//! The engine's requests and answers as bytes, for a driver that runs the
//! engine in one process and answers it from others (`plans/SHARING.md` §1).
//!
//! Every decoder treats its input as hostile: each tag, count and length is
//! checked before it is used, each path is parsed again as a [`SharePath`],
//! and a value is refused whole rather than partly taken. The encoding is
//! canonical, one spelling for each value, so a decoded value re-encodes to
//! the bytes it came from.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::time::{Duration64, Time64};

use super::op::{
    At, Change, Chunk, Copied, Entry, FileAnswer, FileOp, FileResult, LeaseAsk, LeaseGrant, List,
    ListClass, Listing, LockRange, Metadata, Noticed, NotifyFilter, Open, OpenOptions, Opened,
    Shape, Volume,
};
use super::{
    Answer, Limits, Names, Request, ServerConfig, ShareListing, SignIn, TreeAccess, Verified,
};
use crate::file::create::{Access, CreateAction, DiskId, Disposition, ShareAccess};
use crate::file::lease::{LeaseState, LeaseVersion};
use crate::file::name::SharePath;
use crate::file::notify::{Action, MAX_CHANGES};
use crate::file::{FileAttributes, MAX_IO};
use crate::negotiate::Dialect;
use crate::status::NtStatus;
use crate::wire::{Encoder, Reader};
use crate::SmbError;

/// The longest text field: a share's name, a pattern, a label.
const TEXT_MAX: usize = 4096;

/// The longest account or domain name, or NTLMv2 blob, a sign-in carries.
const SIGN_IN_FIELD_MAX: usize = 4096;

/// The most names a server answers to.
const TARGETS_MAX: usize = 64;

const REQUEST_CHALLENGE: u8 = 1;
const REQUEST_VERIFY: u8 = 2;
const REQUEST_CONNECT: u8 = 3;
const REQUEST_FILE: u8 = 4;
const REQUEST_CANCEL: u8 = 5;
const REQUEST_TREE_CLOSED: u8 = 6;
const REQUEST_SESSION_CLOSED: u8 = 7;
const REQUEST_REPLACES: u8 = 8;

const ANSWER_CHALLENGE: u8 = 1;
const ANSWER_VERIFIED: u8 = 2;
const ANSWER_CONNECTED: u8 = 3;
const ANSWER_FILE: u8 = 4;

const OP_OPEN: u8 = 1;
const OP_CLOSE: u8 = 2;
const OP_READ: u8 = 3;
const OP_WRITE: u8 = 4;
const OP_FLUSH: u8 = 5;
const OP_LIST: u8 = 6;
const OP_STAT: u8 = 7;
const OP_STAT_VOLUME: u8 = 8;
const OP_SET: u8 = 9;
const OP_LOCK: u8 = 10;
const OP_UNLOCK: u8 = 11;
const OP_SET_SPARSE: u8 = 12;
const OP_ZERO: u8 = 13;
const OP_ALLOCATED: u8 = 14;
const OP_COPY: u8 = 15;
const OP_LEASE_ACK: u8 = 16;
const OP_NOTIFY: u8 = 17;

const CHANGE_BASIC: u8 = 1;
const CHANGE_RENAME: u8 = 2;
const CHANGE_LINK: u8 = 3;
const CHANGE_DISPOSITION: u8 = 4;
const CHANGE_END_OF_FILE: u8 = 5;
const CHANGE_ALLOCATION: u8 = 6;

const ANSWER_OPENED: u8 = 1;
const ANSWER_CLOSED: u8 = 2;
const ANSWER_DATA: u8 = 3;
const ANSWER_WRITTEN: u8 = 4;
const ANSWER_LISTING: u8 = 5;
const ANSWER_METADATA: u8 = 6;
const ANSWER_VOLUME: u8 = 7;
const ANSWER_RANGES: u8 = 8;
const ANSWER_COPIED: u8 = 9;
const ANSWER_DONE: u8 = 10;
const ANSWER_LEASE_ACKED: u8 = 11;
const ANSWER_CHANGES: u8 = 12;

/// The least one encoded change takes: its action and an empty path.
const CHANGE_LEN: usize = 4 + 4;

/// The least an encoded [`Metadata`] takes, which bounds how many entries a
/// listing's bytes can honestly hold.
const METADATA_LEN: usize = 4 * Time64::WIRE_LEN + 8 + 8 + 4 + 8 + 8 + 4 + 1 + 4 + 4 + 2;

