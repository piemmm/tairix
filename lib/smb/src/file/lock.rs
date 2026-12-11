//! `LOCK` (MS-SMB2 §2.2.26, §2.2.27): byte-range locks taken and released on
//! an open.

use alloc::vec::Vec;

use tairix_util::flags;

use crate::file::FileId;
use crate::header::structure;
use crate::wire::{Encoder, Reader};
use crate::SmbError;

/// The most ranges one request may carry: a fixed bound on a stranger's
/// list, well past what any client locks at once.
pub const MAX_LOCKS: usize = 64;

/// One range's bytes on the wire.
const ELEMENT_LEN: usize = 24;

flags! {
    /// What a `LOCK` element does (MS-SMB2 §2.2.26.1).
    pub struct LockFlags(u32) {
        /// A shared lock.
        const SHARED = 0x0000_0001;
        /// An exclusive lock.
        const EXCLUSIVE = 0x0000_0002;
        /// Release a lock.
        const UNLOCK = 0x0000_0004;
        /// Fail rather than wait for a conflicting lock to go.
        const FAIL_IMMEDIATELY = 0x0000_0010;
    }
}

/// One range of a `LOCK` request.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LockElement {
    /// Where the range starts.
    pub offset: u64,
    /// How long it is.
    pub length: u64,
    /// What to do with it.
    pub flags: LockFlags,
}

/// A `LOCK` request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LockRequest {
    /// The lock sequence a resilient or durable open replays against.
    pub sequence: u32,
    /// The open.
    pub file_id: FileId,
    /// The ranges, at least one.
    pub elements: Vec<LockElement>,
}

impl LockRequest {
    /// Append the request's body after its header. More than [`MAX_LOCKS`]
    /// ranges, or none, latch [`SmbError::TooLarge`] or
    /// [`SmbError::Malformed`].
    pub fn encode(&self, enc: &mut Encoder) {
        if self.elements.is_empty() {
            enc.fail(SmbError::Malformed);
        } else if self.elements.len() > MAX_LOCKS {
            enc.fail(SmbError::TooLarge);
        }
        enc.u16(48);
        let count = enc.u16_of(self.elements.len());
        enc.u16(count);
        enc.u32(self.sequence);
        enc.bytes(&self.file_id);
        for element in &self.elements {
            enc.u64(element.offset);
            enc.u64(element.length);
            enc.u32(element.flags.bits());
            enc.u32(0);
        }
    }

    /// The request in `message`, header included.
    ///
    /// # Errors
    ///
    /// [`SmbError::Malformed`] for a request that is not well formed or
    /// carries no range, [`SmbError::TooLarge`] past [`MAX_LOCKS`].
    pub fn decode(message: &[u8]) -> Result<Self, SmbError> {
        let mut r = structure(message, 48)?;
        let count = usize::from(r.u16()?);
        if count == 0 {
            return Err(SmbError::Malformed);
        }
        if count > MAX_LOCKS {
            return Err(SmbError::TooLarge);
        }
        let sequence = r.u32()?;
        let file_id = r.array()?;
        let mut elements = Vec::new();
        elements
            .try_reserve_exact(count)
            .map_err(|_| SmbError::OutOfMemory)?;
        let mut ranges = Reader::new(r.bytes(count * ELEMENT_LEN)?);
        for _ in 0..count {
            let offset = ranges.u64()?;
            let length = ranges.u64()?;
            let flags = LockFlags::from_bits(ranges.u32()?);
            ranges.skip(4)?;
            elements.push(LockElement {
                offset,
                length,
                flags,
            });
        }
        Ok(Self {
            sequence,
            file_id,
            elements,
        })
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::{LockElement, LockFlags, LockRequest, MAX_LOCKS};
    use crate::header::HEADER_LEN;
    use crate::vectors;
    use crate::wire::Encoder;
    use crate::SmbError;

    fn element(offset: u64) -> LockElement {
        LockElement {
            offset,
            length: 10,
            flags: LockFlags::EXCLUSIVE.with(LockFlags::FAIL_IMMEDIATELY),
        }
    }

    #[test]
    fn a_lock_request_reads_back_every_range() {
        let request = LockRequest {
            sequence: 0x11,
            file_id: [3; 16],
            elements: vec![element(0), element(100)],
        };
        let bytes = vectors::message(|enc| request.encode(enc));
        assert_eq!(bytes.len(), HEADER_LEN + 24 + 2 * 24);
        assert_eq!(bytes[HEADER_LEN..HEADER_LEN + 4], [48, 0, 2, 0]);
        assert_eq!(LockRequest::decode(&bytes).as_ref(), Ok(&request));
    }

    #[test]
    fn a_lock_request_with_no_range_or_too_many_is_refused() {
        let mut enc = Encoder::new();
        LockRequest {
            sequence: 0,
            file_id: [0; 16],
            elements: vec![],
        }
        .encode(&mut enc);
        assert_eq!(enc.finish(), Err(SmbError::Malformed));
        let many = LockRequest {
            sequence: 0,
            file_id: [0; 16],
            elements: (0..=MAX_LOCKS as u64).map(element).collect(),
        };
        let mut enc = Encoder::new();
        many.encode(&mut enc);
        assert_eq!(enc.finish(), Err(SmbError::TooLarge));

        let one = LockRequest {
            sequence: 0,
            file_id: [0; 16],
            elements: vec![element(0)],
        };
        let bytes = vectors::message(|enc| one.encode(enc));
        let mut none = bytes.clone();
        none[HEADER_LEN + 2] = 0;
        assert_eq!(LockRequest::decode(&none), Err(SmbError::Malformed));
        let mut past = bytes.clone();
        past[HEADER_LEN + 2] = 65;
        assert_eq!(LockRequest::decode(&past), Err(SmbError::TooLarge));
        let mut short = bytes;
        short[HEADER_LEN + 2] = 2;
        assert_eq!(LockRequest::decode(&short), Err(SmbError::Malformed));
    }
}
