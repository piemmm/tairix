//! The frames the front exchanges with each child: a connection's protocol
//! worker, a session's file worker, and a tree connect's opener
//! (`plans/SHARING.md` §1).
//!
//! A frame is one tag byte and its fields, written with the engine's own wire
//! and read whole: a frame cut short is refused, as is one with a byte left
//! over. On a pipe each frame travels in [`fragments`], so no queue between two
//! processes has to hold the largest frame at once.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::time::{Duration64, Time64};
use tairix_abi::ProcId;
use tairix_smb::file::create::{Access, ShareAccess};
use tairix_smb::file::lease::{LeaseBreak, LeaseState};
use tairix_smb::server::op::{FileOp, FileResult};
use tairix_smb::server::wire::{
    decode_answer, decode_blob, decode_config, decode_file_op, decode_file_result, decode_listings,
    decode_request, decode_text, decode_time, decode_uptime, encode_answer, encode_blob,
    encode_config, encode_file_op, encode_file_result, encode_listings, encode_request,
    encode_time, encode_uptime,
};
use tairix_smb::server::{Answer, Request, ServerConfig, ShareListing, Token, TreeAccess};
use tairix_smb::status::NtStatus;
use tairix_smb::wire::{Encoder, Reader};
use tairix_smb::SmbError;

/// The most bytes one fragment carries.
pub const FRAGMENT_MAX: usize = 64 << 10;

/// The largest frame reassembled: a listing or a read's data at the most the
/// engine asks, with room for their fields.
pub const FRAME_MAX: usize = 4 << 20;

/// The most client bytes one frame carries either way.
pub const CHUNK_MAX: usize = FRAGMENT_MAX - 16;

/// The length of the key a protocol worker's generator is keyed with.
pub const SEED_LEN: usize = 32;

const TO_PROTOCOL_START: u8 = 1;
const TO_PROTOCOL_RECEIVED: u8 = 2;
const TO_PROTOCOL_ANSWER: u8 = 3;
const TO_PROTOCOL_TICK: u8 = 4;
const TO_PROTOCOL_SHARES: u8 = 5;
const TO_PROTOCOL_REVOKE: u8 = 6;
const TO_PROTOCOL_EXPIRE: u8 = 7;
const TO_PROTOCOL_RESEED: u8 = 8;
const TO_PROTOCOL_CLOCK: u8 = 9;
const TO_PROTOCOL_PENDING: u8 = 10;
const TO_PROTOCOL_LEASE_BREAK: u8 = 11;

const FROM_PROTOCOL_SEND: u8 = 1;
const FROM_PROTOCOL_REQUEST: u8 = 2;
const FROM_PROTOCOL_DEADLINE: u8 = 3;
const FROM_PROTOCOL_WANT_SEED: u8 = 4;
const FROM_PROTOCOL_CLOSED: u8 = 5;

const TO_FILES_FOLDER: u8 = 1;
const TO_FILES_OP: u8 = 2;
const TO_FILES_ADMITTED: u8 = 3;
const TO_FILES_TREE_CLOSED: u8 = 4;
const TO_FILES_CANCEL: u8 = 5;
const TO_FILES_BREAK_HANDLES: u8 = 6;

const FROM_FILES_FOLDER: u8 = 1;
const FROM_FILES_ADMIT: u8 = 2;
const FROM_FILES_DONE: u8 = 3;
const FROM_FILES_PENDING: u8 = 4;
const FROM_FILES_BREAK: u8 = 5;
const FROM_FILES_HANDLES_BROKEN: u8 = 6;

const FROM_OPENER_GRANTED: u8 = 1;
const FROM_OPENER_REFUSED: u8 = 2;

/// The volume a share's folder lies on, as a session's file worker describes
/// it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeName {
    /// Its label.
    pub label: String,
    /// Its filesystem's name.
    pub filesystem: String,
    /// The serial number clients are told.
    pub serial: u32,
}