/// Encode `request`.
pub fn encode_request(request: &Request, enc: &mut Encoder) {
    match request {
        Request::Challenge { token } => {
            enc.u8(REQUEST_CHALLENGE);
            enc.u64(*token);
        }
        Request::Verify {
            token,
            session,
            sign_in,
        } => {
            enc.u8(REQUEST_VERIFY);
            enc.u64(*token);
            enc.u64(*session);
            put_blob(enc, &sign_in.user);
            put_blob(enc, &sign_in.domain);
            enc.bytes(&sign_in.server_challenge);
            enc.bytes(&sign_in.proof);
            put_blob(enc, &sign_in.blob);
        }
        Request::Connect {
            token,
            session,
            share,
            tree,
        } => {
            enc.u8(REQUEST_CONNECT);
            enc.u64(*token);
            enc.u64(*session);
            put_blob(enc, share.as_bytes());
            enc.u32(*tree);
        }
        Request::File {
            token,
            session,
            tree,
            op,
        } => {
            enc.u8(REQUEST_FILE);
            enc.u64(*token);
            enc.u64(*session);
            enc.u32(*tree);
            encode_file_op(op, enc);
        }
        Request::Cancel { token } => {
            enc.u8(REQUEST_CANCEL);
            enc.u64(*token);
        }
        Request::TreeClosed { session, tree } => {
            enc.u8(REQUEST_TREE_CLOSED);
            enc.u64(*session);
            enc.u32(*tree);
        }
        Request::SessionClosed { session } => {
            enc.u8(REQUEST_SESSION_CLOSED);
            enc.u64(*session);
        }
        Request::Replaces {
            session,
            previous,
            uid,
        } => {
            enc.u8(REQUEST_REPLACES);
            enc.u64(*session);
            enc.u64(*previous);
            enc.u32(*uid);
        }
    }
}

/// Decode a request.
///
/// # Errors
///
/// [`SmbError::Malformed`] for anything [`encode_request`] would not write,
/// [`SmbError::OutOfMemory`] where its fields cannot be held.
pub fn decode_request(r: &mut Reader<'_>) -> Result<Request, SmbError> {
    Ok(match r.u8()? {
        REQUEST_CHALLENGE => Request::Challenge { token: r.u64()? },
        REQUEST_VERIFY => Request::Verify {
            token: r.u64()?,
            session: r.u64()?,
            sign_in: SignIn {
                user: get_owned(r, SIGN_IN_FIELD_MAX)?,
                domain: get_owned(r, SIGN_IN_FIELD_MAX)?,
                server_challenge: r.array()?,
                proof: r.array()?,
                blob: get_owned(r, SIGN_IN_FIELD_MAX)?,
            },
        },
        REQUEST_CONNECT => Request::Connect {
            token: r.u64()?,
            session: r.u64()?,
            share: get_text(r)?,
            tree: r.u32()?,
        },
        REQUEST_FILE => Request::File {
            token: r.u64()?,
            session: r.u64()?,
            tree: r.u32()?,
            op: decode_file_op(r)?,
        },
        REQUEST_CANCEL => Request::Cancel { token: r.u64()? },
        REQUEST_TREE_CLOSED => Request::TreeClosed {
            session: r.u64()?,
            tree: r.u32()?,
        },
        REQUEST_SESSION_CLOSED => Request::SessionClosed { session: r.u64()? },
        REQUEST_REPLACES => Request::Replaces {
            session: r.u64()?,
            previous: r.u64()?,
            uid: r.u32()?,
        },
        _ => return Err(SmbError::Malformed),
    })
}

/// Encode `answer`. A verified sign-in's session key is written as it
/// stands, so the caller wipes the bytes once they are sent.
pub fn encode_answer(answer: &Answer, enc: &mut Encoder) {
    match answer {
        Answer::Challenge(challenge) => {
            enc.u8(ANSWER_CHALLENGE);
            enc.bytes(challenge);
        }
        Answer::Verified(verified) => {
            enc.u8(ANSWER_VERIFIED);
            put_result(enc, verified.as_ref(), |enc, verified| {
                enc.u32(verified.uid);
                enc.bytes(&verified.session_base_key);
                put_count(enc, verified.shares.len());
                for listing in &verified.shares {
                    put_listing(enc, listing);
                }
            });
        }
        Answer::Connected(connected) => {
            enc.u8(ANSWER_CONNECTED);
            put_result(enc, connected.as_ref(), |enc, access| {
                enc.u8(tree_access_code(*access));
            });
        }
        Answer::File(result) => {
            enc.u8(ANSWER_FILE);
            encode_file_result(result, enc);
        }
    }
}

/// Decode an answer.
///
/// # Errors
///
/// As [`decode_request`].
pub fn decode_answer(r: &mut Reader<'_>) -> Result<Answer, SmbError> {
    Ok(match r.u8()? {
        ANSWER_CHALLENGE => Answer::Challenge(r.array()?),
        ANSWER_VERIFIED => Answer::Verified(get_result(r, |r| {
            let uid = r.u32()?;
            let session_base_key = r.array()?;
            let count = get_count(r, 8)?;
            let mut shares = owned_vec(count)?;
            for _ in 0..count {
                shares.push(get_listing(r)?);
            }
            Ok(Verified {
                uid,
                session_base_key,
                shares,
            })
        })?),
        ANSWER_CONNECTED => Answer::Connected(get_result(r, |r| tree_access(r.u8()?))?),
        ANSWER_FILE => Answer::File(decode_file_result(r)?),
        _ => return Err(SmbError::Malformed),
    })
}

