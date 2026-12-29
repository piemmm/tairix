//! Where a session keeps each part of its address space
//! (`plans/RISCOS-EMULATOR.md` §3, §12).
//!
//! A session is made with one of three layouts. The shared one admits 26-bit
//! code, so everything such code can be handed lies below 64 MiB: the RMA,
//! the system heap, the stacks and the host pages at the top of that window,
//! the screen's place below them, the areas 26-bit callers make below that,
//! and application space under those; but for the desktop's screen memory,
//! which a desktop outgrows the window for. Another is for a session whose
//! program is 32-bit: application space to 512 MiB and everything shared
//! above it, and 26-bit code refused.
//! The third is machine mode's: an Archimedes's under RISC OS 3.1, where
//! software that drives the chips hard-codes it.

use core::ops::Range;

use super::{Bits, FONT_CACHE};

/// The bottom of application space, where every task's slot starts.
pub const APPLICATION: u32 = 0x8000;
/// The top of the 26-bit address space.
pub const WINDOW_TOP: u32 = 0x0400_0000;
/// Zero page's size: the kernel workspace software reads, the processor
/// vectors at its start, and the VDU driver's workspace from &1000.
pub const ZERO_PAGE_SIZE: u32 = 0x4000;
/// Where the 32-bit profile has its vectors, and zero page with them.
pub const HIGH_ZERO_PAGE: u32 = 0xFFFF_0000;
/// ScratchSpace, the workspace modules borrow while a call lasts.
pub const SCRATCH: Range<u32> = 0x4000..0x8000;
/// The 32-bit profile's page at zero: read-only, so a pointer through null
/// finds nothing it may change.
pub const COMPATIBILITY: Range<u32> = 0..0x1000;

/// How far above its stack chunk's base a C program's stack limit lies, which
/// it is entered with in R10: a module's C code has the supervisor stack for
/// its first chunk.
pub const STACK_LIMIT_ABOVE: u32 = 560;

/// Each processor mode's stack: where it lies, its top being where it
/// starts.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Stacks {
    /// Supervisor mode's: starting a mebibyte, at whose base a module's C
    /// code keeps its static data's relocations.
    pub supervisor: Range<u32>,
    /// IRQ mode's.
    pub irq: Range<u32>,
    /// Abort mode's.
    pub abort: Range<u32>,
    /// Undefined mode's.
    pub undefined: Range<u32>,
}

impl Stacks {
    /// Every stack.
    #[must_use]
    pub const fn all(&self) -> [&Range<u32>; 4] {
        [&self.supervisor, &self.irq, &self.abort, &self.undefined]
    }
}

/// Where every context's own screen memory lies, one context's at a time:
/// a context set aside leaves its screen there until another's needs the
/// place.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ScreenPlace {
    /// Mapped twice, the copies meeting at the range's middle, so a screen
    /// turned by a hardware scroll reads on unbroken, as RISC OS 5 maps it.
    Doubled(Range<u32>),
    /// A machine's: mapped once, ending at the range's end, on the frames
    /// from zero, as its video DMA reads them.
    Machine(Range<u32>),
}

impl ScreenPlace {
    /// The addresses it reserves.
    #[must_use]
    pub const fn range(&self) -> &Range<u32> {
        match self {
            Self::Doubled(range) | Self::Machine(range) => range,
        }
    }

    /// The most screen memory it holds.
    #[must_use]
    pub const fn most(&self) -> u32 {
        match self {
            Self::Doubled(range) => (range.end - range.start) / 2,
            Self::Machine(range) => range.end - range.start,
        }
    }

    /// The machine's video memory, which nothing but its screen uses: all
    /// a screen may hold, as on a Risc PC; none on a machine of MEMC's,
    /// whose screen is in its RAM.
    #[must_use]
    pub const fn video(&self) -> u32 {
        match self {
            Self::Doubled(_) => self.most(),
            Self::Machine(_) => 0,
        }
    }
}

/// A place a machine's RISC OS keeps one of its own areas at.
#[derive(Debug)]
pub struct Kept {
    /// The area's number.
    pub number: u32,
    /// Where it lies, growing up from the start, its most the range's
    /// length.
    pub place: Range<u32>,
}