/// What the front tells a connection's protocol worker.
#[derive(Debug, PartialEq)]
pub enum ToProtocol {
    /// The connection's first frame: how to serve, and from when.
    Start {
        /// The engine's configuration.
        config: ServerConfig,
        /// The monotonic time the connection was accepted.
        uptime: Duration64,
        /// The wall time at `uptime`.
        wall: Time64,
        /// The key the worker's generator starts from.
        seed: [u8; SEED_LEN],
    },
    /// Bytes the client sent.
    Received(Vec<u8>),
    /// An answer to an engine request.
    Answer {
        /// The request's token.
        token: Token,
        /// The answer.
        answer: Answer,
    },
    /// Time has passed to this monotonic uptime.
    Tick(Duration64),
    /// A session's account reaches these shares now.
    Shares {
        /// The session.
        session: u64,
        /// The shares, as a listing names them.
        shares: Vec<ShareListing>,
    },
    /// Withdraw a session's trees on a share.
    Revoke {
        /// The session.
        session: u64,
        /// The share's name.
        share: String,
    },
    /// A session on another connection replaced this one.
    Expire {
        /// The session.
        session: u64,
    },
    /// Fresh key material for the worker's generator.
    Reseed([u8; SEED_LEN]),
    /// The wall clock moved: it reads `wall` at monotonic `uptime`.
    Clock {
        /// The wall time.
        wall: Time64,
        /// The monotonic time it was read at.
        uptime: Duration64,
    },
    /// The file operation `token` will be a while: answer it pending where the
    /// engine can.
    Pending {
        /// The request's token.
        token: Token,
    },
    /// Tell a session's client a lease of its is breaking.
    LeaseBreak {
        /// The session.
        session: u64,
        /// The break.
        notice: LeaseBreak,
    },
}

/// What a protocol worker tells the front.
#[derive(Debug, PartialEq)]
pub enum FromProtocol {
    /// Bytes for the client.
    Send(Vec<u8>),
    /// Something the engine needs done.
    Request(Request),
    /// The monotonic uptime the worker next needs a tick at.
    Deadline(Option<Duration64>),
    /// The worker's generator wants fresh key material.
    WantSeed,
    /// The connection ended.
    Closed,
}

/// A file's identity: its volume's and its own.
#[derive(Copy, Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FileKey {
    /// The volume.
    pub volume: [u8; 16],
    /// The file within it.
    pub node: u64,
}

/// What the front tells a session's file worker.
#[derive(Debug, PartialEq)]
pub enum ToFiles {
    /// Take the folder `grantor` delegated for `tree`.
    Folder {
        /// The tree.
        tree: u32,
        /// The opener that delegated it.
        grantor: ProcId,
        /// The delegation.
        handle: u64,
        /// How far the session reaches it.
        access: TreeAccess,
        /// The volume it lies on.
        volume: VolumeName,
    },
    /// Perform an operation on a tree.
    Op {
        /// The request's token.
        token: Token,
        /// The tree.
        tree: u32,
        /// What to do.
        op: FileOp,
    },
    /// The answer to an admission the file worker asked for.
    Admitted {
        /// The open's token.
        token: Token,
        /// Admitted, or the status refusing it.
        result: Result<(), NtStatus>,
    },
    /// A tree is gone: close its opens and let its folder go.
    TreeClosed {
        /// The tree.
        tree: u32,
    },
    /// The client cancelled the operation `token`: answer it cancelled if it
    /// is still waiting.
    Cancel {
        /// The request's token.
        token: Token,
    },
    /// An open of another's met a sharing violation: break the handle caching
    /// of the session's leases on `file`, then answer
    /// [`FromFiles::HandlesBroken`], so the open can be judged again once
    /// opens the client kept only for caching are closed.
    BreakHandles {
        /// The file.
        file: FileKey,
        /// The front's number for the asking.
        ticket: u64,
    },
}

