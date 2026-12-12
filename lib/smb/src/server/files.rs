//! The file commands: each decoded and checked against the open and the tree
//! it names, turned into a [`FileOp`] for the program serving the session's
//! files, and that program's answer encoded as the response.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use super::info::{self, OpenView};
use super::op::{
    At, Change, Chunk, FileAnswer, FileOp, FileResult, Handle, LeaseAsk, LeaseGrant, List,
    ListClass, LockRange, Metadata, Noticed, Open, OpenOptions, Shape,
};
use super::pipe::PipeState;
use super::{
    behind_header, echo_body, error_body, Chain, Environment, OpenFile, Request, Server, Step,
    TreeAccess, Wait,
};
use crate::file::create::{
    Access, CreateAction, CreateOptions, CreateRequest, CreateResponse, Disposition, Extras,
    MaximalAccess, OplockLevel, ShareAccess,
};
use crate::file::dir::{ListingFlags, QueryDirectoryRequest, QueryDirectoryResponse};
use crate::file::info::{
    BasicUpdate, DispositionInfo, EndOfFileInfo, InfoType, QueryInfoRequest, QueryInfoResponse,
    RenameInfo, SetInfoRequest, SetInfoResponse,
};
use crate::file::io::{
    CloseRequest, CloseResponse, ClosedAttributes, FlushRequest, ReadRequest, ReadResponse,
    WriteRequest, WriteResponse,
};
use crate::file::lease::{Lease, LeaseAck, LeaseKey, LeaseState, LeaseVersion};
use crate::file::lock::{LockFlags, LockRequest};
use crate::file::name::SharePath;
use crate::file::notify::{write_changes, ChangeNotifyRequest, ChangeNotifyResponse, MAX_CHANGES};
use crate::file::pattern::is_pattern;
use crate::file::{credit_charge, FileAttributes, FileId, FileTimes, NO_FILE};
use crate::header::{structure, Address, Command, Flags, Header, HEADER_LEN};
use crate::ioctl::{IoctlRequest, IoctlResponse, IS_FSCTL};
use crate::negotiate::{
    validate_negotiate_input, validate_negotiate_output, FSCTL_VALIDATE_NEGOTIATE_INFO,
};
use crate::rpc::FSCTL_PIPE_TRANSCEIVE;
use crate::simple::ErrorResponse;
use crate::status::NtStatus;
use crate::wire::{time_of_filetime, Encoder, Reader};
use crate::SmbError;

/// The generic rights and the rights no client is given (MS-DTYP §2.4.3).
const GENERIC_ALL: u32 = 0x1000_0000;
const GENERIC_EXECUTE: u32 = 0x2000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const GENERIC_READ: u32 = 0x8000_0000;
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
const ACCESS_SYSTEM_SECURITY: u32 = 0x0100_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const WRITE_OWNER: u32 = 0x0008_0000;

/// What each generic right stands for: the generic file rights, and for
/// `GENERIC_ALL` everything a client is given.
const FILE_GENERIC_READ: u32 = 0x0012_0089;
const FILE_GENERIC_WRITE: u32 = 0x0012_0116;
const FILE_GENERIC_EXECUTE: u32 = 0x0012_00a0;
const FILE_ALL_GIVEN: u32 = 0x0013_01ff;

/// The rights that change an object, none of which a read-only tree grants.
const CHANGING: u32 = 0x0001_0156;

/// The most a read-only tree's open holds.
const READ_ONLY_RIGHTS: u32 = 0x0012_00a9;

/// `FILE_OPEN_BY_FILE_ID` and `FILE_RESERVE_OPFILTER`, which this server does
/// not serve.
const OPEN_BY_FILE_ID: u32 = 0x0000_2000;
const RESERVE_OPFILTER: u32 = 0x0010_0000;

/// The create options `FileModeInformation` reports and a set may change.
const MODE_BITS: u32 = 0x0000_103e;

/// The attributes a create or a set may give an object.
const SETTABLE_ATTRIBUTES: u32 = 0x0000_31a7;

/// The FSCTLs this server answers.
const FSCTL_QUERY_NETWORK_INTERFACE_INFO: u32 = 0x0014_01fc;
const FSCTL_DFS_GET_REFERRALS: u32 = 0x0006_0194;
const FSCTL_DFS_GET_REFERRALS_EX: u32 = 0x0006_01b0;
const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00a8;
const FSCTL_SET_SPARSE: u32 = 0x0009_00c4;
const FSCTL_SET_ZERO_DATA: u32 = 0x0009_80c8;
const FSCTL_QUERY_ALLOCATED_RANGES: u32 = 0x0009_40cf;
pub(super) const FSCTL_SRV_REQUEST_RESUME_KEY: u32 = 0x0014_0078;
const FSCTL_SRV_COPYCHUNK: u32 = 0x0014_40f2;
pub(super) const FSCTL_SRV_COPYCHUNK_WRITE: u32 = 0x0014_80f2;

/// A server-side copy's bounds, answered to a copy past them.
const COPY_CHUNKS_MAX: u32 = 256;
const COPY_CHUNK_BYTES_MAX: u32 = 1 << 20;
const COPY_TOTAL_MAX: u32 = 16 << 20;

/// A resume key's length, and the response that carries it.
const RESUME_KEY_LEN: usize = 24;
const RESUME_KEY_RESPONSE_LEN: usize = 32;

/// The most output a query may ask the server to make.
const MAX_QUERY_OUTPUT: usize = 64 << 10;

/// `FileDispositionInformationEx`'s delete flag.
const DISPOSITION_DELETE: u32 = 0x0000_0001;

/// The furthest a byte of a file may lie: a file offset is a signed 64-bit
/// quantity, so a range ending past this is no range a file has.
const MAX_OFFSET: u64 = i64::MAX as u64;

/// Whether `length` bytes from `offset` lie within any file's reach.
const fn within_files(offset: u64, length: u64) -> bool {
    match offset.checked_add(length) {
        Some(end) => end <= MAX_OFFSET,
        None => false,
    }
}

/// `size` as a length a file may be set to.
fn file_size(size: u64) -> Result<u64, NtStatus> {
    if within_files(0, size) {
        Ok(size)
    } else {
        Err(NtStatus::INVALID_PARAMETER)
    }
}

/// A file command waiting on its answer, and what encoding the answer needs.
#[derive(Debug)]
pub(super) enum Call {
    Create(Box<Creating>),
    Close {
        post_query: bool,
    },
    Read {
        minimum: u32,
    },
    Write,
    Flush,
    List {
        class: ListClass,
        limit: usize,
    },
    Stat {
        handle: Handle,
        class: u8,
        limit: usize,
    },
    Volume {
        class: u8,
        limit: usize,
    },
    Security {
        additional: u32,
        limit: usize,
    },
    Set {
        handle: Handle,
        renamed: Option<SharePath>,
    },
    Lock,
    Fsctl {
        ctl_code: u32,
        file_id: FileId,
        max_output: usize,
    },
    LeaseAck {
        key: LeaseKey,
    },
    Notify {
        length: u32,
    },
}

/// An open being made.
#[derive(Debug)]
pub(super) struct Creating {
    handle: Handle,
    tree: u32,
    path: SharePath,
    mode: u32,
    read_only: bool,
    /// A read-only tree's open-or-create, asked as an open: a missing object
    /// is the creation refused.
    creation_refused: bool,
    /// The lease asked for, answered in the version it was asked in.
    lease: Option<LeaseAsk>,
}

