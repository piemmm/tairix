//! Where each field sits in a 64-bit instruction.

#[derive(Clone, Copy)]
pub(super) struct Field {
    shift: u32,
    width: u32,
}

impl Field {
    const fn new(shift: u32, width: u32) -> Self {
        Self { shift, width }
    }

    pub(super) const fn mask(self) -> u64 {
        ((1 << self.width) - 1) << self.shift
    }

    /// The field's value in `word`.
    #[allow(clippy::cast_possible_truncation)] // masked to the field, at most 21 bits
    pub(super) const fn get(self, word: u64) -> u32 {
        ((word & self.mask()) >> self.shift) as u32
    }

    /// The value of a field at most a byte wide.
    #[allow(clippy::cast_possible_truncation)] // every caller's field is a byte or narrower
    pub(super) const fn byte(self, word: u64) -> u8 {
        self.get(word) as u8
    }

    /// `value` in the field's place.
    pub(super) const fn put(self, value: u32) -> u64 {
        ((value as u64) << self.shift) & self.mask()
    }
}

pub(super) const OP_MUL: Field = Field::new(58, 6);
pub(super) const SIG: Field = Field::new(53, 5);
pub(super) const COND: Field = Field::new(46, 7);
pub(super) const MM: Field = Field::new(45, 1);
pub(super) const MA: Field = Field::new(44, 1);
pub(super) const WADDR_M: Field = Field::new(38, 6);
pub(super) const WADDR_A: Field = Field::new(32, 6);
pub(super) const OP_ADD: Field = Field::new(24, 8);
pub(super) const MUL_B: Field = Field::new(21, 3);
pub(super) const MUL_A: Field = Field::new(18, 3);
pub(super) const ADD_B: Field = Field::new(15, 3);
pub(super) const ADD_A: Field = Field::new(12, 3);
pub(super) const RADDR_A: Field = Field::new(6, 6);
pub(super) const RADDR_B: Field = Field::new(0, 6);

/// A branch's opcode: no multiply operation, and signals `0b10xxx`, whose low
/// three bits the branch's offset overlays.
pub(super) const BRANCH_SIG: Field = Field::new(56, 2);
pub(super) const BRANCH_SIG_VALUE: u32 = 0b10;
pub(super) const BRANCH_ADDR_LOW: Field = Field::new(35, 21);
pub(super) const BRANCH_COND: Field = Field::new(32, 3);
pub(super) const BRANCH_ADDR_HIGH: Field = Field::new(24, 8);
pub(super) const BRANCH_MSFIGN: Field = Field::new(21, 2);
pub(super) const BRANCH_BDU: Field = Field::new(15, 3);
pub(super) const BRANCH_UB: Field = Field::new(14, 1);
pub(super) const BRANCH_BDI: Field = Field::new(12, 2);

/// The bits a branch never reads: 23, 20 to 18, and the second read address.
pub(super) const BRANCH_RESERVED: u64 = (1 << 23) | (0b111 << 18) | RADDR_B.mask();
