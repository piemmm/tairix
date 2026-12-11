//! What a server answers for an information class, a listing or a security
//! descriptor, made from an object's [`Metadata`] or a volume's description.

use alloc::vec::Vec;

use tairix_abi::time::Time64;

use super::op::{Entry, ListClass, Metadata, Volume};
use crate::file::dir::{write_entries, EntryRecord};
use crate::file::info::{
    BasicInfo, FsAbilities, FsAttribute, FsFullSize, FsVolume, InternalInfo, NetworkOpenInfo,
    StandardInfo,
};
use crate::file::name::SharePath;
use crate::file::{FileAttributes, FileTimes};
use crate::status::NtStatus;
use crate::wire::{filetime_floor, time_of_filetime, utf16le, utf16le_len, Encoder};
use crate::SmbError;

/// `FILE_DEVICE_DISK`, and `FILE_DEVICE_IS_MOUNTED`.
const DEVICE_DISK: u32 = 0x0000_0007;
const DEVICE_IS_MOUNTED: u32 = 0x0000_0020;

/// The default data stream's name, as a stream listing names it.
const DATA_STREAM: &str = "::$DATA";

/// `SSINFO_FLAGS_ALIGNED_DEVICE` and `SSINFO_FLAGS_PARTITION_ALIGNED_ON_DEVICE`.
const SECTORS_ALIGNED: u32 = 0x0000_0003;

/// The parts of a security descriptor a query may ask for.
const OWNER: u32 = 0x0000_0001;
const GROUP: u32 = 0x0000_0002;
const DACL: u32 = 0x0000_0004;
const SACL: u32 = 0x0000_0008;

/// A self-relative descriptor's control bits: `SE_SELF_RELATIVE`, and
/// `SE_DACL_PRESENT`.
const SELF_RELATIVE: u16 = 0x8000;
const DACL_PRESENT: u16 = 0x0004;

/// The generic rights a permission bit grants (MS-DTYP §2.4.3).
const FILE_GENERIC_READ: u32 = 0x0012_0089;
const FILE_GENERIC_WRITE: u32 = 0x0012_0116;
const FILE_GENERIC_EXECUTE: u32 = 0x0012_00a0;
/// What an object's owner may also do whatever its bits say: read and change
/// its attributes and its descriptor, and delete it.
const OWNER_RIGHTS: u32 = 0x000d_0180;

/// The SID authorities an account and a group are named under: the Unix
/// user and group namespaces, `S-1-22-1-<uid>` and `S-1-22-2-<gid>`, and
/// everyone, `S-1-1-0`.
const UNIX_AUTHORITY: u8 = 22;
const UNIX_USER: u32 = 1;
const UNIX_GROUP: u32 = 2;
const WORLD_AUTHORITY: u8 = 1;
const EVERYONE: u32 = 0;

/// An object's metadata class answered, before the caller's buffer bound: the
/// bytes, and how many of them must fit for a truncated answer to be one.
#[derive(Debug)]
pub(super) struct Answered {
    pub(super) output: Vec<u8>,
    /// `None` for a class that is answered whole or not at all.
    pub(super) truncatable_past: Option<usize>,
}

/// What an open contributes to the classes that describe it rather than its
/// object.
#[derive(Copy, Clone, Debug)]
pub(super) struct OpenView<'a> {
    pub(super) granted: u32,
    pub(super) position: u64,
    pub(super) mode: u32,
    pub(super) path: &'a SharePath,
}

/// A time as the protocol carries it: floored to FILETIME's 100 nanoseconds,
/// and FILETIME zero, "no time", for one outside its range.
pub(super) fn reported(time: Time64) -> Time64 {
    let filetime = filetime_floor(time).unwrap_or(0);
    time_of_filetime(filetime).unwrap_or(time)
}

/// An object's four times as the protocol carries them.
pub(super) fn times(metadata: &Metadata) -> FileTimes {
    FileTimes {
        created: reported(metadata.created),
        accessed: reported(metadata.accessed),
        written: reported(metadata.written),
        changed: reported(metadata.changed),
    }
}

/// Whether a file class is made from the object's metadata, rather than from
/// the open alone.
pub(super) const fn file_needs_metadata(class: u8) -> bool {
    matches!(class, 4 | 5 | 6 | 18 | 22 | 28 | 34 | 35 | 59)
}