/// One of the layouts a session is made with.
#[derive(Debug)]
pub struct Layout {
    /// Whether a 26-bit program may run.
    pub admits_26bit: bool,
    /// The highest a 26-bit slot's top may reach; nothing in a layout that
    /// admits no 26-bit code.
    pub top_26bit: u32,
    /// The highest a 32-bit slot's top may reach.
    pub top_32bit: u32,
    /// The RMA, growing up from the start.
    pub rma: Range<u32>,
    /// The system heap, growing up from the start.
    pub system_heap: Range<u32>,
    /// The stacks, each with an unmapped page below it to catch an overflow.
    pub stacks: Stacks,
    /// The host pages.
    pub host: Range<u32>,
    /// Where the areas 26-bit callers make are placed, downward from the top:
    /// the window between 26-bit application space and the shared parts. A
    /// 32-bit slot grows into it only while no 26-bit code is resident.
    pub window: Option<Range<u32>>,
    /// Where every other dynamic area is placed, upward from the start or
    /// the application-space limit, around the kernel's parts within it.
    pub areas: Range<u32>,
    /// Where each context's own screen lies.
    pub screen: ScreenPlace,
    /// A machine's: the places its RISC OS keeps some of its own areas at,
    /// each made there rather than among the rest.
    pub kept: &'static [Kept],
    /// A machine's physically mapped RAM: every frame by number from its
    /// start, repeated through it, the privileged modes' alone.
    pub physical: Option<Range<u32>>,
    /// The frames from zero a machine's video DMA reaches, which allocation
    /// leaves to the screen while it can.
    pub dma_frames: u32,
}

impl Layout {
    /// The addressing the kernel's own callers take: 26-bit where the layout
    /// admits it.
    #[must_use]
    pub const fn kernel_bits(&self) -> Bits {
        if self.admits_26bit {
            Bits::Bit26
        } else {
            Bits::Bit32
        }
    }
}

/// The shared session's layout, 26-bit code welcome.
///
/// Application space reaches 28 MiB for a 26-bit task, as on the RiscPC. The
/// window's other 36 MiB is shared out: 10 MiB for 26-bit callers' areas, 4
/// MiB for the screen, 16 MiB for the RMA, 4 MiB for the system heap, a
/// mebibyte of stacks and one of host pages.
pub static SHARED: Layout = Layout {
    admits_26bit: true,
    top_26bit: 0x01C0_0000,
    top_32bit: 0x0260_0000,
    rma: 0x02A0_0000..0x03A0_0000,
    system_heap: 0x03A0_0000..0x03DF_F000,
    stacks: Stacks {
        irq: 0x03E0_E000..0x03E1_0000,
        supervisor: 0x03E0_0000..0x03E0_8000,
        abort: 0x03E2_E000..0x03E3_0000,
        undefined: 0x03E3_E000..0x03E4_0000,
    },
    host: 0x03F0_0000..WINDOW_TOP,
    window: Some(0x01C0_0000..0x0260_0000),
    areas: WINDOW_TOP..0xFA00_0000,
    screen: ScreenPlace::Doubled(0x0260_0000..0x02A0_0000),
    kept: &[],
    physical: None,
    dma_frames: 0,
};

/// The layout for a session whose program declares 32-bit.
pub static RISC_OS_5: Layout = Layout {
    admits_26bit: false,
    top_26bit: 0,
    top_32bit: 0x2000_0000,
    rma: 0x2000_0000..0x3000_0000,
    system_heap: 0x3000_0000..0x3200_0000,
    stacks: Stacks {
        irq: 0xFA10_0000..0xFA10_2000,
        supervisor: 0xFA20_0000..0xFA20_8000,
        abort: 0xFA30_0000..0xFA30_2000,
        undefined: 0xFA40_0000..0xFA40_2000,
    },
    host: 0xFC00_0000..0xFD00_0000,
    window: None,
    areas: WINDOW_TOP..0xFA00_0000,
    screen: ScreenPlace::Doubled(0x3200_0000..0x3300_0000),
    kept: &[],
    physical: None,
    dma_frames: 0,
};

