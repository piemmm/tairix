//! The SDIO card's own protocol: its commands, their arguments and responses,
//! the common registers (CCCR), each function's registers (FBR), and the card
//! information structure (CIS) the card describes itself in.
//!
//! Reference: SD Specifications Part E1, SDIO Simplified Specification v3.00:
//! initialization (spec §3); `CMD52`, `CMD53`, R4 and R5 (spec §5); the CCCR
//! (spec §6.9); the FBR (spec §6.10); the CIS tuples (spec §16).

use tairix_abi::DriverError;
use tairix_sdhci::command::{Command, ResponseKind};

/// `CMD0`: every card to the idle state; an I/O-only card ignores it.
pub const GO_IDLE_STATE: Command = Command::new(0, ResponseKind::None);
/// `CMD3`: the card publishes its relative address (R6).
pub const SEND_RELATIVE_ADDR: Command = Command::new(3, ResponseKind::Short);
/// `CMD5`: the card's I/O operating conditions (R4, which carries no CRC).
pub const IO_SEND_OP_COND: Command = Command::new(5, ResponseKind::ShortNoCrc);
/// `CMD7`: select the addressed card (R1; an I/O card holds no busy).
pub const SELECT_CARD: Command = Command::new(7, ResponseKind::Short);
/// `CMD52`: one register (R5).
pub const IO_RW_DIRECT: Command = Command::new(52, ResponseKind::Short);
/// `CMD53`: a run of bytes or blocks (R5, moves data).
pub const IO_RW_EXTENDED: Command = Command::data(53, ResponseKind::Short);

/// R4 bit 31: the card has finished powering up.
pub const R4_READY: u32 = 1 << 31;
/// R4 bits `[30:28]`: how many I/O functions the card has.
const R4_FUNCTIONS_SHIFT: u32 = 28;
/// R4 bits `[23:0]`: the voltages the card takes.
pub const R4_OCR: u32 = 0x00FF_FFFF;
/// The OCR window of a 3.3 V supply: 3.2–3.3 V and 3.3–3.4 V.
pub const OCR_3V3: u32 = 0x0030_0000;

/// The number of I/O functions an R4 response states.
#[must_use]
pub const fn r4_functions(r4: u32) -> u8 {
    ((r4 >> R4_FUNCTIONS_SHIFT) & 0b111) as u8
}

/// R5 flag: the previous command's CRC failed.
const R5_COM_CRC_ERROR: u32 = 1 << 15;
/// R5 flag: the command is illegal in the card's state.
const R5_ILLEGAL_COMMAND: u32 = 1 << 14;
/// R5 flag: a general error.
const R5_ERROR: u32 = 1 << 11;
/// R5 flag: no such function.
const R5_FUNCTION_NUMBER: u32 = 1 << 9;
/// R5 flag: the argument is out of the function's range.
const R5_OUT_OF_RANGE: u32 = 1 << 8;

/// What an R5 response's flags report wrong, if anything.
///
/// # Errors
///
/// [`DriverError::TransferCorrupted`] for a CRC failure, [`DriverError::OutOfRange`]
/// for an illegal command, a function the card lacks, or an argument out of
/// range, and [`DriverError::DeviceFault`] for the general error.
pub const fn r5_status(r5: u32) -> Result<u8, DriverError> {
    if r5 & R5_COM_CRC_ERROR != 0 {
        Err(DriverError::TransferCorrupted)
    } else if r5 & (R5_ILLEGAL_COMMAND | R5_FUNCTION_NUMBER | R5_OUT_OF_RANGE) != 0 {
        Err(DriverError::OutOfRange)
    } else if r5 & R5_ERROR != 0 {
        Err(DriverError::DeviceFault)
    } else {
        Ok((r5 & 0xFF) as u8)
    }
}

/// The relative address an R6 response publishes, in place for `CMD7`.
#[must_use]
pub const fn r6_address(r6: u32) -> u32 {
    r6 & 0xFFFF_0000
}

/// The `CMD52` argument reading or writing one register.
#[must_use]
pub const fn direct_arg(function: u8, address: u32, write: Option<u8>, read_back: bool) -> u32 {
    let mut arg = ((function as u32) & 0b111) << 28 | (address & 0x1_FFFF) << 9;
    if let Some(value) = write {
        arg |= 1 << 31 | value as u32;
        if read_back {
            arg |= 1 << 27;
        }
    }
    arg
}

/// The `CMD53` argument moving `count` bytes, or blocks in block mode; a
/// byte count of 512 is spelled zero.
#[must_use]
pub const fn extended_arg(
    function: u8,
    address: u32,
    write: bool,
    blocks: bool,
    increment: bool,
    count: u16,
) -> u32 {
    (write as u32) << 31
        | ((function as u32) & 0b111) << 28
        | (blocks as u32) << 27
        | (increment as u32) << 26
        | (address & 0x1_FFFF) << 9
        | (count as u32 & 0x1FF)
}

