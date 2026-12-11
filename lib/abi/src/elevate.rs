//! The per-invocation elevation IPC protocol (`plans/CAPABILITY_USE.md` CU5).
//!
//! Elevation is *starting a new process under a more-privileged account,
//! through the one spawn-as-user holder, after re-authentication* — never a
//! runtime capability raise. The shell forwards an `elevate <user> <program>`
//! request to the **session supervisor serving its own console** (the login
//! process, which already holds `CAP_SPAWN_AS_USER` + `CAP_USERS_READ`); the
//! supervisor re-authenticates the target account exactly as a fresh login
//! would (timing-equalised, secret dropped immediately), spawns the program
//! as that account on the same console, and replies with the program's exit
//! code once it finishes. The requesting shell's own identity and capability
//! set are never touched.
//!
//! A [`ElevateRequest::Run`] carries a bounded argument vector, so a caller
//! can run the tool that already owns a store with the one change a user
//! asked for instead of growing a second writer for that store. The vector
//! widens no authority — the request already named an arbitrary absolute
//! program — and the supervisor performs every check it always did.
//!
//! A graphical caller cannot use that exchange: its reply arrives only
//! once the elevated program has exited, so a desktop session posting it
//! would stop serving windows to the very program it is waiting for. Such
//! a caller posts [`ElevateRequest::Launch`] instead — the identical
//! re-authentication, but the reply carries the started program's pid and
//! the broker never waits for it. The elevated program is interactive and
//! collects its own input, which is why the launch carries no argv.
//!
//! A caller that must *show* what an elevated run printed posts
//! [`ElevateRequest::Capture`]: the identical re-authentication and the
//! identical run, but the child's standard output is bound to a pipe the
//! supervisor owns and drained under [`ELEVATE_MAX_OUTPUT`], and the reply
//! carries those bytes beside the exit code. It is a separate form rather
//! than a flag on [`ElevateRequest::Run`] because relaying a program's
//! output to an unprivileged caller is a new information flow and is meant
//! to be visible as one at the call site. It widens no authority: the
//! caller must still offer the account's password, and an account that can
//! be re-authenticated could already be given a shell through
//! [`ElevateRequest::Launch`] — what the seam bounds is the *volume* of
//! relayed bytes, not their secrecy.
//!
//! A caller that must speak a protocol to the program it starts posts
//! [`ElevateRequest::LaunchWired`]: the identical re-authentication as a
//! launch, but the program's standard input and output are pipes the broker
//! makes, and the reply hands the caller its ends of them as delegations to
//! redeem, beside the program's kernel-attested instance. It is how the
//! desktop runs the screen recorder as an administrator for one recording
//! whose sound the signed-in account may not record, and the broker starts no
//! other program this way.
//!
//! The same broker also answers a narrower [`ElevateRequest::Verify`]
//! request that re-authenticates the **caller's own** kernel-attested
//! account and runs nothing — the primitive a graphical session's screen
//! lock needs, without a second authenticator existing anywhere in the
//! tree. It carries no username or uid on the wire: the supervisor reads
//! the caller's attested uid off the same `call_peer_origin` result the
//! console check already uses, so a lock screen can never be tricked into
//! checking a password against someone else's account.
//!
//! [`ElevateRequest::VerifyAccount`] re-authenticates a *named* account and
//! runs nothing: how the password of an account whose SMB sign-in an
//! administrator has just turned on is typed now rather than at its next
//! sign-in (`plans/SHARING.md` §2.3). It widens nothing a [`ElevateRequest::Run`]
//! does not already offer, and is metered and audited the same way.
//!
//! # Rendezvous
//!
//! Each console's supervisor binds its own synchronous call endpoint under
//! [`elevate_endpoint`]`(console)` — a reserved per-console id, exactly the
//! [`crate::mailbox_ipc::MAILBOX_ENDPOINT`] pattern — so elevation on one
//! console never queues behind another's. Both ends derive the id from their
//! **kernel-attested** console ([`crate::Origin::console`], via
//! `self_origin`), never from a claimed value, and the serving supervisor
//! additionally cross-checks each caller's attested console against its own
//! (`call_peer_origin`) before touching the request.
//!
//! # Security posture
//!
//! The endpoint is unrestricted-sender: the gate is the re-authentication
//! itself, exactly as the login prompt is reachable by anyone at the
//! keyboard. An account may allow a program only when every capability the
//! program's signed manifest requests lies within the account's ceiling; the
//! supervisor decides that from its own database and the manifest, never
//! from the request. A wrong password, an unknown account, a locked account,
//! and an account that may not allow the program are refused
//! **indistinguishably** ([`ElevateReply::Refused`] with
//! [`Errno::PermissionDenied`]), and every attempt is audited by the
//! supervisor and metered per account with the login screen's own budget,
//! so a request for an account still cooling down is answered
//! [`ElevateReply::Cooling`] without being checked. The request carries the
//! offered password in the clear across the kernel-copied IPC buffer (the
//! same trust boundary as typing it at the login prompt); both ends zeroise
//! their copies as soon as the exchange resolves.

use core::num::NonZeroU64;

use crate::le::{
    put_i32, put_i64, put_u32, put_u64, read_i32, read_i64, read_u32, read_u64, Reader, Writer,
};
use crate::origin::{ProcId, PROC_ID_LEN};
use crate::process::CONSOLE_INDEX_MAX;
use crate::secret::Secret;
use crate::time::Duration64;
use crate::Errno;

/// Protocol version carried by every [`ElevateRequest`]; a request with any
/// other version is refused at decode (fail closed, never guessed).
pub const ELEVATE_VERSION: u16 = 1;

/// Hard byte bound on one encoded [`ElevateRequest`] — also the endpoint's
/// maximum request size. A fail-closed memory bound (the strings inside are
/// semantically validated by the supervisor), mirroring
/// [`crate::users_admin::USERS_ADMIN_MAX_REQUEST`].
///
/// Wide enough for the account, the offered secret, an absolute program path,
/// and a full [`ELEVATE_MAX_ARGV_BYTES`] argument vector with its framing.
pub const ELEVATE_MAX_REQUEST: usize = 2048;

/// Most arguments one [`ElevateRequest::Run`] may carry.
///
/// A containment bound, not a capacity: the vector exists so a caller can
/// hand a store-writing tool the changes a user asked for, and a staged
/// change costs `configure` three words — its expectation, its key and its
/// value — so twenty-one changes and the `--` before them fit.
/// [`ELEVATE_MAX_ARGV_BYTES`] bounds the request whatever the count.
pub const ELEVATE_MAX_ARGS: usize = 64;

/// Longest single argument, in bytes.
///
/// Holds every value the configuration registry admits — a key name, a
/// closed-set spelling, an absolute path, or a full list of network time
/// servers — and refuses anything that could only be a paste of something
/// else.
pub const ELEVATE_MAX_ARG_LEN: usize = 512;

/// Most argument *content* bytes one request may carry, across the whole
/// vector and excluding the per-argument framing.
///
/// Bounds the vector as a whole, so [`ELEVATE_MAX_ARGS`] arguments each at
/// [`ELEVATE_MAX_ARG_LEN`] cannot together outgrow the request.
pub const ELEVATE_MAX_ARGV_BYTES: usize = 1024;

/// Most bytes of a captured run's standard output one
/// [`ElevateReply::Captured`] carries.
///
/// A fixed containment bound, not a capacity: it caps how much
/// attacker-influenced text an unprivileged caller can have a privileged
/// program hand back in one exchange. Sized from the widest listing the
/// only consumer asks for — the `configure` tool printing both
/// configuration registries, whose per-interface lines run to roughly a
/// kilobyte for an interface with every key set — so a machine's whole
/// addressing fits and a program that prints an unbounded stream does not.
/// A run that prints more is answered [`ElevateReply::Overran`], never
/// truncated.
pub const ELEVATE_MAX_OUTPUT: usize = 4096;

/// Byte length of the fixed head every encoded [`ElevateReply`] carries: a
/// status word and the value word beside it.
const REPLY_HEAD_LEN: usize = 12;

/// Byte length of an encoded [`ElevateReply::Wired`]: the head, the started
/// program's instance, and its two delegation handles.
const WIRED_REPLY_LEN: usize = REPLY_HEAD_LEN + PROC_ID_LEN + 8 + 8;

/// Largest encoded [`ElevateReply`] — also the endpoint's maximum reply
/// size. A captured run and an account listing append a length-prefixed
/// region bounded by [`ELEVATE_MAX_OUTPUT`], and a wired launch a short fixed
/// tail; every other reply is exactly the fixed head.
pub const ELEVATE_MAX_REPLY: usize = REPLY_HEAD_LEN + 4 + ELEVATE_MAX_OUTPUT;

/// Base of the reserved per-console elevation endpoint-id range; console
/// `n`'s supervisor serves `ELEVATE_ENDPOINT_BASE + n`. (`b"ELV"` spelled in
/// hex, disjoint from [`crate::mailbox_ipc::MAILBOX_ENDPOINT`] and every
/// other reserved id.)
pub const ELEVATE_ENDPOINT_BASE: u64 = 0x454C_5600;

/// The elevation call-endpoint id serving installed console `console`.
///
/// Both ends pass their **kernel-attested** console index
/// ([`crate::Origin::console`]); a value past [`CONSOLE_INDEX_MAX`] —
/// including the [`crate::ORIGIN_CONSOLE_NONE`] "not console-backed"
/// sentinel — names no endpoint and fails closed, so a process with no
/// console can never derive a rendezvous.
///
/// # Errors
///
/// [`Errno::OutOfRange`] when `console` is not a representable installed
/// console index.
pub const fn elevate_endpoint(console: u64) -> Result<u64, Errno> {
    if console > CONSOLE_INDEX_MAX as u64 {
        return Err(Errno::OutOfRange);
    }
    Ok(ELEVATE_ENDPOINT_BASE + console)
}

