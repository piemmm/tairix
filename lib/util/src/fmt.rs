//! No-allocation numeric formatters used to attach numeric identifiers
//! to structured log records.
//!
//! These helpers were extracted from `kernel/sec` once a second
//! consumer (`kernel/ipc`) needed them.
//! Both crates render task / port / capability identifiers into
//! `lib/log`'s structured field values without touching an
//! allocator on the hot path; the helpers therefore live here so the
//! code exists in exactly one place. `lib/util` deliberately has no
//! direct dependency on `lib/log` (none of its items take a
//! `tairix_log::Field`), so the cross-crate type is named in prose
//! rather than as an intra-doc link.
//!
//! Every function is total, panic-free, and writes only ASCII bytes
//! into the caller's stack buffer.

use tairix_digits::decimal;

/// Render `value` into `buf` as decimal text and return the populated
/// sub-slice.
///
/// `buf` holds the longest `i32`, `i32::MIN` with its sign, so the
/// function never panics.
#[must_use]
pub fn format_i32(value: i32, buf: &mut [u8; 12]) -> &str {
    decimal_text(value < 0, u64::from(value.unsigned_abs()), buf)
}

/// Saturating decimal formatter for `usize`.
///
/// Counts greater than `i32::MAX` are clamped to `i32::MAX` rather
/// than overflowing or panicking. Used for "how many capabilities did
/// we install" / "how many bytes are buffered" style audit fields.
#[must_use]
pub fn format_usize(value: usize, buf: &mut [u8; 12]) -> &str {
    let clamped = i32::try_from(value).unwrap_or(i32::MAX);
    format_i32(clamped, buf)
}

/// Render `value` into `buf` as decimal text and return the populated
/// sub-slice.
///
/// Full-range and total: every `u64` — including `u64::MAX`
/// (`"18446744073709551615"`, 20 digits) — renders without clamping,
/// panicking, or allocating. Unlike [`format_usize`] this never saturates
/// and is `usize`-width-independent, so a 64-bit quantity (a duration in
/// milliseconds, a byte count) is rendered faithfully on every target,
/// including the 32-bit `usize` of `wasm32`.
#[must_use]
pub fn format_u64(value: u64, buf: &mut [u8; 20]) -> &str {
    decimal_text(false, value, buf)
}

/// `magnitude` in decimal at the front of `buf`, after a `-` when
/// `negative`: the text written.
fn decimal_text(negative: bool, magnitude: u64, buf: &mut [u8]) -> &str {
    let sign = usize::from(negative);
    let end = sign + decimal::significant(magnitude);
    if negative {
        buf[0] = b'-';
    }
    decimal::fill(&mut buf[sign..end], magnitude);
    // Only a sign and digits were written, so the text is ASCII.
    core::str::from_utf8(&buf[..end]).unwrap_or("?")
}

/// Render `value` into `buf` as a fixed-width 16-nibble lowercase hex
/// string and return the populated sub-slice.
///
/// Used to attach opaque numeric identifiers (task ids, port ids,
/// signer key fingerprints) to audit records without revealing
/// structure that would help an attacker correlate them.
#[must_use]
pub fn format_hex_u64(value: u64, buf: &mut [u8; 16]) -> &str {
    tairix_digits::hex::fill(buf, value);
    core::str::from_utf8(&buf[..]).unwrap_or("?")
}

/// Bytes [`format_hex_offset`] writes: `+0x` plus 16 nibbles.
pub const HEX_OFFSET_LEN: usize = 19;

/// Render `offset` into `buf` as `+0x` followed by fixed-width 16-nibble
/// lowercase hex, and return the populated sub-slice.
///
/// The leading `+` is what stops a reader mistaking a diagnostic's code
/// address for an absolute runtime one: every address on a kernel or user
/// post-mortem record is expressed relative to a load base, so the marker
/// is the difference between an offline `addr2line` input and a disclosed
/// load address.
#[must_use]
pub fn format_hex_offset(offset: u64, buf: &mut [u8; HEX_OFFSET_LEN]) -> &str {
    buf[0] = b'+';
    buf[1] = b'0';
    buf[2] = b'x';
    let mut hex = [0u8; 16];
    let rendered = format_hex_u64(offset, &mut hex);
    buf[3..].copy_from_slice(rendered.as_bytes());
    core::str::from_utf8(&buf[..]).unwrap_or("+0x")
}

