//! Where each field sits in a 64-bit instruction.

pub(super) use crate::field::Field;

use super::Reg;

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