/// What a file worker tells the front.
#[derive(Debug, PartialEq)]
pub enum FromFiles {
    /// A tree's folder was taken, or why not.
    Folder {
        /// The tree.
        tree: u32,
        /// Taken, or the status refusing the tree connect.
        result: Result<(), NtStatus>,
    },
    /// An open has found its file and asks to be admitted to it before it
    /// changes anything.
    Admit {
        /// The open's token.
        token: Token,
        /// The file.
        key: FileKey,
        /// The access the open is granted.
        access: Access,
        /// What it lets other opens do.
        share: ShareAccess,
        /// Whether it is a directory.
        directory: bool,
    },
    /// An operation's answer.
    Done {
        /// The request's token.
        token: Token,
        /// What it came to.
        result: FileResult,
    },
    /// The operation `token` waits on a lease, its client's or another's.
    Pending {
        /// The request's token.
        token: Token,
    },
    /// A lease of the session's is breaking: tell its client.
    Break {
        /// The break.
        notice: LeaseBreak,
    },
    /// The handle caching [`ToFiles::BreakHandles`] asked about is broken, or
    /// was never held.
    HandlesBroken {
        /// The front's number for the asking.
        ticket: u64,
    },
}

/// What an opener tells the front, once.
#[derive(Debug, PartialEq)]
pub enum FromOpener {
    /// The folder is delegated to the file worker.
    Granted {
        /// The delegation.
        handle: u64,
        /// How far it reaches: no further than the shares document says.
        access: TreeAccess,
        /// The volume the folder lies on.
        volume: VolumeName,
    },
    /// The folder could not be delegated.
    Refused(NtStatus),
}

impl ToProtocol {
    /// Whether the frame carries a secret its encoding must be wiped of.
    #[must_use]
    pub const fn is_secret(&self) -> bool {
        matches!(
            self,
            Self::Start { .. } | Self::Reseed(_) | Self::Answer { .. }
        )
    }

    /// The frame's bytes.
    ///
    /// # Errors
    ///
    /// [`SmbError::OutOfMemory`] or [`SmbError::TooLarge`].
    pub fn encode(&self) -> Result<Vec<u8>, SmbError> {
        let mut enc = Encoder::new();
        match self {
            Self::Start {
                config,
                uptime,
                wall,
                seed,
            } => {
                enc.u8(TO_PROTOCOL_START);
                encode_config(config, &mut enc);
                encode_uptime(*uptime, &mut enc);
                encode_time(*wall, &mut enc);
                enc.bytes(seed);
            }
            Self::Received(bytes) => {
                enc.u8(TO_PROTOCOL_RECEIVED);
                encode_blob(bytes, &mut enc);
            }
            Self::Answer { token, answer } => {
                enc.u8(TO_PROTOCOL_ANSWER);
                enc.u64(*token);
                encode_answer(answer, &mut enc);
            }
            Self::Tick(uptime) => {
                enc.u8(TO_PROTOCOL_TICK);
                encode_uptime(*uptime, &mut enc);
            }
            Self::Shares { session, shares } => {
                enc.u8(TO_PROTOCOL_SHARES);
                enc.u64(*session);
                encode_listings(shares, &mut enc);
            }
            Self::Revoke { session, share } => {
                enc.u8(TO_PROTOCOL_REVOKE);
                enc.u64(*session);
                encode_blob(share.as_bytes(), &mut enc);
            }
            Self::Expire { session } => {
                enc.u8(TO_PROTOCOL_EXPIRE);
                enc.u64(*session);
            }
            Self::Reseed(seed) => {
                enc.u8(TO_PROTOCOL_RESEED);
                enc.bytes(seed);
            }
            Self::Clock { wall, uptime } => {
                enc.u8(TO_PROTOCOL_CLOCK);
                encode_time(*wall, &mut enc);
                encode_uptime(*uptime, &mut enc);
            }
            Self::Pending { token } => {
                enc.u8(TO_PROTOCOL_PENDING);
                enc.u64(*token);
            }
            Self::LeaseBreak { session, notice } => {
                enc.u8(TO_PROTOCOL_LEASE_BREAK);
                enc.u64(*session);
                put_lease_break(&mut enc, notice);
            }
        }
        enc.finish()
    }