/// What a create on a read-only tree may be asked as: never one that makes
/// anything, so the program serving the files is never asked to on its
/// account's word alone.
const fn read_only_disposition(disposition: Disposition) -> Disposition {
    match disposition {
        Disposition::OpenIf => Disposition::Open,
        other => other,
    }
}

/// A response's body for `status` with nothing more to say.
fn refused(status: NtStatus) -> Result<Step, SmbError> {
    Ok(Step::Respond(status, error_body()?))
}

/// An error response carrying a size the client must ask with:
/// `STATUS_BUFFER_TOO_SMALL`'s answer.
fn too_small(required: usize) -> Result<Step, SmbError> {
    let required = u32::try_from(required).map_err(|_| SmbError::TooLarge)?;
    let body = behind_header(|enc| {
        ErrorResponse {
            context_count: 0,
            data: required.to_le_bytes().to_vec(),
        }
        .encode(enc);
    })?;
    Ok(Step::Respond(NtStatus::BUFFER_TOO_SMALL, body))
}

/// The status a request's decode failure is answered with.
fn malformed(err: SmbError) -> Result<Step, SmbError> {
    match err {
        SmbError::Name => refused(NtStatus::OBJECT_NAME_INVALID),
        SmbError::OutOfMemory => refused(NtStatus::INSUFFICIENT_RESOURCES),
        _ => refused(NtStatus::INVALID_PARAMETER),
    }
}

/// The rights a create asks for, generic rights mapped, and how the open is
/// made: or the status refusing it, for options this server does not serve,
/// rights no client is given, or a change asked of a read-only tree.
fn open_rights(request: &CreateRequest, read_only: bool) -> Result<(u32, OpenOptions), NtStatus> {
    let options = request.options;
    if options.contains(CreateOptions::DIRECTORY_FILE)
        && options.contains(CreateOptions::NON_DIRECTORY_FILE)
    {
        return Err(NtStatus::INVALID_PARAMETER);
    }
    if options.bits() & (OPEN_BY_FILE_ID | RESERVE_OPFILTER) != 0 {
        return Err(NtStatus::NOT_SUPPORTED);
    }
    let asked = request.access.bits();
    if asked & (ACCESS_SYSTEM_SECURITY | WRITE_DAC | WRITE_OWNER) != 0 {
        return Err(NtStatus::ACCESS_DENIED);
    }
    let rights = mapped(asked);
    let maximum_allowed = asked & MAXIMUM_ALLOWED != 0;
    let delete_on_close = options.contains(CreateOptions::DELETE_ON_CLOSE);
    if delete_on_close && rights & Access::DELETE.bits() == 0 && !maximum_allowed {
        return Err(NtStatus::ACCESS_DENIED);
    }
    let replaces = !matches!(request.disposition, Disposition::Open | Disposition::OpenIf);
    if read_only && (rights & CHANGING != 0 || replaces || delete_on_close) {
        return Err(NtStatus::ACCESS_DENIED);
    }
    let mut flags = OpenOptions::NONE;
    for (holds, flag) in [
        (maximum_allowed, OpenOptions::MAXIMUM_ALLOWED),
        (delete_on_close, OpenOptions::DELETE_ON_CLOSE),
        (
            options.contains(CreateOptions::WRITE_THROUGH),
            OpenOptions::WRITE_THROUGH,
        ),
        (request.maximal_access, OpenOptions::MAXIMAL_ACCESS),
        (request.disk_id, OpenOptions::DISK_ID),
    ] {
        if holds {
            flags = flags.with(flag);
        }
    }
    Ok((rights, flags))
}

/// The `FileId` an open of `handle` is named by.
fn file_id(handle: Handle) -> FileId {
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&handle.to_le_bytes());
    id[8..].copy_from_slice(&handle.to_le_bytes());
    id
}

/// `access` with each generic right mapped to the rights it stands for.
const fn mapped(access: u32) -> u32 {
    let mut rights = access & 0x0013_01ff;
    if access & GENERIC_READ != 0 {
        rights |= FILE_GENERIC_READ;
    }
    if access & GENERIC_WRITE != 0 {
        rights |= FILE_GENERIC_WRITE;
    }
    if access & GENERIC_EXECUTE != 0 {
        rights |= FILE_GENERIC_EXECUTE;
    }
    if access & GENERIC_ALL != 0 {
        rights |= FILE_ALL_GIVEN;
    }
    rights
}

impl Server {
    pub(super) fn file_request(
        &mut self,
        chain: &Chain,
        header: &Header,
        message: &[u8],
        env: &mut dyn Environment,
    ) -> Result<Step, SmbError> {
        let Address::Sync { tree_id } = header.address else {
            return refused(NtStatus::INVALID_PARAMETER);
        };
        let session = header.session_id;
        let Some(ready) = self.ready(session) else {
            return refused(NtStatus::USER_SESSION_DELETED);
        };
        let Some(tree) = ready.trees.iter().find(|tree| tree.id == tree_id) else {
            return refused(NtStatus::NETWORK_NAME_DELETED);
        };
        if tree.revoked {
            return refused(NtStatus::NETWORK_NAME_DELETED);
        }
        let access = tree.access;
        match header.command {
            Command::Create => self.create(header, message, tree_id, access),
            Command::Close => self.close_file(chain, header, message),
            Command::Read => self.read(chain, header, message),
            Command::Write => self.write(chain, header, message),
            Command::Flush => self.flush(chain, header, message),
            Command::QueryDirectory => self.list(chain, header, message),
            Command::QueryInfo => self.query_info(chain, header, message),
            Command::SetInfo => self.set_info(chain, header, message),
            Command::Lock => self.lock(chain, header, message),
            Command::Ioctl => self.ioctl(chain, header, message, env),
            Command::OplockBreak => lease_ack(header, message),
            Command::ChangeNotify => self.change_notify(chain, header, message),
            _ => refused(NtStatus::NOT_SUPPORTED),
        }
    }

    /// Watch a directory open, answered once it has changed: pending at once,
    /// so the compound goes on.
    fn change_notify(
        &mut self,
        chain: &Chain,
        header: &Header,
        message: &[u8],
    ) -> Result<Step, SmbError> {
        let request = match ChangeNotifyRequest::decode(message) {
            Ok(request) => request,
            Err(err) => return malformed(err),
        };
        let Some(handle) = self.resolve(chain, header, request.file_id) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let Some(open) = self.open(header, handle) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        if !open.directory {
            return refused(NtStatus::INVALID_PARAMETER);
        }
        if !open.granted.contains(Access::READ_DATA) {
            return refused(NtStatus::ACCESS_DENIED);
        }
        let room = MAX_CHANGES.min(self.config.max_io as usize);
        if request.output_length as usize > room {
            return refused(NtStatus::INVALID_PARAMETER);
        }
        let Address::Sync { tree_id } = header.address else {
            return refused(NtStatus::INVALID_PARAMETER);
        };
        Ok(Step::AskAsync(
            Request::File {
                token: 0,
                session: header.session_id,
                tree: tree_id,
                op: FileOp::Notify {
                    handle,
                    filter: request.filter,
                    tree: request.watch_tree,
                    length: request.output_length,
                },
            },
            Wait::File(Call::Notify {
                length: request.output_length,
            }),
        ))
    }