/// CCCR: the CCCR and SDIO revisions.
pub const CCCR_REVISION: u32 = 0x00;
/// CCCR: the I/O function enables.
pub const CCCR_IO_ENABLE: u32 = 0x02;
/// CCCR: the I/O functions that are ready.
pub const CCCR_IO_READY: u32 = 0x03;
/// CCCR: the I/O abort register; bit 3 resets the card's I/O.
pub const CCCR_ABORT: u32 = tairix_abi::driver::sdio::CCCR_ABORT;
/// The abort register's I/O reset.
pub const ABORT_RESET: u8 = 1 << 3;
/// CCCR: the bus interface control; bits `[1:0]` the bus width.
pub const CCCR_BUS_INTERFACE: u32 = 0x07;
/// The bus interface control's width field.
const BUS_WIDTH: u8 = 0b11;
/// The bus interface control's 4-bit width.
const BUS_WIDTH_4BIT: u8 = 0b10;
/// CCCR: the card capability.
pub const CCCR_CARD_CAPABILITY: u32 = 0x08;
/// Card capability: a low-speed card, held to 400 kHz.
const CAPABILITY_LOW_SPEED: u8 = 1 << 6;
/// Card capability: a low-speed card that has the 4-bit bus.
const CAPABILITY_LOW_SPEED_4BIT: u8 = 1 << 7;
/// CCCR: the common CIS pointer, three bytes from here.
pub const CCCR_CIS_POINTER: u32 = 0x09;
/// CCCR: the bus speed select; bit 0 says the card has High Speed.
pub const CCCR_BUS_SPEED: u32 = 0x13;
/// Bus speed: the card supports High Speed.
const SPEED_SUPPORTS_HIGH: u8 = 1 << 0;
/// Bus speed: select High Speed.
pub const SPEED_ENABLE_HIGH: u8 = 1 << 1;

/// The bus interface control with the 4-bit width selected.
#[must_use]
pub const fn four_bit(control: u8) -> u8 {
    (control & !BUS_WIDTH) | BUS_WIDTH_4BIT
}

/// Whether a card whose capability register reads `capability` is held to
/// 400 kHz.
#[must_use]
pub const fn low_speed(capability: u8) -> bool {
    capability & CAPABILITY_LOW_SPEED != 0
}

/// Whether a card whose capability register reads `capability` has the
/// 4-bit bus: every full-speed card, and a low-speed one that says so.
#[must_use]
pub const fn has_4bit(capability: u8) -> bool {
    !low_speed(capability) || capability & CAPABILITY_LOW_SPEED_4BIT != 0
}

/// Whether a card whose bus speed register reads `speed` has High Speed.
#[must_use]
pub const fn supports_high_speed(speed: u8) -> bool {
    speed & SPEED_SUPPORTS_HIGH != 0
}

/// The first register of function `function`'s FBR.
#[must_use]
pub const fn fbr(function: u8) -> u32 {
    0x100 * function as u32
}

/// FBR: the function's CIS pointer, three bytes from here.
pub const FBR_CIS_POINTER: u32 = 0x09;
/// FBR: the function's block size, two bytes from here.
pub const FBR_BLOCK_SIZE: u32 = 0x10;

/// The first address of the card's CIS area.
const CIS_FIRST: u32 = 0x1000;
/// The last address of the card's CIS area.
const CIS_LAST: u32 = 0x1_7FFF;

/// The most tuples one CIS walk reads before it gives up on a chain that never
/// ends: a defence, not a capacity. As many as 512 bytes of the shortest hold.
const CIS_TUPLES_MAX: usize = 256;

/// CIS tuple: nothing, a single byte.
const TUPLE_NULL: u8 = 0x00;
/// CIS tuple: the manufacturer's codes.
const TUPLE_MANFID: u8 = 0x20;
/// CIS tuple: a function's extension.
const TUPLE_FUNCE: u8 = 0x22;
/// CIS tuple: the end of the chain.
const TUPLE_END: u8 = 0xFF;

/// What a CIS walk found.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Cis {
    /// The manufacturer's codes, `(manufacturer, card)`, from the common CIS.
    pub identity: Option<(u16, u16)>,
    /// The largest block size the function takes, from its extension tuple.
    pub max_block: Option<u16>,
    /// The fastest transfer rate the card states, in bits per second per line,
    /// from the common CIS's extension tuple.
    pub max_rate: Option<u32>,
}