/// Encode `op`.
pub fn encode_file_op(op: &FileOp, enc: &mut Encoder) {
    match op {
        FileOp::Open(open) => {
            enc.u8(OP_OPEN);
            put_open(enc, open);
        }
        FileOp::Close { handle, metadata } => {
            tagged(enc, OP_CLOSE, *handle, |enc| put_bool(enc, *metadata));
        }
        FileOp::Read {
            handle,
            offset,
            length,
        } => tagged(enc, OP_READ, *handle, |enc| {
            enc.u64(*offset);
            enc.u32(*length);
        }),
        FileOp::Write { handle, at, data } => tagged(enc, OP_WRITE, *handle, |enc| {
            let offset = match at {
                At::Offset(offset) => Some(offset),
                At::End => None,
            };
            put_option(enc, offset, |enc, offset| enc.u64(*offset));
            put_blob(enc, data);
        }),
        FileOp::Flush { handle } => tagged(enc, OP_FLUSH, *handle, |_| {}),
        FileOp::List(list) => {
            enc.u8(OP_LIST);
            put_list(enc, list);
        }
        FileOp::Stat { handle } => tagged(enc, OP_STAT, *handle, |_| {}),
        FileOp::StatVolume { handle } => tagged(enc, OP_STAT_VOLUME, *handle, |_| {}),
        FileOp::Set { handle, change } => {
            tagged(enc, OP_SET, *handle, |enc| put_change(enc, change));
        }
        FileOp::Lock {
            handle,
            ranges,
            wait,
        } => tagged(enc, OP_LOCK, *handle, |enc| {
            put_count(enc, ranges.len());
            for range in ranges {
                put_lock_range(enc, range);
            }
            put_bool(enc, *wait);
        }),
        FileOp::Unlock { handle, ranges } => {
            tagged(enc, OP_UNLOCK, *handle, |enc| put_pairs(enc, ranges));
        }
        FileOp::SetSparse { handle, sparse } => {
            tagged(enc, OP_SET_SPARSE, *handle, |enc| put_bool(enc, *sparse));
        }
        FileOp::Zero {
            handle,
            offset,
            end,
        } => tagged(enc, OP_ZERO, *handle, |enc| {
            enc.u64(*offset);
            enc.u64(*end);
        }),
        FileOp::Allocated {
            handle,
            offset,
            length,
            max,
        } => tagged(enc, OP_ALLOCATED, *handle, |enc| {
            enc.u64(*offset);
            enc.u64(*length);
            put_count(enc, *max);
        }),
        FileOp::Copy {
            source,
            target,
            chunks,
        } => tagged(enc, OP_COPY, *source, |enc| {
            enc.u64(*target);
            put_count(enc, chunks.len());
            for chunk in chunks {
                put_chunk(enc, chunk);
            }
        }),
        FileOp::LeaseAck { key, state } => {
            enc.u8(OP_LEASE_ACK);
            enc.bytes(key);
            enc.u32(state.bits());
        }
        FileOp::Notify {
            handle,
            filter,
            tree,
            length,
        } => tagged(enc, OP_NOTIFY, *handle, |enc| {
            enc.u32(filter.bits());
            put_bool(enc, *tree);
            enc.u32(*length);
        }),
    }
}

/// An operation's tag, the open it names first, then `rest`.
fn tagged(enc: &mut Encoder, tag: u8, handle: u64, rest: impl FnOnce(&mut Encoder)) {
    enc.u8(tag);
    enc.u64(handle);
    rest(enc);
}

fn put_open(enc: &mut Encoder, open: &Open) {
    enc.u64(open.handle);
    put_path(enc, &open.path);
    enc.u32(open.disposition.code());
    enc.u8(shape_code(open.shape));
    enc.u32(open.access.bits());
    enc.u32(open.share.bits());
    enc.u8(open.options.bits());
    enc.u32(open.attributes.bits());
    put_option(enc, open.allocation.as_ref(), |enc, bytes| enc.u64(*bytes));
    put_option(enc, open.lease.as_ref(), put_lease_ask);
}

fn put_lease_ask(enc: &mut Encoder, ask: &LeaseAsk) {
    enc.bytes(&ask.key);
    enc.u32(ask.state.bits());
    put_option(enc, ask.parent.as_ref(), |enc, key| enc.bytes(key));
    enc.u16(ask.epoch);
    enc.u8(match ask.version {
        LeaseVersion::One => 1,
        LeaseVersion::Two => 2,
    });
}

/// A lease ask, refused where its first version would carry what that
/// version has no room for.
fn get_lease_ask(r: &mut Reader<'_>) -> Result<LeaseAsk, SmbError> {
    let key = r.array()?;
    let state = lease_state(r.u32()?)?;
    let parent = get_option(r, Reader::array)?;
    let epoch = r.u16()?;
    let version = match r.u8()? {
        1 if parent.is_none() && epoch == 0 => LeaseVersion::One,
        2 => LeaseVersion::Two,
        _ => return Err(SmbError::Malformed),
    };
    Ok(LeaseAsk {
        key,
        state,
        parent,
        epoch,
        version,
    })
}

fn put_lease_grant(enc: &mut Encoder, grant: &LeaseGrant) {
    enc.u32(grant.state.bits());
    enc.u16(grant.epoch);
    put_option(enc, grant.parent.as_ref(), |enc, key| enc.bytes(key));
    put_bool(enc, grant.breaking);
}