/// Bytes [`format_hex_offset_list`] needs per rendered offset: one offset
/// plus its separating comma. The trailing comma is never written, so a
/// buffer of `n * HEX_OFFSET_STRIDE` always holds `n` offsets.
pub const HEX_OFFSET_STRIDE: usize = HEX_OFFSET_LEN + 1;

/// Render `offsets` into `buf` as a comma-separated list of
/// [`format_hex_offset`] values, and return the populated sub-slice.
///
/// The one spelling of a rendered backtrace, so a kernel post-mortem and a
/// user-space stall report cannot disagree about how a frame chain reads.
/// Renders as many whole offsets as `buf` holds and stops, so a caller with
/// a fixed field buffer gets a prefix rather than nothing.
#[must_use]
pub fn format_hex_offset_list<'b>(offsets: &[u64], buf: &'b mut [u8]) -> &'b str {
    let mut used = 0;
    for &offset in offsets {
        let separator = usize::from(used > 0);
        if used + separator + HEX_OFFSET_LEN > buf.len() {
            break;
        }
        if separator == 1 {
            buf[used] = b',';
            used += 1;
        }
        let mut one = [0u8; HEX_OFFSET_LEN];
        let text = format_hex_offset(offset, &mut one);
        buf[used..used + HEX_OFFSET_LEN].copy_from_slice(text.as_bytes());
        used += HEX_OFFSET_LEN;
    }
    core::str::from_utf8(&buf[..used]).unwrap_or("")
}

/// Render `bytes` into `buf` as lowercase hex, two characters per byte, and
/// return the populated sub-slice.
///
/// Used to attach an opaque byte blob — a device descriptor, a wire header —
/// to a diagnostic record. Renders as many whole bytes as `buf` holds and
/// stops, so a caller with a fixed field buffer gets a prefix rather than
/// nothing; the caller chunks a longer blob across records.
#[must_use]
pub fn format_hex_bytes<'b>(bytes: &[u8], buf: &'b mut [u8]) -> &'b str {
    // The two-character slots number `buf.len() / 2`, so the zip stops at
    // whichever of the two runs out and `rendered` is exactly its length.
    let rendered = bytes.len().min(buf.len() / 2);
    let (slots, _odd_trailing_byte) = buf.as_chunks_mut::<2>();
    for (byte, slot) in bytes.iter().zip(slots.iter_mut()) {
        *slot = tairix_digits::hex::digits(*byte);
    }
    core::str::from_utf8(&buf[..rendered * 2]).unwrap_or("?")
}

#[cfg(test)]
mod tests {
    use super::{
        format_hex_bytes, format_hex_offset, format_hex_offset_list, format_hex_u64, format_i32,
        format_u64, format_usize, HEX_OFFSET_LEN, HEX_OFFSET_STRIDE,
    };

    #[test]
    fn format_i32_zero() {
        let mut buf = [0u8; 12];
        assert_eq!(format_i32(0, &mut buf), "0");
    }

    #[test]
    fn format_i32_positive() {
        let mut buf = [0u8; 12];
        assert_eq!(format_i32(12_345, &mut buf), "12345");
    }

    #[test]
    fn format_i32_negative() {
        let mut buf = [0u8; 12];
        assert_eq!(format_i32(-7, &mut buf), "-7");
    }

    #[test]
    fn format_i32_min_does_not_panic() {
        let mut buf = [0u8; 12];
        assert_eq!(format_i32(i32::MIN, &mut buf), "-2147483648");
    }

    #[test]
    fn format_i32_max() {
        let mut buf = [0u8; 12];
        assert_eq!(format_i32(i32::MAX, &mut buf), "2147483647");
    }

    #[test]
    fn format_usize_saturates_above_i32_max() {
        let mut buf = [0u8; 12];
        // Anything above `i32::MAX` clamps; the renderer must not panic.
        assert_eq!(
            format_usize(usize::MAX, &mut buf),
            format_i32(i32::MAX, &mut [0u8; 12]),
        );
    }

    #[test]
    fn format_usize_normal_value() {
        let mut buf = [0u8; 12];
        assert_eq!(format_usize(42, &mut buf), "42");
    }

    #[test]
    fn format_u64_zero() {
        let mut buf = [0u8; 20];
        assert_eq!(format_u64(0, &mut buf), "0");
    }

    #[test]
    fn format_u64_normal_value() {
        let mut buf = [0u8; 20];
        assert_eq!(format_u64(1_234_567_890, &mut buf), "1234567890");
    }