/// Where an Archimedes's MEMC puts physically mapped RAM, which only the
/// privileged modes reach.
pub const ARCHIMEDES_PHYSICAL: Range<u32> = 0x0200_0000..0x0300_0000;
/// The most screen memory RISC OS gives a MEMC machine: video DMA's half
/// mebibyte, less the cursor's and sound's buffers.
pub const MEMC_SCREEN_MOST: u32 = 480 * 1024;
/// The RAM a lone `MEMC1a` addresses: 128 pages of 32 KiB.
pub const MEMC_RAM: u32 = 128 * 32 * 1024;
/// The bytes MEMC's video DMA address generators reach, from frame zero.
pub const MEMC_DMA_REACH: u32 = 0x8_0000;

/// Machine mode's layout: an Archimedes's under RISC OS 3.1, as the VLSI ARM
/// family data manual maps MEMC's space. Logical RAM is the bottom 32 MiB:
/// application space to 16 MiB, the areas above it, the RMA at &1800000, and
/// screen memory ending where physically mapped RAM begins, on the frames
/// from zero that video DMA reaches. The chips answer above that, and the
/// host pages lie in high ROM.
pub static ARCHIMEDES: Layout = Layout {
    admits_26bit: true,
    top_26bit: 0x0100_0000,
    top_32bit: 0x0100_0000,
    rma: 0x0180_0000..0x01C0_0000,
    system_heap: 0x01C0_0000..0x01CF_F000,
    stacks: Stacks {
        irq: 0x01D0_E000..0x01D1_0000,
        supervisor: 0x01D0_0000..0x01D0_8000,
        abort: 0x01D2_E000..0x01D3_0000,
        undefined: 0x01D3_E000..0x01D4_0000,
    },
    host: 0x0380_0000..0x0390_0000,
    window: None,
    areas: 0x0100_0000..0x0180_0000,
    screen: ScreenPlace::Machine(
        ARCHIMEDES_PHYSICAL.start - MEMC_SCREEN_MOST..ARCHIMEDES_PHYSICAL.start,
    ),
    // The font cache at 30 MiB, a mebibyte at most, as RISC OS 3.1's memory
    // map has it: above the system heap, apart from the other areas.
    kept: &[Kept {
        number: FONT_CACHE,
        place: 0x01E0_0000..0x01F0_0000,
    }],
    physical: Some(ARCHIMEDES_PHYSICAL),
    dma_frames: MEMC_DMA_REACH / tairix_riscos_arm::mmu::PAGE_SIZE,
};

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use tairix_riscos_arm::mmu::PAGE_SIZE;

    fn disjoint(parts: &[Range<u32>]) -> bool {
        parts.iter().enumerate().all(|(i, a)| {
            parts[i + 1..]
                .iter()
                .all(|b| a.end <= b.start || b.end <= a.start)
        })
    }

    #[test]
    fn every_part_of_each_layout_is_whole_pages_and_apart() {
        for layout in [&SHARED, &RISC_OS_5, &ARCHIMEDES] {
            let [s, i, a, u] = layout.stacks.all();
            let mut parts = vec![
                APPLICATION..layout.top_32bit.max(layout.top_26bit),
                layout.rma.clone(),
                layout.system_heap.clone(),
                // A stack's guard page below it.
                s.start - PAGE_SIZE..s.end,
                i.start - PAGE_SIZE..i.end,
                a.start - PAGE_SIZE..a.end,
                u.start - PAGE_SIZE..u.end,
                layout.host.clone(),
                HIGH_ZERO_PAGE..HIGH_ZERO_PAGE + ZERO_PAGE_SIZE,
            ];
            parts.extend(layout.window.clone());
            parts.push(layout.screen.range().clone());
            parts.extend(layout.kept.iter().map(|kept| kept.place.clone()));
            parts.extend(layout.physical.clone());
            if let Some(window) = &layout.window {
                // The window is where 32-bit slots may grow: apart from all
                // but application space, which it continues.
                assert_eq!(window.start, layout.top_26bit);
                assert_eq!(window.end, layout.top_32bit);
                parts[0] = APPLICATION..window.start;
            }
            for part in &parts {
                assert!(
                    part.start % PAGE_SIZE == 0 && part.end % PAGE_SIZE == 0,
                    "{part:X?}"
                );
                assert!(part.start < part.end, "{part:X?}");
            }
            assert!(disjoint(&parts), "{layout:X?}");
            // Areas are placed around the RMA and system heap, never over
            // the rest.
            let [s, i, a, u] = layout.stacks.all();
            for part in [s, i, a, u, &layout.host] {
                assert!(
                    part.end <= layout.areas.start || layout.areas.end <= part.start,
                    "{part:X?}"
                );
            }
        }
    }

    /// A module's C code finds its static data's relocations at the base
    /// of the supervisor stack, which it takes to be the stack pointer
    /// rounded down to a mebibyte, as every RISC OS lays the stack out.
    #[test]
    fn the_supervisor_stack_starts_a_mebibyte_its_pointer_never_leaves() {
        const MEBIBYTE: u32 = 0x10_0000;
        for layout in [&SHARED, &RISC_OS_5, &ARCHIMEDES] {
            let stack = &layout.stacks.supervisor;
            assert_eq!(stack.start % MEBIBYTE, 0, "{stack:X?}");
            assert_eq!((stack.end - 1) & !(MEBIBYTE - 1), stack.start, "{stack:X?}");
        }
    }

    #[test]
    fn what_26bit_code_is_handed_lies_below_64_mib() {
        let shared = &SHARED;
        for part in [
            &shared.rma,
            &shared.system_heap,
            &shared.host,
            &shared.stacks.supervisor,
            &shared.stacks.irq,
            &shared.stacks.abort,
            &shared.stacks.undefined,
            shared.screen.range(),
        ] {
            assert!(part.end <= WINDOW_TOP, "{part:X?}");
        }
        assert_eq!(
            shared.top_26bit - APPLICATION,
            28 * 1024 * 1024 - APPLICATION
        );
        assert!(!RISC_OS_5.admits_26bit);
        assert_eq!(RISC_OS_5.top_32bit, 512 * 1024 * 1024);
        assert_eq!(RISC_OS_5.kernel_bits(), Bits::Bit32);
        assert_eq!(shared.kernel_bits(), Bits::Bit26, "26-bit where admitted");
    }

    #[test]
    fn machine_mode_lays_logical_ram_out_as_an_archimedes_under_risc_os_3_1() {
        let machine = &ARCHIMEDES;
        assert_eq!(machine.kernel_bits(), Bits::Bit26);
        assert_eq!(machine.rma.start, 0x0180_0000);
        assert_eq!(
            machine.screen,
            ScreenPlace::Machine(0x01F8_8000..0x0200_0000),
            "logical RAM's top"
        );
        assert_eq!(machine.physical, Some(0x0200_0000..0x0300_0000));
        assert!(
            matches!(machine.kept, [Kept { number: FONT_CACHE, place }]
                if *place == (0x01E0_0000..0x01F0_0000)),
            "the font cache's own mebibyte at 30 MiB"
        );
        assert_eq!(
            machine.dma_frames * PAGE_SIZE,
            512 * 1024,
            "MEMC's DMA reach"
        );
        assert!(
            0x0380_0000 <= machine.host.start && machine.host.end <= WINDOW_TOP,
            "the host pages are its high ROM"
        );
        for part in machine.stacks.all().into_iter().chain([
            &machine.rma,
            &machine.system_heap,
            &machine.areas,
        ]) {
            assert!(part.end <= 0x0200_0000, "logical RAM: {part:X?}");
        }
        assert!(machine.top_26bit <= machine.areas.start && machine.window.is_none());
        for layout in [&SHARED, &RISC_OS_5] {
            assert!(matches!(layout.screen, ScreenPlace::Doubled(_)) && layout.physical.is_none());
        }
    }
}