/// The argument vector an [`ElevateRequest::Run`] hands the program it
/// starts.
///
/// Bounded three ways ([`ELEVATE_MAX_ARGS`], [`ELEVATE_MAX_ARG_LEN`],
/// [`ELEVATE_MAX_ARGV_BYTES`]) and checked by one shared rule at both
/// construction and decode, so an encoder and a decoder can never disagree
/// on what is admissible.
///
/// The arguments are **data**: the broker hands them to the program
/// verbatim and interprets none of them, so an empty argument is a
/// well-formed one and is carried as typed. Every argument's *meaning* is
/// the started program's to judge, and it fails closed on anything it does
/// not understand exactly as it does on a command line.
///
/// It carries either a caller's slice or the packed wire bytes a decode
/// borrowed, because this crate has no allocator to rebuild a slice with;
/// the two compare and iterate identically, so which one a value holds is
/// never observable.
#[derive(Copy, Clone)]
pub struct ElevateArgv<'a> {
    repr: ArgvRepr<'a>,
}

/// How an [`ElevateArgv`] is holding its arguments.
#[derive(Copy, Clone)]
enum ArgvRepr<'a> {
    /// A caller's own slice.
    Slice(&'a [&'a str]),
    /// The `count`-argument packed region a decode borrowed, already
    /// validated: `count` repetitions of a `u16` length and that many UTF-8
    /// bytes, and nothing after them.
    Packed { count: u16, bytes: &'a [u8] },
}

impl<'a> ElevateArgv<'a> {
    /// The empty vector: the program is started with no arguments of its
    /// own, which is what every request carried before the vector existed.
    pub const NONE: Self = Self {
        repr: ArgvRepr::Slice(&[]),
    };

    /// The vector over `args`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] when `args` holds more than
    /// [`ELEVATE_MAX_ARGS`] arguments, one longer than
    /// [`ELEVATE_MAX_ARG_LEN`], or more than [`ELEVATE_MAX_ARGV_BYTES`]
    /// content bytes in total.
    pub fn new(args: &'a [&'a str]) -> Result<Self, Errno> {
        check_argv(args.len(), args.iter().map(|arg| arg.len()))?;
        Ok(Self {
            repr: ArgvRepr::Slice(args),
        })
    }

    /// How many arguments the vector carries.
    #[must_use]
    pub const fn len(&self) -> usize {
        match self.repr {
            ArgvRepr::Slice(args) => args.len(),
            ArgvRepr::Packed { count, .. } => count as usize,
        }
    }

    /// Whether the program is started with no arguments of its own.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The arguments, in order.
    #[must_use]
    pub const fn iter(&self) -> ElevateArgvIter<'a> {
        match self.repr {
            ArgvRepr::Slice(args) => ElevateArgvIter::Slice(args),
            ArgvRepr::Packed { count, bytes } => ElevateArgvIter::Packed { left: count, bytes },
        }
    }

    /// The encoded length of the vector: the count, then each argument's
    /// length prefix and bytes.
    fn encoded_len(&self) -> usize {
        self.iter().fold(2, |total, arg| total + 2 + arg.len())
    }
}

impl<'a> IntoIterator for ElevateArgv<'a> {
    type Item = &'a str;
    type IntoIter = ElevateArgvIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &ElevateArgv<'a> {
    type Item = &'a str;
    type IntoIter = ElevateArgvIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl PartialEq for ElevateArgv<'_> {
    /// By content, so a decoded vector equals the slice it was encoded from.
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl Eq for ElevateArgv<'_> {}

impl core::fmt::Debug for ElevateArgv<'_> {
    /// By content, for the same reason equality is.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// The arguments of an [`ElevateArgv`], in order.
#[derive(Clone, Debug)]
pub enum ElevateArgvIter<'a> {
    /// Walking a caller's slice.
    Slice(&'a [&'a str]),
    /// Walking a validated packed region.
    Packed {
        /// Arguments still to yield.
        left: u16,
        /// The remaining length-prefixed arguments.
        bytes: &'a [u8],
    },
}

impl<'a> Iterator for ElevateArgvIter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        match self {
            Self::Slice(args) => {
                let (first, rest) = args.split_first()?;
                *args = rest;
                Some(first)
            }
            Self::Packed { left, bytes } => {
                if *left == 0 {
                    return None;
                }
                // The region was validated at decode, so every step here
                // succeeds; ending the walk on a short read keeps that an
                // invariant rather than a panic.
                let mut r = Reader::new(bytes);
                let arg = r.str().ok()?;
                *bytes = bytes.get(r.position()..)?;
                *left -= 1;
                Some(arg)
            }
        }
    }
}

/// Most bytes the packed arguments of one [`ElevateWords`] occupy: every
/// argument's length prefix and its bytes.
pub(crate) const ELEVATE_WORDS_BYTES: usize = ELEVATE_MAX_ARGS * 2 + ELEVATE_MAX_ARGV_BYTES;

/// An argument vector held by value, for a fixed frame that carries one
/// rather than borrowing it.
///
/// Admitted by the one rule an [`ElevateArgv`] is, at construction and at
/// decode alike, and read back as one ([`argv`](Self::argv)), so the words a
/// frame carried and the vector a request hands the program cannot differ.
#[derive(Copy, Clone)]
pub struct ElevateWords {
    count: u16,
    len: u16,
    /// Each argument's `u16` length and bytes, back to back; zero past `len`.
    packed: [u8; ELEVATE_WORDS_BYTES],
}

impl ElevateWords {
    /// No arguments.
    pub const NONE: Self = Self {
        count: 0,
        len: 0,
        packed: [0; ELEVATE_WORDS_BYTES],
    };

    /// The words of `args`, in order.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] exactly where [`ElevateArgv::new`] refuses
    /// `args`.
    pub fn new(args: &[&str]) -> Result<Self, Errno> {
        check_argv(args.len(), args.iter().map(|arg| arg.len()))?;
        let mut words = Self::NONE;
        let len = {
            let mut w = Writer::new(&mut words.packed);
            for arg in args {
                w.str(arg)?;
            }
            w.written()
        };
        words.len = u16::try_from(len).map_err(|_| Errno::LengthOutOfRange)?;
        words.count = u16::try_from(args.len()).map_err(|_| Errno::LengthOutOfRange)?;
        Ok(words)
    }

    /// The words as the vector a request carries.
    #[must_use]
    pub fn argv(&self) -> ElevateArgv<'_> {
        ElevateArgv {
            repr: ArgvRepr::Packed {
                count: self.count,
                bytes: self.packed_bytes(),
            },
        }
    }

    /// How many words there are.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count as usize
    }

    /// Whether there are none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The word count and the packed words, as a frame carries them.
    pub(crate) fn packed(&self) -> (u16, &[u8]) {
        (self.count, self.packed_bytes())
    }

    /// How many bytes the packed words take.
    pub(crate) const fn packed_len(&self) -> usize {
        self.len as usize
    }

    /// The `count` words packed in `bytes`, checked whole by the rule a
    /// constructed vector obeys.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for a region past the bound, a word running
    /// past the region or past its own bound, or bytes left after the last
    /// word; [`Errno::OutOfRange`] for a word that is not UTF-8.
    pub(crate) fn from_packed(count: u16, bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() > ELEVATE_WORDS_BYTES {
            return Err(Errno::LengthOutOfRange);
        }
        let mut r = Reader::new(bytes);
        read_words(&mut r, count)?;
        if !r.exhausted() {
            return Err(Errno::LengthOutOfRange);
        }
        let mut words = Self::NONE;
        words.packed[..bytes.len()].copy_from_slice(bytes);
        words.len = u16::try_from(bytes.len()).map_err(|_| Errno::LengthOutOfRange)?;
        words.count = count;
        Ok(words)
    }

    fn packed_bytes(&self) -> &[u8] {
        self.packed.get(..usize::from(self.len)).unwrap_or(&[])
    }
}

impl PartialEq for ElevateWords {
    /// By content, as the vector they view compares.
    fn eq(&self, other: &Self) -> bool {
        self.argv() == other.argv()
    }
}

impl Eq for ElevateWords {}

impl core::fmt::Debug for ElevateWords {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(&self.argv(), f)
    }
}

/// The one admissibility rule for an argument vector, applied to a caller's
/// slice and to a decoded region alike.
///
/// # Errors
///
/// [`Errno::LengthOutOfRange`] when the count, any one argument, or the
/// total content exceeds its bound.
fn check_argv(count: usize, lengths: impl Iterator<Item = usize>) -> Result<(), Errno> {
    if count > ELEVATE_MAX_ARGS {
        return Err(Errno::LengthOutOfRange);
    }
    let mut total = 0usize;
    for len in lengths {
        if len > ELEVATE_MAX_ARG_LEN {
            return Err(Errno::LengthOutOfRange);
        }
        total = total.saturating_add(len);
        if total > ELEVATE_MAX_ARGV_BYTES {
            return Err(Errno::LengthOutOfRange);
        }
    }
    Ok(())
}

