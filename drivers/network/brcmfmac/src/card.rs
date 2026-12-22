//! The radio's SDIO card as the driver reaches it: the `sdio-v1` calls the
//! host serves, behind a seam a model of the dongle answers in tests.

use tairix_abi::driver::sdio::{IoOp, ReadBytes};
use tairix_abi::Errno;

/// What the card's host does for the driver.
pub trait Card {
    /// Run `ops` in order, answering the byte each direct access read; the
    /// first failure ends the batch.
    ///
    /// # Errors
    ///
    /// The host's refusal, or the fault of the operation that failed.
    fn transfer(&mut self, ops: &[IoOp]) -> Result<ReadBytes, Errno>;

    /// Enable I/O function `function`, or disable it.
    ///
    /// # Errors
    ///
    /// The host's refusal.
    fn enable_function(&mut self, function: u8, enable: bool) -> Result<(), Errno>;

    /// Set function `function`'s block size.
    ///
    /// # Errors
    ///
    /// The host's refusal.
    fn set_block_size(&mut self, function: u8, size: u16) -> Result<(), Errno>;

    /// The region the card's transfers move through.
    fn region(&mut self) -> &mut [u8];

    /// Arm the card's interrupt, if it is not armed, and wait at most
    /// `timeout_us` for it, answering whether it fired.
    ///
    /// # Errors
    ///
    /// The host's refusal.
    fn await_interrupt(&mut self, timeout_us: u32) -> Result<bool, Errno>;

    /// Arm the card's interrupt for the serve loop's wake to report.
    ///
    /// # Errors
    ///
    /// The host's refusal.
    fn arm_interrupt(&mut self) -> Result<(), Errno>;

    /// Whether the interrupt armed earlier has fired, without waiting; a
    /// fired interrupt is disarmed.
    ///
    /// # Errors
    ///
    /// The host's refusal.
    fn take_interrupt(&mut self) -> Result<bool, Errno>;
}
