//! Where each field sits in a 64-bit instruction.

use super::Reg;

/// A field `WIDTH` bits wide.
#[derive(Clone, Copy)]
pub(super) struct Field<const WIDTH: u32> {
    shift: u32,
}

impl<const WIDTH: u32> Field<WIDTH> {
    const fn new(shift: u32) -> Self {
        assert!(WIDTH > 0 && shift + WIDTH <= u64::BITS);
        Self { shift }
    }

    pub(super) const fn mask(self) -> u64 {
        ((1 << WIDTH) - 1) << self.shift
    }

    /// The field's value in `word`.
    #[allow(clippy::cast_possible_truncation)] // masked to a field no wider than 32 bits
    pub(super) const fn get(self, word: u64) -> u32 {
        const { assert!(WIDTH <= u32::BITS) };
        ((word & self.mask()) >> self.shift) as u32
    }

    /// The field's value in `word`, for a field no wider than a byte.
    #[allow(clippy::cast_possible_truncation)] // a field no wider than a byte
    pub(super) const fn byte(self, word: u64) -> u8 {
        const { assert!(WIDTH <= u8::BITS) };
        self.get(word) as u8
    }

    /// `value` in the field's place, bits past its width dropped.
    pub(super) const fn put(self, value: u32) -> u64 {
        ((value as u64) << self.shift) & self.mask()
    }
}

/// The width of a read or write address, which names one register of the file.
pub(super) const ADDRESS_BITS: u32 = 6;

impl Field<ADDRESS_BITS> {
    /// The register the address in `word` names.
    pub(super) const fn reg(self, word: u64) -> Reg {
        Reg::of_address(self.byte(word))
    }
}

pub(super) const OP_MUL: Field<6> = Field::new(58);
pub(super) const SIG: Field<5> = Field::new(53);
pub(super) const COND: Field<7> = Field::new(46);
pub(super) const MM: Field<1> = Field::new(45);
pub(super) const MA: Field<1> = Field::new(44);
pub(super) const WADDR_M: Field<ADDRESS_BITS> = Field::new(38);
pub(super) const WADDR_A: Field<ADDRESS_BITS> = Field::new(32);
pub(super) const OP_ADD: Field<8> = Field::new(24);
pub(super) const MUL_B: Field<3> = Field::new(21);
pub(super) const MUL_A: Field<3> = Field::new(18);
pub(super) const ADD_B: Field<3> = Field::new(15);
pub(super) const ADD_A: Field<3> = Field::new(12);
pub(super) const RADDR_A: Field<ADDRESS_BITS> = Field::new(6);
pub(super) const RADDR_B: Field<ADDRESS_BITS> = Field::new(0);

/// A loading signal's write address and magic bit, in the condition field.
pub(super) const SIGNAL_WADDR: Field<ADDRESS_BITS> = Field::new(46);
pub(super) const SIGNAL_MAGIC: Field<1> = Field::new(52);

/// A branch's opcode: no multiply operation, and signals `0b10xxx`, whose low
/// three bits the branch's offset overlays.
pub(super) const BRANCH_SIG: Field<2> = Field::new(56);
pub(super) const BRANCH_SIG_VALUE: u32 = 0b10;
pub(super) const BRANCH_ADDR_LOW: Field<21> = Field::new(35);
pub(super) const BRANCH_COND: Field<3> = Field::new(32);
pub(super) const BRANCH_ADDR_HIGH: Field<8> = Field::new(24);
pub(super) const BRANCH_MSFIGN: Field<2> = Field::new(21);
pub(super) const BRANCH_BDU: Field<3> = Field::new(15);
pub(super) const BRANCH_UB: Field<1> = Field::new(14);
pub(super) const BRANCH_BDI: Field<2> = Field::new(12);

/// The bits a branch never reads: 23, 20 to 18, and the second read address.
pub(super) const BRANCH_RESERVED: u64 = (1 << 23) | (0b111 << 18) | RADDR_B.mask();
