//! A driver's firmware: the files its bundle carries beside `Run`, read from
//! the kernel's driver store (`plans/WIRELESS.md` W18).
//!
//! A bundle that ships firmware keeps it in its [`FIRMWARE_DIR`] directory.
//! The kernel grants the driver it loads from such a bundle the
//! [`DRIVER_FIRMWARE_ENDPOINT`], restricted to holders of that grant, and
//! answers a read only from the caller's own bundle. The driver checks every
//! file against the size and SHA-256 its own crate pins ([`FirmwarePin`]),
//! the pins the image build fetches against, so the store vouches for
//! nothing it serves.

use crate::le::{put_u32, read_u32};
use crate::reply::{decode_status_reply, encode_status_reply, STATUS_REPLY_LEN};
use crate::Errno;

/// The endpoint the kernel's driver store serves firmware on, to the holder
/// of its grant alone.
pub const DRIVER_FIRMWARE_ENDPOINT: u64 = 0xD012_5702;

/// The directory beside a driver bundle's `Run` its firmware lives in.
pub const FIRMWARE_DIR: &str = "Firmware";

/// The longest firmware file name: one path component.
pub const FIRMWARE_NAME_MAX: usize = 64;

/// The largest firmware file the store serves: a bound on what one bundle
/// can make the kernel read, not a capacity.
pub const FIRMWARE_FILE_MAX: u32 = 16 * 1024 * 1024;

/// The most bytes one read answers.
pub const FIRMWARE_CHUNK_MAX: u32 = 60 * 1024;

/// A read's fixed part: the name's length, then the offset and length after
/// the name.
const READ_FIXED_LEN: usize = 1 + 8;

/// The longest read request.
pub const FIRMWARE_MAX_REQUEST: usize = READ_FIXED_LEN + FIRMWARE_NAME_MAX;

/// A read's answer opens with this header, the status word and the file's
/// whole size, and the bytes read follow it. A refused read is answered with
/// the status word alone ([`encode_status_reply`]).
pub const READ_REPLY_HEADER_LEN: usize = STATUS_REPLY_LEN + 4;

/// The longest reply.
pub const FIRMWARE_MAX_REPLY: usize = READ_REPLY_HEADER_LEN + FIRMWARE_CHUNK_MAX as usize;

/// One firmware file a driver ships: where its bundle keeps it, its exact
/// size and SHA-256, and the upstream address the image build fetches it
/// from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FirmwarePin {
    /// The file's name in the bundle's [`FIRMWARE_DIR`].
    pub name: &'static str,
    /// Its exact length in bytes.
    pub size: u32,
    /// Its SHA-256.
    pub sha256: [u8; 32],
    /// The HTTPS address of the pinned upstream copy.
    pub source: &'static str,
}

/// Whether `name` may name a firmware file: one path component of 1 to
/// [`FIRMWARE_NAME_MAX`] bytes of letters, digits and `.`, `_`, `-`, `,` or
/// `+`, not starting with a dot, so it can never climb out of its bundle.
#[must_use]
pub fn firmware_name_valid(name: &[u8]) -> bool {
    (1..=FIRMWARE_NAME_MAX).contains(&name.len())
        && name[0] != b'.'
        && name
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || b"._-,+".contains(&byte))
}

/// A read of part of one firmware file.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FirmwareRead<'a> {
    /// The file's name, one component [`firmware_name_valid`] admits.
    pub name: &'a str,
    /// The first byte wanted.
    pub offset: u32,
    /// How many bytes are wanted, at most [`FIRMWARE_CHUNK_MAX`].
    pub len: u32,
}

impl<'a> FirmwareRead<'a> {
    /// Encode the read into `out`, answering its length.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] if `out` cannot hold it, or the shape
    /// [`Self::decode`] refuses.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Errno> {
        self.validate()?;
        let len = READ_FIXED_LEN + self.name.len();
        let frame = out.get_mut(..len).ok_or(Errno::BufferTooSmall)?;
        frame[0] = u8::try_from(self.name.len()).map_err(|_| Errno::LengthOutOfRange)?;
        frame[1..=self.name.len()].copy_from_slice(self.name.as_bytes());
        put_u32(frame, 1 + self.name.len(), self.offset);
        put_u32(frame, 5 + self.name.len(), self.len);
        Ok(len)
    }

    /// Decode a read frame.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for a frame not exactly its read's length
    /// or a length of none or past [`FIRMWARE_CHUNK_MAX`], [`Errno::BadMagic`]
    /// for a name [`firmware_name_valid`] refuses, and [`Errno::OutOfRange`]
    /// for an offset past [`FIRMWARE_FILE_MAX`].
    pub fn decode(bytes: &'a [u8]) -> Result<Self, Errno> {
        let (&name_len, rest) = bytes.split_first().ok_or(Errno::LengthOutOfRange)?;
        let name_len = usize::from(name_len);
        if rest.len() != name_len + 8 {
            return Err(Errno::LengthOutOfRange);
        }
        let read = Self {
            name: core::str::from_utf8(&rest[..name_len]).map_err(|_| Errno::BadMagic)?,
            offset: read_u32(rest, name_len),
            len: read_u32(rest, name_len + 4),
        };
        read.validate()?;
        Ok(read)
    }

    fn validate(&self) -> Result<(), Errno> {
        if !firmware_name_valid(self.name.as_bytes()) {
            return Err(Errno::BadMagic);
        }
        if self.len == 0 || self.len > FIRMWARE_CHUNK_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        if self.offset > FIRMWARE_FILE_MAX {
            return Err(Errno::OutOfRange);
        }
        Ok(())
    }
}

