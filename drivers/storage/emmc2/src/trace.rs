//! What the driver reports as it works: the step it is starting, what the
//! card answered, and what the controller engine noted.
//!
//! A host that records nothing keeps [`tairix_sdhci::host::SdhciHost::trace`]'s
//! default; the bring-up tests read the records to check each step taken.

use tairix_abi::blkio::BlkReissue;
use tairix_abi::DriverError;
use tairix_sdhci::engine::Fault;
use tairix_sdhci::host::Note;

use crate::bus::{Link, Rung};
use crate::card::SCR_BYTES;
use crate::BringUpStage;

/// One report from the driver.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Trace {
    /// A negotiation attempt is starting at this rung.
    Attempt(Rung),
    /// A bring-up step is starting.
    Stage(BringUpStage),
    /// The base clock the SD clock is divided from.
    BaseClock {
        /// Its rate, in Hz.
        hz: u32,
        /// The board supplied it, rather than the capabilities register.
        from_board: bool,
    },
    /// What the controller engine noted.
    Host(Note),
    /// The card's operating conditions register, once powered up.
    Ocr(u32),
    /// The card's SCR, as it sent it.
    Scr([u8; SCR_BYTES]),
    /// A switch-function status block.
    Switch {
        /// The access modes the card offers (`CMD6` group 1 bitmap).
        access_modes: u16,
        /// The current limits it offers (group 4 bitmap).
        current_limits: u16,
        /// The access mode it reports selected.
        access_mode: u8,
    },
    /// The ADMA2 staging the transfers will use.
    Dma {
        /// Device address of the data area.
        data: u64,
        /// Device address of the descriptor table.
        table: u64,
        /// Blocks moved per command.
        stage_blocks: usize,
    },
    /// The DMA verify read differed from the data port's.
    DmaMismatch {
        /// The first byte offset that differed.
        offset: usize,
        /// What the data port read there.
        port: u8,
        /// What landed in the staging.
        dma: u8,
    },
    /// Bring-up finished on this link.
    Ready(Link),
    /// A transfer the block layer asked for failed.
    TransferFailed {
        /// It was a write.
        write: bool,
        /// Its first block.
        lba: u64,
        /// Its length, in blocks.
        blocks: u64,
        /// The step it failed at, where the controller or card said.
        fault: Option<Fault>,
        /// What it failed with.
        error: DriverError,
        /// When it may be issued again, as its recovery left the controller.
        reissue: BlkReissue,
    },
}

impl From<Note> for Trace {
    fn from(note: Note) -> Self {
        Self::Host(note)
    }
}
