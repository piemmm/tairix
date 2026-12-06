# ADFS driver

`drivers/filesystem/adfs` (`tairix-drv-fs-adfs`) is the read/write
interoperability driver for Acorn ADFS / RISC OS `FileCore` volumes. It
attaches a volume behind any `tairix_abi::driver::block::Block` device
and exposes it through the versioned `FilesystemRead`,
`FilesystemWrite`, `FilesystemAttrs`, and `FilesystemStats` traits. A
node's timestamps travel in `NodeInfo::times`, filled by the read
surface (there is no separate timestamp trait).

## Formats

Every ADFS on-disc format is supported, for reading and writing:

- **Old map** (S, M, L, D floppies and old-map hard discs): the
  checksummed free-space map in sectors 0–1, with every object a single
  contiguous run of 256-byte sectors. S/M/L use the 1280-byte `Hugo`
  directory (47 entries); D uses the 2048-byte directory (77 entries).
- **New map** (E, F floppies and new-map hard discs): a multi-zone
  allocation map of variable-length fragments — an `idlen`-bit fragment
  id, zero bits, and a stop bit per fragment, with a per-zone free-space
  list, per-zone check bytes, and a map-wide cross-check. F-class and
  hard-disc volumes carry the checksummed boot block at `0xC00` with the
  embedded disc record; E-class volumes carry the record at the start of
  zone 0. Small objects may share a fragment through the share offset in
  the low byte of an indirect disc address. The map is held twice, the
  second copy straight after the first: the driver reads the first copy
  whose every zone and cross-check holds, as `FileCore` does, and writes
  both.
- **Big directories** (E+, F+): the variable-length `SBPr`/`oven`
  format with a name heap and 255-byte names, growing in 2048-byte
  grains to the format's 4 MiB ceiling. The root's size lives in the
  disc record and both copies (map zone 0 and the boot block) are kept
  in step when it grows.

The variant is identified by probing (boot block, then bare disc
record, then old map), and every checksum is validated before the
volume is accepted; corruption anywhere refuses the volume or directory
rather than serving suspect data. A disc record is admitted only when its
zone spare leaves room for the zone header and zone 0's map bits hold the
record and one whole fragment, so a forged geometry is refused before any
zone is read.

## Volumes served read-only

Three kinds of volume are read but never written. The driver gives the
kernel the reason as a `WriteRefusal`, and every change is refused with
`ReadOnly` before anything is written:

- **An image short of its disc** (`truncated`): a dump missing its final
  tracks, its map recording more disc than the image holds. It is read
  where it reaches. An object past the end fails its read, and nothing is
  written, since an allocation could land past the end.
- **Entries past an end marker** (`unsupported_feature`): some protected
  discs pack a directory's entries at the end of its table, behind empty
  slots, and seal it as though it were empty. Such entries are listed after
  the live ones when the whole run stands in name order, and left out
  otherwise. No check byte covers them, so the directory is never written
  back.
- **Map copies that disagree** (`unsupported_feature`): both copies check,
  yet record different maps — the same discs record an empty disc in the
  first copy and their files in the second. An object the first copy lacks
  is read through the second, and nothing is written, since an allocation
  from the first copy could land on what only the second records.

## RISC OS metadata

The RISC OS load/exec words are surfaced through the canonical
`acorn.*` attribute keys of the shared metadata registry
([metadata registry](./metadata-registry.md)): `acorn.loadaddr`,
`acorn.execaddr`, `acorn.attr`, and — for filetyped objects —
`acorn.filetype` and `acorn.datestamp`. The conversions live in the
`tairix_fsmeta` Acorn preset, so a copy to `ARXFS` and back reproduces
the native fields byte-for-byte. A typed object's 40-bit centisecond
stamp is reported (widened to `Time64`) as all four node timestamps;
ADFS stores exactly one instant, and an untyped object honestly reports
the epoch rather than a fabricated time. So does RISC OS's own epoch, the
zero stamp: it is the reading of a clock that was never set.