fn get_lease_grant(r: &mut Reader<'_>) -> Result<LeaseGrant, SmbError> {
    Ok(LeaseGrant {
        state: lease_state(r.u32()?)?,
        epoch: r.u16()?,
        parent: get_option(r, Reader::array::<16>)?,
        breaking: get_bool(r)?,
    })
}

fn lease_state(bits: u32) -> Result<LeaseState, SmbError> {
    if bits & !LeaseState::ALL.bits() != 0 {
        return Err(SmbError::Malformed);
    }
    Ok(LeaseState::from_bits(bits))
}

fn put_list(enc: &mut Encoder, list: &List) {
    enc.u64(list.handle);
    put_blob(enc, list.pattern.as_bytes());
    put_bool(enc, list.restart);
    put_bool(enc, list.single);
    enc.u8(list.class.code());
    put_count(enc, list.max_bytes);
}

fn put_lock_range(enc: &mut Encoder, range: &LockRange) {
    enc.u64(range.offset);
    enc.u64(range.length);
    put_bool(enc, range.exclusive);
}

fn put_chunk(enc: &mut Encoder, chunk: &Chunk) {
    enc.u64(chunk.source);
    enc.u64(chunk.target);
    enc.u32(chunk.length);
}

/// Decode a file operation.
///
/// # Errors
///
/// As [`decode_request`].
pub fn decode_file_op(r: &mut Reader<'_>) -> Result<FileOp, SmbError> {
    Ok(match r.u8()? {
        OP_OPEN => FileOp::Open(Open {
            handle: r.u64()?,
            path: get_path(r)?,
            disposition: Disposition::from_code(r.u32()?).ok_or(SmbError::Malformed)?,
            shape: shape(r.u8()?)?,
            access: Access::from_bits(r.u32()?),
            share: share_access(r.u32()?)?,
            options: open_options(r.u8()?)?,
            attributes: FileAttributes::from_bits(r.u32()?),
            allocation: get_option(r, Reader::u64)?,
            lease: get_option(r, get_lease_ask)?,
        }),
        OP_CLOSE => FileOp::Close {
            handle: r.u64()?,
            metadata: get_bool(r)?,
        },
        OP_READ => FileOp::Read {
            handle: r.u64()?,
            offset: r.u64()?,
            length: io_length(r.u32()?)?,
        },
        OP_WRITE => FileOp::Write {
            handle: r.u64()?,
            at: get_option(r, Reader::u64)?.map_or(At::End, At::Offset),
            data: get_owned(r, MAX_IO)?,
        },
        OP_FLUSH => FileOp::Flush { handle: r.u64()? },
        OP_LIST => FileOp::List(List {
            handle: r.u64()?,
            pattern: get_text(r)?,
            restart: get_bool(r)?,
            single: get_bool(r)?,
            class: ListClass::from_code(r.u8()?).ok_or(SmbError::Malformed)?,
            max_bytes: get_size(r, MAX_IO)?,
        }),
        OP_STAT => FileOp::Stat { handle: r.u64()? },
        OP_STAT_VOLUME => FileOp::StatVolume { handle: r.u64()? },
        OP_SET => FileOp::Set {
            handle: r.u64()?,
            change: get_change(r)?,
        },
        OP_LOCK => get_lock(r)?,
        OP_UNLOCK => FileOp::Unlock {
            handle: r.u64()?,
            ranges: get_pairs(r)?,
        },
        OP_SET_SPARSE => FileOp::SetSparse {
            handle: r.u64()?,
            sparse: get_bool(r)?,
        },
        OP_ZERO => FileOp::Zero {
            handle: r.u64()?,
            offset: r.u64()?,
            end: r.u64()?,
        },
        OP_ALLOCATED => FileOp::Allocated {
            handle: r.u64()?,
            offset: r.u64()?,
            length: r.u64()?,
            max: get_size(r, MAX_IO)?,
        },
        OP_COPY => get_copy(r)?,
        OP_LEASE_ACK => FileOp::LeaseAck {
            key: r.array::<16>()?,
            state: lease_state(r.u32()?)?,
        },
        OP_NOTIFY => FileOp::Notify {
            handle: r.u64()?,
            filter: NotifyFilter::from_bits(r.u32()?),
            tree: get_bool(r)?,
            length: u32::try_from(get_size(r, MAX_CHANGES)?).map_err(|_| SmbError::Malformed)?,
        },
        _ => return Err(SmbError::Malformed),
    })
}

fn get_lock(r: &mut Reader<'_>) -> Result<FileOp, SmbError> {
    let handle = r.u64()?;
    let count = get_count(r, 17)?;
    let mut ranges = owned_vec(count)?;
    for _ in 0..count {
        ranges.push(LockRange {
            offset: r.u64()?,
            length: r.u64()?,
            exclusive: get_bool(r)?,
        });
    }
    Ok(FileOp::Lock {
        handle,
        ranges,
        wait: get_bool(r)?,
    })
}

fn get_copy(r: &mut Reader<'_>) -> Result<FileOp, SmbError> {
    let source = r.u64()?;
    let target = r.u64()?;
    let count = get_count(r, 20)?;
    let mut chunks = owned_vec(count)?;
    for _ in 0..count {
        chunks.push(Chunk {
            source: r.u64()?,
            target: r.u64()?,
            length: r.u32()?,
        });
    }
    Ok(FileOp::Copy {
        source,
        target,
        chunks,
    })
}