/// A file information class (MS-FSCC §2.4) answered.
pub(super) fn file_class(
    class: u8,
    view: &OpenView<'_>,
    metadata: Option<&Metadata>,
) -> Result<Answered, NtStatus> {
    let mut enc = Encoder::new();
    let mut truncatable_past = None;
    let meta = || metadata.ok_or(NtStatus::INVALID_PARAMETER);
    match class {
        4 => basic(meta()?).encode(&mut enc),
        5 => standard(meta()?).encode(&mut enc),
        6 => InternalInfo {
            index: meta()?.file_id,
        }
        .encode(&mut enc),
        // Extended attributes held, and the alignment a buffer needs: none.
        7 | 17 => enc.u32(0),
        8 => enc.u32(view.granted),
        14 => enc.u64(view.position),
        16 => enc.u32(view.mode),
        18 => {
            let metadata = meta()?;
            basic(metadata).encode(&mut enc);
            standard(metadata).encode(&mut enc);
            InternalInfo {
                index: metadata.file_id,
            }
            .encode(&mut enc);
            enc.u32(0);
            enc.u32(view.granted);
            enc.u64(view.position);
            enc.u32(view.mode);
            enc.u32(0);
            truncatable_past = Some(enc.position() + 4);
            name_information(&mut enc, view.path, true);
        }
        21 => return Err(NtStatus::OBJECT_NAME_NOT_FOUND),
        22 => {
            let metadata = meta()?;
            truncatable_past = Some(0);
            if !metadata.is_directory() {
                enc.u32(0);
                let len = enc.u32_of(utf16le_len(DATA_STREAM));
                enc.u32(len);
                enc.u64(metadata.size);
                enc.u64(metadata.allocation);
                utf16le(DATA_STREAM, &mut enc);
            }
        }
        28 => {
            enc.u64(meta()?.size);
            enc.zeros(8);
        }
        34 => NetworkOpenInfo {
            times: times(meta()?),
            allocation_size: meta()?.allocation,
            end_of_file: meta()?.size,
            attributes: attributes(meta()?),
        }
        .encode(&mut enc),
        35 => {
            enc.u32(attributes(meta()?).bits());
            enc.u32(0);
        }
        48 => {
            truncatable_past = Some(4);
            name_information(&mut enc, view.path, false);
        }
        59 => {
            let metadata = meta()?;
            enc.u64(metadata.volume);
            enc.u64(metadata.file_id);
            enc.u64(0);
        }
        _ => return Err(NtStatus::INVALID_INFO_CLASS),
    }
    let output = enc.finish().map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
    Ok(Answered {
        output,
        truncatable_past,
    })
}

/// A filesystem information class (MS-FSCC §2.5) answered.
pub(super) fn volume_class(class: u8, volume: &Volume) -> Result<Answered, NtStatus> {
    let mut enc = Encoder::new();
    let mut truncatable_past = None;
    match class {
        1 => {
            truncatable_past = Some(18);
            FsVolume {
                created: reported(volume.created),
                serial: volume.serial,
                label: volume.label.clone(),
            }
            .encode(&mut enc);
        }
        3 => {
            enc.u64(volume.total_units);
            enc.u64(volume.available_units);
            enc.u32(volume.unit / volume.sector.max(1));
            enc.u32(volume.sector);
        }
        4 => {
            enc.u32(DEVICE_DISK);
            enc.u32(DEVICE_IS_MOUNTED);
        }
        5 => {
            truncatable_past = Some(12);
            let mut abilities =
                FsAbilities::CASE_PRESERVED_NAMES.with(FsAbilities::UNICODE_ON_DISK);
            for (holds, ability) in [
                (volume.case_sensitive, FsAbilities::CASE_SENSITIVE_SEARCH),
                (volume.sparse, FsAbilities::SPARSE_FILES),
                (volume.read_only, FsAbilities::READ_ONLY_VOLUME),
            ] {
                if holds {
                    abilities = abilities.with(ability);
                }
            }
            FsAttribute {
                abilities,
                max_name_length: volume.max_name,
                name: volume.filesystem.clone(),
            }
            .encode(&mut enc);
        }
        7 => FsFullSize {
            total_units: volume.total_units,
            caller_available_units: volume.available_units,
            available_units: volume.free_units,
            sectors_per_unit: volume.unit / volume.sector.max(1),
            bytes_per_sector: volume.sector,
        }
        .encode(&mut enc),
        8 => {
            enc.u64(u64::from(volume.serial));
            enc.zeros(56);
        }
        11 => {
            for _ in 0..4 {
                enc.u32(volume.sector);
            }
            enc.u32(SECTORS_ALIGNED);
            enc.u32(0);
            enc.u32(0);
        }
        _ => return Err(NtStatus::INVALID_INFO_CLASS),
    }
    let output = enc.finish().map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
    Ok(Answered {
        output,
        truncatable_past,
    })
}

/// `answered` held to a buffer of `limit` bytes: whole, truncated with
/// `STATUS_BUFFER_OVERFLOW` where the class allows, or refused as too small.
pub(super) fn fit(answered: Answered, limit: usize) -> Result<(NtStatus, Vec<u8>), NtStatus> {
    let Answered {
        mut output,
        truncatable_past,
    } = answered;
    if output.len() <= limit {
        return Ok((NtStatus::SUCCESS, output));
    }
    match truncatable_past {
        Some(fixed) if limit >= fixed => {
            output.truncate(limit);
            Ok((NtStatus::BUFFER_OVERFLOW, output))
        }
        _ => Err(NtStatus::INFO_LENGTH_MISMATCH),
    }
}