A new file or directory is typed Data (`&FFD`), as RISC OS types a file
created without one, since an untyped object's load and exec words would
name addresses to load and run it at. It is stamped with the host's wall
clock (`VolumeHost::wall_time`, [driver traits](../abi/driver_traits.md)),
to the centisecond. A write or truncate restamps a typed object, and an
untyped one keeps its addresses. The entry is an object's only metadata,
so the stamp rides with the write's own entry update where the write needs
one; an overwrite in place pays one directory write for it. A rename keeps
the stamp. While the clock is unset, or for a time outside the 1900–2248
the stamp holds, the stamp is zero, which reads back as no time
(`tairix_fsmeta`'s `acorn::stamp_centiseconds`, which HostFS shows a native
time through too).
`fs_set_times` sets a typed object's stamp as its modification time, to the
centisecond, 1900 to 2248 but for the zero (`tairix_fsmeta`'s
`acorn::STAMP_FIELD`); an access time is kept only as that stamp, and an
untyped object and the root keep no time to set.

ADFS has no per-inode owner, mode, ACL, or capability gate: the §5.3
security metadata lives in the VFS layer, and the driver makes no
permission decisions. The `FileCore` attribute bits (including `L`,
locked) are surfaced as data through `acorn.attr` for the policy layer.
They are RISC OS's own access controls, not a store for TAIRiX's record:
a create ignores the record it is given, and a new object takes the bits
RISC OS gives one, owner read and write for a file and owner read for a
directory, locked on the 1280-byte format.

## Allocation

Old-map growth extends a contiguous run in place where free space
follows it and relocates the object otherwise; the 82-entry free-area
table is a format bound and fails closed (`NoSpace`) when fragmentation
exhausts it — the format's own "compaction required" condition. New-map
growth absorbs free map bits after an object's last fragment, appends
same-id fragments later in scan order (lookup concatenates fragments in
scan order, so appending earlier would reorder data), and relocates as
the last resort; shrinking returns fragments to the per-zone free
lists. A shared fragment is freed only when neither the directory
holding the object nor another of its entries uses it: `FileCore` shares a
fragment only between a directory and its files, or files of one
directory.

Fixed directories never resize (their 47/77-entry capacity is a format
bound); big directories grow in place and never relocate, keeping
directory node ids stable.

## Node ids

An object's id names it by its address and the address of the directory
whose entry holds it, so a stat, read or write by id reads that one
directory; the id is also the number `stat` reports. An object with no
allocation has no address, and is named by a digest of its name instead.
A write that gives an empty file its first allocation or moves a file, and
a truncation to nothing, therefore change its id: the driver declares
`NodeIdentity::ContentDerived`, and a caller looks the name up again after
writing. Two empty siblings whose names share a digest share an id, and a
write by it is refused as `Unsupported` rather than guessed. A directory's
id carries its parent's address, and the parent pointer each directory
records gives the parent's own. `parent` finds the directory's entry in its
parent first, so a removed directory answers `NotFound`.

## Pins

An object the kernel pins is reported under a token until its last unpin,
since its own id moves when a write relocates it and a directory's carries
its parent's address. A file's pin finds it again by its directory's address
and its name as `FileCore` folds it, which a rename updates; a directory's
by its address, which a directory keeps for life; the root keeps its own id.
Lookups, listings and `parent` answer the token, while `stat` goes on
reporting the object's own number. Every table a pin is recorded in grows
fallibly, so a hold that cannot be recorded is refused with `OutOfMemory`.

A removal of a pinned object, or a rename replacing it, deletes its entry but
keeps its fragments until the last unpin frees them (`Unpinned::Freed`): the
file reads, writes, truncates and changes its `acorn.*` metadata through its
token, and `stat` reports no name. A file sharing a fragment first takes one
of its own, since a shared fragment is freed with the last entry naming it.
A removed directory a pin holds takes no entries: a lookup in it, its parent
and a creation or move into it answer `NotFound`, and it lists nothing.

No pin outlives the mount, and `FileCore` keeps no orphan record, so a crash
with a deleted object still pinned leaves its fragments allocated and named
by no entry, for the format's own checker to reclaim.

## Listing

Directory entries are kept in case-insensitive sorted order, so an
insertion or removal shifts every entry after it. A listing therefore loads
the directory once per call and resumes by name rather than position: its
cursor carries the index and the volume's write generation, which every
insertion and removal bumps. While the generation is unchanged the index
holds; once it has moved, the listing resumes just past the name it last
returned, by binary search, a place no insertion or removal moves — so an
entry present throughout a listing is listed exactly once.

## Names

