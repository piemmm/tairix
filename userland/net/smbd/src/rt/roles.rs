//! The child roles the front re-enters `smbd`'s `Run` in: a connection's
//! protocol worker, a session's file worker, a tree connect's opener.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::time::Duration64;
use tairix_abi::waitset::WaitSourceKind;
use tairix_abi::{CapabilityId, LeaseRoom, GRANT_SUBTREE, STDIN};
use tairix_caps::CapabilitySet;
use tairix_procinfo::{document_reading, ConfigReading, IpcTransport, Namespace};
use tairix_sandbox::proto::{recv_frame_into, send_frame};
use tairix_sandbox::rt::StdioChannel;
use tairix_shareconfig::SharesConfig;
use tairix_smb::status::NtStatus;

use super::fs::RtFs;
use crate::files::Files;
use crate::frames::{fragment_bytes, fragments, FromOpener, Reassembly, ToFiles, VolumeName};
use crate::opener::{arguments, ceiling, decide, refusal};
use crate::protocol::{Clock, Protocol};
use crate::shares::Account;

/// The role token a file worker is re-entered with.
pub const FILES_ROLE: &[u8] = b"--smbd-files";

/// The file worker's wait-set tokens: the front's pipe, its leases' breaks,
/// each room it waits for and each folder it watches, its id beneath the tag.
const FROM_FRONT: u64 = 1;
const LEASE_BREAKS: u64 = 2;
const ROOM_TAG: u64 = 1 << 63;
const FOLDER_TAG: u64 = 1 << 62;
const TAGS: u64 = ROOM_TAG | FOLDER_TAG;

/// The kernel's monotonic clock, all a sandboxed worker may read.
struct RtClock;

impl Clock for RtClock {
    fn uptime(&self) -> Duration64 {
        Duration64::from_nanos(tairix_rt::clock_get())
    }
}

/// Serve as a connection's protocol worker.
pub fn protocol() -> i32 {
    match tairix_sandbox::rt::serve_session_stdio(&mut Protocol::new(RtClock)) {
        tairix_sandbox::ServeEnd::Failed(_) => 70,
        _ => 0,
    }
}

/// Send one frame to the front in its fragments.
fn send(bytes: &[u8]) -> Result<(), NtStatus> {
    let mut out = StdioChannel;
    for (more, piece) in fragments(bytes) {
        let fragment = fragment_bytes(more, piece).map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
        send_frame(&mut out, &fragment).map_err(|_| NtStatus::CANCELLED)?;
    }
    Ok(())
}

/// The next whole frame from the front; `None` once it has closed the pipe.
fn receive(reassembly: &mut Reassembly, buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let mut input = StdioChannel;
    loop {
        if !recv_frame_into(&mut input, buf).ok()? {
            return None;
        }
        if let Some(frame) = reassembly.take(buf).ok()? {
            return Some(frame);
        }
    }
}

/// The monotonic time now.
fn now() -> Duration64 {
    Duration64::from_nanos(tairix_rt::clock_get())
}

/// Serve as a session's file worker, holding no capability at all: one
/// wait-set holds the front's pipe, the session's lease breaks and the room
/// each held-back operation waits for, and nothing polls.
pub fn files() -> i32 {
    if tairix_rt::cap_narrow(&CapabilitySet::empty()).is_err() {
        return 70;
    }
    let Ok(set) = tairix_rt::WaitSet::create() else {
        return 70;
    };
    let joined = set
        .add(WaitSourceKind::Stream, u64::from(STDIN), FROM_FRONT)
        .and_then(|()| set.add(WaitSourceKind::LeaseBreak, 0, LEASE_BREAKS));
    if joined.is_err() {
        return 70;
    }
    let mut files = Files::new(RtFs);
    let mut rooms: Vec<(u64, u64)> = Vec::new();
    let mut folders: Vec<(u64, u64)> = Vec::new();
    let mut membership = None;
    let mut reassembly = Reassembly::default();
    let mut buf = Vec::new();
    loop {
        for frame in files.take_frames() {
            let Ok(bytes) = frame.encode() else {
                return 70;
            };
            if send(&bytes).is_err() {
                return 70;
            }
        }
        if membership != Some(files.membership()) {
            let wanted_rooms = files
                .rooms()
                .map(|(room, fd, within)| (room, LeaseRoom { fd, within }.id()));
            let wanted_folders = files
                .watched_folders()
                .map(|(folder, fd)| (folder, u64::from(fd)));
            let synced = sync_members(
                &set,
                WaitSourceKind::LeaseRoom,
                ROOM_TAG,
                wanted_rooms,
                &mut rooms,
            )
            .and_then(|()| {
                sync_members(
                    &set,
                    WaitSourceKind::DirWatch,
                    FOLDER_TAG,
                    wanted_folders,
                    &mut folders,
                )
            });
            if synced.is_err() {
                return 70;
            }
            membership = Some(files.membership());
        }
        let deadline = files
            .deadline()
            .map_or(u64::MAX, |deadline| deadline.saturating_total_nanos());
        match set.wait_until(deadline) {
            Ok(Some(FROM_FRONT)) => {
                let Some(frame) = receive(&mut reassembly, &mut buf) else {
                    return 0;
                };
                let Ok(frame) = ToFiles::decode(&frame) else {
                    return 70;
                };
                files.answer(frame, now());
            }
            Ok(Some(LEASE_BREAKS)) => files.kernel_breaks(now()),
            Ok(Some(token)) if token & ROOM_TAG != 0 => files.room_ready(token & !TAGS, now()),
            Ok(Some(token)) if token & FOLDER_TAG != 0 => files.folder_changed(token & !TAGS),
            Ok(Some(_)) => {}
            Ok(None) => files.tick(now()),
            Err(_) => return 70,
        }
    }
}

