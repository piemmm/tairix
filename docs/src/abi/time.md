# 64-bit-native time (`abi-v1`)

TAIRiX is 64-bit-time-native (`AGENTS.md` §21). No kernel ABI, userland
ABI, IPC type, log format, native filesystem, or persistent OS metadata
may store absolute time as 32-bit seconds. The canonical time types live
in `lib/abi/src/time.rs` (`tairix_abi::time`).

## The types

- [`Time64`] — an absolute instant: signed 64-bit seconds since the Unix
  epoch plus a nanosecond field in `0..`[`NANOS_PER_SEC`]: a POSIX
  `struct timespec` (seconds *and* nanoseconds) whose seconds are always
  64-bit, not a seconds-only `time_t`.
- [`Duration64`] — a span of time: signed 64-bit seconds plus the same
  canonical nanosecond field. [`Duration64::from_nanos`] splits a
  monotonic nanosecond count (e.g. nanoseconds since boot) exactly.

Both keep the sub-second component canonical (`0..NANOS_PER_SEC`), so the
derived ordering is chronological and the 12-byte little-endian wire
encoding (8-byte seconds + 4-byte nanoseconds) is unambiguous. Pointer
width is not time width: neither type is ever a `usize`, `u32`, or
`time_t` on the wire.

## Checked narrowing

Converting to a narrower representation is always *checked*. A legacy
on-disk timestamp field calls [`Time64::secs_i32`] or
[`Time64::secs_u32`] rather than casting; a value outside the target
range fails with [`Errno::TimestampOutOfRange`]. Silent truncation,
wrapping, saturation, or timezone guessing is forbidden (§21). Filesystem
drivers therefore preserve the widest range and precision their on-disk
format supports and surface an out-of-range exact-preservation write as
an error rather than corrupting the stored time.

## Arithmetic

[`Time64::total_nanos`] and [`Duration64::total_nanos`] give the exact
nanosecond count as an `i128`, which holds every value either type can, and
[`Time64::from_total_nanos`] turns one back, refusing a count past the range.
Moving an instant by a span ([`Time64::saturating_add`] and
`saturating_sub`), or adding two spans, carries the nanoseconds into the
seconds before it clamps, so a result past the range is its earliest or latest
value and a sum the carry brings back into range is exact. A conversion or a
one-second span names [`NANOS_PER_SEC_U64`], the `u64` twin of
`NANOS_PER_SEC`, rather than spelling the number, and a wider type's
conversion widens `NANOS_PER_SEC`. `cargo xtask nanos-check` refuses the
number wherever it scales or stands for a span, but for a call's argument and
a comparison, which it cannot tell from a value; a billion that is no
conversion is listed in its exemptions with the reason it stays.

## MS-DOS stamps

[`DosTime`] is the one MS-DOS date and time, as FAT, zip and RAR records
carry it: local time to two seconds, 1980 to 2107, with no zone, so it is
read as UTC. `DosTime::from_time64` refuses an instant outside that range
and `to_time64` a stamp whose fields name no date; a format that must store
one anyway clamps first, as zip does, and keeps the exact time beside it
where it has a field for it.

## Tests

Unit tests cover the epoch, dates before 1970, dates past the 2038 (`i32`)
and 2106 (`u32`) boundaries, non-canonical nanosecond rejection, and the
checked narrowing at both ends. Both decoders are also driven by the
`lib/abi` fuzz harness (`AGENTS.md` §19.6).

[`Time64`]: ../../tairix_abi/time/struct.Time64.html
[`Duration64`]: ../../tairix_abi/time/struct.Duration64.html
[`Duration64::from_nanos`]: ../../tairix_abi/time/struct.Duration64.html#method.from_nanos
[`Time64::secs_i32`]: ../../tairix_abi/time/struct.Time64.html#method.secs_i32
[`Time64::secs_u32`]: ../../tairix_abi/time/struct.Time64.html#method.secs_u32
[`NANOS_PER_SEC`]: ../../tairix_abi/time/constant.NANOS_PER_SEC.html
[`NANOS_PER_SEC_U64`]: ../../tairix_abi/time/constant.NANOS_PER_SEC_U64.html
[`Time64::total_nanos`]: ../../tairix_abi/time/struct.Time64.html#method.total_nanos
[`Duration64::total_nanos`]: ../../tairix_abi/time/struct.Duration64.html#method.total_nanos
[`Time64::from_total_nanos`]: ../../tairix_abi/time/struct.Time64.html#method.from_total_nanos
[`Time64::saturating_add`]: ../../tairix_abi/time/struct.Time64.html#method.saturating_add
[`Errno::TimestampOutOfRange`]: ../../tairix_abi/error/enum.Errno.html