/// Encode an operation's answer.
pub fn encode_file_result(result: &FileResult, enc: &mut Encoder) {
    put_result(enc, result.as_ref(), encode_file_answer);
}

/// Decode an operation's answer.
///
/// # Errors
///
/// As [`decode_request`].
pub fn decode_file_result(r: &mut Reader<'_>) -> Result<FileResult, SmbError> {
    get_result(r, decode_file_answer)
}

fn encode_file_answer(enc: &mut Encoder, answer: &FileAnswer) {
    match answer {
        FileAnswer::Opened(opened) => {
            enc.u8(ANSWER_OPENED);
            enc.u32(opened.action.code());
            put_metadata(enc, &opened.metadata);
            enc.u32(opened.granted.bits());
            put_option(enc, opened.maximal_access.as_ref(), |enc, access| {
                enc.u32(access.bits());
            });
            put_option(enc, opened.disk_id.as_ref(), |enc, disk| {
                enc.u64(disk.file);
                enc.u64(disk.volume);
            });
            put_option(enc, opened.lease.as_ref(), put_lease_grant);
        }
        FileAnswer::Closed(metadata) => {
            enc.u8(ANSWER_CLOSED);
            put_option(enc, metadata.as_ref(), put_metadata);
        }
        FileAnswer::Data(data) => {
            enc.u8(ANSWER_DATA);
            put_blob(enc, data);
        }
        FileAnswer::Written(written) => {
            enc.u8(ANSWER_WRITTEN);
            enc.u32(*written);
        }
        FileAnswer::Listing(listing) => {
            enc.u8(ANSWER_LISTING);
            put_count(enc, listing.entries.len());
            for entry in &listing.entries {
                put_blob(enc, entry.name.as_bytes());
                put_metadata(enc, &entry.metadata);
            }
            put_bool(enc, listing.no_match);
        }
        FileAnswer::Metadata(metadata) => {
            enc.u8(ANSWER_METADATA);
            put_metadata(enc, metadata);
        }
        FileAnswer::Volume(volume) => {
            enc.u8(ANSWER_VOLUME);
            put_blob(enc, volume.label.as_bytes());
            enc.u32(volume.serial);
            put_time(enc, volume.created);
            put_blob(enc, volume.filesystem.as_bytes());
            enc.u32(volume.unit);
            enc.u32(volume.sector);
            enc.u64(volume.total_units);
            enc.u64(volume.free_units);
            enc.u64(volume.available_units);
            enc.u32(volume.max_name);
            put_bool(enc, volume.case_sensitive);
            put_bool(enc, volume.sparse);
            put_bool(enc, volume.read_only);
        }
        FileAnswer::Ranges(ranges) => {
            enc.u8(ANSWER_RANGES);
            put_pairs(enc, ranges);
        }
        FileAnswer::Copied(copied) => {
            enc.u8(ANSWER_COPIED);
            enc.u32(copied.chunks);
            enc.u32(copied.partial);
            enc.u64(copied.total);
        }
        FileAnswer::LeaseAcked(state) => {
            enc.u8(ANSWER_LEASE_ACKED);
            enc.u32(state.bits());
        }
        FileAnswer::Changes(changes) => {
            enc.u8(ANSWER_CHANGES);
            put_count(enc, changes.len());
            for change in changes {
                enc.u32(change.action.map_or(0, Action::code));
                put_path(enc, &change.path);
            }
        }
        FileAnswer::Done => enc.u8(ANSWER_DONE),
    }
}

fn decode_file_answer(r: &mut Reader<'_>) -> Result<FileAnswer, SmbError> {
    Ok(match r.u8()? {
        ANSWER_OPENED => FileAnswer::Opened(Opened {
            action: CreateAction::from_code(r.u32()?).ok_or(SmbError::Malformed)?,
            metadata: get_metadata(r)?,
            granted: Access::from_bits(r.u32()?),
            maximal_access: get_option(r, |r| r.u32().map(Access::from_bits))?,
            disk_id: get_option(r, |r| {
                Ok(DiskId {
                    file: r.u64()?,
                    volume: r.u64()?,
                })
            })?,
            lease: get_option(r, get_lease_grant)?,
        }),
        ANSWER_CLOSED => FileAnswer::Closed(get_option(r, get_metadata)?),
        ANSWER_DATA => FileAnswer::Data(get_owned(r, MAX_IO)?),
        ANSWER_WRITTEN => FileAnswer::Written(r.u32()?),
        ANSWER_LISTING => {
            let count = get_count(r, 4 + METADATA_LEN)?;
            let mut entries = owned_vec(count)?;
            for _ in 0..count {
                entries.push(Entry {
                    name: get_text(r)?,
                    metadata: get_metadata(r)?,
                });
            }
            FileAnswer::Listing(Listing {
                entries,
                no_match: get_bool(r)?,
            })
        }
        ANSWER_METADATA => FileAnswer::Metadata(get_metadata(r)?),
        ANSWER_VOLUME => FileAnswer::Volume(Volume {
            label: get_text(r)?,
            serial: r.u32()?,
            created: get_time(r)?,
            filesystem: get_text(r)?,
            unit: r.u32()?,
            sector: r.u32()?,
            total_units: r.u64()?,
            free_units: r.u64()?,
            available_units: r.u64()?,
            max_name: r.u32()?,
            case_sensitive: get_bool(r)?,
            sparse: get_bool(r)?,
            read_only: get_bool(r)?,
        }),
        ANSWER_RANGES => FileAnswer::Ranges(get_pairs(r)?),
        ANSWER_COPIED => FileAnswer::Copied(Copied {
            chunks: r.u32()?,
            partial: r.u32()?,
            total: r.u64()?,
        }),
        ANSWER_DONE => FileAnswer::Done,
        ANSWER_LEASE_ACKED => FileAnswer::LeaseAcked(lease_state(r.u32()?)?),
        ANSWER_CHANGES => {
            let count = get_count(r, CHANGE_LEN)?;
            let mut changes = owned_vec(count)?;
            for _ in 0..count {
                let action = match r.u32()? {
                    0 => None,
                    code => Some(Action::from_code(code).ok_or(SmbError::Malformed)?),
                };
                let path = get_path(r)?;
                if path.is_root() {
                    return Err(SmbError::Malformed);
                }
                changes.push(Noticed { action, path });
            }
            FileAnswer::Changes(changes)
        }
        _ => return Err(SmbError::Malformed),
    })
}