    /// The open a request names: its own `FileId`, or for a related request
    /// naming none the one its compound's create made. The open must lie on
    /// the request's tree.
    fn resolve(&self, chain: &Chain, header: &Header, named: FileId) -> Option<Handle> {
        let named = if named == NO_FILE && header.flags.contains(Flags::RELATED_OPERATIONS) {
            chain.context.file?
        } else {
            named
        };
        let Address::Sync { tree_id } = header.address else {
            return None;
        };
        let persistent = u64::from_le_bytes(named[..8].try_into().ok()?);
        let handle = u64::from_le_bytes(named[8..].try_into().ok()?);
        let open = self.ready(header.session_id)?.opens.get(&handle)?;
        (open.persistent == persistent && open.tree == tree_id).then_some(handle)
    }

    fn open_mut(&mut self, header: &Header, handle: Handle) -> Option<&mut OpenFile> {
        self.ready_mut(header.session_id)?.opens.get_mut(&handle)
    }

    fn open(&self, header: &Header, handle: Handle) -> Option<&OpenFile> {
        self.ready(header.session_id)?.opens.get(&handle)
    }

    /// Ask the session's file program for `op`, the compound waiting.
    fn ask_file(header: &Header, op: FileOp, call: Call) -> Step {
        let Address::Sync { tree_id } = header.address else {
            return Step::Nothing;
        };
        Step::Ask(
            Request::File {
                token: 0,
                session: header.session_id,
                tree: tree_id,
                op,
            },
            Wait::File(call),
        )
    }

    fn create(
        &mut self,
        header: &Header,
        message: &[u8],
        tree: u32,
        access: Option<TreeAccess>,
    ) -> Result<Step, SmbError> {
        let request = match CreateRequest::decode(message) {
            Ok(request) => request,
            Err(err) => return malformed(err),
        };
        let Some(access) = access else {
            return self.create_pipe(header, &request, tree);
        };
        let Ok(extras) = Extras::decode(message) else {
            return refused(NtStatus::INVALID_PARAMETER);
        };
        // No snapshot is served, and nothing was made durable to reconnect.
        if extras.snapshot
            || matches!(
                request.durable,
                Some(crate::file::create::Durable::Reconnect { .. })
            )
        {
            return refused(NtStatus::OBJECT_NAME_NOT_FOUND);
        }
        let options = request.options;
        let read_only = access == TreeAccess::ReadOnly;
        let (rights, flags) = match open_rights(&request, read_only) {
            Ok(checked) => checked,
            Err(status) => return refused(status),
        };
        let limit = self.config.limits.opens;
        let Some(ready) = self.ready(header.session_id) else {
            return refused(NtStatus::USER_SESSION_DELETED);
        };
        if ready.opens.len() >= limit {
            return refused(NtStatus::TOO_MANY_OPENED_FILES);
        }
        self.next_handle += 1;
        let handle = self.next_handle;
        let shape = if options.contains(CreateOptions::DIRECTORY_FILE) {
            Shape::Directory
        } else if options.contains(CreateOptions::NON_DIRECTORY_FILE) {
            Shape::File
        } else {
            Shape::Any
        };
        let disposition = if read_only {
            read_only_disposition(request.disposition)
        } else {
            request.disposition
        };
        let lease = request.lease.map(|asked| LeaseAsk {
            key: asked.key,
            state: LeaseState::from_bits(asked.state.bits() & LeaseState::ALL.bits()),
            parent: asked.parent,
            epoch: asked.epoch,
            version: asked.version,
        });
        let open = Open {
            handle,
            path: request.path.clone(),
            disposition,
            shape,
            access: Access::from_bits(rights),
            share: ShareAccess::from_bits(request.share.bits() & 0x7),
            options: flags,
            attributes: FileAttributes::from_bits(request.attributes.bits() & SETTABLE_ATTRIBUTES),
            allocation: extras.allocation,
            lease,
        };
        let creating = Creating {
            handle,
            tree,
            path: request.path,
            mode: options.bits() & MODE_BITS,
            read_only,
            creation_refused: read_only && request.disposition == Disposition::OpenIf,
            lease,
        };
        Ok(Self::ask_file(
            header,
            FileOp::Open(open),
            Call::Create(Box::new(creating)),
        ))
    }

    fn create_pipe(
        &mut self,
        header: &Header,
        request: &CreateRequest,
        tree: u32,
    ) -> Result<Step, SmbError> {
        let Some(pipe) = PipeState::open(request.path.as_str()) else {
            return refused(NtStatus::OBJECT_NAME_NOT_FOUND);
        };
        let limit = self.config.limits.opens;
        self.next_handle += 1;
        let handle = self.next_handle;
        let Some(ready) = self.ready_mut(header.session_id) else {
            return refused(NtStatus::USER_SESSION_DELETED);
        };
        if ready.opens.len() >= limit {
            return refused(NtStatus::TOO_MANY_OPENED_FILES);
        }
        let open = OpenFile {
            tree,
            persistent: handle,
            path: request.path.clone(),
            granted: Access::from_bits(FILE_GENERIC_READ | FILE_GENERIC_WRITE),
            directory: false,
            mode: 0,
            position: 0,
            resume_key: None,
            pipe: Some(pipe),
        };
        ready
            .opens
            .try_insert(handle, open)
            .map_err(|_| SmbError::OutOfMemory)?;
        let epoch = time_of_filetime(0)?;
        let response = CreateResponse {
            oplock: OplockLevel::None,
            reparse_point: false,
            action: CreateAction::Opened,
            times: FileTimes {
                created: epoch,
                accessed: epoch,
                written: epoch,
                changed: epoch,
            },
            allocation_size: 0,
            end_of_file: 0,
            attributes: FileAttributes::NORMAL,
            file_id: file_id(handle),
            lease: None,
            durable_timeout_ms: None,
            maximal_access: None,
            disk_id: None,
        };
        let body = behind_header(|enc| response.encode(enc))?;
        Ok(Step::Created(NtStatus::SUCCESS, body, file_id(handle)))
    }

    fn close_file(
        &mut self,
        chain: &Chain,
        header: &Header,
        message: &[u8],
    ) -> Result<Step, SmbError> {
        let request = match CloseRequest::decode(message) {
            Ok(request) => request,
            Err(err) => return malformed(err),
        };
        let Some(handle) = self.resolve(chain, header, request.file_id) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let Some(open) = self
            .ready_mut(header.session_id)
            .and_then(|ready| ready.opens.remove(&handle))
        else {
            return refused(NtStatus::FILE_CLOSED);
        };
        if open.pipe.is_some() {
            let body = behind_header(|enc| CloseResponse { attributes: None }.encode(enc))?;
            return Ok(Step::Respond(NtStatus::SUCCESS, body));
        }
        Ok(Self::ask_file(
            header,
            FileOp::Close {
                handle,
                metadata: request.post_query,
            },
            Call::Close {
                post_query: request.post_query,
            },
        ))
    }