RISC OS separates a path with `.` and writes the dot of a name from elsewhere
as `/`, the reverse of TAIRiX, so every name crosses the driver with the two
exchanged: a RISC OS `ReadMe/txt` is listed and found as `ReadMe.txt`, and
`notes.txt` is written `notes/txt`. No RISC OS name holds a space, so a space
and the hard space RISC OS writes for one trade places too, as RISC OS's own
filing systems for other machines' discs exchange them. A name's characters
cross between UTF-8 and RISC OS's Latin-1 — ISO 8859-1 with RISC OS's own
characters in `0x80`–`0x9F` — so a no-break space, the byte a space is
written as, is refused. Both are the one RISC OS name conversion
(`tairix_fsmeta::preset::acorn::leaf_from_riscos` and `leaf_to_riscos`), so a
name crosses the same way here as through an archive. A big directory keeps
the whole of that Latin-1; a fixed-format one keeps seven bits, so there a
name is held to printable ASCII, which a hard space is not. A name holding a
slash is refused, since it would reach the disc as a separator, as are a
character the directory cannot hold and RISC OS's own specials
(`$ & % @ \ ^ : # * " |`).
An entry on the disc that no path can spell, or that RISC OS could not have
written — RISC OS's `/` or `//`, which cross to `.` and `..`, a name holding
the `.` RISC OS keeps out, a space, a special, or a control code — is left out
of a listing rather than refusing the directory; a lookup of a name RISC OS
cannot spell finds nothing.

Names match ignoring ASCII case, and the driver declares that rule to the VFS.
A rename to a case variant of an entry's own name re-spells it where it stands
— its place in the order is unchanged — and a rename replacing a sibling takes
the spelling asked for.

## Disc title

The disc's name is its title (`FilesystemLabel`): up to ten characters of
RISC OS's Latin-1, padded with spaces, which the probe and the driver both
read as UTF-8 through the one decode they share (`tairix_fsprobe::adfs`), a
byte RISC OS's Latin-1 leaves undefined ending the name as a control byte
does, so the title a volume attaches with is the one it is later read as. A
new map keeps it in the disc record,
so a retitle rewrites zone 0 of both map copies, each check byte refreshed,
and the boot block's copy, resealed, where the disc has one. An old map
spells it a character at a time across its two sectors (`0x0F7`–`0x0FB` and
`0x1F6`–`0x1FA`), both resealed; on a disc a Level 3 file server partitioned,
those bytes are also the low bytes of its partition pointers, which a retitle
overwrites. An eleventh character is refused as `LengthOutOfRange`, and a
space — the name's padding — one of RISC OS's specials
(`$ & % @ \ ^ : . # * " |`) or a character its Latin-1 lacks as `OutOfRange`;
neither refusal writes anything. A title is no path component, so `.` and `/`
are not exchanged in it as they are in a name. The empty title clears the
name, and a volume served read-only refuses a retitle (`ReadOnly`). A retitle
the disc fails, reading its map or writing it, keeps the name the volume held
and leaves it refusing writes, damaged: a map the disc will not read back or
take is no map to go on writing. The disc's identity is a digest of what formatting
fixes — a new map's disc record without its disc id, boot option, name or big
root's size, and an old map's size and directory form — so a retitle leaves
it as it was, and two discs formatted alike share it.

## Served from user space

On removable media the driver is served from user space ([Volumes served from user space](./served.md)): its `Run`
binary binds `tairix,volume-adfs` and runs with `CAP_FS_SERVE` and
`CAP_LOG_EMIT`, and the volume is mounted under the storage-group identity
map.

## Test surface

Per-variant unit tests cover round-trips (with remount), listings,
lookups, sparse writes, truncation, removal with space-reclaim
verification, renames including replacement and cycle refusal, forced
relocation, disc-full behaviour, name validation, big-directory growth,
the metadata round-trips, and pins: one token for every hold, kept through
writes and renames, a removed or replaced pinned object kept until its last
unpin, a removed pinned directory taking no entries, `release_pins`, and the
fragments a removal leaves allocated when the mount ends. A corruption
suite damages every checksummed structure in turn (old-map sums, directory
check bytes and sequence pairs, zone checks, the cross-check, the boot
block, big-dir headers and heaps, entry pointers) and asserts the driver
fails closed. The recovery tests cover the read-only volumes above and the
two map copies: every write leaves them identical, a first copy with a
damaged zone is read past to the second, and two damaged copies are
refused.
`tests/fuzz_adfs_mount.rs` is the fuzz harness registered with
`cargo xtask fuzz`: seed-logged byte sweeps over valid images of each
map flavour plus PRNG mutations, half of them shaping the disc record's
geometry at its edges behind a re-sealed boot block or zone check, with the
invariant that `open`, the read surface and a file driven through a pin
never panic.