/// Encode `config`.
pub fn encode_config(config: &ServerConfig, enc: &mut Encoder) {
    enc.bytes(&config.server_guid);
    enc.u16(config.floor.code());
    put_blob(enc, config.names.netbios.as_bytes());
    put_blob(enc, config.names.workgroup.as_bytes());
    put_blob(enc, config.names.dns.as_bytes());
    put_count(enc, config.names.targets.len());
    for target in &config.names.targets {
        put_blob(enc, target.as_bytes());
    }
    enc.u32(config.max_io);
    put_count(enc, config.limits.sessions);
    put_count(enc, config.limits.trees);
    put_count(enc, config.limits.opens);
    enc.u32(config.limits.failed_sign_ins);
    enc.u64(config.limits.sign_in_grace_secs);
    put_count(enc, config.limits.async_requests);
}

/// Decode a configuration.
///
/// # Errors
///
/// As [`decode_request`].
pub fn decode_config(r: &mut Reader<'_>) -> Result<ServerConfig, SmbError> {
    let server_guid = r.array()?;
    let floor = Dialect::from_code(r.u16()?).ok_or(SmbError::Malformed)?;
    let netbios = get_text(r)?;
    let workgroup = get_text(r)?;
    let dns = get_text(r)?;
    let count = get_count(r, 4)?;
    if count > TARGETS_MAX {
        return Err(SmbError::Malformed);
    }
    let mut targets = owned_vec(count)?;
    for _ in 0..count {
        targets.push(get_text(r)?);
    }
    Ok(ServerConfig {
        server_guid,
        floor,
        names: Names {
            netbios,
            workgroup,
            dns,
            targets,
        },
        max_io: io_length(r.u32()?)?,
        limits: Limits {
            sessions: get_size(r, usize::MAX)?,
            trees: get_size(r, usize::MAX)?,
            opens: get_size(r, usize::MAX)?,
            failed_sign_ins: r.u32()?,
            sign_in_grace_secs: r.u64()?,
            async_requests: get_size(r, usize::MAX)?,
        },
    })
}

/// Encode an uptime.
pub fn encode_uptime(uptime: Duration64, enc: &mut Encoder) {
    enc.bytes(&uptime.to_le_bytes());
}

/// Decode an uptime.
///
/// # Errors
///
/// [`SmbError::Malformed`] for one [`encode_uptime`] would not write.
pub fn decode_uptime(r: &mut Reader<'_>) -> Result<Duration64, SmbError> {
    Duration64::from_bytes(r.bytes(Duration64::WIRE_LEN)?).map_err(|_| SmbError::Malformed)
}

/// Encode a time.
pub fn encode_time(time: Time64, enc: &mut Encoder) {
    put_time(enc, time);
}

/// Decode a time.
///
/// # Errors
///
/// [`SmbError::Malformed`] for one [`encode_time`] would not write.
pub fn decode_time(r: &mut Reader<'_>) -> Result<Time64, SmbError> {
    get_time(r)
}

/// Encode a share listing.
pub fn encode_listings(shares: &[ShareListing], enc: &mut Encoder) {
    put_count(enc, shares.len());
    for listing in shares {
        put_listing(enc, listing);
    }
}

/// Decode a share listing.
///
/// # Errors
///
/// As [`decode_request`].
pub fn decode_listings(r: &mut Reader<'_>) -> Result<Vec<ShareListing>, SmbError> {
    let count = get_count(r, 8)?;
    let mut shares = owned_vec(count)?;
    for _ in 0..count {
        shares.push(get_listing(r)?);
    }
    Ok(shares)
}

/// Encode a length-prefixed byte string.
pub fn encode_blob(bytes: &[u8], enc: &mut Encoder) {
    put_blob(enc, bytes);
}

