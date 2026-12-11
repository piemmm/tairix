//! `IPC$`'s one pipe, `srvsvc`, and the two calls a share browser makes of
//! it: `NetrShareEnum`, listing the shares the session's account may reach,
//! and `NetrShareGetInfo`, describing one.
//!
//! A pipe is message mode: each PDU the server writes is one message, and a
//! read too short for it is answered with the start and
//! `STATUS_BUFFER_OVERFLOW`, the rest left for the next read.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use super::setup::same_share;
use super::ShareListing;
use crate::rpc::{
    read_share_enum_request, read_share_info_request, write_share_enum, write_share_info, Bind,
    BindAck, Pdu, ResponseFragment, ShareInfo, ShareKind, ShareRecord, ACCEPTANCE, ACCESS_DENIED,
    INVALID_LEVEL, MAX_FRAGMENT, NDR, NET_NAME_NOT_FOUND, PIPE, SHARE_ENUM, SHARE_GET_INFO,
    SPECIAL, SRVSVC,
};
use crate::status::NtStatus;
use crate::wire::Encoder;
use crate::SmbError;

/// `nca_s_op_rng_error`: the call names no operation the interface has.
const OPERATION_RANGE: u32 = 0x1c01_0002;

/// A bind rejection's reason: `protocol_version_not_supported`.
const VERSION_NOT_SUPPORTED: u16 = 4;

/// A response fragment's fixed part, which its stub follows.
const FRAGMENT_FIXED: usize = 24;

/// The least fragment any end must receive (C706 §12.6.3.1).
const MIN_FRAGMENT: u16 = 1432;

/// The association group every bind is answered with: one pipe, one group.
const ASSOCIATION: u32 = 0x0001_2345;

/// `SHI1005_FLAGS_ENCRYPT_DATA`: every share of this server is sealed.
const ENCRYPT_DATA: u32 = 0x0000_8000;

/// The messages one pipe may hold unread: a whole listing's fragments.
const MAX_WAITING: usize = 256;

/// What `IPC$` itself says it is.
const IPC_REMARK: &str = "IPC Service";

/// An open `srvsvc` pipe.
#[derive(Debug)]
pub(super) struct PipeState {
    /// The largest fragment the client receives, once it has bound.
    max_frag: usize,
    /// The messages written to the client and not yet read.
    waiting: VecDeque<Vec<u8>>,
    /// What a short read left of the message it began.
    rest: Vec<u8>,
}

impl PipeState {
    /// The pipe a create on `IPC$` opens, or none for a name it does not
    /// serve.
    pub(super) fn open(name: &str) -> Option<Self> {
        same_share(name, PIPE).then(|| Self {
            max_frag: MAX_FRAGMENT,
            waiting: VecDeque::new(),
            rest: Vec::new(),
        })
    }

    /// Act on one PDU the client wrote, queueing what the server answers.
    ///
    /// # Errors
    ///
    /// [`NtStatus::INVALID_PARAMETER`] for bytes that are no PDU a client
    /// sends, [`NtStatus::INSUFFICIENT_RESOURCES`] past the unread bound.
    pub(super) fn write(&mut self, shares: &[ShareListing], pdu: &[u8]) -> Result<(), NtStatus> {
        let pdu = Pdu::decode(pdu).map_err(|_| NtStatus::INVALID_PARAMETER)?;
        let mut enc = Encoder::new();
        match pdu {
            Pdu::Bind(bind) => self.answer_bind(&bind, &mut enc),
            Pdu::Request(request) if request.first && request.last => {
                let stub = match request.opnum {
                    SHARE_ENUM => share_enum(shares, request.stub),
                    SHARE_GET_INFO => share_info(shares, request.stub),
                    _ => None,
                };
                let Some(stub) = stub else {
                    Pdu::Fault {
                        call_id: request.call_id,
                        status: OPERATION_RANGE,
                    }
                    .encode(&mut enc);
                    return self.queue(enc);
                };
                let stub = stub.map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
                let per_fragment = self.max_frag.saturating_sub(FRAGMENT_FIXED).max(1);
                let chunks = stub.len().div_ceil(per_fragment).max(1);
                if self.waiting.len() + chunks > MAX_WAITING {
                    return Err(NtStatus::INSUFFICIENT_RESOURCES);
                }
                for index in 0..chunks {
                    let start = index * per_fragment;
                    let end = (start + per_fragment).min(stub.len());
                    let mut fragment = Encoder::new();
                    Pdu::Response(ResponseFragment {
                        call_id: request.call_id,
                        first: index == 0,
                        last: index + 1 == chunks,
                        context: request.context,
                        stub: &stub[start..end],
                    })
                    .encode(&mut fragment);
                    self.queue(fragment)?;
                }
                return Ok(());
            }
            Pdu::Request(request) => Pdu::Fault {
                call_id: request.call_id,
                status: OPERATION_RANGE,
            }
            .encode(&mut enc),
            _ => return Err(NtStatus::INVALID_PARAMETER),
        }
        self.queue(enc)
    }