    /// Read a frame.
    ///
    /// # Errors
    ///
    /// [`SmbError::Malformed`] for one [`encode`](Self::encode) would not
    /// write, [`SmbError::OutOfMemory`].
    pub fn decode(bytes: &[u8]) -> Result<Self, SmbError> {
        whole(bytes, |r| {
            Ok(match r.u8()? {
                TO_PROTOCOL_START => Self::Start {
                    config: decode_config(r)?,
                    uptime: decode_uptime(r)?,
                    wall: decode_time(r)?,
                    seed: r.array()?,
                },
                TO_PROTOCOL_RECEIVED => {
                    Self::Received(tairix_smb::wire::owned(decode_blob(r, CHUNK_MAX)?)?)
                }
                TO_PROTOCOL_ANSWER => Self::Answer {
                    token: r.u64()?,
                    answer: decode_answer(r)?,
                },
                TO_PROTOCOL_TICK => Self::Tick(decode_uptime(r)?),
                TO_PROTOCOL_SHARES => Self::Shares {
                    session: r.u64()?,
                    shares: decode_listings(r)?,
                },
                TO_PROTOCOL_REVOKE => Self::Revoke {
                    session: r.u64()?,
                    share: decode_text(r)?,
                },
                TO_PROTOCOL_EXPIRE => Self::Expire { session: r.u64()? },
                TO_PROTOCOL_RESEED => Self::Reseed(r.array()?),
                TO_PROTOCOL_CLOCK => Self::Clock {
                    wall: decode_time(r)?,
                    uptime: decode_uptime(r)?,
                },
                TO_PROTOCOL_PENDING => Self::Pending { token: r.u64()? },
                TO_PROTOCOL_LEASE_BREAK => Self::LeaseBreak {
                    session: r.u64()?,
                    notice: get_lease_break(r)?,
                },
                _ => return Err(SmbError::Malformed),
            })
        })
    }
}

impl FromProtocol {
    /// The frame's bytes.
    ///
    /// # Errors
    ///
    /// As [`ToProtocol::encode`].
    pub fn encode(&self) -> Result<Vec<u8>, SmbError> {
        let mut enc = Encoder::new();
        match self {
            Self::Send(bytes) => {
                enc.u8(FROM_PROTOCOL_SEND);
                encode_blob(bytes, &mut enc);
            }
            Self::Request(request) => {
                enc.u8(FROM_PROTOCOL_REQUEST);
                encode_request(request, &mut enc);
            }
            Self::Deadline(deadline) => {
                enc.u8(FROM_PROTOCOL_DEADLINE);
                match deadline {
                    Some(uptime) => {
                        enc.u8(1);
                        encode_uptime(*uptime, &mut enc);
                    }
                    None => enc.u8(0),
                }
            }
            Self::WantSeed => enc.u8(FROM_PROTOCOL_WANT_SEED),
            Self::Closed => enc.u8(FROM_PROTOCOL_CLOSED),
        }
        enc.finish()
    }

    /// Read a frame.
    ///
    /// # Errors
    ///
    /// As [`ToProtocol::decode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, SmbError> {
        whole(bytes, |r| {
            Ok(match r.u8()? {
                FROM_PROTOCOL_SEND => {
                    Self::Send(tairix_smb::wire::owned(decode_blob(r, CHUNK_MAX)?)?)
                }
                FROM_PROTOCOL_REQUEST => Self::Request(decode_request(r)?),
                FROM_PROTOCOL_DEADLINE => Self::Deadline(match r.u8()? {
                    0 => None,
                    1 => Some(decode_uptime(r)?),
                    _ => return Err(SmbError::Malformed),
                }),
                FROM_PROTOCOL_WANT_SEED => Self::WantSeed,
                FROM_PROTOCOL_CLOSED => Self::Closed,
                _ => return Err(SmbError::Malformed),
            })
        })
    }
}