/// Wire opcode naming an [`ElevateRequest::Run`] request.
const OPCODE_RUN: u8 = 0;
/// Wire opcode naming an [`ElevateRequest::Verify`] request.
const OPCODE_VERIFY: u8 = 1;
/// Wire opcode naming an [`ElevateRequest::Launch`] request.
const OPCODE_LAUNCH: u8 = 2;
/// Wire opcode naming an [`ElevateRequest::Capture`] request.
const OPCODE_CAPTURE: u8 = 3;
/// Wire opcode naming an [`ElevateRequest::Authorisers`] request.
const OPCODE_AUTHORISERS: u8 = 4;
/// Wire opcode naming an [`ElevateRequest::LaunchWired`] request.
const OPCODE_LAUNCH_WIRED: u8 = 5;
/// Wire opcode naming an [`ElevateRequest::VerifyAccount`] request.
const OPCODE_VERIFY_ACCOUNT: u8 = 6;

/// One elevation request, posted to the console's supervisor.
///
/// The strings are only *shape*-checked here (UTF-8, within
/// [`ELEVATE_MAX_REQUEST`], non-empty); the supervisor performs the semantic
/// validation (account exists, password verifies, program resolves) and
/// refuses all failures indistinguishably. Every `password` field is a
/// secret: every holder zeroises its buffer as soon as the exchange
/// resolves.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ElevateRequest<'a> {
    /// Re-authenticate `username` and, on success, run `program` as that
    /// account with the argument vector `argv`.
    ///
    /// The vector is what lets a caller run the tool that already owns a
    /// store with the one change a user asked for, rather than growing a
    /// second writer for that store. It widens no authority: the request
    /// already named an arbitrary absolute program, and the broker still
    /// re-authenticates the account, loads through the ordinary signed load
    /// gate, runs as that account, and audits the decision.
    Run {
        /// The target account to re-authenticate and run as.
        username: &'a str,
        /// The offered password for that account.
        password: Secret<'a>,
        /// Absolute path of the program to spawn on success.
        program: &'a str,
        /// The arguments to hand it, [`ElevateArgv::NONE`] for none.
        argv: ElevateArgv<'a>,
    },
    /// Re-authenticate `username` and, on success, run `program` as that
    /// account with the argument vector `argv`, answering **what it
    /// printed** beside its exit code.
    ///
    /// The same authority, re-authentication, signed load gate, run-as-uid
    /// and audit as [`Self::Run`]; the difference is the information flow,
    /// which is why it is its own form. The child's standard output and
    /// standard error are bound to one pipe the supervisor owns rather than
    /// the caller's console, drained under [`ELEVATE_MAX_OUTPUT`], and
    /// returned as [`ElevateReply::Captured`]. Its standard input is closed — a run
    /// nobody can see cannot be prompting — and a run that prints more
    /// than the bound is answered [`ElevateReply::Overran`] with no bytes
    /// at all, never a truncation the caller could mistake for the whole.
    Capture {
        /// The target account to re-authenticate and run as.
        username: &'a str,
        /// The offered password for that account.
        password: Secret<'a>,
        /// Absolute path of the program to spawn on success.
        program: &'a str,
        /// The arguments to hand it, [`ElevateArgv::NONE`] for none.
        argv: ElevateArgv<'a>,
    },
    /// Re-authenticate the **calling principal's own** account against
    /// `password`; run nothing.
    ///
    /// Deliberately carries no username or uid: the broker authenticates
    /// against the caller's kernel-attested uid (the same attestation the
    /// console placement check already reads), never a value the request
    /// itself supplies, so a caller can only ever re-verify *itself* — the
    /// primitive a screen lock needs and nothing more.
    Verify {
        /// The offered password for the caller's own account.
        password: Secret<'a>,
    },
    /// Re-authenticate `username` against `password`; run nothing.
    ///
    /// A verified password reaches the kernel as every verification's does,
    /// which keeps its NT hash for an account whose SMB sign-in waits for
    /// one. Answered [`ElevateReply::Verified`].
    VerifyAccount {
        /// The account whose password is offered.
        username: &'a str,
        /// The offered password for that account.
        password: Secret<'a>,
    },
    /// Re-authenticate `username` and, on success, start `program` as that
    /// account **without waiting for it**, answering its pid.
    ///
    /// The same authority and the same re-authentication as [`Self::Run`];
    /// only the reply timing differs. It exists for a caller that must keep
    /// serving the elevated program while it runs — a graphical session,
    /// which owns the compositor the program draws through — and would
    /// otherwise deadlock against a reply that waits for that program's
    /// exit. The program is interactive: it takes no argv and collects
    /// whatever it needs itself.
    Launch {
        /// The target account to re-authenticate and run as.
        username: &'a str,
        /// The offered password for that account.
        password: Secret<'a>,
        /// Absolute path of the program to start on success.
        program: &'a str,
    },
    /// Re-authenticate `username` and, on success, start `program` as that
    /// account with its standard input and output wired to the caller,
    /// without waiting for it, answering [`ElevateReply::Wired`].
    ///
    /// The same authority and re-authentication as [`Self::Launch`]; what
    /// differs is where the program's streams go. The broker makes the two
    /// pipes, starts the program in the caller's own login session, and hands
    /// the caller its ends of them, so the caller speaks a protocol to a
    /// program running with authority the caller does not hold. Only the
    /// screen recorder is started this way; every other program is refused.
    LaunchWired {
        /// The target account to re-authenticate and run as.
        username: &'a str,
        /// The offered password for that account.
        password: Secret<'a>,
        /// Absolute path of the program to start on success.
        program: &'a str,
    },
    /// Which accounts may allow `program`, from the `offset`th: whether the
    /// caller's own account may, and a page of those that may.
    ///
    /// Answered only to the desktop session presenting on the supervisor's
    /// own console, for a program in one of the system's read-only stores:
    /// the system's authorisation prompt is its one use. A page names each
    /// account by its shown and login names, never by the authority that
    /// qualifies it, and names no account that may not.
    Authorisers {
        /// Absolute path of the program the prompt is for.
        program: &'a str,
        /// The first account of the page, counted from zero.
        offset: u32,
    },
}

impl<'a> ElevateRequest<'a> {
    /// Encode the request little-endian into `out`, returning the encoded
    /// length.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] when a field is empty or the encoding
    /// would exceed [`ELEVATE_MAX_REQUEST`]; [`Errno::BufferTooSmall`] when
    /// `out` cannot hold it, which leaves `out` untouched rather than holding
    /// a password the rest did not follow.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Errno> {
        let total = self.encoded_len()?;
        if total > ELEVATE_MAX_REQUEST {
            return Err(Errno::LengthOutOfRange);
        }
        if out.len() < total {
            return Err(Errno::BufferTooSmall);
        }
        let mut w = Writer::new(out);
        w.u16(ELEVATE_VERSION)?;
        w.u8(self.opcode())?;
        match *self {
            Self::Run {
                username,
                password,
                program,
                argv,
            }
            | Self::Capture {
                username,
                password,
                program,
                argv,
            } => {
                w.str(username)?;
                w.str(password.expose())?;
                w.str(program)?;
                w.u16(u16::try_from(argv.len()).map_err(|_| Errno::LengthOutOfRange)?)?;
                for arg in argv {
                    w.str(arg)?;
                }
            }
            Self::Launch {
                username,
                password,
                program,
            }
            | Self::LaunchWired {
                username,
                password,
                program,
            } => {
                w.str(username)?;
                w.str(password.expose())?;
                w.str(program)?;
            }
            Self::Verify { password } => w.str(password.expose())?,
            Self::VerifyAccount { username, password } => {
                w.str(username)?;
                w.str(password.expose())?;
            }
            Self::Authorisers { program, offset } => {
                w.str(program)?;
                w.u32(offset)?;
            }
        }
        Ok(w.written())
    }

    /// The bytes the request encodes to, every field checked.
    fn encoded_len(&self) -> Result<usize, Errno> {
        let body = match *self {
            Self::Run {
                username,
                password,
                program,
                argv,
            }
            | Self::Capture {
                username,
                password,
                program,
                argv,
            } => {
                if username.is_empty() || password.is_empty() || program.is_empty() {
                    return Err(Errno::LengthOutOfRange);
                }
                check_argv(argv.len(), argv.iter().map(str::len))?;
                (2 + username.len())
                    + (2 + password.len())
                    + (2 + program.len())
                    + argv.encoded_len()
            }
            Self::Launch {
                username,
                password,
                program,
            }
            | Self::LaunchWired {
                username,
                password,
                program,
            } => {
                if username.is_empty() || password.is_empty() || program.is_empty() {
                    return Err(Errno::LengthOutOfRange);
                }
                (2 + username.len()) + (2 + password.len()) + (2 + program.len())
            }
            Self::Verify { password } => {
                if password.is_empty() {
                    return Err(Errno::LengthOutOfRange);
                }
                2 + password.len()
            }
            Self::VerifyAccount { username, password } => {
                if username.is_empty() || password.is_empty() {
                    return Err(Errno::LengthOutOfRange);
                }
                (2 + username.len()) + (2 + password.len())
            }
            Self::Authorisers { program, .. } => {
                if program.is_empty() {
                    return Err(Errno::LengthOutOfRange);
                }
                (2 + program.len()) + 4
            }
        };
        Ok(2 + 1 + body)
    }

    /// The wire opcode naming this request.
    const fn opcode(&self) -> u8 {
        match *self {
            Self::Run { .. } => OPCODE_RUN,
            Self::Verify { .. } => OPCODE_VERIFY,
            Self::VerifyAccount { .. } => OPCODE_VERIFY_ACCOUNT,
            Self::Launch { .. } => OPCODE_LAUNCH,
            Self::Capture { .. } => OPCODE_CAPTURE,
            Self::Authorisers { .. } => OPCODE_AUTHORISERS,
            Self::LaunchWired { .. } => OPCODE_LAUNCH_WIRED,
        }
    }

    /// Decode a request from `bytes`, failing closed on any malformation:
    /// wrong version, an unknown opcode, over-long buffer, a field running
    /// past the end, non-UTF-8 bytes, an empty field, or trailing bytes.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] / [`Errno::OutOfRange`] per the rules
    /// above — never a partial decode.
    pub fn decode(bytes: &'a [u8]) -> Result<Self, Errno> {
        if bytes.len() > ELEVATE_MAX_REQUEST {
            return Err(Errno::LengthOutOfRange);
        }
        let mut r = Reader::new(bytes);
        if r.u16()? != ELEVATE_VERSION {
            return Err(Errno::OutOfRange);
        }
        let request = match r.u8()? {
            opcode @ (OPCODE_RUN | OPCODE_LAUNCH | OPCODE_CAPTURE | OPCODE_LAUNCH_WIRED) => {
                let username = r.str()?;
                let password = Secret::new(r.str()?);
                let program = r.str()?;
                if username.is_empty() || password.is_empty() || program.is_empty() {
                    return Err(Errno::LengthOutOfRange);
                }
                match opcode {
                    OPCODE_RUN => Self::Run {
                        username,
                        password,
                        program,
                        argv: read_argv(&mut r)?,
                    },
                    OPCODE_CAPTURE => Self::Capture {
                        username,
                        password,
                        program,
                        argv: read_argv(&mut r)?,
                    },
                    OPCODE_LAUNCH_WIRED => Self::LaunchWired {
                        username,
                        password,
                        program,
                    },
                    _ => Self::Launch {
                        username,
                        password,
                        program,
                    },
                }
            }
            OPCODE_VERIFY => {
                let password = Secret::new(r.str()?);
                if password.is_empty() {
                    return Err(Errno::LengthOutOfRange);
                }
                Self::Verify { password }
            }
            OPCODE_VERIFY_ACCOUNT => {
                let username = r.str()?;
                let password = Secret::new(r.str()?);
                if username.is_empty() || password.is_empty() {
                    return Err(Errno::LengthOutOfRange);
                }
                Self::VerifyAccount { username, password }
            }
            OPCODE_AUTHORISERS => {
                let program = r.str()?;
                if program.is_empty() {
                    return Err(Errno::LengthOutOfRange);
                }
                Self::Authorisers {
                    program,
                    offset: r.u32()?,
                }
            }
            _ => return Err(Errno::OutOfRange),
        };
        if !r.exhausted() {
            return Err(Errno::LengthOutOfRange);
        }
        Ok(request)
    }
}

