//! Bits taken least significant first from an [`Input`], as squeezing and
//! PKZIP's imploding pack them.

use crate::Input;

#[derive(Default)]
pub(crate) struct Bits {
    held: u64,
    count: u32,
}

impl Bits {
    /// The next `n` bits, at most 32, or `None` where the input ends first.
    pub(crate) fn take(&mut self, input: &mut dyn Input, n: u32) -> Option<u32> {
        while self.count < n {
            self.held |= u64::from(input.byte()?) << self.count;
            self.count += 8;
        }
        let value = self.held & ((1 << n) - 1);
        self.held >>= n;
        self.count -= n;
        u32::try_from(value).ok()
    }
}