impl ToFiles {
    /// The frame's bytes.
    ///
    /// # Errors
    ///
    /// As [`ToProtocol::encode`].
    pub fn encode(&self) -> Result<Vec<u8>, SmbError> {
        let mut enc = Encoder::new();
        match self {
            Self::Folder {
                tree,
                grantor,
                handle,
                access,
                volume,
            } => {
                enc.u8(TO_FILES_FOLDER);
                enc.u32(*tree);
                enc.bytes(grantor.as_bytes());
                enc.u64(*handle);
                enc.u8(tree_access_code(*access));
                put_volume(&mut enc, volume);
            }
            Self::Op { token, tree, op } => {
                enc.u8(TO_FILES_OP);
                enc.u64(*token);
                enc.u32(*tree);
                encode_file_op(op, &mut enc);
            }
            Self::Admitted { token, result } => {
                enc.u8(TO_FILES_ADMITTED);
                enc.u64(*token);
                put_status_result(&mut enc, *result);
            }
            Self::TreeClosed { tree } => {
                enc.u8(TO_FILES_TREE_CLOSED);
                enc.u32(*tree);
            }
            Self::Cancel { token } => {
                enc.u8(TO_FILES_CANCEL);
                enc.u64(*token);
            }
            Self::BreakHandles { file, ticket } => {
                enc.u8(TO_FILES_BREAK_HANDLES);
                put_file_key(&mut enc, file);
                enc.u64(*ticket);
            }
        }
        enc.finish()
    }

    /// Read a frame.
    ///
    /// # Errors
    ///
    /// As [`ToProtocol::decode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, SmbError> {
        whole(bytes, |r| {
            Ok(match r.u8()? {
                TO_FILES_FOLDER => Self::Folder {
                    tree: r.u32()?,
                    grantor: ProcId::from_raw(r.array()?),
                    handle: r.u64()?,
                    access: tree_access(r.u8()?)?,
                    volume: get_volume(r)?,
                },
                TO_FILES_OP => Self::Op {
                    token: r.u64()?,
                    tree: r.u32()?,
                    op: decode_file_op(r)?,
                },
                TO_FILES_ADMITTED => Self::Admitted {
                    token: r.u64()?,
                    result: get_status_result(r)?,
                },
                TO_FILES_TREE_CLOSED => Self::TreeClosed { tree: r.u32()? },
                TO_FILES_CANCEL => Self::Cancel { token: r.u64()? },
                TO_FILES_BREAK_HANDLES => Self::BreakHandles {
                    file: get_file_key(r)?,
                    ticket: r.u64()?,
                },
                _ => return Err(SmbError::Malformed),
            })
        })
    }
}

impl FromFiles {
    /// The frame's bytes.
    ///
    /// # Errors
    ///
    /// As [`ToProtocol::encode`].
    pub fn encode(&self) -> Result<Vec<u8>, SmbError> {
        let mut enc = Encoder::new();
        match self {
            Self::Folder { tree, result } => {
                enc.u8(FROM_FILES_FOLDER);
                enc.u32(*tree);
                put_status_result(&mut enc, *result);
            }
            Self::Admit {
                token,
                key,
                access,
                share,
                directory,
            } => {
                enc.u8(FROM_FILES_ADMIT);
                enc.u64(*token);
                put_file_key(&mut enc, key);
                enc.u32(access.bits());
                enc.u32(share.bits());
                enc.u8(u8::from(*directory));
            }
            Self::Done { token, result } => {
                enc.u8(FROM_FILES_DONE);
                enc.u64(*token);
                encode_file_result(result, &mut enc);
            }
            Self::Pending { token } => {
                enc.u8(FROM_FILES_PENDING);
                enc.u64(*token);
            }
            Self::Break { notice } => {
                enc.u8(FROM_FILES_BREAK);
                put_lease_break(&mut enc, notice);
            }
            Self::HandlesBroken { ticket } => {
                enc.u8(FROM_FILES_HANDLES_BROKEN);
                enc.u64(*ticket);
            }
        }
        enc.finish()
    }