    #[test]
    fn format_u64_above_usize32_and_i32_max_is_not_clamped() {
        let mut buf = [0u8; 20];
        // Well beyond `i32::MAX`/`u32::MAX`, so it would clamp or truncate
        // through the `usize`/`i32` formatters: the full-range renderer
        // must reproduce it exactly.
        assert_eq!(format_u64(10_000_000_000, &mut buf), "10000000000");
    }

    #[test]
    fn format_u64_max() {
        let mut buf = [0u8; 20];
        assert_eq!(format_u64(u64::MAX, &mut buf), "18446744073709551615");
    }

    #[test]
    fn format_hex_u64_zero_is_sixteen_zeros() {
        let mut buf = [0u8; 16];
        assert_eq!(format_hex_u64(0, &mut buf), "0000000000000000");
    }

    #[test]
    fn format_hex_u64_full_range() {
        let mut buf = [0u8; 16];
        assert_eq!(
            format_hex_u64(0x0123_4567_89ab_cdef, &mut buf),
            "0123456789abcdef"
        );
    }

    #[test]
    fn format_hex_u64_high_bit_set() {
        let mut buf = [0u8; 16];
        assert_eq!(format_hex_u64(u64::MAX, &mut buf), "ffffffffffffffff");
    }

    #[test]
    fn format_hex_bytes_renders_two_lowercase_characters_per_byte() {
        let mut buf = [0u8; 8];
        assert_eq!(
            format_hex_bytes(&[0x05, 0x01, 0x09, 0xff], &mut buf),
            "050109ff"
        );
    }

    #[test]
    fn format_hex_bytes_of_nothing_is_empty() {
        let mut buf = [0u8; 8];
        assert_eq!(format_hex_bytes(&[], &mut buf), "");
    }

    #[test]
    fn format_hex_bytes_renders_whole_bytes_only_when_the_buffer_runs_out() {
        // Five characters hold two whole bytes; the third is not half-rendered.
        let mut buf = [0u8; 5];
        assert_eq!(format_hex_bytes(&[0xde, 0xad, 0xbe], &mut buf), "dead");
    }

    #[test]
    fn format_hex_bytes_covers_every_nibble() {
        let mut buf = [0u8; 16];
        assert_eq!(
            format_hex_bytes(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef], &mut buf),
            "0123456789abcdef"
        );
    }

    #[test]
    fn format_hex_bytes_into_an_unusable_buffer_is_empty() {
        let mut buf = [0u8; 1];
        assert_eq!(format_hex_bytes(&[0xaa], &mut buf), "");
    }

    #[test]
    fn format_hex_offset_marks_the_value_as_relative() {
        let mut buf = [0u8; HEX_OFFSET_LEN];
        assert_eq!(
            format_hex_offset(0x1234_5678, &mut buf),
            "+0x0000000012345678"
        );
    }

    #[test]
    fn format_hex_offset_renders_the_extremes_full_width() {
        let mut buf = [0u8; HEX_OFFSET_LEN];
        assert_eq!(format_hex_offset(0, &mut buf), "+0x0000000000000000");
        assert_eq!(format_hex_offset(u64::MAX, &mut buf), "+0xffffffffffffffff");
    }

    #[test]
    fn an_offset_list_joins_with_commas_and_no_trailing_one() {
        let mut buf = [0u8; 3 * HEX_OFFSET_STRIDE];
        assert_eq!(
            format_hex_offset_list(&[1, 2], &mut buf),
            "+0x0000000000000001,+0x0000000000000002"
        );
    }

    #[test]
    fn an_empty_offset_list_renders_nothing() {
        let mut buf = [0u8; HEX_OFFSET_STRIDE];
        assert_eq!(format_hex_offset_list(&[], &mut buf), "");
    }

    #[test]
    fn an_offset_list_renders_a_prefix_rather_than_overrunning_its_buffer() {
        // Room for two offsets and one separator exactly; the third is
        // dropped rather than truncated mid-value.
        let mut buf = [0u8; 2 * HEX_OFFSET_LEN + 1];
        assert_eq!(
            format_hex_offset_list(&[1, 2, 3], &mut buf),
            "+0x0000000000000001,+0x0000000000000002"
        );
        // A buffer too small for even one offset renders nothing.
        let mut tiny = [0u8; HEX_OFFSET_LEN - 1];
        assert_eq!(format_hex_offset_list(&[1], &mut tiny), "");
    }
}
