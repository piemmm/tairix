//! CRC-32 as IEEE 802.3 defines it: reflected, polynomial `0xEDB8_8320`,
//! starting from all ones and complemented at the end — the checksum PNG
//! chunks, GPT headers and entry arrays, and zip and gzip members carry.
//!
//! It is a framing checksum foreign formats specify, not one TAIRiX chooses:
//! the block-integrity checksum of TAIRiX's own formats is CRC-32C
//! (`lib/crc32c`), a different polynomial. Neither is a security primitive.

#![no_std]

/// The reflected generator polynomial.
const POLY: u32 = 0xEDB8_8320;

/// The bytes folded in at once.
const SLICE: usize = 8;

/// The remainder of every byte value followed by `k` zero bytes, at `[k]`:
/// what folds a slice of bytes in at once, as Intel's slicing-by-8 does.
/// Generated at build time so no table is transcribed by hand.
const TABLES: [[u32; 256]; SLICE] = tables();

const fn tables() -> [[u32; 256]; SLICE] {
    let mut tables = [[0u32; 256]; SLICE];
    let mut byte: u32 = 0;
    while byte < 256 {
        let mut crc = byte;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ POLY
            };
            bit += 1;
        }
        tables[0][byte as usize] = crc;
        byte += 1;
    }
    let mut zeros = 1;
    while zeros < SLICE {
        let mut byte = 0;
        while byte < 256 {
            let before = tables[zeros - 1][byte];
            tables[zeros][byte] = (before >> 8) ^ tables[0][(before & 0xFF) as usize];
            byte += 1;
        }
        zeros += 1;
    }
    tables
}

/// The remainder `[k]` of the tables gives `byte` of a word.
fn remainder(zeros: usize, word: u32, byte: u32) -> u32 {
    TABLES[zeros][usize::from(word.to_le_bytes()[byte as usize])]
}

/// Advances the raw CRC-32 register `state` over `data`, inverting neither
/// side: what ARMv8's `CRC32` instructions compute, and the step every
/// checksum here takes.
#[must_use]
pub fn update(state: u32, data: &[u8]) -> u32 {
    let (slices, rest) = data.as_chunks::<SLICE>();
    let mut crc = state;
    for slice in slices {
        let low = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) ^ crc;
        let high = u32::from_le_bytes([slice[4], slice[5], slice[6], slice[7]]);
        crc = remainder(7, low, 0)
            ^ remainder(6, low, 1)
            ^ remainder(5, low, 2)
            ^ remainder(4, low, 3)
            ^ remainder(3, high, 0)
            ^ remainder(2, high, 1)
            ^ remainder(1, high, 2)
            ^ remainder(0, high, 3);
    }
    rest.iter().fold(crc, |crc, &byte| {
        (crc >> 8) ^ remainder(0, crc ^ u32::from(byte), 0)
    })
}

/// The CRC-32 of `data`.
#[must_use]
pub fn checksum(data: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(data);
    crc.finish()
}

/// A CRC-32 taken over bytes that arrive in pieces: the checksum of every
/// piece fed in, in order, is the checksum of their concatenation.
#[derive(Copy, Clone, Debug)]
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    /// A checksum over no bytes yet.
    #[must_use]
    pub const fn new() -> Self {
        Self { state: u32::MAX }
    }

    /// Fold `data` in.
    pub fn update(&mut self, data: &[u8]) {
        self.state = update(self.state, data);
    }

    /// The checksum of everything folded in.
    #[must_use]
    pub const fn finish(self) -> u32 {
        !self.state
    }
}

#[cfg(test)]
mod tests;