    /// Read a frame.
    ///
    /// # Errors
    ///
    /// As [`ToProtocol::decode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, SmbError> {
        whole(bytes, |r| {
            Ok(match r.u8()? {
                FROM_FILES_FOLDER => Self::Folder {
                    tree: r.u32()?,
                    result: get_status_result(r)?,
                },
                FROM_FILES_ADMIT => Self::Admit {
                    token: r.u64()?,
                    key: get_file_key(r)?,
                    access: Access::from_bits(r.u32()?),
                    share: share_access(r.u32()?)?,
                    directory: match r.u8()? {
                        0 => false,
                        1 => true,
                        _ => return Err(SmbError::Malformed),
                    },
                },
                FROM_FILES_DONE => Self::Done {
                    token: r.u64()?,
                    result: decode_file_result(r)?,
                },
                FROM_FILES_PENDING => Self::Pending { token: r.u64()? },
                FROM_FILES_BREAK => Self::Break {
                    notice: get_lease_break(r)?,
                },
                FROM_FILES_HANDLES_BROKEN => Self::HandlesBroken { ticket: r.u64()? },
                _ => return Err(SmbError::Malformed),
            })
        })
    }
}

impl FromOpener {
    /// The frame's bytes.
    ///
    /// # Errors
    ///
    /// As [`ToProtocol::encode`].
    pub fn encode(&self) -> Result<Vec<u8>, SmbError> {
        let mut enc = Encoder::new();
        match self {
            Self::Granted {
                handle,
                access,
                volume,
            } => {
                enc.u8(FROM_OPENER_GRANTED);
                enc.u64(*handle);
                enc.u8(tree_access_code(*access));
                put_volume(&mut enc, volume);
            }
            Self::Refused(status) => {
                enc.u8(FROM_OPENER_REFUSED);
                put_status_result(&mut enc, Err(*status));
            }
        }
        enc.finish()
    }

    /// Read a frame.
    ///
    /// # Errors
    ///
    /// As [`ToProtocol::decode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, SmbError> {
        whole(bytes, |r| {
            Ok(match r.u8()? {
                FROM_OPENER_GRANTED => Self::Granted {
                    handle: r.u64()?,
                    access: tree_access(r.u8()?)?,
                    volume: get_volume(r)?,
                },
                FROM_OPENER_REFUSED => match get_status_result(r)? {
                    Err(status) => Self::Refused(status),
                    Ok(()) => return Err(SmbError::Malformed),
                },
                _ => return Err(SmbError::Malformed),
            })
        })
    }
}

/// The pieces `frame` travels in: each carries whether more of the frame
/// follows, then its bytes.
pub fn fragments(frame: &[u8]) -> impl Iterator<Item = (bool, &[u8])> {
    let count = frame.len().div_ceil(FRAGMENT_MAX).max(1);
    (0..count).map(move |index| {
        let start = index * FRAGMENT_MAX;
        let end = frame.len().min(start + FRAGMENT_MAX);
        (index + 1 < count, &frame[start..end])
    })
}

/// A fragment as it is written: the more-follows byte, then its bytes.
///
/// # Errors
///
/// [`SmbError::OutOfMemory`].
pub fn fragment_bytes(more: bool, bytes: &[u8]) -> Result<Vec<u8>, SmbError> {
    let mut out = Vec::new();
    out.try_reserve_exact(bytes.len() + 1)
        .map_err(|_| SmbError::OutOfMemory)?;
    out.push(u8::from(more));
    out.extend_from_slice(bytes);
    Ok(out)
}

/// A frame being put back together from its fragments.
#[derive(Debug, Default)]
pub struct Reassembly {
    held: Vec<u8>,
}

impl Reassembly {
    /// Take one fragment: the whole frame once its last arrives.
    ///
    /// # Errors
    ///
    /// [`SmbError::Malformed`] for a fragment that is not one, or a frame
    /// past [`FRAME_MAX`]; [`SmbError::OutOfMemory`].
    pub fn take(&mut self, fragment: &[u8]) -> Result<Option<Vec<u8>>, SmbError> {
        let (&more, bytes) = fragment.split_first().ok_or(SmbError::Malformed)?;
        if more > 1 || bytes.len() > FRAGMENT_MAX || (more == 1 && bytes.len() != FRAGMENT_MAX) {
            return Err(SmbError::Malformed);
        }
        if self.held.len() + bytes.len() > FRAME_MAX {
            return Err(SmbError::Malformed);
        }
        if more == 0 && self.held.is_empty() {
            return tairix_smb::wire::owned(bytes).map(Some);
        }
        self.held
            .try_reserve(bytes.len())
            .map_err(|_| SmbError::OutOfMemory)?;
        self.held.extend_from_slice(bytes);
        if more == 1 {
            return Ok(None);
        }
        Ok(Some(core::mem::take(&mut self.held)))
    }
}