/// Write the header of a read's answer over the first
/// [`READ_REPLY_HEADER_LEN`] bytes of `frame`, whose remainder already holds
/// the bytes read, so a server reads them into place rather than copying
/// them in.
///
/// # Errors
///
/// [`Errno::BufferTooSmall`] if `frame` cannot hold the header, or
/// [`Errno::LengthOutOfRange`] for more than [`FIRMWARE_CHUNK_MAX`] bytes
/// after it.
pub fn encode_read_reply(frame: &mut [u8], size: u32) -> Result<(), Errno> {
    let read = frame
        .len()
        .checked_sub(READ_REPLY_HEADER_LEN)
        .ok_or(Errno::BufferTooSmall)?;
    if read > FIRMWARE_CHUNK_MAX as usize {
        return Err(Errno::LengthOutOfRange);
    }
    frame[..STATUS_REPLY_LEN].copy_from_slice(&encode_status_reply(Ok(())));
    put_u32(frame, STATUS_REPLY_LEN, size);
    Ok(())
}

/// Decode a read's answer: the file's whole size and the bytes read.
///
/// # Errors
///
/// The refusal it carries, or [`Errno::BadMagic`] for a frame too short to
/// hold a size, or carrying more than [`FIRMWARE_CHUNK_MAX`] bytes.
pub fn decode_read_reply(bytes: &[u8]) -> Result<(u32, &[u8]), Errno> {
    decode_status_reply(bytes)?;
    if bytes.len() < READ_REPLY_HEADER_LEN || bytes.len() > FIRMWARE_MAX_REPLY {
        return Err(Errno::BadMagic);
    }
    Ok((
        read_u32(bytes, STATUS_REPLY_LEN),
        &bytes[READ_REPLY_HEADER_LEN..],
    ))
}

#[cfg(test)]
mod tests {
    extern crate alloc;

    use super::*;

    #[test]
    fn only_one_plain_component_names_a_file() {
        for good in [
            b"radio-sdio.bin".as_slice(),
            b"radio-sdio.vendor,board-model-b.txt",
            b"a+b_c",
        ] {
            assert!(firmware_name_valid(good), "{good:?}");
        }
        for bad in [
            b"".as_slice(),
            b".",
            b"..",
            b".hidden",
            b"../Run",
            b"a/b",
            b"a\\b",
            b"a b",
            &[b'a'; FIRMWARE_NAME_MAX + 1],
        ] {
            assert!(!firmware_name_valid(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_read_round_trips_and_its_answer_too() {
        let read = FirmwareRead {
            name: "fw.bin",
            offset: 4096,
            len: FIRMWARE_CHUNK_MAX,
        };
        let mut out = [0u8; FIRMWARE_MAX_REQUEST];
        let len = read.encode(&mut out).unwrap();
        assert_eq!(FirmwareRead::decode(&out[..len]), Ok(read));

        let mut reply = [0u8; READ_REPLY_HEADER_LEN + 3];
        reply[READ_REPLY_HEADER_LEN..].copy_from_slice(b"abc");
        encode_read_reply(&mut reply, 9000).unwrap();
        assert_eq!(decode_read_reply(&reply), Ok((9000, b"abc".as_slice())));
        assert_eq!(
            decode_read_reply(&encode_status_reply(Err(Errno::NotFound))),
            Err(Errno::NotFound)
        );
    }

    #[test]
    fn an_answer_holds_a_header_and_at_most_a_chunk() {
        let mut short = [0u8; READ_REPLY_HEADER_LEN - 1];
        assert_eq!(encode_read_reply(&mut short, 0), Err(Errno::BufferTooSmall));
        let mut long = alloc::vec![0u8; FIRMWARE_MAX_REPLY + 1];
        assert_eq!(
            encode_read_reply(&mut long, 0),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            encode_read_reply(&mut long[..FIRMWARE_MAX_REPLY], 0),
            Ok(())
        );
        let mut empty = [0u8; READ_REPLY_HEADER_LEN];
        encode_read_reply(&mut empty, 7).unwrap();
        assert_eq!(decode_read_reply(&empty), Ok((7, [].as_slice())));
        assert_eq!(
            decode_read_reply(&empty[..READ_REPLY_HEADER_LEN - 1]),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn a_read_out_of_shape_is_refused() {
        let mut out = [0u8; FIRMWARE_MAX_REQUEST];
        let read = |name, offset, len| FirmwareRead { name, offset, len };
        assert_eq!(read("../x", 0, 1).encode(&mut out), Err(Errno::BadMagic));
        assert_eq!(
            read("x", 0, 0).encode(&mut out),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            read("x", 0, FIRMWARE_CHUNK_MAX + 1).encode(&mut out),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            read("x", FIRMWARE_FILE_MAX + 1, 1).encode(&mut out),
            Err(Errno::OutOfRange)
        );
        let len = read("x", 0, 1).encode(&mut out).unwrap();
        assert_eq!(
            FirmwareRead::decode(&out[..=len]),
            Err(Errno::LengthOutOfRange)
        );
        let mut bad = out;
        bad[1] = b'/';
        assert_eq!(FirmwareRead::decode(&bad[..len]), Err(Errno::BadMagic));
        bad[1] = 0xFF;
        assert_eq!(
            FirmwareRead::decode(&bad[..len]),
            Err(Errno::BadMagic),
            "a name that is not text"
        );
    }
}