/// What an [`ElevateRequest::LaunchWired`] started, as its caller takes it up.
///
/// The program is the broker's child, and the broker reaps it. The caller
/// speaks to it over the two pipe ends these delegations convey, and names it
/// by its instance in every grant it makes it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WiredLaunch {
    /// The program's process, as the kernel attested the broker's child.
    pub instance: ProcId,
    /// The delegation the caller redeems for the write end of the pipe the
    /// program reads as its standard input.
    pub input: NonZeroU64,
    /// The delegation the caller redeems for the read end of the pipe the
    /// program writes as its standard output.
    pub output: NonZeroU64,
}

/// The supervisor's answer to one [`ElevateRequest`].
///
/// Borrows the buffer it was decoded from, because [`Self::Captured`] and
/// [`Self::Authorisers`] carry bytes of it and this crate has no allocator to
/// own them with; every other variant borrows nothing.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ElevateReply<'a> {
    /// A [`ElevateRequest::Run`] re-authenticated, the program ran on the
    /// caller's console as that account, and it exited with this code.
    Completed {
        /// The elevated program's exit status, exactly as `wait` reported it.
        exit_code: i32,
    },
    /// A [`ElevateRequest::Verify`] re-authenticated the caller's own
    /// account; nothing was run.
    Verified,
    /// A [`ElevateRequest::Launch`] re-authenticated and the program was
    /// started as that account; it is still running.
    ///
    /// The pid lets the caller recognise the elevated program among its
    /// peers (a graphical session matches it to the window client that
    /// connects). It is the broker's child, not the caller's, so the caller
    /// cannot wait on it — the broker reaps it.
    Launched {
        /// Process id of the started program, always non-negative.
        pid: i64,
    },
    /// An [`ElevateRequest::LaunchWired`] re-authenticated and the program was
    /// started as that account, wired to the caller; it is still running.
    Wired(WiredLaunch),
    /// An [`ElevateRequest::Capture`] re-authenticated, the program ran as
    /// that account with its output bound to the supervisor's pipe, and it
    /// exited with this code having printed these bytes.
    ///
    /// The output is *everything* the program wrote, its standard error
    /// among it, so a refusal is read in the program's own words: a run that
    /// printed more than [`ELEVATE_MAX_OUTPUT`] answers [`Self::Overran`]
    /// instead, so a caller never reads a prefix as if it were the lot.
    /// The bytes are the program's, not the supervisor's — arbitrary,
    /// possibly not UTF-8, and to be treated as data by whoever asked for
    /// them.
    Captured {
        /// The elevated program's exit status, exactly as `wait` reported
        /// it.
        exit_code: i32,
        /// Everything it wrote to standard output.
        output: &'a [u8],
    },
    /// An [`ElevateRequest::Capture`] re-authenticated and the program ran,
    /// but it printed more than [`ELEVATE_MAX_OUTPUT`]; no output is
    /// returned.
    ///
    /// Distinct from a refusal because the run genuinely happened and its
    /// exit code is real — whatever it did, it did — and distinct from
    /// [`Self::Captured`] because a truncated prefix is a different answer
    /// from a complete one and must not be mistaken for it.
    Overran {
        /// The elevated program's exit status.
        exit_code: i32,
    },
    /// The answer to an [`ElevateRequest::Authorisers`]: whether the caller's
    /// own account may allow the program, and a page of the accounts that
    /// may, as [`crate::session_ipc::encode_account_page`] writes one.
    ///
    /// When `own` is set the caller's own account leads the listing, so the
    /// prompt that offers it first and the others after reads them in the
    /// order they are listed.
    Authorisers {
        /// Whether the caller's own account may allow it.
        own: bool,
        /// The page, which [`crate::session_ipc::decode_account_page`] reads.
        page: &'a [u8],
    },
    /// The account the request is for is still cooling down after refused
    /// attempts: nothing was checked, and nothing will be until
    /// `retry_after` has passed.
    Cooling {
        /// How long until the account may be tried again.
        retry_after: Duration64,
    },
    /// The request was refused. Authentication failures (wrong password,
    /// unknown account, locked account) are all
    /// [`Errno::PermissionDenied`], indistinguishably; other codes report
    /// mechanical failures (an unresolvable program, a spawn refusal).
    Refused(Errno),
}

/// Wire status word naming a completed [`ElevateReply::Verified`] reply.
const STATUS_VERIFIED: i32 = 1;
/// Wire status word naming an [`ElevateReply::Launched`] reply.
const STATUS_LAUNCHED: i32 = 2;
/// Wire status word naming an [`ElevateReply::Captured`] reply.
const STATUS_CAPTURED: i32 = 3;
/// Wire status word naming an [`ElevateReply::Overran`] reply.
const STATUS_OVERRAN: i32 = 4;
/// Wire status word naming an [`ElevateReply::Authorisers`] reply.
const STATUS_AUTHORISERS: i32 = 5;
/// Wire status word naming an [`ElevateReply::Cooling`] reply.
const STATUS_COOLING: i32 = 6;
/// Wire status word naming an [`ElevateReply::Wired`] reply.
const STATUS_WIRED: i32 = 7;

const _: () = assert!(
    crate::session_ipc::SESSION_MAX_REPLY <= ELEVATE_MAX_OUTPUT,
    "an account page fits the reply's region"
);
const _: () = assert!(
    WIRED_REPLY_LEN <= ELEVATE_MAX_REPLY,
    "a wired launch fits the reply"
);