impl Cis {
    /// Whether a walk of `function`'s CIS has read every tuple it looks for.
    /// The largest block and the fastest rate come in one.
    const fn complete(&self, function: u8) -> bool {
        self.max_block.is_some() && (function != 0 || self.identity.is_some())
    }
}

/// Walk the CIS at `pointer`, reading each byte through `read`, for a
/// function's tuples when `function` is non-zero or the common ones
/// otherwise, until it has read each it looks for or the chain ends: most of
/// a card's CIS is its vendor's own.
///
/// # Errors
///
/// [`DriverError::OutOfRange`] for a pointer or a tuple outside the CIS area,
/// [`DriverError::DeviceFault`] for a chain longer than `CIS_TUPLES_MAX`,
/// or `read`'s failure.
pub fn walk_cis(
    pointer: u32,
    function: u8,
    mut read: impl FnMut(u32) -> Result<u8, DriverError>,
) -> Result<Cis, DriverError> {
    let mut cis = Cis::default();
    let mut at = pointer;
    for _ in 0..CIS_TUPLES_MAX {
        if !(CIS_FIRST..=CIS_LAST).contains(&at) {
            return Err(DriverError::OutOfRange);
        }
        let code = read(at)?;
        match code {
            TUPLE_END => return Ok(cis),
            TUPLE_NULL => {
                at += 1;
                continue;
            }
            _ => {}
        }
        if at == CIS_LAST {
            return Err(DriverError::OutOfRange);
        }
        let len = read(at + 1)?;
        // A link of 0xFF ends the chain as the end tuple does.
        if len == TUPLE_END {
            return Ok(cis);
        }
        let body = at + 2;
        if body + u32::from(len) > CIS_LAST + 1 {
            return Err(DriverError::OutOfRange);
        }
        let byte = |read: &mut dyn FnMut(u32) -> Result<u8, DriverError>, offset: u32| {
            if offset < u32::from(len) {
                read(body + offset).map(Some)
            } else {
                Ok(None)
            }
        };
        let word = |read: &mut dyn FnMut(u32) -> Result<u8, DriverError>, offset: u32| {
            Ok::<_, DriverError>(match (byte(read, offset)?, byte(read, offset + 1)?) {
                (Some(low), Some(high)) => Some(u16::from_le_bytes([low, high])),
                _ => None,
            })
        };
        match code {
            TUPLE_MANFID if function == 0 => {
                if let (Some(manufacturer), Some(card)) = (word(&mut read, 0)?, word(&mut read, 2)?)
                {
                    cis.identity = Some((manufacturer, card));
                }
            }
            TUPLE_FUNCE => match (function, byte(&mut read, 0)?) {
                (0, Some(0x00)) => {
                    cis.max_block = word(&mut read, 1)?;
                    cis.max_rate = byte(&mut read, 3)?.and_then(transfer_rate);
                }
                (1.., Some(0x01)) => cis.max_block = word(&mut read, 12)?,
                _ => {}
            },
            _ => {}
        }
        if cis.complete(function) {
            return Ok(cis);
        }
        at = body + u32::from(len);
    }
    Err(DriverError::DeviceFault)
}

/// The rate a transfer-speed byte states (the CSD's `TRAN_SPEED` form), in
/// bits per second per line; [`None`] for a reserved unit or value.
#[must_use]
pub fn transfer_rate(code: u8) -> Option<u32> {
    // The values are tenths of the unit's multiplier.
    const TENTHS: [u32; 16] = [
        0, 10, 12, 13, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 70, 80,
    ];
    let unit = match code & 0b111 {
        0 => 100_000,
        1 => 1_000_000,
        2 => 10_000_000,
        3 => 100_000_000,
        _ => return None,
    };
    let tenths = TENTHS[usize::from((code >> 3) & 0xF)];
    (tenths != 0).then(|| unit / 10 * tenths)
}