/// Bring the wait-set's `kind` members into line with `wanted`, each a
/// `(key, member id)` the worker names; `armed` holds those added, each
/// reported as its key beneath `tag`.
fn sync_members(
    set: &tairix_rt::WaitSet,
    kind: WaitSourceKind,
    tag: u64,
    wanted: impl Iterator<Item = (u64, u64)>,
    armed: &mut Vec<(u64, u64)>,
) -> Result<(), tairix_abi::Errno> {
    let mut wanted: Vec<(u64, u64)> = wanted.collect();
    wanted.sort_unstable();
    for &(key, member) in armed.iter() {
        if wanted.binary_search(&(key, member)).is_err() {
            set.remove(kind, member)?;
        }
    }
    armed.retain(|armed| wanted.binary_search(armed).is_ok());
    armed
        .try_reserve(wanted.len().saturating_sub(armed.len()))
        .map_err(|_| tairix_abi::Errno::OutOfMemory)?;
    let held = armed.len();
    for (key, member) in wanted {
        if armed[..held].binary_search(&(key, member)).is_err() {
            set.add(kind, member, tag | key)?;
            armed.push((key, member));
        }
    }
    armed.sort_unstable();
    Ok(())
}

/// Serve as a tree connect's opener: report once, then wait for the front to
/// let go, keeping the delegation alive until the file worker has taken it.
pub fn opener() -> i32 {
    let report = match open_and_delegate() {
        Ok(granted) => granted,
        Err(status) => FromOpener::Refused(status),
    };
    let Ok(bytes) = report.encode() else {
        return 70;
    };
    if send(&bytes).is_err() {
        return 70;
    }
    // The front closes the pipe once the file worker holds the folder.
    let mut reassembly = Reassembly::default();
    let mut buf = Vec::new();
    while receive(&mut reassembly, &mut buf).is_some() {}
    0
}

fn open_and_delegate() -> Result<FromOpener, NtStatus> {
    let mut keep = CapabilitySet::empty();
    keep.insert(CapabilityId::FS_ACCESS);
    tairix_rt::cap_narrow(&keep).map_err(|_| NtStatus::ACCESS_DENIED)?;
    let (id, recipient) = arguments(
        tairix_rt::arg(2).unwrap_or(b""),
        tairix_rt::arg(3).unwrap_or(b""),
    )?;
    let own = tairix_procinfo::self_account(&IpcTransport)
        .ok()
        .flatten()
        .ok_or(NtStatus::ACCESS_DENIED)?;
    let account = Account {
        uid: own.uid,
        gid: own.primary_gid,
        groups: own.supplementary_gids().to_vec(),
    };
    let ConfigReading::Read(config) = document_reading::<SharesConfig>() else {
        return Err(NtStatus::BAD_NETWORK_NAME);
    };
    let (path, access) = decide(&config, &id, &account)?;
    let folder = tairix_rt::Dir::open(path.as_bytes())
        .map_err(|ret| refusal(tairix_abi::Errno::from_syscall(ret)))?;
    let volume = volume_of(&path);
    let handle = tairix_rt::fd_grant(folder.fd(), ceiling(access), recipient, GRANT_SUBTREE);
    let handle =
        u64::try_from(handle).map_err(|_| refusal(tairix_abi::Errno::from_syscall(handle)))?;
    Ok(FromOpener::Granted {
        handle,
        access,
        volume,
    })
}

/// The volume a share's folder lies on, as the mount list names it.
fn volume_of(path: &str) -> VolumeName {
    let named = Namespace::read(&IpcTransport).ok().and_then(|namespace| {
        let (_, volume) = namespace.volume_at(path.as_bytes())?;
        let id = volume.volume_id();
        let serial = u32::from_le_bytes([id[0], id[1], id[2], id[3]])
            ^ u32::from_le_bytes([id[12], id[13], id[14], id[15]]);
        Some(VolumeName {
            label: String::from(volume.title().as_str()),
            filesystem: String::from_utf8(volume.fstype_bytes().to_vec()).unwrap_or_default(),
            serial,
        })
    });
    named.unwrap_or(VolumeName {
        label: String::new(),
        filesystem: String::new(),
        serial: 0,
    })
}