/// Read `bytes` with `fields`, refusing a frame with bytes left over.
fn whole<T>(
    bytes: &[u8],
    fields: impl FnOnce(&mut Reader<'_>) -> Result<T, SmbError>,
) -> Result<T, SmbError> {
    let mut r = Reader::new(bytes);
    let value = fields(&mut r)?;
    if r.remaining() != 0 {
        return Err(SmbError::Malformed);
    }
    Ok(value)
}

fn put_file_key(enc: &mut Encoder, key: &FileKey) {
    enc.bytes(&key.volume);
    enc.u64(key.node);
}

fn get_file_key(r: &mut Reader<'_>) -> Result<FileKey, SmbError> {
    Ok(FileKey {
        volume: r.array()?,
        node: r.u64()?,
    })
}

fn put_lease_break(enc: &mut Encoder, notice: &LeaseBreak) {
    enc.u16(notice.epoch);
    enc.u8(u8::from(notice.ack_required));
    enc.bytes(&notice.key);
    enc.u32(notice.current.bits());
    enc.u32(notice.new.bits());
}

fn get_lease_break(r: &mut Reader<'_>) -> Result<LeaseBreak, SmbError> {
    let state = |bits: u32| {
        if bits & !LeaseState::ALL.bits() == 0 {
            Ok(LeaseState::from_bits(bits))
        } else {
            Err(SmbError::Malformed)
        }
    };
    Ok(LeaseBreak {
        epoch: r.u16()?,
        ack_required: match r.u8()? {
            0 => false,
            1 => true,
            _ => return Err(SmbError::Malformed),
        },
        key: r.array()?,
        current: state(r.u32()?)?,
        new: state(r.u32()?)?,
    })
}

fn put_volume(enc: &mut Encoder, volume: &VolumeName) {
    encode_blob(volume.label.as_bytes(), enc);
    encode_blob(volume.filesystem.as_bytes(), enc);
    enc.u32(volume.serial);
}

fn get_volume(r: &mut Reader<'_>) -> Result<VolumeName, SmbError> {
    Ok(VolumeName {
        label: decode_text(r)?,
        filesystem: decode_text(r)?,
        serial: r.u32()?,
    })
}

fn put_status_result(enc: &mut Encoder, result: Result<(), NtStatus>) {
    match result {
        Ok(()) => enc.u8(0),
        Err(status) => {
            enc.u8(1);
            enc.u32(status.code());
        }
    }
}

fn get_status_result(r: &mut Reader<'_>) -> Result<Result<(), NtStatus>, SmbError> {
    match r.u8()? {
        0 => Ok(Ok(())),
        1 => {
            let status = NtStatus::from_code(r.u32()?);
            if status.is_error() {
                Ok(Err(status))
            } else {
                Err(SmbError::Malformed)
            }
        }
        _ => Err(SmbError::Malformed),
    }
}

const fn tree_access_code(access: TreeAccess) -> u8 {
    match access {
        TreeAccess::ReadOnly => 0,
        TreeAccess::ReadWrite => 1,
    }
}

fn tree_access(code: u8) -> Result<TreeAccess, SmbError> {
    match code {
        0 => Ok(TreeAccess::ReadOnly),
        1 => Ok(TreeAccess::ReadWrite),
        _ => Err(SmbError::Malformed),
    }
}

fn share_access(bits: u32) -> Result<ShareAccess, SmbError> {
    let all = ShareAccess::READ
        .with(ShareAccess::WRITE)
        .with(ShareAccess::DELETE);
    if bits & !all.bits() != 0 {
        return Err(SmbError::Malformed);
    }
    Ok(ShareAccess::from_bits(bits))
}

#[cfg(test)]
#[path = "frames_tests.rs"]
mod tests;