impl<'a> ElevateReply<'a> {
    /// Encode the reply into `out`, returning the encoded length.
    ///
    /// The first word is a result discriminant: `0` for a completed run,
    /// `1` for a verified re-authentication, `2` for a started program,
    /// `3` for a captured one, `4` for one whose output overran the bound,
    /// `5` for the accounts that may allow a program, `6` for an account
    /// cooling down, `7` for a program started wired to the caller, else the
    /// negated [`Errno`] discriminant (the [`crate::driver_store`]
    /// status-word convention). The second word is the exit code of a
    /// completed, captured, or overrun run, the pid of a started program,
    /// the own-account flag of a listing, the wait in nanoseconds of a
    /// cooling account, and `0` for [`Self::Verified`], [`Self::Wired`] and
    /// [`Self::Refused`]. A [`Self::Captured`] or [`Self::Authorisers`] reply
    /// appends a `u32` length and that many bytes, and a [`Self::Wired`] one
    /// the program's instance and its two delegation handles; every other
    /// reply ends at the head.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] when `out` cannot hold the encoding;
    /// [`Errno::OutOfRange`] on a negative pid, an output longer than
    /// [`ELEVATE_MAX_OUTPUT`], or a wired launch naming no process.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Errno> {
        if out.len() < REPLY_HEAD_LEN {
            return Err(Errno::BufferTooSmall);
        }
        // The word is `i64`-wide because it carries a pid, and a pid is a
        // task id drawn over the whole 64-bit space; an exit code merely
        // widens into it.
        let (status, word) = match *self {
            Self::Completed { exit_code } => (0, i64::from(exit_code)),
            Self::Verified => (STATUS_VERIFIED, 0),
            Self::Launched { pid } => {
                if pid < 0 {
                    return Err(Errno::OutOfRange);
                }
                (STATUS_LAUNCHED, pid)
            }
            Self::Captured { exit_code, output } => {
                return encode_region(out, STATUS_CAPTURED, i64::from(exit_code), output);
            }
            Self::Authorisers { own, page } => {
                crate::session_ipc::decode_account_page(page).map_err(|_| Errno::OutOfRange)?;
                return encode_region(out, STATUS_AUTHORISERS, i64::from(own), page);
            }
            Self::Overran { exit_code } => (STATUS_OVERRAN, i64::from(exit_code)),
            Self::Wired(launch) => return encode_wired(out, launch),
            Self::Cooling { retry_after } => (
                STATUS_COOLING,
                i64::try_from(retry_after.saturating_total_nanos()).unwrap_or(i64::MAX),
            ),
            Self::Refused(err) => (-err.as_i32(), 0),
        };
        put_i32(out, 0, status);
        put_i64(out, 4, word);
        Ok(REPLY_HEAD_LEN)
    }

    /// Decode a reply from `bytes`, failing closed on a wrong length, an
    /// unknown errno, an unrecognised status word, a launched pid that is
    /// negative, a captured output region that is over-long, short, or
    /// followed by trailing bytes, or a wired launch naming no process or a
    /// delegation the kernel never mints.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] on a wrong length;
    /// [`Errno::OutOfRange`] on an unrecognised status word, an
    /// unrepresentable pid, an over-long output region, or a wired launch
    /// naming no process or a zero delegation.
    pub fn decode(bytes: &'a [u8]) -> Result<Self, Errno> {
        if bytes.len() < REPLY_HEAD_LEN || bytes.len() > ELEVATE_MAX_REPLY {
            return Err(Errno::LengthOutOfRange);
        }
        let status = read_i32(bytes, 0);
        let word = read_i64(bytes, 4);
        if status == STATUS_CAPTURED {
            return Ok(Self::Captured {
                exit_code: i32::try_from(word).map_err(|_| Errno::OutOfRange)?,
                output: decode_region(bytes)?,
            });
        }
        if status == STATUS_AUTHORISERS {
            let page = decode_region(bytes)?;
            crate::session_ipc::decode_account_page(page).map_err(|_| Errno::OutOfRange)?;
            return Ok(Self::Authorisers {
                own: match word {
                    0 => false,
                    1 => true,
                    _ => return Err(Errno::OutOfRange),
                },
                page,
            });
        }
        if status == STATUS_WIRED {
            return decode_wired(bytes, word);
        }
        // Every other reply is exactly the head: trailing bytes are a frame
        // this end does not understand, not a longer one to read past.
        if bytes.len() != REPLY_HEAD_LEN {
            return Err(Errno::LengthOutOfRange);
        }
        match status {
            0 => Ok(Self::Completed {
                exit_code: i32::try_from(word).map_err(|_| Errno::OutOfRange)?,
            }),
            STATUS_VERIFIED => Ok(Self::Verified),
            STATUS_LAUNCHED if word >= 0 => Ok(Self::Launched { pid: word }),
            STATUS_OVERRAN => Ok(Self::Overran {
                exit_code: i32::try_from(word).map_err(|_| Errno::OutOfRange)?,
            }),
            STATUS_COOLING => Ok(Self::Cooling {
                retry_after: Duration64::from_nanos(
                    u64::try_from(word).map_err(|_| Errno::OutOfRange)?,
                ),
            }),
            s if s < 0 => {
                let errno = Errno::try_from_status(s).ok_or(Errno::OutOfRange)?;
                Ok(Self::Refused(errno))
            }
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Encode a reply whose head carries `status` and `word`, followed by a `u32`
/// length and `region`'s bytes.
fn encode_region(out: &mut [u8], status: i32, word: i64, region: &[u8]) -> Result<usize, Errno> {
    if region.len() > ELEVATE_MAX_OUTPUT {
        return Err(Errno::OutOfRange);
    }
    let len = u32::try_from(region.len()).map_err(|_| Errno::OutOfRange)?;
    let end = REPLY_HEAD_LEN + 4 + region.len();
    if out.len() < end {
        return Err(Errno::BufferTooSmall);
    }
    put_i32(out, 0, status);
    put_i64(out, 4, word);
    put_u32(out, REPLY_HEAD_LEN, len);
    out[REPLY_HEAD_LEN + 4..end].copy_from_slice(region);
    Ok(end)
}

/// The region a reply carries after its head: a `u32` length and exactly
/// that many bytes, with nothing after them.
fn decode_region(bytes: &[u8]) -> Result<&[u8], Errno> {
    if bytes.len() < REPLY_HEAD_LEN + 4 {
        return Err(Errno::LengthOutOfRange);
    }
    let len = read_u32(bytes, REPLY_HEAD_LEN) as usize;
    if len > ELEVATE_MAX_OUTPUT {
        return Err(Errno::OutOfRange);
    }
    if bytes.len() != REPLY_HEAD_LEN + 4 + len {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(&bytes[REPLY_HEAD_LEN + 4..])
}

/// Encode a [`ElevateReply::Wired`] reply: the head, then the program's
/// instance and its two delegation handles.
fn encode_wired(out: &mut [u8], launch: WiredLaunch) -> Result<usize, Errno> {
    if launch.instance.is_kernel() {
        return Err(Errno::OutOfRange);
    }
    if out.len() < WIRED_REPLY_LEN {
        return Err(Errno::BufferTooSmall);
    }
    put_i32(out, 0, STATUS_WIRED);
    put_i64(out, 4, 0);
    out[REPLY_HEAD_LEN..REPLY_HEAD_LEN + PROC_ID_LEN].copy_from_slice(launch.instance.as_bytes());
    put_u64(out, REPLY_HEAD_LEN + PROC_ID_LEN, launch.input.get());
    put_u64(out, REPLY_HEAD_LEN + PROC_ID_LEN + 8, launch.output.get());
    Ok(WIRED_REPLY_LEN)
}

/// Decode the [`ElevateReply::Wired`] reply `bytes` hold, whose head carried
/// `word`: exactly the head and its tail, naming a process and two
/// delegations.
fn decode_wired(bytes: &[u8], word: i64) -> Result<ElevateReply<'_>, Errno> {
    if bytes.len() != WIRED_REPLY_LEN {
        return Err(Errno::LengthOutOfRange);
    }
    if word != 0 {
        return Err(Errno::OutOfRange);
    }
    let instance = ProcId::from_bytes(&bytes[REPLY_HEAD_LEN..REPLY_HEAD_LEN + PROC_ID_LEN])?;
    if instance.is_kernel() {
        return Err(Errno::OutOfRange);
    }
    // The kernel mints delegation handles from one: zero names none.
    let handle = |at| NonZeroU64::new(read_u64(bytes, at)).ok_or(Errno::OutOfRange);
    Ok(ElevateReply::Wired(WiredLaunch {
        instance,
        input: handle(REPLY_HEAD_LEN + PROC_ID_LEN)?,
        output: handle(REPLY_HEAD_LEN + PROC_ID_LEN + 8)?,
    }))
}

/// A `u16` argument count and that many length-prefixed UTF-8 arguments,
/// validated whole against the same rule an encoder applies.
///
/// Every argument is decoded here — its length read, its bytes taken, its
/// UTF-8 checked — so the region the borrowed [`ElevateArgv`] keeps is one
/// that walks cleanly, and the iterator over it needs no error path of its
/// own.
fn read_argv<'a>(r: &mut Reader<'a>) -> Result<ElevateArgv<'a>, Errno> {
    let count = r.u16()?;
    let from = r.position();
    read_words(r, count)?;
    Ok(ElevateArgv {
        repr: ArgvRepr::Packed {
            count,
            bytes: r.since(from)?,
        },
    })
}

