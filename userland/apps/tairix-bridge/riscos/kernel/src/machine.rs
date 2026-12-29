//! Machine mode as the kernel sees it (`plans/RISCOS-EMULATOR.md` §12): the
//! machine a session models, the release its software is told it runs, and
//! the chips another crate provides, which answer where the layout maps
//! nothing.

use alloc::boxed::Box;
use core::ops::Range;

use tairix_riscos_arm::bus::Watch;
use tairix_riscos_arm::cpu::Unmodelled;
use tairix_riscos_arm::mmu::{Device, PAGE_SIZE};
use tairix_riscos_arm::profile::{Profile, ARM3};

use crate::memory::layout::{Layout, ARCHIMEDES, MEMC_RAM};
use crate::os::{Fail, Os, Unwind};
use crate::release::{Release, RISC_OS_3_10, RISC_OS_5};

/// A machine that machine mode models.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Machine {
    /// An Archimedes running RISC OS 3.1: an ARM3, `MEMC1a`, `VIDC1a` and
    /// IOC.
    Archimedes,
}

impl Machine {
    /// The release its software is told it runs.
    #[must_use]
    pub const fn release(self) -> &'static Release {
        match self {
            Self::Archimedes => &RISC_OS_3_10,
        }
    }

    /// Its RISC OS's memory layout.
    #[must_use]
    pub const fn layout(self) -> &'static Layout {
        match self {
            Self::Archimedes => &ARCHIMEDES,
        }
    }

    /// Its processor: what its 26-bit code runs on.
    #[must_use]
    pub const fn processor(self) -> &'static Profile {
        match self {
            Self::Archimedes => &ARM3,
        }
    }

    /// The RAM it has, in pages.
    #[must_use]
    pub const fn ram_pages(self) -> u32 {
        match self {
            Self::Archimedes => MEMC_RAM / PAGE_SIZE,
        }
    }

    /// What its CMOS is configured to beyond a reset's values, by logical
    /// location: a system sprite area period software `*SLoad`s into without
    /// configuring one, as such a machine's owner had.
    #[must_use]
    pub const fn configured(self) -> &'static [(u8, u8)] {
        match self {
            Self::Archimedes => &[(crate::cmos::SPRITE_SIZE, CONFIGURED_SPRITE_PAGES)],
        }
    }
}

/// The system sprite area an Archimedes in machine mode is configured with,
/// in pages: 256K.
const CONFIGURED_SPRITE_PAGES: u8 = {
    let pages = 256 * 1024 / PAGE_SIZE;
    assert!(pages < 1 << crate::cmos::PAGES_BITS);
    pages.to_le_bytes()[0]
};

/// What the chips do at each frame of the screen: latch what takes effect
/// at a vertical sync.
pub type Frame = for<'a, 'b> fn(&'a mut Os<'b>);

/// Whether the chips hold a change for the next frame.
pub type Waiting = for<'a, 'b> fn(&'a mut Os<'b>) -> bool;

/// What the chips learn of the session before guest code runs, which that
/// code's accesses to them then follow: the session's layout, or what the
/// drivers have told the video hardware since.
pub type Sync = for<'a, 'b> fn(&'a mut Os<'b>);

/// Whether the chips stopped the processor at an access to learn something
/// of the session first: it is made again once [`Sync`] has told them.
pub type Asks = for<'a, 'b> fn(&'a mut Os<'b>) -> bool;

/// What the program's placing the desktop's screen `start` bytes into its
/// memory reached of the machine it was made for: none where the session is
/// one.
pub type Placing = for<'a, 'b> fn(&'a mut Os<'b>, start: u32) -> Option<Unmodelled>;

/// The chips a session's address space answers through where its layout
/// maps nothing.
pub struct Chips {
    /// The device that answers.
    pub device: Box<dyn Device>,
    /// Where it answers.
    pub range: Range<u32>,
    /// Accesses nothing in the session models, wherever they fall.
    pub guards: &'static [Watch],
    /// What the chips do at each frame.
    pub frame: Option<Frame>,
    /// Whether they hold a change for the next.
    pub waiting: Option<Waiting>,
    /// What they learn before guest code runs.
    pub sync: Option<Sync>,
    /// Whether an access they stopped is to be made again.
    pub asks: Option<Asks>,
    /// What placing the desktop's screen reached.
    pub placing: Option<Placing>,
}

/// What the chips do at the session's turns.
#[derive(Clone, Copy, Default)]
pub(crate) struct Hooks {
    frame: Option<Frame>,
    waiting: Option<Waiting>,
    sync: Option<Sync>,
    asks: Option<Asks>,
    placing: Option<Placing>,
}

/// `chips`, if any, attached to `memory`: the hooks they leave the session.
pub(crate) fn attach(
    memory: &mut crate::memory::Memory,
    chips: Option<Chips>,
) -> Result<Hooks, crate::memory::MemoryError> {
    let Some(chips) = chips else {
        return Ok(Hooks::default());
    };
    memory.attach_chips(chips.device, chips.range, chips.guards)?;
    Ok(Hooks {
        frame: chips.frame,
        waiting: chips.waiting,
        sync: chips.sync,
        asks: chips.asks,
        placing: chips.placing,
    })
}

impl Os<'_> {
    /// The machine the session models.
    #[must_use]
    pub const fn machine(&self) -> Option<Machine> {
        self.world.machine
    }

    /// The release the session's software is told it runs.
    #[must_use]
    pub const fn release_answers(&self) -> &'static Release {
        match self.world.machine {
            Some(machine) => machine.release(),
            None => &RISC_OS_5,
        }
    }

    /// The chips' device, as the crate that made it knows it.
    pub fn chips<T: core::any::Any>(&mut self) -> Option<&mut T> {
        self.memory.device_mut::<T>()
    }

    /// The program places the screen shown `start` bytes into screen memory.
    /// One made for the Archimedes that has chosen no mode takes the
    /// desktop's for its machine's, whose memory it goes on to find and to
    /// write as that machine's lies.
    ///
    /// # Errors
    ///
    /// The unwind that stops such a program, outside machine mode.
    pub fn screen_placed(&mut self, start: u32) -> Result<(), Fail> {
        if !self.takes_desktop_for_machine() {
            return Ok(());
        }
        let reached = self
            .world
            .chips
            .placing
            .and_then(|placing| placing(self, start));
        reached.map_or(Ok(()), |reached| {
            Err(Fail::Unwind(Unwind::Unmodelled(reached)))
        })
    }

    /// A frame of the screen: what the chips latch at a vertical sync.
    pub fn vertical_sync(&mut self) {
        if let Some(frame) = self.world.chips.frame {
            frame(self);
        }
    }

    /// The frames passed latched: a machine's picture is shown as it stands
    /// then, as its video DMA begins to read it, before its program draws on.
    pub fn frame_latched(&mut self) {
        if self.world.chips.frame.is_some() {
            self.show();
        }
    }

    /// Whether the chips hold a change for the next frame, which a deadline
    /// is then given for.
    pub fn chips_waiting(&mut self) -> bool {
        self.world
            .chips
            .waiting
            .is_some_and(|waiting| waiting(self))
    }

    /// Whether the access the chips stopped the processor at is to be made
    /// again, for what [`Self::sync_chips`] tells them first.
    pub(crate) fn chips_ask(&mut self) -> bool {
        self.world.chips.asks.is_some_and(|asks| asks(self))
    }

    /// The chips told what they learn before guest code runs.
    pub(crate) fn sync_chips(&mut self) {
        if let Some(sync) = self.world.chips.sync {
            sync(self);
        }
    }
}