    /// The next `length` bytes of the message being read, and whether it
    /// goes on.
    ///
    /// # Errors
    ///
    /// [`NtStatus::PIPE_EMPTY`] when nothing waits to be read.
    pub(super) fn read(&mut self, length: usize) -> Result<(NtStatus, Vec<u8>), NtStatus> {
        if self.rest.is_empty() {
            self.rest = self.waiting.pop_front().ok_or(NtStatus::PIPE_EMPTY)?;
        }
        let taken = length.min(self.rest.len());
        let data: Vec<u8> = self.rest.drain(..taken).collect();
        let status = if self.rest.is_empty() {
            NtStatus::SUCCESS
        } else {
            NtStatus::BUFFER_OVERFLOW
        };
        Ok((status, data))
    }

    fn queue(&mut self, enc: Encoder) -> Result<(), NtStatus> {
        let message = enc.finish().map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
        if self.waiting.len() >= MAX_WAITING {
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        }
        self.waiting
            .try_reserve(1)
            .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
        self.waiting.push_back(message);
        Ok(())
    }

    fn answer_bind(&mut self, bind: &Bind, enc: &mut Encoder) {
        if bind.abstract_syntax != SRVSVC
            || bind.transfer_syntax != NDR
            || bind.max_recv_frag < MIN_FRAGMENT
        {
            Pdu::BindNak {
                call_id: bind.call_id,
                reason: VERSION_NOT_SUPPORTED,
            }
            .encode(enc);
            return;
        }
        self.max_frag = MAX_FRAGMENT.min(usize::from(bind.max_recv_frag));
        let frag = u16::try_from(self.max_frag).unwrap_or(u16::MAX);
        Pdu::BindAck(BindAck {
            call_id: bind.call_id,
            max_xmit_frag: frag,
            max_recv_frag: frag,
            assoc_group: ASSOCIATION,
            secondary_address: b"\\PIPE\\srvsvc\0",
            result: ACCEPTANCE,
            reason: 0,
            transfer_syntax: NDR,
        })
        .encode(enc);
    }
}

/// Every share the session may reach, and `IPC$`, as a listing names them.
fn records(shares: &[ShareListing]) -> impl Iterator<Item = ShareRecord<'_>> {
    shares
        .iter()
        .map(|share| ShareRecord {
            name: &share.name,
            share_type: ShareKind::Disk.code(),
            remark: &share.remark,
        })
        .chain(core::iter::once(ShareRecord {
            name: "IPC$",
            share_type: ShareKind::Ipc.code() | SPECIAL,
            remark: IPC_REMARK,
        }))
}

/// A `NetrShareEnum` answer's stub, or `None` for a request out of shape.
fn share_enum(shares: &[ShareListing], stub: &[u8]) -> Option<Result<Vec<u8>, SmbError>> {
    read_share_enum_request(stub).ok()?;
    let listed: Vec<ShareRecord<'_>> = records(shares).collect();
    let mut enc = Encoder::new();
    write_share_enum(&mut enc, &listed, 0);
    Some(enc.finish())
}

/// A `NetrShareGetInfo` answer's stub, or `None` for a request out of shape.
fn share_info(shares: &[ShareListing], stub: &[u8]) -> Option<Result<Vec<u8>, SmbError>> {
    let (name, level) = read_share_info_request(stub).ok()?;
    let record = records(shares).find(|record| same_share(record.name, &name));
    let flags = record
        .filter(|record| record.share_type == ShareKind::Disk.code())
        .map_or(0, |_| ENCRYPT_DATA);
    let info = match (record, level) {
        (None, _) => Err(NET_NAME_NOT_FOUND),
        (Some(record), 0) => Ok(ShareInfo::Name(record.name)),
        (Some(record), 1) => Ok(ShareInfo::Summary(record)),
        (Some(record), 501) => Ok(ShareInfo::Flagged(record, flags)),
        (Some(_), 1005) => Ok(ShareInfo::Flags(flags)),
        // A share's path and permissions are an administrator's to read.
        (Some(_), 2 | 502 | 503) => Err(ACCESS_DENIED),
        (Some(_), _) => Err(INVALID_LEVEL),
    };
    let mut enc = Encoder::new();
    write_share_info(&mut enc, level, info.as_ref().map_err(|&status| status));
    Some(enc.finish())
}