/// Walk `count` length-prefixed UTF-8 arguments, refusing any the
/// admissibility rule refuses.
fn read_words(r: &mut Reader<'_>, count: u16) -> Result<(), Errno> {
    if count as usize > ELEVATE_MAX_ARGS {
        return Err(Errno::LengthOutOfRange);
    }
    let mut total = 0usize;
    for _ in 0..count {
        let arg = r.str()?;
        if arg.len() > ELEVATE_MAX_ARG_LEN {
            return Err(Errno::LengthOutOfRange);
        }
        total = total.saturating_add(arg.len());
        if total > ELEVATE_MAX_ARGV_BYTES {
            return Err(Errno::LengthOutOfRange);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        elevate_endpoint, ElevateArgv, ElevateReply, ElevateRequest, ElevateWords, WiredLaunch,
        ELEVATE_ENDPOINT_BASE, ELEVATE_MAX_ARGS, ELEVATE_MAX_ARGV_BYTES, ELEVATE_MAX_ARG_LEN,
        ELEVATE_MAX_OUTPUT, ELEVATE_MAX_REPLY, ELEVATE_MAX_REQUEST, ELEVATE_VERSION,
        ELEVATE_WORDS_BYTES,
    };
    use crate::secret::Secret;
    use crate::session_ipc::{encode_account_page, SessionAccount, SESSION_MAX_REPLY};
    use crate::time::Duration64;
    use crate::{Errno, ProcId, ORIGIN_CONSOLE_NONE, PROC_ID_LEN};
    use core::num::NonZeroU64;

    #[test]
    fn endpoint_is_per_console_and_refuses_non_consoles() {
        assert_eq!(elevate_endpoint(0), Ok(ELEVATE_ENDPOINT_BASE));
        assert_eq!(elevate_endpoint(1), Ok(ELEVATE_ENDPOINT_BASE + 1));
        assert_eq!(elevate_endpoint(255), Ok(ELEVATE_ENDPOINT_BASE + 255));
        // Past the installed-console index range: no rendezvous.
        assert_eq!(elevate_endpoint(256), Err(Errno::OutOfRange));
        // The "not console-backed" origin sentinel derives nothing.
        assert_eq!(
            elevate_endpoint(ORIGIN_CONSOLE_NONE),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn run_request_round_trips() {
        let req = ElevateRequest::Run {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/System/Commands/users.app/Run",
            argv: ElevateArgv::NONE,
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut buf).expect("encodes");
        assert_eq!(ElevateRequest::decode(&buf[..len]), Ok(req));
    }

    #[test]
    fn a_short_buffer_is_refused_rather_than_left_holding_the_password() {
        let req = ElevateRequest::Run {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/System/Commands/users.app/Run",
            argv: ElevateArgv::NONE,
        };
        let mut full = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut full).expect("encodes");
        for short in 0..len {
            let mut out = [0u8; ELEVATE_MAX_REQUEST];
            assert_eq!(req.encode(&mut out[..short]), Err(Errno::BufferTooSmall));
            assert!(out.iter().all(|byte| *byte == 0), "{short} bytes");
        }
    }

    #[test]
    fn launch_request_round_trips() {
        let req = ElevateRequest::Launch {
            username: "root",
            password: Secret::new("hunter2"),
            program: crate::DATETIME_RUN_PATH,
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut buf).expect("encodes");
        assert_eq!(ElevateRequest::decode(&buf[..len]), Ok(req));
    }

    #[test]
    fn launch_and_run_are_distinct_on_the_wire() {
        let mut run_buf = [0u8; ELEVATE_MAX_REQUEST];
        let mut launch_buf = [0u8; ELEVATE_MAX_REQUEST];
        let launch_len = ElevateRequest::Launch {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/x",
        }
        .encode(&mut launch_buf)
        .expect("encodes");
        // Even with no arguments to carry, a run spells its (empty) vector,
        // so the two opcodes never encode to the same bytes.
        let bare = ElevateRequest::Run {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/x",
            argv: ElevateArgv::NONE,
        }
        .encode(&mut run_buf)
        .expect("encodes");
        assert_eq!(bare, launch_len + 2);
        assert_ne!(run_buf[..launch_len], launch_buf[..launch_len]);
        // And a launch has nowhere to put arguments: the program it starts
        // is interactive and collects its own input.
        let args = ["os.loginType", "text"];
        let carried = ElevateRequest::Run {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/x",
            argv: ElevateArgv::new(&args).expect("within bounds"),
        }
        .encode(&mut run_buf)
        .expect("encodes");
        assert!(carried > bare);
    }

    #[test]
    fn launch_request_rejects_empty_fields_both_ways() {
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        for req in [
            ElevateRequest::Launch {
                username: "",
                password: Secret::new("p"),
                program: "/x",
            },
            ElevateRequest::Launch {
                username: "u",
                password: Secret::new(""),
                program: "/x",
            },
            ElevateRequest::Launch {
                username: "u",
                password: Secret::new("p"),
                program: "",
            },
        ] {
            assert_eq!(req.encode(&mut buf), Err(Errno::LengthOutOfRange));
        }
        // A hand-built launch record with an empty program is refused at
        // decode too (the wire is not trusted to mirror the encoder).
        let mut bytes = [0u8; 11];
        bytes[..2].copy_from_slice(&ELEVATE_VERSION.to_le_bytes());
        bytes[2] = 2; // OPCODE_LAUNCH
        bytes[3..5].copy_from_slice(&1u16.to_le_bytes());
        bytes[5] = b'u';
        bytes[6..8].copy_from_slice(&1u16.to_le_bytes());
        bytes[8] = b'p';
        bytes[9..11].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(ElevateRequest::decode(&bytes), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn verify_request_round_trips() {
        let req = ElevateRequest::Verify {
            password: Secret::new("hunter2"),
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut buf).expect("encodes");
        assert_eq!(ElevateRequest::decode(&buf[..len]), Ok(req));
    }

    #[test]
    fn verify_account_round_trips_and_refuses_an_empty_field_both_ways() {
        let req = ElevateRequest::VerifyAccount {
            username: "ada",
            password: Secret::new("hunter2"),
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut buf).expect("encodes");
        assert_eq!(ElevateRequest::decode(&buf[..len]), Ok(req));
        for (username, password) in [("", "p"), ("u", "")] {
            assert_eq!(
                ElevateRequest::VerifyAccount {
                    username,
                    password: Secret::new(password)
                }
                .encode(&mut buf),
                Err(Errno::LengthOutOfRange)
            );
        }
        // Opcode 6, an empty username, then "p".
        let bytes = [1, 0, 6, 0, 0, 1, 0, b'p'];
        assert_eq!(ElevateRequest::decode(&bytes), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn run_request_rejects_empty_fields_both_ways() {
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        for req in [
            ElevateRequest::Run {
                username: "",
                password: Secret::new("p"),
                program: "/x",
                argv: ElevateArgv::NONE,
            },
            ElevateRequest::Run {
                username: "u",
                password: Secret::new(""),
                program: "/x",
                argv: ElevateArgv::NONE,
            },
            ElevateRequest::Run {
                username: "u",
                password: Secret::new("p"),
                program: "",
                argv: ElevateArgv::NONE,
            },
        ] {
            assert_eq!(req.encode(&mut buf), Err(Errno::LengthOutOfRange));
        }
        // A hand-built record with an empty username is refused at decode
        // too (the wire is not trusted to mirror the encoder).
        let mut bytes = [0u8; 13];
        bytes[..2].copy_from_slice(&ELEVATE_VERSION.to_le_bytes());
        bytes[2] = 0; // OPCODE_RUN
                      // username len 0, password len 1 = "p", program len 1 = "x".
        bytes[5..7].copy_from_slice(&1u16.to_le_bytes());
        bytes[7] = b'p';
        bytes[8..10].copy_from_slice(&1u16.to_le_bytes());
        bytes[10] = b'x';
        assert_eq!(
            ElevateRequest::decode(&bytes[..11]),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn verify_request_rejects_empty_password() {
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        assert_eq!(
            ElevateRequest::Verify {
                password: Secret::new("")
            }
            .encode(&mut buf),
            Err(Errno::LengthOutOfRange)
        );
        // A hand-built record with an empty password is refused at decode
        // too (the wire is not trusted to mirror the encoder).
        let mut bytes = [0u8; 5];
        bytes[..2].copy_from_slice(&ELEVATE_VERSION.to_le_bytes());
        bytes[2] = 1; // OPCODE_VERIFY
        bytes[3..5].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(ElevateRequest::decode(&bytes), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn request_decode_fails_closed_on_malformations() {
        let req = ElevateRequest::Run {
            username: "root",
            password: Secret::new("pw"),
            program: "/System/Commands/ps.app/Run",
            argv: ElevateArgv::NONE,
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut buf).expect("encodes");

        // Wrong version.
        let mut wrong = buf;
        wrong[0] = 9;
        assert_eq!(
            ElevateRequest::decode(&wrong[..len]),
            Err(Errno::OutOfRange)
        );
        // Unknown opcode (one past the seven the protocol defines).
        let mut unknown_opcode = buf;
        unknown_opcode[2] = 7;
        assert_eq!(
            ElevateRequest::decode(&unknown_opcode[..len]),
            Err(Errno::OutOfRange)
        );
        // Truncated.
        assert_eq!(
            ElevateRequest::decode(&buf[..len - 1]),
            Err(Errno::LengthOutOfRange)
        );
        // Trailing bytes.
        assert_eq!(
            ElevateRequest::decode(&buf[..=len]),
            Err(Errno::LengthOutOfRange)
        );
        // Non-UTF-8 in a field.
        let mut bad = buf;
        bad[5] = 0xFF;
        assert_eq!(ElevateRequest::decode(&bad[..len]), Err(Errno::OutOfRange));
        // Over-long buffer bound.
        let oversized = [0u8; ELEVATE_MAX_REQUEST + 1];
        assert_eq!(
            ElevateRequest::decode(&oversized),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn oversized_request_is_refused_at_encode() {
        let long = [b'a'; ELEVATE_MAX_REQUEST];
        let long = core::str::from_utf8(&long).expect("ascii");
        let req = ElevateRequest::Run {
            username: long,
            password: Secret::new("p"),
            program: "/x",
            argv: ElevateArgv::NONE,
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST * 2];
        assert_eq!(req.encode(&mut buf), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn run_request_round_trips_its_argument_vector() {
        let args = ["os.loginType", "text"];
        let req = ElevateRequest::Run {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/System/Commands/configure.app/Run",
            argv: ElevateArgv::new(&args).expect("within bounds"),
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut buf).expect("encodes");
        let decoded = ElevateRequest::decode(&buf[..len]).expect("decodes");
        assert_eq!(decoded, req);
        let ElevateRequest::Run { argv, .. } = decoded else {
            panic!("a run request decodes as one");
        };
        assert_eq!(argv.len(), 2);
        assert!(argv.iter().eq(args));
    }

    #[test]
    fn an_empty_argument_is_carried_as_typed() {
        // The arguments are data the broker hands over verbatim; judging an
        // argument's spelling is the started program's job, not the wire's.
        let args = ["time.servers", ""];
        let req = ElevateRequest::Run {
            username: "root",
            password: Secret::new("p"),
            program: "/x",
            argv: ElevateArgv::new(&args).expect("within bounds"),
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut buf).expect("encodes");
        assert_eq!(ElevateRequest::decode(&buf[..len]), Ok(req));
    }

    #[test]
    fn an_argument_vector_is_bounded_three_ways() {
        let one = "a";
        let too_many = [one; ELEVATE_MAX_ARGS + 1];
        assert_eq!(ElevateArgv::new(&too_many), Err(Errno::LengthOutOfRange));
        assert!(ElevateArgv::new(&too_many[..ELEVATE_MAX_ARGS]).is_ok());

        let long = [b'a'; ELEVATE_MAX_ARG_LEN + 1];
        let long = core::str::from_utf8(&long).expect("ascii");
        assert_eq!(ElevateArgv::new(&[long]), Err(Errno::LengthOutOfRange));
        assert!(ElevateArgv::new(&[&long[..ELEVATE_MAX_ARG_LEN]]).is_ok());

        // Each argument within its own bound, the vector over the total.
        let chunk = &long[..ELEVATE_MAX_ARG_LEN];
        let spread = [chunk; ELEVATE_MAX_ARGV_BYTES / ELEVATE_MAX_ARG_LEN + 1];
        assert_eq!(ElevateArgv::new(&spread), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn an_over_long_vector_is_refused_at_decode_too() {
        // The wire is not trusted to mirror the encoder: a hand-built record
        // claiming more arguments than the bound admits is refused before a
        // single one of them is read.
        let mut bytes = [0u8; 16];
        bytes[..2].copy_from_slice(&ELEVATE_VERSION.to_le_bytes());
        bytes[2] = 0; // OPCODE_RUN
        let mut at = 3;
        for field in ["u", "p", "/x"] {
            let len = u16::try_from(field.len()).expect("short");
            bytes[at..at + 2].copy_from_slice(&len.to_le_bytes());
            at += 2;
            bytes[at..at + field.len()].copy_from_slice(field.as_bytes());
            at += field.len();
        }
        let count = u16::try_from(ELEVATE_MAX_ARGS + 1).expect("small");
        bytes[at..at + 2].copy_from_slice(&count.to_le_bytes());
        at += 2;
        assert_eq!(
            ElevateRequest::decode(&bytes[..at]),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn a_vector_of_non_utf8_bytes_is_refused_at_decode() {
        let args = ["key", "value"];
        let req = ElevateRequest::Run {
            username: "root",
            password: Secret::new("p"),
            program: "/x",
            argv: ElevateArgv::new(&args).expect("within bounds"),
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut buf).expect("encodes");
        // The last argument's final byte, which is inside its own content.
        buf[len - 1] = 0xFF;
        assert_eq!(ElevateRequest::decode(&buf[..len]), Err(Errno::OutOfRange));
    }

    #[test]
    fn the_widest_admissible_vector_still_fits_one_request() {
        // The request bound is not a second, tighter limit on the vector: a
        // vector at every one of its own bounds still encodes, beside a
        // full account, secret and program path.
        let arg = [b'a'; ELEVATE_MAX_ARGV_BYTES / ELEVATE_MAX_ARGS];
        let arg = core::str::from_utf8(&arg).expect("ascii");
        let args = [arg; ELEVATE_MAX_ARGS];
        let account = [b'u'; 64];
        let secret = [b's'; 256];
        let program = [b'/'; 512];
        let req = ElevateRequest::Run {
            username: core::str::from_utf8(&account).expect("ascii"),
            password: Secret::new(core::str::from_utf8(&secret).expect("ascii")),
            program: core::str::from_utf8(&program).expect("ascii"),
            argv: ElevateArgv::new(&args).expect("within bounds"),
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut buf).expect("encodes");
        assert_eq!(ElevateRequest::decode(&buf[..len]), Ok(req));
    }

    #[test]
    fn reply_round_trips_every_variant() {
        let widest = [b'x'; ELEVATE_MAX_OUTPUT];
        let mut buf = [0u8; ELEVATE_MAX_REPLY];
        for reply in [
            ElevateReply::Completed { exit_code: 0 },
            ElevateReply::Completed { exit_code: 130 },
            ElevateReply::Verified,
            ElevateReply::Launched { pid: 0 },
            ElevateReply::Launched { pid: 4210 },
            ElevateReply::Captured {
                exit_code: 0,
                output: b"",
            },
            ElevateReply::Captured {
                exit_code: 2,
                output: b"os.loginType graphical\n",
            },
            ElevateReply::Captured {
                exit_code: 0,
                output: &widest,
            },
            ElevateReply::Overran { exit_code: 0 },
            ElevateReply::Overran { exit_code: 7 },
            ElevateReply::Wired(wired()),
            ElevateReply::Refused(Errno::PermissionDenied),
            ElevateReply::Refused(Errno::NotFound),
        ] {
            let len = reply.encode(&mut buf).expect("encodes");
            assert_eq!(ElevateReply::decode(&buf[..len]), Ok(reply));
        }
    }

    #[test]
    fn a_reply_with_no_output_is_exactly_the_head() {
        let mut buf = [0u8; ELEVATE_MAX_REPLY];
        let head = ElevateReply::Verified.encode(&mut buf).expect("encodes");
        // Every non-captured reply is that one length, so a peer that only
        // ever posts the output-free forms needs no larger buffer than the
        // head — and a captured one is exactly the head plus its region.
        for reply in [
            ElevateReply::Completed { exit_code: 3 },
            ElevateReply::Launched { pid: 9 },
            ElevateReply::Overran { exit_code: 3 },
            ElevateReply::Refused(Errno::NotFound),
        ] {
            assert_eq!(reply.encode(&mut buf), Ok(head));
        }
        assert_eq!(
            ElevateReply::Captured {
                exit_code: 0,
                output: b"abcd",
            }
            .encode(&mut buf),
            Ok(head + 4 + 4)
        );
        assert_eq!(
            ElevateReply::Captured {
                exit_code: 0,
                output: &[0u8; ELEVATE_MAX_OUTPUT],
            }
            .encode(&mut buf),
            Ok(ELEVATE_MAX_REPLY)
        );
    }

    #[test]
    fn reply_decode_fails_closed() {
        let head = ELEVATE_MAX_REPLY - 4 - ELEVATE_MAX_OUTPUT;
        // Wrong length.
        assert_eq!(
            ElevateReply::decode(&[0u8; 0]),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            ElevateReply::decode(&[0u8; 11]),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            ElevateReply::decode(&[0u8; 13]),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            ElevateReply::decode(&[0u8; ELEVATE_MAX_REPLY + 1]),
            Err(Errno::LengthOutOfRange)
        );
        // A status word past the known discriminants (`0` completed, `1`
        // verified, `2` launched, `3` captured, `4` overran, `5` authorisers,
        // `6` cooling, `7` wired) is neither a success nor a negated errno.
        let mut buf = [0u8; ELEVATE_MAX_REPLY];
        buf[..4].copy_from_slice(&8i32.to_le_bytes());
        assert_eq!(ElevateReply::decode(&buf[..head]), Err(Errno::OutOfRange));
        // A launched reply whose pid word is negative names no process.
        buf[..4].copy_from_slice(&2i32.to_le_bytes());
        buf[4..head].copy_from_slice(&(-1i64).to_le_bytes());
        assert_eq!(ElevateReply::decode(&buf[..head]), Err(Errno::OutOfRange));
        assert_eq!(
            ElevateReply::Launched { pid: -1 }.encode(&mut buf),
            Err(Errno::OutOfRange)
        );
        buf[4..head].copy_from_slice(&0i64.to_le_bytes());
        // An unknown negated errno is refused, never guessed.
        buf[..4].copy_from_slice(&(-9999i32).to_le_bytes());
        assert_eq!(ElevateReply::decode(&buf[..head]), Err(Errno::OutOfRange));
    }

    #[test]
    fn an_authorisers_request_round_trips_and_names_a_program() {
        let request = ElevateRequest::Authorisers {
            program: "/System/Components/datetime.app/Run",
            offset: 16,
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = request.encode(&mut buf).expect("encodes");
        assert_eq!(ElevateRequest::decode(&buf[..len]), Ok(request));
        assert_eq!(
            ElevateRequest::Authorisers {
                program: "",
                offset: 0
            }
            .encode(&mut buf),
            Err(Errno::LengthOutOfRange)
        );
        // Short of its offset word: a frame this end does not understand.
        assert_eq!(
            ElevateRequest::decode(&buf[..len - 1]),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn an_authorisers_reply_carries_an_account_page_and_refuses_any_other() {
        let accounts = [SessionAccount::new("Ada Lovelace", "ada", false).expect("an account")];
        let mut page = [0u8; SESSION_MAX_REPLY];
        let page_len = encode_account_page(&mut page, 1, 0, &accounts).expect("a page");
        let page = &page[..page_len];
        let mut buf = [0u8; ELEVATE_MAX_REPLY];
        for own in [false, true] {
            let reply = ElevateReply::Authorisers { own, page };
            let len = reply.encode(&mut buf).expect("encodes");
            assert_eq!(ElevateReply::decode(&buf[..len]), Ok(reply));
        }
        let len = ElevateReply::Authorisers { own: true, page }
            .encode(&mut buf)
            .expect("encodes");
        // An answer to "may your own account" that is neither is refused.
        buf[4..12].copy_from_slice(&2i64.to_le_bytes());
        assert_eq!(ElevateReply::decode(&buf[..len]), Err(Errno::OutOfRange));
        // A region that is no account page is refused at both ends.
        assert_eq!(
            ElevateReply::Authorisers {
                own: false,
                page: b"not a page"
            }
            .encode(&mut buf),
            Err(Errno::OutOfRange)
        );
        let len = ElevateReply::Captured {
            exit_code: 0,
            output: b"not a page",
        }
        .encode(&mut buf)
        .expect("encodes");
        buf[..4].copy_from_slice(&5i32.to_le_bytes());
        assert_eq!(ElevateReply::decode(&buf[..len]), Err(Errno::OutOfRange));
    }

    #[test]
    fn a_cooling_reply_states_how_long_and_refuses_a_negative_wait() {
        let reply = ElevateReply::Cooling {
            retry_after: Duration64::from_secs(30),
        };
        let mut buf = [0u8; ELEVATE_MAX_REPLY];
        let len = reply.encode(&mut buf).expect("encodes");
        assert_eq!(ElevateReply::decode(&buf[..len]), Ok(reply));
        buf[4..12].copy_from_slice(&(-1i64).to_le_bytes());
        assert_eq!(ElevateReply::decode(&buf[..len]), Err(Errno::OutOfRange));
    }

    #[test]
    fn a_captured_reply_decode_refuses_a_mismatched_region() {
        let head = ELEVATE_MAX_REPLY - 4 - ELEVATE_MAX_OUTPUT;
        let mut buf = [0u8; ELEVATE_MAX_REPLY];
        let len = ElevateReply::Captured {
            exit_code: 0,
            output: b"abcd",
        }
        .encode(&mut buf)
        .expect("encodes");
        // The head alone claims a region that is not there.
        assert_eq!(
            ElevateReply::decode(&buf[..head]),
            Err(Errno::LengthOutOfRange)
        );
        // A region shorter or longer than its length word is a frame this
        // end does not understand, never a prefix to read anyway.
        assert_eq!(
            ElevateReply::decode(&buf[..len - 1]),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            ElevateReply::decode(&buf[..=len]),
            Err(Errno::LengthOutOfRange)
        );
        // A length word past the bound is refused before any slicing.
        let mut over = [0u8; ELEVATE_MAX_REPLY];
        over[..4].copy_from_slice(&3i32.to_le_bytes());
        over[head..head + 4].copy_from_slice(
            &u32::try_from(ELEVATE_MAX_OUTPUT + 1)
                .expect("fits")
                .to_le_bytes(),
        );
        assert_eq!(ElevateReply::decode(&over), Err(Errno::OutOfRange));
        // And an output longer than the bound cannot be encoded either.
        assert_eq!(
            ElevateReply::Captured {
                exit_code: 0,
                output: &[0u8; ELEVATE_MAX_OUTPUT + 1],
            }
            .encode(&mut [0u8; ELEVATE_MAX_REPLY + 1]),
            Err(Errno::OutOfRange)
        );
        // A buffer that holds the head but not the region refuses rather
        // than writing a frame whose length word lies.
        assert_eq!(
            ElevateReply::Captured {
                exit_code: 0,
                output: b"abcd",
            }
            .encode(&mut buf[..head + 4]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn a_capture_request_round_trips_and_is_its_own_form() {
        let req = ElevateRequest::Capture {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/System/Commands/configure.app/Run",
            argv: ElevateArgv::new(&["wan.ipv4.method"]).expect("within bounds"),
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut buf).expect("encodes");
        assert_eq!(ElevateRequest::decode(&buf[..len]), Ok(req));

        // The same fields posted as a `Run` encode to different bytes, so a
        // supervisor can never take one form for the other.
        let mut run_buf = [0u8; ELEVATE_MAX_REQUEST];
        let run_len = ElevateRequest::Run {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/System/Commands/configure.app/Run",
            argv: ElevateArgv::new(&["wan.ipv4.method"]).expect("within bounds"),
        }
        .encode(&mut run_buf)
        .expect("encodes");
        assert_eq!(len, run_len);
        assert_ne!(buf[..len], run_buf[..run_len]);
    }

    #[test]
    fn held_words_read_back_as_the_vector_they_were_built_from() {
        let args = ["wan.ipv4.method", "", "dhcp"];
        let words = ElevateWords::new(&args).expect("within bounds");
        assert_eq!(words.len(), 3);
        assert!(!words.is_empty());
        assert_eq!(
            words.argv(),
            ElevateArgv::new(&args).expect("within bounds")
        );
        assert!(ElevateWords::NONE.is_empty());
        assert_eq!(ElevateWords::NONE.argv(), ElevateArgv::NONE);
        assert_ne!(words, ElevateWords::NONE);
    }

    #[test]
    fn held_words_are_bounded_exactly_as_a_vector_is() {
        let one = "a";
        let too_many = [one; ELEVATE_MAX_ARGS + 1];
        assert_eq!(
            ElevateWords::new(&too_many).err(),
            ElevateArgv::new(&too_many).err()
        );
        let long = [b'a'; ELEVATE_MAX_ARG_LEN];
        let long = core::str::from_utf8(&long).expect("ascii");
        let spread = [long; ELEVATE_MAX_ARGV_BYTES / ELEVATE_MAX_ARG_LEN + 1];
        assert_eq!(
            ElevateWords::new(&spread).err(),
            Some(Errno::LengthOutOfRange)
        );
        // The widest admissible vector fills the held region exactly.
        let arg = [b'a'; ELEVATE_MAX_ARGV_BYTES / ELEVATE_MAX_ARGS];
        let arg = core::str::from_utf8(&arg).expect("ascii");
        let widest = ElevateWords::new(&[arg; ELEVATE_MAX_ARGS]).expect("within bounds");
        assert_eq!(widest.packed().1.len(), ELEVATE_WORDS_BYTES);
    }

    #[test]
    fn packed_words_are_admitted_whole_or_not_at_all() {
        let words = ElevateWords::new(&["key", "value"]).expect("within bounds");
        let (count, bytes) = words.packed();
        assert_eq!(ElevateWords::from_packed(count, bytes), Ok(words));
        // A count the bytes do not hold, or bytes the count leaves over.
        assert_eq!(
            ElevateWords::from_packed(count + 1, bytes),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            ElevateWords::from_packed(count - 1, bytes),
            Err(Errno::LengthOutOfRange)
        );
        // A word that is not text.
        let mut dirty = [0u8; 16];
        dirty[..bytes.len()].copy_from_slice(bytes);
        dirty[bytes.len() - 1] = 0xFF;
        assert_eq!(
            ElevateWords::from_packed(count, &dirty[..bytes.len()]),
            Err(Errno::OutOfRange)
        );
        // More words than the bound, refused before any is read.
        let too_many = u16::try_from(ELEVATE_MAX_ARGS + 1).expect("small");
        assert_eq!(
            ElevateWords::from_packed(too_many, &[]),
            Err(Errno::LengthOutOfRange)
        );
        let past = [0u8; ELEVATE_WORDS_BYTES + 1];
        assert_eq!(
            ElevateWords::from_packed(0, &past),
            Err(Errno::LengthOutOfRange)
        );
    }

    /// A program started wired to its caller, as a broker answers it.
    fn wired() -> WiredLaunch {
        WiredLaunch {
            instance: ProcId::from_raw([7; PROC_ID_LEN]),
            input: NonZeroU64::new(3).expect("non-zero"),
            output: NonZeroU64::new(4).expect("non-zero"),
        }
    }

    #[test]
    fn a_wired_launch_round_trips_and_is_its_own_form() {
        let program = crate::recorder_ipc::RECORDER_RUN_PATH;
        let req = ElevateRequest::LaunchWired {
            username: "root",
            password: Secret::new("hunter2"),
            program,
        };
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = req.encode(&mut buf).expect("encodes");
        assert_eq!(ElevateRequest::decode(&buf[..len]), Ok(req));
        // The same fields posted as a plain launch are other bytes, so a
        // broker can never take one for the other.
        let mut launch_buf = [0u8; ELEVATE_MAX_REQUEST];
        let launch_len = ElevateRequest::Launch {
            username: "root",
            password: Secret::new("hunter2"),
            program,
        }
        .encode(&mut launch_buf)
        .expect("encodes");
        assert_eq!(len, launch_len);
        assert_ne!(buf[..len], launch_buf[..launch_len]);
        let unnamed = ElevateRequest::LaunchWired {
            username: "root",
            password: Secret::new("hunter2"),
            program: "",
        };
        assert_eq!(unnamed.encode(&mut buf), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn a_wired_reply_round_trips_and_refuses_one_naming_no_process() {
        let mut buf = [0u8; ELEVATE_MAX_REPLY];
        let len = ElevateReply::Wired(wired())
            .encode(&mut buf)
            .expect("encodes");
        assert_eq!(
            ElevateReply::decode(&buf[..len]),
            Ok(ElevateReply::Wired(wired()))
        );
        // Short or long of its tail: a frame this end does not understand.
        assert_eq!(
            ElevateReply::decode(&buf[..len - 1]),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            ElevateReply::decode(&buf[..=len]),
            Err(Errno::LengthOutOfRange)
        );
        // A value word the form does not carry.
        let mut worded = buf;
        worded[4] = 1;
        assert_eq!(ElevateReply::decode(&worded[..len]), Err(Errno::OutOfRange));
        // A zero delegation, which the kernel never mints.
        let mut empty = buf;
        empty[len - 8..len].fill(0);
        assert_eq!(ElevateReply::decode(&empty[..len]), Err(Errno::OutOfRange));
        // The kernel sentinel names no process, at either end.
        let mut kernel = buf;
        kernel[12..12 + PROC_ID_LEN].fill(0);
        assert_eq!(ElevateReply::decode(&kernel[..len]), Err(Errno::OutOfRange));
        let unnamed = WiredLaunch {
            instance: ProcId::KERNEL,
            ..wired()
        };
        assert_eq!(
            ElevateReply::Wired(unnamed).encode(&mut buf),
            Err(Errno::OutOfRange)
        );
        // A buffer short of the tail refuses rather than writing half a frame.
        assert_eq!(
            ElevateReply::Wired(wired()).encode(&mut buf[..len - 1]),
            Err(Errno::BufferTooSmall)
        );
    }
}
