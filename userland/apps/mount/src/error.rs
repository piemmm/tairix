//! The outcomes of running a `mount` command.

use alloc::string::String;
use core::fmt;

use tairix_abi::imageattach::ImageRefusal;
use tairix_abi::volume::ReplayAnswer;
use tairix_abi::Errno;
use tairix_help::MISUSE;
use tairix_netshare::credentials::{CredentialsFileError, SignInError};
use tairix_netshare::Error as ShareError;
use tairix_procinfo::{CallError, ListError, Unnamed};
use tairix_util::getopt::Refusal;
use tairix_util::quote::{quote, quote_if_needed, quote_subject};
use tairix_util::secret::SecretFileRefusal;

/// Why a `mount` invocation did not complete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MountError {
    /// An option `getopt` refuses, worded as it words it.
    Option(Refusal),
    /// More than two operands, options with nothing to mount, or two
    /// different names asked for.
    Usage,
    /// An unknown, empty or out-of-place `-o` element, named by its key and
    /// never its value.
    BadOption(String),
    /// A `-t` list naming an empty type.
    BadTypes(String),
    /// A name no volume may take.
    BadName(String),
    /// A `//` operand that names no share.
    BadShare(String),
    /// A password asked for on the command line, where others could read it.
    PasswordGiven,
    /// A `uid=` or `gid=` naming no account or group.
    UnknownOwner {
        /// The option, `uid` or `gid`.
        option: &'static str,
        /// The name, as given.
        name: String,
    },
    /// The kernel would not attest the caller, whose identity a share's
    /// presentation is decided by.
    Unattested,
    /// The share's sign-in could not be settled.
    SignIn(SignInError),
    /// A share asked to be presented to others, which needs the mount
    /// authority the caller does not hold.
    Presenting(String),
    /// The network-share service did not mount the share.
    ShareRefused {
        /// The share, as given.
        source: String,
        /// Why.
        error: ShareError,
    },
    /// A `-t` value no disk image holds.
    UnknownType {
        /// The image, as given.
        image: String,
        /// The type, as given.
        name: String,
    },
    /// The image or its filesystem takes no writes, and `-w` asked for them.
    WriteProtected {
        /// The image, as given.
        image: String,
    },
    /// A share that takes no writes, which `-w` asked for, was mounted
    /// read-only and could not be taken back down.
    LeftMounted {
        /// The share, as given.
        image: String,
        /// Where it stays mounted.
        at: String,
        /// The kernel's refusal to take it down.
        errno: Errno,
    },
    /// The image holds nothing the kernel mounts.
    Refused {
        /// The image, as given.
        image: String,
        /// Why.
        why: ImageRefusal,
    },
    /// The caller has the volume the image holds mounted already.
    AlreadyMounted {
        /// The image, as given.
        image: String,
        /// Where it was asked to be shown.
        asked: String,
        /// Where it is mounted.
        at: String,
    },
    /// The kernel refused or failed the mount.
    Mount {
        /// The image or share, as given.
        source: String,
        /// Its refusal.
        errno: Errno,
    },
    /// The directory the image was to be shown at, or the catalog entry its
    /// name asked for, refused it.
    Target {
        /// The directory as resolved, or as given where it did not resolve, or
        /// the catalog entry its name asked for.
        target: String,
        /// Its refusal.
        errno: Errno,
    },
    /// No volume, or no one volume, is the one the name an answer was asked
    /// for names.
    Unresolved {
        /// The name, as given.
        name: String,
        /// Why it names none.
        why: Unnamed,
    },
    /// The volume named holds no writes awaiting an answer.
    NotHeld(String),
    /// The kernel refused or failed an answer for a volume's held writes.
    Answer {
        /// The volume, as named.
        name: String,
        /// What was asked of its writes.
        answer: ReplayAnswer,
        /// Its refusal.
        errno: Errno,
    },
    /// Listing the mount table failed: the transport errored or the reply
    /// did not decode against `sysinfo-v1`.
    Service(Errno),
    /// Writing to the terminal failed.
    Output(Errno),
}

impl MountError {
    /// The exit status util-linux's `mount` gives the failure: `1` for a
    /// command line it did not understand or an answer the caller may not
    /// give, `2` for a service or terminal that failed it, `32` for a mount or
    /// an answer that failed.
    #[must_use]
    pub const fn status(&self) -> i32 {
        match self {
            Self::Option(_)
            | Self::Usage
            | Self::BadOption(_)
            | Self::BadTypes(_)
            | Self::BadName(_)
            | Self::BadShare(_)
            | Self::PasswordGiven
            | Self::UnknownOwner { .. }
            | Self::Presenting(_)
            | Self::SignIn(
                SignInError::File {
                    why:
                        CredentialsFileError::Read(
                            SecretFileRefusal::Io(_)
                            | SecretFileRefusal::NotAFile
                            | SecretFileRefusal::Exposed
                            | SecretFileRefusal::TooLong(_),
                        )
                        | CredentialsFileError::Refused(_),
                    ..
                }
                | SignInError::NoUser
                | SignInError::Domains
                | SignInError::Unusable,
            )
            | Self::ShareRefused {
                error: ShareError::NotPermitted,
                ..
            }
            | Self::Mount {
                errno: Errno::PermissionDenied,
                ..
            }
            | Self::Answer {
                errno: Errno::PermissionDenied,
                ..
            } => MISUSE,
            // The kernel would not attest the caller, however it was asked.
            Self::Service(_)
            | Self::Output(_)
            | Self::Unattested
            | Self::SignIn(
                SignInError::Directory(_)
                | SignInError::File {
                    why: CredentialsFileError::Read(SecretFileRefusal::Unattested(_)),
                    ..
                },
            ) => 2,
            Self::SignIn(SignInError::NoPassword(_))
            | Self::ShareRefused { .. }
            | Self::UnknownType { .. }
            | Self::WriteProtected { .. }
            | Self::LeftMounted { .. }
            | Self::Refused { .. }
            | Self::AlreadyMounted { .. }
            | Self::Mount { .. }
            | Self::Target { .. }
            | Self::Unresolved { .. }
            | Self::NotHeld(_)
            | Self::Answer { .. } => 32,
        }
    }