    fn read(&mut self, chain: &Chain, header: &Header, message: &[u8]) -> Result<Step, SmbError> {
        let request = match ReadRequest::decode(message) {
            Ok(request) => request,
            Err(err) => return malformed(err),
        };
        let Some(handle) = self.resolve(chain, header, request.file_id) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let length = request.length as usize;
        if length > self.config.max_io as usize
            || header.credit_charge < credit_charge(length)
            || !within_files(request.offset, u64::from(request.length))
        {
            return refused(NtStatus::INVALID_PARAMETER);
        }
        let Some(open) = self.open_mut(header, handle) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        if let Some(pipe) = &mut open.pipe {
            return match pipe.read(length) {
                Ok((status, data)) => {
                    let body = behind_header(|enc| ReadResponse { data: &data }.encode(enc))?;
                    Ok(Step::Respond(status, body))
                }
                Err(status) => refused(status),
            };
        }
        if open.directory {
            return refused(NtStatus::INVALID_DEVICE_REQUEST);
        }
        if !open
            .granted
            .intersects(Access::READ_DATA.with(Access::EXECUTE))
        {
            return refused(NtStatus::ACCESS_DENIED);
        }
        Ok(Self::ask_file(
            header,
            FileOp::Read {
                handle,
                offset: request.offset,
                length: request.length,
            },
            Call::Read {
                minimum: request.minimum,
            },
        ))
    }

    fn write(&mut self, chain: &Chain, header: &Header, message: &[u8]) -> Result<Step, SmbError> {
        let request = match WriteRequest::decode(message) {
            Ok(request) => request,
            Err(err) => return malformed(err),
        };
        let Some(handle) = self.resolve(chain, header, request.file_id) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let length = request.data.len();
        if length > self.config.max_io as usize || header.credit_charge < credit_charge(length) {
            return refused(NtStatus::INVALID_PARAMETER);
        }
        let Some(ready) = self.ready_mut(header.session_id) else {
            return refused(NtStatus::USER_SESSION_DELETED);
        };
        let shares = &ready.shares;
        let Some(open) = ready.opens.get_mut(&handle) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        if let Some(pipe) = &mut open.pipe {
            if let Err(status) = pipe.write(shares, request.data) {
                return refused(status);
            }
            let count = u32::try_from(length).map_err(|_| SmbError::TooLarge)?;
            let body = behind_header(|enc| WriteResponse { count }.encode(enc))?;
            return Ok(Step::Respond(NtStatus::SUCCESS, body));
        }
        if open.directory {
            return refused(NtStatus::INVALID_DEVICE_REQUEST);
        }
        let at = if open.granted.contains(Access::WRITE_DATA) {
            if request.offset == u64::MAX && open.granted.contains(Access::APPEND_DATA) {
                At::End
            } else {
                At::Offset(request.offset)
            }
        } else if open.granted.contains(Access::APPEND_DATA) && request.offset == u64::MAX {
            At::End
        } else {
            return refused(NtStatus::ACCESS_DENIED);
        };
        if let At::Offset(offset) = at {
            if !within_files(offset, length as u64) {
                return refused(NtStatus::INVALID_PARAMETER);
            }
        }
        let mut data = Vec::new();
        data.try_reserve_exact(length)
            .map_err(|_| SmbError::OutOfMemory)?;
        data.extend_from_slice(request.data);
        Ok(Self::ask_file(
            header,
            FileOp::Write { handle, at, data },
            Call::Write,
        ))
    }

    fn flush(&mut self, chain: &Chain, header: &Header, message: &[u8]) -> Result<Step, SmbError> {
        let request = match FlushRequest::decode(message) {
            Ok(request) => request,
            Err(err) => return malformed(err),
        };
        let Some(handle) = self.resolve(chain, header, request.file_id) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let Some(open) = self.open(header, handle) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        if open.pipe.is_some() {
            return Ok(Step::Respond(NtStatus::SUCCESS, echo_body()?));
        }
        if !open
            .granted
            .intersects(Access::WRITE_DATA.with(Access::APPEND_DATA))
        {
            return refused(NtStatus::ACCESS_DENIED);
        }
        Ok(Self::ask_file(
            header,
            FileOp::Flush { handle },
            Call::Flush,
        ))
    }

    fn list(&mut self, chain: &Chain, header: &Header, message: &[u8]) -> Result<Step, SmbError> {
        let request = match QueryDirectoryRequest::decode(message) {
            Ok(request) => request,
            Err(err) => return malformed(err),
        };
        let Some(handle) = self.resolve(chain, header, request.file_id) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let Some(open) = self.open(header, handle) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        if open.pipe.is_some() || !open.directory {
            return refused(NtStatus::INVALID_PARAMETER);
        }
        if !open.granted.contains(Access::READ_DATA) {
            return refused(NtStatus::ACCESS_DENIED);
        }
        let Some(class) = ListClass::from_code(request.class) else {
            return refused(NtStatus::INVALID_INFO_CLASS);
        };
        let limit = request.output_length as usize;
        if limit == 0
            || limit > self.config.max_io as usize
            || header.credit_charge < credit_charge(limit)
        {
            return refused(NtStatus::INVALID_PARAMETER);
        }
        let pattern = if request.pattern.is_empty() {
            String::from("*")
        } else {
            request.pattern
        };
        if !is_pattern(&pattern) {
            return refused(NtStatus::OBJECT_NAME_INVALID);
        }
        let flags = request.flags;
        let list = List {
            handle,
            pattern,
            restart: flags.intersects(ListingFlags::RESTART_SCANS.with(ListingFlags::REOPEN)),
            single: flags.contains(ListingFlags::RETURN_SINGLE_ENTRY),
            class,
            max_bytes: limit,
        };
        Ok(Self::ask_file(
            header,
            FileOp::List(list),
            Call::List { class, limit },
        ))
    }

    fn query_info(
        &mut self,
        chain: &Chain,
        header: &Header,
        message: &[u8],
    ) -> Result<Step, SmbError> {
        let request = match QueryInfoRequest::decode(message) {
            Ok(request) => request,
            Err(err) => return malformed(err),
        };
        let Some(handle) = self.resolve(chain, header, request.file_id) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let Some(open) = self.open(header, handle) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        if open.pipe.is_some() {
            return refused(NtStatus::NOT_SUPPORTED);
        }
        let limit = (request.output_length as usize).min(MAX_QUERY_OUTPUT);
        let (info_type, class) = request.class.codes();
        let read_attributes = open.granted.contains(Access::READ_ATTRIBUTES);
        match info_type {
            t if t == InfoType::File.code() => {
                if !info::file_needs_metadata(class) {
                    let view = OpenView {
                        granted: open.granted.bits(),
                        position: open.position,
                        mode: open.mode,
                        path: &open.path,
                    };
                    return answer_info(info::file_class(class, &view, None), limit);
                }
                if !read_attributes {
                    return refused(NtStatus::ACCESS_DENIED);
                }
                Ok(Self::ask_file(
                    header,
                    FileOp::Stat { handle },
                    Call::Stat {
                        handle,
                        class,
                        limit,
                    },
                ))
            }
            t if t == InfoType::FileSystem.code() => {
                if !matches!(class, 1 | 3 | 4 | 5 | 7 | 8 | 11) {
                    return refused(NtStatus::INVALID_INFO_CLASS);
                }
                Ok(Self::ask_file(
                    header,
                    FileOp::StatVolume { handle },
                    Call::Volume { class, limit },
                ))
            }
            t if t == InfoType::Security.code() => {
                if !open.granted.contains(Access::READ_CONTROL) {
                    return refused(NtStatus::ACCESS_DENIED);
                }
                Ok(Self::ask_file(
                    header,
                    FileOp::Stat { handle },
                    Call::Security {
                        additional: request.additional,
                        limit,
                    },
                ))
            }
            t if t == InfoType::Quota.code() => refused(NtStatus::NOT_SUPPORTED),
            _ => refused(NtStatus::INVALID_PARAMETER),
        }
    }