/// An object's self-relative security descriptor (MS-DTYP §2.4.6), holding
/// the parts `additional` asks for: its owner and group as Unix SIDs, and a
/// DACL granting each its permission bits.
pub(super) fn security_descriptor(
    metadata: &Metadata,
    additional: u32,
) -> Result<Vec<u8>, NtStatus> {
    if additional & SACL != 0 {
        return Err(NtStatus::ACCESS_DENIED);
    }
    let owner = sid(UNIX_AUTHORITY, &[UNIX_USER, metadata.owner]);
    let group = sid(UNIX_AUTHORITY, &[UNIX_GROUP, metadata.group]);
    let everyone = sid(WORLD_AUTHORITY, &[EVERYONE]);
    let mode = u32::from(metadata.mode);
    let grants = |bits: u32| {
        [
            (0o4, FILE_GENERIC_READ),
            (0o2, FILE_GENERIC_WRITE),
            (0o1, FILE_GENERIC_EXECUTE),
        ]
        .into_iter()
        .filter(|(bit, _)| bits & bit != 0)
        .fold(0, |mask, (_, right)| mask | right)
    };
    let aces = [
        (&owner, grants(mode >> 6) | OWNER_RIGHTS),
        (&group, grants(mode >> 3)),
        (&everyone, grants(mode)),
    ];
    let mut enc = Encoder::new();
    enc.u8(1);
    enc.u8(0);
    let control = if additional & DACL != 0 {
        SELF_RELATIVE | DACL_PRESENT
    } else {
        SELF_RELATIVE
    };
    enc.u16(control);
    let fields = enc.position();
    enc.zeros(16);
    let patch = |enc: &mut Encoder, at: usize| {
        let offset = enc.u32_of(enc.position());
        enc.patch_u32(fields + at, offset);
    };
    if additional & OWNER != 0 {
        patch(&mut enc, 0);
        enc.bytes(&owner);
    }
    if additional & GROUP != 0 {
        patch(&mut enc, 4);
        enc.bytes(&group);
    }
    if additional & DACL != 0 {
        patch(&mut enc, 12);
        let size: usize = 8 + aces.iter().map(|(sid, _)| 8 + sid.len()).sum::<usize>();
        enc.u8(2);
        enc.u8(0);
        let size = enc.u16_of(size);
        enc.u16(size);
        let count = enc.u16_of(aces.len());
        enc.u16(count);
        enc.u16(0);
        for (sid, mask) in aces {
            enc.u8(0);
            enc.u8(0);
            let ace = enc.u16_of(8 + sid.len());
            enc.u16(ace);
            enc.u32(mask);
            enc.bytes(sid);
        }
    }
    enc.finish().map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)
}

/// A listing's entries written in `class`, the first at the output's start.
///
/// # Errors
///
/// [`SmbError::Protocol`] when they do not fit `limit`: the program answering
/// the listing sized it past the buffer it was given.
pub(super) fn listing(
    class: ListClass,
    entries: &[Entry],
    limit: usize,
) -> Result<Vec<u8>, SmbError> {
    let records: Vec<EntryRecord<'_>> = entries
        .iter()
        .map(|entry| EntryRecord {
            file_index: 0,
            times: times(&entry.metadata),
            end_of_file: entry.metadata.size,
            allocation_size: entry.metadata.allocation,
            attributes: attributes(&entry.metadata),
            ea_size: 0,
            file_id: entry.metadata.file_id,
            name: &entry.name,
        })
        .collect();
    let mut enc = Encoder::new();
    write_entries(&mut enc, class, &records);
    let output = enc.finish()?;
    if output.len() > limit {
        return Err(SmbError::Protocol);
    }
    Ok(output)
}

/// An object's attributes as SMB states them: `NORMAL` stands alone, and
/// only where no other attribute does.
pub(super) fn attributes(metadata: &Metadata) -> FileAttributes {
    let held = metadata.attributes.without(FileAttributes::NORMAL);
    if held.bits() == 0 {
        FileAttributes::NORMAL
    } else {
        held
    }
}

fn basic(metadata: &Metadata) -> BasicInfo {
    BasicInfo {
        times: times(metadata),
        attributes: attributes(metadata),
    }
}

fn standard(metadata: &Metadata) -> StandardInfo {
    StandardInfo {
        allocation_size: metadata.allocation,
        end_of_file: metadata.size,
        links: metadata.links,
        delete_pending: metadata.delete_pending,
        directory: metadata.is_directory(),
    }
}

/// A name class: its length and the open's path, with a leading `\` where
/// `rooted` asks.
fn name_information(enc: &mut Encoder, path: &SharePath, rooted: bool) {
    let len = path.utf16_len() + if rooted { 2 } else { 0 };
    let len = enc.u32_of(len);
    enc.u32(len);
    if rooted {
        utf16le("\\", enc);
    }
    path.encode(enc);
}

/// A SID under `authority` with `subauthorities`, as MS-DTYP §2.4.2.2 lays
/// it out.
fn sid(authority: u8, subauthorities: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + 4 * subauthorities.len());
    out.push(1);
    out.push(u8::try_from(subauthorities.len()).unwrap_or(0));
    out.extend_from_slice(&[0, 0, 0, 0, 0, authority]);
    for subauthority in subauthorities {
        out.extend_from_slice(&subauthority.to_le_bytes());
    }
    out
}