/// Decode a length-prefixed byte string no longer than `cap`.
///
/// # Errors
///
/// [`SmbError::Malformed`] past `cap` or the input.
pub fn decode_blob<'a>(r: &mut Reader<'a>, cap: usize) -> Result<&'a [u8], SmbError> {
    get_blob(r, cap)
}

/// Decode a length-prefixed UTF-8 text field.
///
/// # Errors
///
/// As [`decode_request`].
pub fn decode_text(r: &mut Reader<'_>) -> Result<String, SmbError> {
    get_text(r)
}

fn put_change(enc: &mut Encoder, change: &Change) {
    match change {
        Change::Basic {
            created,
            accessed,
            written,
            changed,
            attributes,
        } => {
            enc.u8(CHANGE_BASIC);
            for time in [created, accessed, written, changed] {
                put_option(enc, time.as_ref(), |enc, time| put_time(enc, *time));
            }
            put_option(enc, attributes.as_ref(), |enc, attributes| {
                enc.u32(attributes.bits());
            });
        }
        Change::Rename { to, replace } => {
            enc.u8(CHANGE_RENAME);
            put_path(enc, to);
            put_bool(enc, *replace);
        }
        Change::Link { to, replace } => {
            enc.u8(CHANGE_LINK);
            put_path(enc, to);
            put_bool(enc, *replace);
        }
        Change::Disposition(delete) => {
            enc.u8(CHANGE_DISPOSITION);
            put_bool(enc, *delete);
        }
        Change::EndOfFile(size) => {
            enc.u8(CHANGE_END_OF_FILE);
            enc.u64(*size);
        }
        Change::Allocation(size) => {
            enc.u8(CHANGE_ALLOCATION);
            enc.u64(*size);
        }
    }
}

fn get_change(r: &mut Reader<'_>) -> Result<Change, SmbError> {
    Ok(match r.u8()? {
        CHANGE_BASIC => Change::Basic {
            created: get_option(r, get_time)?,
            accessed: get_option(r, get_time)?,
            written: get_option(r, get_time)?,
            changed: get_option(r, get_time)?,
            attributes: get_option(r, |r| r.u32().map(FileAttributes::from_bits))?,
        },
        CHANGE_RENAME => Change::Rename {
            to: get_path(r)?,
            replace: get_bool(r)?,
        },
        CHANGE_LINK => Change::Link {
            to: get_path(r)?,
            replace: get_bool(r)?,
        },
        CHANGE_DISPOSITION => Change::Disposition(get_bool(r)?),
        CHANGE_END_OF_FILE => Change::EndOfFile(r.u64()?),
        CHANGE_ALLOCATION => Change::Allocation(r.u64()?),
        _ => return Err(SmbError::Malformed),
    })
}

fn put_metadata(enc: &mut Encoder, metadata: &Metadata) {
    for time in [
        metadata.created,
        metadata.accessed,
        metadata.written,
        metadata.changed,
    ] {
        put_time(enc, time);
    }
    enc.u64(metadata.size);
    enc.u64(metadata.allocation);
    enc.u32(metadata.attributes.bits());
    enc.u64(metadata.file_id);
    enc.u64(metadata.volume);
    enc.u32(metadata.links);
    put_bool(enc, metadata.delete_pending);
    enc.u32(metadata.owner);
    enc.u32(metadata.group);
    enc.u16(metadata.mode);
}

fn get_metadata(r: &mut Reader<'_>) -> Result<Metadata, SmbError> {
    Ok(Metadata {
        created: get_time(r)?,
        accessed: get_time(r)?,
        written: get_time(r)?,
        changed: get_time(r)?,
        size: r.u64()?,
        allocation: r.u64()?,
        attributes: FileAttributes::from_bits(r.u32()?),
        file_id: r.u64()?,
        volume: r.u64()?,
        links: r.u32()?,
        delete_pending: get_bool(r)?,
        owner: r.u32()?,
        group: r.u32()?,
        mode: r.u16()?,
    })
}

fn put_listing(enc: &mut Encoder, listing: &ShareListing) {
    put_blob(enc, listing.name.as_bytes());
    put_blob(enc, listing.remark.as_bytes());
}

fn get_listing(r: &mut Reader<'_>) -> Result<ShareListing, SmbError> {
    Ok(ShareListing {
        name: get_text(r)?,
        remark: get_text(r)?,
    })
}

fn put_pairs(enc: &mut Encoder, pairs: &[(u64, u64)]) {
    put_count(enc, pairs.len());
    for &(first, second) in pairs {
        enc.u64(first);
        enc.u64(second);
    }
}

fn get_pairs(r: &mut Reader<'_>) -> Result<Vec<(u64, u64)>, SmbError> {
    let count = get_count(r, 16)?;
    let mut pairs = owned_vec(count)?;
    for _ in 0..count {
        pairs.push((r.u64()?, r.u64()?));
    }
    Ok(pairs)
}

/// An outcome: zero then the value, or one then the error status.
fn put_result<T: ?Sized>(
    enc: &mut Encoder,
    result: Result<&T, &NtStatus>,
    put: impl FnOnce(&mut Encoder, &T),
) {
    match result {
        Ok(value) => {
            enc.u8(0);
            put(enc, value);
        }
        Err(status) => {
            enc.u8(1);
            enc.u32(status.code());
        }
    }
}