    fn set_info(
        &mut self,
        chain: &Chain,
        header: &Header,
        message: &[u8],
    ) -> Result<Step, SmbError> {
        let request = match SetInfoRequest::decode(message) {
            Ok(request) => request,
            Err(err) => return malformed(err),
        };
        let Some(handle) = self.resolve(chain, header, request.file_id) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let Some(open) = self.open_mut(header, handle) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        if open.pipe.is_some() {
            return refused(NtStatus::NOT_SUPPORTED);
        }
        let (info_type, class) = request.class.codes();
        if info_type == InfoType::Quota.code() {
            return refused(NtStatus::NOT_SUPPORTED);
        }
        if info_type != InfoType::File.code() {
            return refused(NtStatus::ACCESS_DENIED);
        }
        let buffer = request.buffer.as_slice();
        match class {
            14 => {
                let Some(position) = le_u64(buffer) else {
                    return refused(NtStatus::INVALID_PARAMETER);
                };
                open.position = position;
                return Ok(Step::Respond(NtStatus::SUCCESS, set_body()?));
            }
            16 => {
                let Some(mode) = le_u32(buffer).filter(|mode| mode & !MODE_BITS == 0) else {
                    return refused(NtStatus::INVALID_PARAMETER);
                };
                open.mode = mode;
                return Ok(Step::Respond(NtStatus::SUCCESS, set_body()?));
            }
            _ => {}
        }
        let change = match change_of(class, buffer, open.granted) {
            Ok(change) => change,
            Err(status) => return refused(status),
        };
        let renamed = match &change {
            Change::Rename { to, .. } => Some(to.clone()),
            _ => None,
        };
        Ok(Self::ask_file(
            header,
            FileOp::Set { handle, change },
            Call::Set { handle, renamed },
        ))
    }

    fn lock(&mut self, chain: &Chain, header: &Header, message: &[u8]) -> Result<Step, SmbError> {
        let request = match LockRequest::decode(message) {
            Ok(request) => request,
            Err(err) => return malformed(err),
        };
        let Some(handle) = self.resolve(chain, header, request.file_id) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let Some(open) = self.open(header, handle) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        if open.pipe.is_some() || open.directory {
            return refused(NtStatus::INVALID_PARAMETER);
        }
        if !open
            .granted
            .intersects(Access::READ_DATA.with(Access::WRITE_DATA))
        {
            return refused(NtStatus::ACCESS_DENIED);
        }
        let unlocks = request
            .elements
            .iter()
            .all(|element| element.flags == LockFlags::UNLOCK);
        if unlocks {
            let ranges = request
                .elements
                .iter()
                .map(|element| (element.offset, element.length))
                .collect();
            return Ok(Self::ask_file(
                header,
                FileOp::Unlock { handle, ranges },
                Call::Lock,
            ));
        }
        let mut ranges = Vec::new();
        ranges
            .try_reserve_exact(request.elements.len())
            .map_err(|_| SmbError::OutOfMemory)?;
        let mut wait = false;
        for element in &request.elements {
            let flags = element.flags.without(LockFlags::FAIL_IMMEDIATELY);
            let exclusive = match flags {
                f if f == LockFlags::SHARED => false,
                f if f == LockFlags::EXCLUSIVE => true,
                _ => return refused(NtStatus::INVALID_PARAMETER),
            };
            if element.length > 0 && element.offset.checked_add(element.length - 1).is_none() {
                return refused(NtStatus::INVALID_LOCK_RANGE);
            }
            wait |= !element.flags.contains(LockFlags::FAIL_IMMEDIATELY);
            ranges.push(LockRange {
                offset: element.offset,
                length: element.length,
                exclusive,
            });
        }
        // Only a lone lock may wait: a batch is taken whole or not at all.
        if wait && ranges.len() > 1 {
            return refused(NtStatus::INVALID_PARAMETER);
        }
        let op = FileOp::Lock {
            handle,
            ranges,
            wait,
        };
        let Step::Ask(request, call) = Self::ask_file(header, op, Call::Lock) else {
            return refused(NtStatus::INVALID_PARAMETER);
        };
        Ok(if wait {
            Step::AskAsync(request, call)
        } else {
            Step::Ask(request, call)
        })
    }

    fn ioctl(
        &mut self,
        chain: &Chain,
        header: &Header,
        message: &[u8],
        env: &mut dyn Environment,
    ) -> Result<Step, SmbError> {
        let request = match IoctlRequest::decode(message) {
            Ok(request) => request,
            Err(err) => return malformed(err),
        };
        if request.flags & IS_FSCTL == 0 {
            return refused(NtStatus::NOT_SUPPORTED);
        }
        let max_output = request.max_output_response as usize;
        let carried = request.input.len().max(max_output);
        if max_output > self.config.max_io as usize || header.credit_charge < credit_charge(carried)
        {
            return refused(NtStatus::INVALID_PARAMETER);
        }
        let ctl_code = request.ctl_code;
        match ctl_code {
            FSCTL_VALIDATE_NEGOTIATE_INFO => return self.validate_negotiate(&request),
            FSCTL_QUERY_NETWORK_INTERFACE_INFO => return refused(NtStatus::NOT_SUPPORTED),
            FSCTL_DFS_GET_REFERRALS | FSCTL_DFS_GET_REFERRALS_EX => {
                return refused(NtStatus::FS_DRIVER_REQUIRED);
            }
            _ => {}
        }
        let Some(handle) = self.resolve(chain, header, request.file_id) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let Some(ready) = self.ready_mut(header.session_id) else {
            return refused(NtStatus::USER_SESSION_DELETED);
        };
        let shares = &ready.shares;
        let Some(open) = ready.opens.get_mut(&handle) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let file_id = file_id(handle);
        if let Some(pipe) = &mut open.pipe {
            if ctl_code != FSCTL_PIPE_TRANSCEIVE {
                return refused(NtStatus::INVALID_DEVICE_REQUEST);
            }
            if let Err(status) = pipe.write(shares, &request.input) {
                return refused(status);
            }
            return match pipe.read(max_output) {
                Ok((status, output)) => fsctl_output(status, ctl_code, file_id, output),
                Err(status) => refused(status),
            };
        }
        self.file_fsctl(header, handle, &request, env)
    }