/// A function's block-size register's two bytes.
#[must_use]
pub const fn block_size_bytes(size: u16) -> [u8; 2] {
    size.to_le_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_arguments_place_every_field() {
        assert_eq!(
            direct_arg(1, 0x1_000A, None, false),
            0x1000_0000 | 0x1_000A << 9
        );
        assert_eq!(
            direct_arg(0, 0x07, Some(0x82), true),
            1 << 31 | 1 << 27 | 0x07 << 9 | 0x82
        );
        assert_eq!(
            extended_arg(2, 0x8000, true, true, false, 4),
            1 << 31 | 2 << 28 | 1 << 27 | 0x8000 << 9 | 4
        );
        assert_eq!(
            extended_arg(1, 0, false, false, true, 512) & 0x1FF,
            0,
            "512 is zero"
        );
    }

    #[test]
    fn the_responses_read_back() {
        assert_eq!(r4_functions(0x9000_0000 | OCR_3V3), 1);
        assert_eq!(r4_functions(0xB0FF_8000), 3);
        assert_eq!(r5_status(0x1043), Ok(0x43), "the io state is no fault");
        assert_eq!(r5_status(0x8000), Err(DriverError::TransferCorrupted));
        assert_eq!(r5_status(0x0200), Err(DriverError::OutOfRange));
        assert_eq!(r5_status(0x0800), Err(DriverError::DeviceFault));
        assert_eq!(r6_address(0xB368_0500), 0xB368_0000);
    }

    #[test]
    fn the_capabilities_decide_the_bus() {
        assert!(has_4bit(0x00));
        assert!(!has_4bit(CAPABILITY_LOW_SPEED));
        assert!(has_4bit(CAPABILITY_LOW_SPEED | CAPABILITY_LOW_SPEED_4BIT));
        assert_eq!(four_bit(0x81), 0x82);
        assert!(supports_high_speed(0x01));
        assert_eq!(transfer_rate(0x32), Some(25_000_000));
        assert_eq!(transfer_rate(0x5A), Some(50_000_000));
        assert_eq!(transfer_rate(0x07), None);
        assert_eq!(transfer_rate(0x02), None, "no multiplier");
    }

    fn cis_at(bytes: &[u8]) -> impl FnMut(u32) -> Result<u8, DriverError> + '_ {
        move |address| {
            bytes
                .get(address as usize - CIS_FIRST as usize)
                .copied()
                .ok_or(DriverError::OutOfRange)
        }
    }

    #[test]
    fn the_common_cis_names_the_card_and_its_limits() {
        let cis = [
            0x00, // null
            0x21, 0x02, 0x0C, 0x00, // FUNCID, skipped
            0x20, 0x04, 0xD0, 0x02, 0xA6, 0xA9, // MANFID 02d0:a9a6
            0x22, 0x04, 0x00, 0x40, 0x00, 0x32, // FUNCE: 64-byte blocks, 25 Mbit/s
            0xFF,
        ];
        let found = walk_cis(CIS_FIRST, 0, cis_at(&cis)).unwrap();
        assert_eq!(found.identity, Some((0x02d0, 0xa9a6)));
        assert_eq!(found.max_block, Some(64));
        assert_eq!(found.max_rate, Some(25_000_000));
    }

    #[test]
    fn a_functions_cis_states_its_largest_block() {
        let mut funce = [0u8; 2 + 14];
        funce[0] = 0x22;
        funce[1] = 14;
        funce[2] = 0x01;
        funce[2 + 12..2 + 14].copy_from_slice(&512u16.to_le_bytes());
        let mut cis = funce.to_vec();
        cis.push(0xFF);
        let found = walk_cis(CIS_FIRST, 2, cis_at(&cis)).unwrap();
        assert_eq!(found.max_block, Some(512));
        assert_eq!(found.identity, None);
    }

    /// Regression: a link of 0xFF was taken for a 255-byte body, and the
    /// link of a tuple at the area's last byte was read past the area.
    #[test]
    fn a_link_of_ff_ends_the_chain_and_no_link_is_read_past_the_area() {
        let cis = [
            0x20, 0x04, 0xD0, 0x02, 0xA6, 0xA9, // MANFID 02d0:a9a6
            0x21, 0xFF, // a tuple whose link ends the chain
            0x99, 0x99, // what lies past the end is never read as tuples
        ];
        let found = walk_cis(CIS_FIRST, 0, cis_at(&cis)).unwrap();
        assert_eq!(found.identity, Some((0x02d0, 0xa9a6)));

        let reads = core::cell::Cell::new(0u32);
        let last = walk_cis(CIS_LAST, 0, |address| {
            assert!(address <= CIS_LAST, "read past the area at {address:#x}");
            reads.set(reads.get() + 1);
            Ok(0x21)
        });
        assert_eq!(last, Err(DriverError::OutOfRange));
        assert_eq!(reads.get(), 1, "only the code");
    }

    #[test]
    fn a_cis_that_runs_off_its_area_or_never_ends_is_refused() {
        assert_eq!(
            walk_cis(0x0FFF, 0, |_| Ok(0xFF)),
            Err(DriverError::OutOfRange)
        );
        assert_eq!(
            walk_cis(CIS_LAST, 0, |_| Ok(0x21)),
            Err(DriverError::OutOfRange),
            "a body past the area"
        );
        let looping = [0x21, 0x00];
        assert_eq!(
            walk_cis(CIS_FIRST, 0, |address| Ok(looping[(address as usize) % 2])),
            Err(DriverError::DeviceFault)
        );
    }
}