fn get_result<T>(
    r: &mut Reader<'_>,
    get: impl FnOnce(&mut Reader<'_>) -> Result<T, SmbError>,
) -> Result<Result<T, NtStatus>, SmbError> {
    match r.u8()? {
        0 => get(r).map(Ok),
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

fn put_option<T>(enc: &mut Encoder, value: Option<&T>, put: impl FnOnce(&mut Encoder, &T)) {
    match value {
        Some(value) => {
            enc.u8(1);
            put(enc, value);
        }
        None => enc.u8(0),
    }
}

fn get_option<'a, T>(
    r: &mut Reader<'a>,
    get: impl FnOnce(&mut Reader<'a>) -> Result<T, SmbError>,
) -> Result<Option<T>, SmbError> {
    match r.u8()? {
        0 => Ok(None),
        1 => get(r).map(Some),
        _ => Err(SmbError::Malformed),
    }
}

fn put_bool(enc: &mut Encoder, value: bool) {
    enc.u8(u8::from(value));
}

fn get_bool(r: &mut Reader<'_>) -> Result<bool, SmbError> {
    match r.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(SmbError::Malformed),
    }
}

fn put_count(enc: &mut Encoder, count: usize) {
    match u32::try_from(count) {
        Ok(count) => enc.u32(count),
        Err(_) => enc.fail(SmbError::TooLarge),
    }
}

/// A count of items each taking at least `each` bytes, refused where the
/// input left could not hold them.
fn get_count(r: &mut Reader<'_>, each: usize) -> Result<usize, SmbError> {
    let count = r.u32()? as usize;
    if count > r.remaining() / each.max(1) {
        return Err(SmbError::Malformed);
    }
    Ok(count)
}

/// A size no greater than `cap`.
fn get_size(r: &mut Reader<'_>, cap: usize) -> Result<usize, SmbError> {
    let size = r.u32()? as usize;
    if size > cap {
        return Err(SmbError::Malformed);
    }
    Ok(size)
}

fn put_blob(enc: &mut Encoder, bytes: &[u8]) {
    put_count(enc, bytes.len());
    enc.bytes(bytes);
}

fn get_blob<'a>(r: &mut Reader<'a>, cap: usize) -> Result<&'a [u8], SmbError> {
    let len = r.u32()? as usize;
    if len > cap {
        return Err(SmbError::Malformed);
    }
    r.bytes(len)
}

fn get_owned(r: &mut Reader<'_>, cap: usize) -> Result<Vec<u8>, SmbError> {
    crate::wire::owned(get_blob(r, cap)?)
}

fn get_text(r: &mut Reader<'_>) -> Result<String, SmbError> {
    let text = core::str::from_utf8(get_blob(r, TEXT_MAX)?).map_err(|_| SmbError::Malformed)?;
    let mut held = String::new();
    held.try_reserve_exact(text.len())
        .map_err(|_| SmbError::OutOfMemory)?;
    held.push_str(text);
    Ok(held)
}

fn put_path(enc: &mut Encoder, path: &SharePath) {
    put_blob(enc, path.as_str().as_bytes());
}

fn get_path(r: &mut Reader<'_>) -> Result<SharePath, SmbError> {
    SharePath::parse(&get_text(r)?).map_err(|err| match err {
        SmbError::OutOfMemory => SmbError::OutOfMemory,
        _ => SmbError::Malformed,
    })
}

fn put_time(enc: &mut Encoder, time: Time64) {
    enc.bytes(&time.to_le_bytes());
}

fn get_time(r: &mut Reader<'_>) -> Result<Time64, SmbError> {
    Time64::from_bytes(r.bytes(Time64::WIRE_LEN)?).map_err(|_| SmbError::Malformed)
}

fn owned_vec<T>(count: usize) -> Result<Vec<T>, SmbError> {
    let mut items = Vec::new();
    items
        .try_reserve_exact(count)
        .map_err(|_| SmbError::OutOfMemory)?;
    Ok(items)
}

/// A read or write length no greater than any the engine asks.
fn io_length(length: u32) -> Result<u32, SmbError> {
    if length as usize > MAX_IO {
        return Err(SmbError::Malformed);
    }
    Ok(length)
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

const fn shape_code(shape: Shape) -> u8 {
    match shape {
        Shape::Any => 0,
        Shape::Directory => 1,
        Shape::File => 2,
    }
}

fn shape(code: u8) -> Result<Shape, SmbError> {
    match code {
        0 => Ok(Shape::Any),
        1 => Ok(Shape::Directory),
        2 => Ok(Shape::File),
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

fn open_options(bits: u8) -> Result<OpenOptions, SmbError> {
    let all = OpenOptions::MAXIMUM_ALLOWED
        .with(OpenOptions::DELETE_ON_CLOSE)
        .with(OpenOptions::WRITE_THROUGH)
        .with(OpenOptions::MAXIMAL_ACCESS)
        .with(OpenOptions::DISK_ID);
    if bits & !all.bits() != 0 {
        return Err(SmbError::Malformed);
    }
    Ok(OpenOptions::from_bits(bits))
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