    /// An FSCTL on a file or directory open.
    fn file_fsctl(
        &mut self,
        header: &Header,
        handle: Handle,
        request: &IoctlRequest,
        env: &mut dyn Environment,
    ) -> Result<Step, SmbError> {
        let ctl_code = request.ctl_code;
        let max_output = request.max_output_response as usize;
        let file_id = file_id(handle);
        let Some(open) = self.open_mut(header, handle) else {
            return refused(NtStatus::FILE_CLOSED);
        };
        let granted = open.granted;
        let fsctl = |op: FileOp| {
            Self::ask_file(
                header,
                op,
                Call::Fsctl {
                    ctl_code,
                    file_id,
                    max_output,
                },
            )
        };
        let input = &request.input;
        match ctl_code {
            FSCTL_GET_REPARSE_POINT => refused(NtStatus::NOT_A_REPARSE_POINT),
            FSCTL_SET_SPARSE => {
                if !granted.intersects(
                    Access::WRITE_DATA
                        .with(Access::APPEND_DATA)
                        .with(Access::WRITE_ATTRIBUTES),
                ) {
                    return refused(NtStatus::ACCESS_DENIED);
                }
                let sparse = match input.as_slice() {
                    [] => true,
                    [flag] => *flag != 0,
                    _ => return refused(NtStatus::INVALID_PARAMETER),
                };
                Ok(fsctl(FileOp::SetSparse { handle, sparse }))
            }
            FSCTL_SET_ZERO_DATA => {
                if !granted.contains(Access::WRITE_DATA) {
                    return refused(NtStatus::ACCESS_DENIED);
                }
                let Some((offset, end)) = two_u64(input) else {
                    return refused(NtStatus::INVALID_PARAMETER);
                };
                if offset > end || end > MAX_OFFSET {
                    return refused(NtStatus::INVALID_PARAMETER);
                }
                Ok(fsctl(FileOp::Zero {
                    handle,
                    offset,
                    end,
                }))
            }
            FSCTL_QUERY_ALLOCATED_RANGES => {
                if !granted.contains(Access::READ_DATA) {
                    return refused(NtStatus::ACCESS_DENIED);
                }
                let Some((offset, length)) =
                    two_u64(input).filter(|&(offset, length)| within_files(offset, length))
                else {
                    return refused(NtStatus::INVALID_PARAMETER);
                };
                let max = max_output / 16;
                if max == 0 {
                    return refused(NtStatus::BUFFER_TOO_SMALL);
                }
                // One more than fits, to tell a whole answer from a cut one.
                Ok(fsctl(FileOp::Allocated {
                    handle,
                    offset,
                    length,
                    max: max + 1,
                }))
            }
            FSCTL_SRV_REQUEST_RESUME_KEY => {
                if max_output < RESUME_KEY_RESPONSE_LEN {
                    return refused(NtStatus::INVALID_PARAMETER);
                }
                let mut key = [0u8; RESUME_KEY_LEN];
                env.random(&mut key)?;
                open.resume_key = Some(key);
                let mut output = alloc::vec![0u8; RESUME_KEY_RESPONSE_LEN];
                output[..RESUME_KEY_LEN].copy_from_slice(&key);
                fsctl_output(NtStatus::SUCCESS, ctl_code, file_id, output)
            }
            FSCTL_SRV_COPYCHUNK | FSCTL_SRV_COPYCHUNK_WRITE => {
                let needs = if ctl_code == FSCTL_SRV_COPYCHUNK {
                    Access::WRITE_DATA.with(Access::READ_DATA)
                } else {
                    Access::WRITE_DATA
                };
                if !granted.contains(needs) {
                    return refused(NtStatus::ACCESS_DENIED);
                }
                self.copy_chunks(header, handle, file_id, input, max_output)
            }
            _ => refused(NtStatus::INVALID_DEVICE_REQUEST),
        }
    }

    fn validate_negotiate(&self, request: &IoctlRequest) -> Result<Step, SmbError> {
        let Some(negotiated) = &self.negotiated else {
            return Err(SmbError::Protocol);
        };
        // What the client says it offered must be what arrived: anything else
        // is a negotiation someone altered.
        if request.file_id != NO_FILE
            || request.input != validate_negotiate_input(&negotiated.request)?
        {
            return Err(SmbError::Integrity);
        }
        let output = validate_negotiate_output(&negotiated.response).to_vec();
        fsctl_output(NtStatus::SUCCESS, request.ctl_code, NO_FILE, output)
    }

    fn copy_chunks(
        &self,
        header: &Header,
        target: Handle,
        file_id: FileId,
        input: &[u8],
        max_output: usize,
    ) -> Result<Step, SmbError> {
        if max_output < 12 {
            return refused(NtStatus::INVALID_PARAMETER);
        }
        let mut r = Reader::new(input);
        let (Ok(key), Ok(count)) = (r.array::<RESUME_KEY_LEN>(), r.u32()) else {
            return refused(NtStatus::INVALID_PARAMETER);
        };
        let past_bounds = || -> Result<Step, SmbError> {
            let mut output = Vec::new();
            for bound in [COPY_CHUNKS_MAX, COPY_CHUNK_BYTES_MAX, COPY_TOTAL_MAX] {
                output.extend_from_slice(&bound.to_le_bytes());
            }
            fsctl_output(
                NtStatus::INVALID_PARAMETER,
                FSCTL_SRV_COPYCHUNK,
                file_id,
                output,
            )
        };
        if count == 0 || count > COPY_CHUNKS_MAX || r.skip(4).is_err() {
            return past_bounds();
        }
        let mut chunks = Vec::new();
        chunks
            .try_reserve_exact(count as usize)
            .map_err(|_| SmbError::OutOfMemory)?;
        let mut total: u64 = 0;
        for _ in 0..count {
            let (Ok(source), Ok(target_at), Ok(length), Ok(())) =
                (r.u64(), r.u64(), r.u32(), r.skip(4))
            else {
                return refused(NtStatus::INVALID_PARAMETER);
            };
            if length == 0 || length > COPY_CHUNK_BYTES_MAX {
                return past_bounds();
            }
            if !within_files(source, u64::from(length))
                || !within_files(target_at, u64::from(length))
            {
                return refused(NtStatus::INVALID_PARAMETER);
            }
            total += u64::from(length);
            chunks.push(Chunk {
                source,
                target: target_at,
                length,
            });
        }
        if total > u64::from(COPY_TOTAL_MAX) || r.remaining() != 0 {
            return past_bounds();
        }
        let Some(ready) = self.ready(header.session_id) else {
            return refused(NtStatus::USER_SESSION_DELETED);
        };
        let Some((&source, _)) = ready.opens.iter().find(|(_, open)| {
            open.resume_key == Some(key) && open.granted.contains(Access::READ_DATA)
        }) else {
            return refused(NtStatus::OBJECT_NAME_NOT_FOUND);
        };
        Ok(Self::ask_file(
            header,
            FileOp::Copy {
                source,
                target,
                chunks,
            },
            Call::Fsctl {
                ctl_code: FSCTL_SRV_COPYCHUNK,
                file_id,
                max_output,
            },
        ))
    }