    /// Whether it is a command line not understood, which the hint to
    /// `--help` follows; a mount or an answer that failed is a sentence alone.
    #[must_use]
    pub const fn misused(&self) -> bool {
        matches!(
            self,
            Self::Option(_)
                | Self::Usage
                | Self::BadOption(_)
                | Self::BadTypes(_)
                | Self::BadName(_)
                | Self::BadShare(_)
                | Self::PasswordGiven
                | Self::UnknownOwner { .. }
                | Self::SignIn(SignInError::Domains)
        )
    }
}

impl From<SignInError> for MountError {
    fn from(why: SignInError) -> Self {
        Self::SignIn(why)
    }
}

impl From<CallError> for MountError {
    // The listing is ungated, so a denial is the service misbehaving, not an
    // authority the user could be granted.
    fn from(err: CallError) -> Self {
        Self::Service(err.errno())
    }
}

impl From<ListError> for MountError {
    fn from(err: ListError) -> Self {
        match err {
            ListError::Call(call) => call.into(),
            ListError::Sink(errno) => Self::Output(errno),
        }
    }
}

/// A failed mount is worded as util-linux words one, a sentence ending in a
/// full stop; a command line not understood is not.
impl fmt::Display for MountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Option(refusal) => write!(f, "{refusal}"),
            Self::Usage => f.write_str("invalid usage"),
            Self::BadOption(key) => write!(f, "invalid mount option {}", quote(key)),
            Self::BadTypes(list) => write!(f, "invalid filesystem type list {}", quote(list)),
            Self::BadName(name) => write!(f, "{} cannot name a volume", quote(name)),
            Self::BadShare(source) => write!(
                f,
                "{} is not a share: name one as //host/share",
                quote(source)
            ),
            Self::PasswordGiven => f.write_str(
                "a password is never given on the command line: mount asks for it, or reads \
                 it from -o credentials=FILE",
            ),
            Self::UnknownOwner { option, name } => {
                let what = if *option == "uid" { "user" } else { "group" };
                write!(f, "{option}={}: no such {what}", quote_if_needed(name))
            }
            Self::Unattested => f.write_str("the account mount runs as could not be read."),
            Self::SignIn(why) => write!(f, "{why}."),
            Self::Presenting(source) => write!(
                f,
                "{}: only the mount authority may present a share to anyone but you.",
                quote_subject(source)
            ),
            Self::ShareRefused { source, error } => {
                write!(f, "{}: {error}.", quote_subject(source))
            }
            Self::UnknownType { image, name } => write!(
                f,
                "{}: unknown filesystem type {}.",
                quote_subject(image),
                quote(name)
            ),
            Self::WriteProtected { image } => write!(
                f,
                "{} is write-protected but explicit read-write mode requested.",
                quote_if_needed(image)
            ),
            Self::LeftMounted { image, at, errno } => write!(
                f,
                "{} is write-protected but explicit read-write mode requested; it stays mounted read-only on {}, as taking it down failed: {errno}.",
                quote_if_needed(image),
                quote_if_needed(at)
            ),
            Self::Refused { image, why } => {
                write!(f, "{}: {}.", quote_subject(image), why.reason())
            }
            Self::AlreadyMounted { image, asked, at } => write!(
                f,
                "{}: {} already mounted on {}.",
                quote_subject(asked),
                quote_if_needed(image),
                quote_if_needed(at)
            ),
            Self::Mount { source, errno } => write!(f, "{}: {errno}.", quote_subject(source)),
            Self::Target { target, errno } => write!(f, "{}: {errno}.", quote_subject(target)),
            Self::Unresolved { name, why } => write!(f, "{}: {why}.", quote_subject(name)),
            Self::NotHeld(name) => write!(
                f,
                "{}: holds no writes awaiting an answer.",
                quote_subject(name)
            ),
            Self::Answer {
                name,
                answer: ReplayAnswer::Write,
                errno: Errno::ReadOnly,
            } => write!(
                f,
                "{}: the disk no longer matches the one the writes were made on; they are \
                 kept, and the volume is read-only.",
                quote_subject(name)
            ),
            Self::Answer {
                name,
                answer,
                errno,
            } => {
                let undone = match answer {
                    ReplayAnswer::Write => "written",
                    ReplayAnswer::Discard => "discarded",
                };
                write!(
                    f,
                    "{}: held writes not {undone}: {errno}.",
                    quote_subject(name)
                )
            }
            Self::Service(errno) => write!(f, "system information service error: {errno}"),
            Self::Output(errno) => write!(f, "terminal write failed: {errno}"),
        }
    }
}