    /// A file command answered.
    pub(super) fn file_answered(
        &mut self,
        header: &Header,
        call: Call,
        result: FileResult,
    ) -> Result<Step, SmbError> {
        let answer = match result {
            Ok(answer) => answer,
            // A read-only tree's create that would have made the object is
            // refused as the change it is.
            Err(NtStatus::OBJECT_NAME_NOT_FOUND) if matches!(&call, Call::Create(creating) if creating.creation_refused) =>
            {
                return refused(NtStatus::ACCESS_DENIED);
            }
            // More changed than can be said, or the watch's open closed: a
            // change response with nothing in it.
            Err(status @ (NtStatus::NOTIFY_ENUM_DIR | NtStatus::NOTIFY_CLEANUP))
                if matches!(call, Call::Notify { .. }) =>
            {
                let body = behind_header(|enc| ChangeNotifyResponse { output: &[] }.encode(enc))?;
                return Ok(Step::Respond(status, body));
            }
            Err(status) => return refused(status),
        };
        match (call, answer) {
            (Call::Create(creating), FileAnswer::Opened(opened)) => {
                self.opened(header, *creating, &opened)
            }
            (Call::Close { post_query }, FileAnswer::Closed(metadata)) => {
                closed(metadata.filter(|_| post_query).as_ref())
            }
            (Call::Read { minimum }, FileAnswer::Data(data)) => read_answered(minimum, &data),
            (Call::Write, FileAnswer::Written(count)) => {
                let body = behind_header(|enc| WriteResponse { count }.encode(enc))?;
                Ok(Step::Respond(NtStatus::SUCCESS, body))
            }
            (Call::Flush | Call::Lock, FileAnswer::Done) => {
                Ok(Step::Respond(NtStatus::SUCCESS, echo_body()?))
            }
            (Call::List { class, limit }, FileAnswer::Listing(listing)) => {
                listed(class, limit, &listing)
            }
            (
                Call::Stat {
                    handle,
                    class,
                    limit,
                },
                FileAnswer::Metadata(metadata),
            ) => {
                let Some(open) = self.open(header, handle) else {
                    return refused(NtStatus::FILE_CLOSED);
                };
                let view = OpenView {
                    granted: open.granted.bits(),
                    position: open.position,
                    mode: open.mode,
                    path: &open.path,
                };
                answer_info(info::file_class(class, &view, Some(&metadata)), limit)
            }
            (Call::Volume { class, limit }, FileAnswer::Volume(volume)) => {
                answer_info(info::volume_class(class, &volume), limit)
            }
            (Call::Security { additional, limit }, FileAnswer::Metadata(metadata)) => {
                described(&metadata, additional, limit)
            }
            (Call::Set { handle, renamed }, FileAnswer::Done) => {
                if let (Some(to), Some(open)) = (renamed, self.open_mut(header, handle)) {
                    open.path = to;
                }
                let body = behind_header(|enc| SetInfoResponse.encode(enc))?;
                Ok(Step::Respond(NtStatus::SUCCESS, body))
            }
            (
                Call::Fsctl {
                    ctl_code,
                    file_id,
                    max_output,
                },
                answer,
            ) => fsctl_answered(ctl_code, file_id, max_output, answer),
            (Call::LeaseAck { key }, FileAnswer::LeaseAcked(state)) => {
                let body = behind_header(|enc| LeaseAck { key, state }.encode(enc))?;
                Ok(Step::Respond(NtStatus::SUCCESS, body))
            }
            (Call::Notify { length }, FileAnswer::Changes(changes)) => notified(length, &changes),
            _ => Err(SmbError::Protocol),
        }
    }

    /// An open made: held under its `FileId` and answered.
    fn opened(
        &mut self,
        header: &Header,
        creating: Creating,
        opened: &super::op::Opened,
    ) -> Result<Step, SmbError> {
        let Creating {
            handle,
            tree,
            path,
            mode,
            read_only,
            lease,
            ..
        } = creating;
        let clamp = |access: Access| {
            if read_only {
                Access::from_bits(access.bits() & READ_ONLY_RIGHTS)
            } else {
                access
            }
        };
        let Some(ready) = self.ready_mut(header.session_id) else {
            return Ok(Step::Nothing);
        };
        // A tree disconnected meanwhile took the open with it.
        if !ready.trees.iter().any(|t| t.id == tree && !t.revoked) {
            return refused(NtStatus::NETWORK_NAME_DELETED);
        }
        let open = OpenFile {
            tree,
            persistent: handle,
            path,
            granted: clamp(opened.granted),
            directory: opened.metadata.is_directory(),
            mode,
            position: 0,
            resume_key: None,
            pipe: None,
        };
        ready
            .opens
            .try_insert(handle, open)
            .map_err(|_| SmbError::OutOfMemory)?;
        let metadata = &opened.metadata;
        let lease = lease.map(|asked| granted_lease(&asked, opened.lease));
        let response = CreateResponse {
            oplock: if lease.is_some() {
                OplockLevel::Lease
            } else {
                OplockLevel::None
            },
            reparse_point: false,
            action: opened.action,
            times: info::times(metadata),
            allocation_size: metadata.allocation,
            end_of_file: metadata.size,
            attributes: info::attributes(metadata),
            file_id: file_id(handle),
            lease,
            durable_timeout_ms: None,
            maximal_access: opened.maximal_access.map(|access| MaximalAccess {
                status: NtStatus::SUCCESS,
                access: clamp(access),
            }),
            disk_id: opened.disk_id,
        };
        let body = behind_header(|enc| response.encode(enc))?;
        Ok(Step::Created(NtStatus::SUCCESS, body, file_id(handle)))
    }
}

/// The lease context answering `asked`: what the open's lease now stands at,
/// or none at all where the program answering granted nothing.
fn granted_lease(asked: &LeaseAsk, granted: Option<LeaseGrant>) -> Lease {
    let granted = granted.unwrap_or(LeaseGrant {
        state: LeaseState::from_bits(0),
        epoch: asked.epoch,
        parent: asked.parent,
        breaking: false,
    });
    Lease {
        key: asked.key,
        state: granted.state,
        parent: granted
            .parent
            .filter(|_| asked.version == LeaseVersion::Two),
        epoch: granted.epoch,
        breaking: granted.breaking,
        version: asked.version,
    }
}

/// A lease break's acknowledgment, answered by the program holding the
/// session's leases. An oplock break's is refused: no oplock is granted.
fn lease_ack(header: &Header, message: &[u8]) -> Result<Step, SmbError> {
    let ack = match LeaseAck::decode(message) {
        Ok(ack) => ack,
        Err(_) if structure(message, 24).is_ok() => {
            return refused(NtStatus::INVALID_OPLOCK_PROTOCOL);
        }
        Err(err) => return malformed(err),
    };
    if ack.state.bits() & !LeaseState::ALL.bits() != 0 {
        return refused(NtStatus::INVALID_PARAMETER);
    }
    Ok(Server::ask_file(
        header,
        FileOp::LeaseAck {
            key: ack.key,
            state: ack.state,
        },
        Call::LeaseAck { key: ack.key },
    ))
}

/// A watch's changes answered, or `STATUS_NOTIFY_ENUM_DIR` where they do not
/// fit the output the client allowed.
fn notified(length: u32, changes: &[Noticed]) -> Result<Step, SmbError> {
    let mut records = Encoder::new();
    write_changes(&mut records, changes);
    let records = records.finish()?;
    if records.len() > length as usize {
        let body = behind_header(|enc| ChangeNotifyResponse { output: &[] }.encode(enc))?;
        return Ok(Step::Respond(NtStatus::NOTIFY_ENUM_DIR, body));
    }
    let body = behind_header(|enc| ChangeNotifyResponse { output: &records }.encode(enc))?;
    Ok(Step::Respond(NtStatus::SUCCESS, body))
}

/// A close answered, with the object's attributes as it closed where they
/// were asked for.
fn closed(metadata: Option<&Metadata>) -> Result<Step, SmbError> {
    let attributes = metadata.map(|metadata| ClosedAttributes {
        times: info::times(metadata),
        allocation_size: metadata.allocation,
        end_of_file: metadata.size,
        attributes: info::attributes(metadata),
    });
    let body = behind_header(|enc| CloseResponse { attributes }.encode(enc))?;
    Ok(Step::Respond(NtStatus::SUCCESS, body))
}

/// A read answered: the end of the file where fewer bytes came than the
/// client's minimum, or none at all.
fn read_answered(minimum: u32, data: &[u8]) -> Result<Step, SmbError> {
    if data.is_empty() || data.len() < minimum as usize {
        return refused(NtStatus::END_OF_FILE);
    }
    let body = behind_header(|enc| ReadResponse { data }.encode(enc))?;
    Ok(Step::Respond(NtStatus::SUCCESS, body))
}

/// A listing answered: its entries, or why there are none.
fn listed(class: ListClass, limit: usize, listing: &super::op::Listing) -> Result<Step, SmbError> {
    if listing.entries.is_empty() {
        return refused(if listing.no_match {
            NtStatus::NO_SUCH_FILE
        } else {
            NtStatus::NO_MORE_FILES
        });
    }
    let output = info::listing(class, &listing.entries, limit)?;
    let body = behind_header(|enc| QueryDirectoryResponse { output: &output }.encode(enc))?;
    Ok(Step::Respond(NtStatus::SUCCESS, body))
}

/// A security descriptor answered, or the size a buffer must be to hold it.
fn described(metadata: &Metadata, additional: u32, limit: usize) -> Result<Step, SmbError> {
    match info::security_descriptor(metadata, additional) {
        Ok(descriptor) if descriptor.len() > limit => too_small(descriptor.len()),
        Ok(descriptor) => {
            let response = QueryInfoResponse {
                output: &descriptor,
            };
            let body = behind_header(|enc| response.encode(enc))?;
            Ok(Step::Respond(NtStatus::SUCCESS, body))
        }
        Err(status) => refused(status),
    }
}

/// The change a file-class set asks for, checked against the rights the open
/// holds.
fn change_of(class: u8, buffer: &[u8], granted: Access) -> Result<Change, NtStatus> {
    let needs = |right: Access| {
        if granted.contains(right) {
            Ok(())
        } else {
            Err(NtStatus::ACCESS_DENIED)
        }
    };
    let decoded = |err: SmbError| match err {
        SmbError::Name => NtStatus::OBJECT_NAME_INVALID,
        _ => NtStatus::INVALID_PARAMETER,
    };
    Ok(match class {
        4 => {
            needs(Access::WRITE_ATTRIBUTES)?;
            let update = BasicUpdate::decode(buffer).map_err(decoded)?;
            Change::Basic {
                created: update.created,
                accessed: update.accessed,
                written: update.written,
                changed: update.changed,
                attributes: update
                    .attributes
                    .map(|bits| FileAttributes::from_bits(bits.bits() & SETTABLE_ATTRIBUTES)),
            }
        }
        10 => {
            needs(Access::DELETE)?;
            let rename = RenameInfo::decode(buffer).map_err(decoded)?;
            Change::Rename {
                to: rename.target,
                replace: rename.replace,
            }
        }
        11 => {
            // A new name changes the object as its attributes do.
            needs(Access::WRITE_ATTRIBUTES)?;
            let link = RenameInfo::decode(buffer).map_err(decoded)?;
            Change::Link {
                to: link.target,
                replace: link.replace,
            }
        }
        13 => {
            needs(Access::DELETE)?;
            Change::Disposition(DispositionInfo::decode(buffer).map_err(decoded)?.delete)
        }
        64 => {
            needs(Access::DELETE)?;
            let flags = le_u32(buffer).ok_or(NtStatus::INVALID_PARAMETER)?;
            Change::Disposition(flags & DISPOSITION_DELETE != 0)
        }
        19 => {
            needs(Access::WRITE_DATA)?;
            Change::Allocation(file_size(
                le_u64(buffer).ok_or(NtStatus::INVALID_PARAMETER)?,
            )?)
        }
        20 => {
            needs(Access::WRITE_DATA)?;
            Change::EndOfFile(file_size(
                EndOfFileInfo::decode(buffer).map_err(decoded)?.end_of_file,
            )?)
        }
        _ => return Err(NtStatus::INVALID_INFO_CLASS),
    })
}

/// A set's success body.
fn set_body() -> Result<Vec<u8>, SmbError> {
    behind_header(|enc| SetInfoResponse.encode(enc))
}

/// The little-endian `u32` that is the whole of `bytes`.
fn le_u32(bytes: &[u8]) -> Option<u32> {
    <[u8; 4]>::try_from(bytes).ok().map(u32::from_le_bytes)
}

/// The little-endian `u64` that is the whole of `bytes`.
fn le_u64(bytes: &[u8]) -> Option<u64> {
    <[u8; 8]>::try_from(bytes).ok().map(u64::from_le_bytes)
}

/// Two little-endian `u64`s that are the whole of `input`.
fn two_u64(input: &[u8]) -> Option<(u64, u64)> {
    let (first, second) = input.split_at_checked(8)?;
    Some((le_u64(first)?, le_u64(second)?))
}

/// An information class answered, or refused, within a buffer of `limit`.
fn answer_info(answered: Result<info::Answered, NtStatus>, limit: usize) -> Result<Step, SmbError> {
    let fitted = answered.and_then(|answered| info::fit(answered, limit));
    match fitted {
        Ok((status, output)) => {
            let body = behind_header(|enc| QueryInfoResponse { output: &output }.encode(enc))?;
            Ok(Step::Respond(status, body))
        }
        Err(status) => refused(status),
    }
}

/// An `IOCTL` response carrying `output`.
fn fsctl_output(
    status: NtStatus,
    ctl_code: u32,
    file_id: FileId,
    output: Vec<u8>,
) -> Result<Step, SmbError> {
    let response = IoctlResponse {
        ctl_code,
        file_id,
        output,
    };
    let body = behind_header(|enc| response.encode(enc))?;
    debug_assert!(body.len() >= HEADER_LEN);
    Ok(Step::Respond(status, body))
}

/// An FSCTL's answer encoded.
fn fsctl_answered(
    ctl_code: u32,
    file_id: FileId,
    max_output: usize,
    answer: FileAnswer,
) -> Result<Step, SmbError> {
    match answer {
        FileAnswer::Done => fsctl_output(NtStatus::SUCCESS, ctl_code, file_id, Vec::new()),
        FileAnswer::Ranges(mut ranges) => {
            let fits = max_output / 16;
            let status = if ranges.len() > fits {
                ranges.truncate(fits);
                NtStatus::BUFFER_OVERFLOW
            } else {
                NtStatus::SUCCESS
            };
            let mut enc = Encoder::new();
            for (offset, length) in ranges {
                enc.u64(offset);
                enc.u64(length);
            }
            fsctl_output(status, ctl_code, file_id, enc.finish()?)
        }
        FileAnswer::Copied(copied) => {
            let mut output = Vec::new();
            let total = u32::try_from(copied.total).unwrap_or(u32::MAX);
            for value in [copied.chunks, copied.partial, total] {
                output.extend_from_slice(&value.to_le_bytes());
            }
            fsctl_output(NtStatus::SUCCESS, ctl_code, file_id, output)
        }
        _ => Err(SmbError::Protocol),
    }
}
