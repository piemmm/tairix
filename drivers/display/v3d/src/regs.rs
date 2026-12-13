//! The V3D 4.2's registers the driver drives: the hub's identity and
//! interrupts, and the core's caches, interrupts, control list executor and
//! binner pool. Offsets and fields are read from the GPL-2.0+ `v3d` driver's
//! register header. The MMU's page of the hub is the kernel's and appears
//! nowhere here.

use tairix_abi::memory::PAGE_SIZE;

/// One of the GPU's two register windows.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Window {
    /// The hub, shared by the cores: the first page of the node's `hub`.
    Hub,
    /// Core 0: the first page of the node's `core0`.
    Core,
}

/// The bytes of each window the driver maps: every register it drives lies in
/// its window's first page.
pub const WINDOW_BYTES: usize = PAGE_SIZE;

/// A register: its window and its offset there.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Reg {
    /// Its window.
    pub window: Window,
    /// Its byte offset in the window.
    pub offset: usize,
}

const fn hub(offset: usize) -> Reg {
    Reg {
        window: Window::Hub,
        offset,
    }
}

const fn core(offset: usize) -> Reg {
    Reg {
        window: Window::Core,
        offset,
    }
}

/// The hub's identity: the technology version and revision, and the cores.
pub const HUB_IDENT1: Reg = hub(0x00c);
/// Writing a bit clears that hub interrupt.
pub const HUB_INT_CLR: Reg = hub(0x058);
/// Writing a bit masks that hub interrupt.
pub const HUB_INT_MSK_SET: Reg = hub(0x060);

/// Every hub interrupt the 4.2 raises: the MMU's three, its error, and the
/// TFU's two.
pub const HUB_INT_ALL: u32 = 0x3f;

/// The slice caches' invalidation: the TMU's two, the uniforms' and the
/// instructions', four bits each, one a slice.
pub const CTL_SLCACTL: Reg = core(0x024);
/// The texture L2 cache's control.
pub const CTL_L2TCACTL: Reg = core(0x030);
/// The first and last address an L2T flush covers.
pub const CTL_L2TFLSTA: Reg = core(0x034);
/// See [`CTL_L2TFLSTA`].
pub const CTL_L2TFLEND: Reg = core(0x038);
/// The core's interrupts.
pub const CTL_INT_STS: Reg = core(0x050);
/// Writing a bit clears that interrupt.
pub const CTL_INT_CLR: Reg = core(0x058);
/// Writing a bit masks that interrupt.
pub const CTL_INT_MSK_SET: Reg = core(0x060);
/// Writing a bit unmasks that interrupt.
pub const CTL_INT_MSK_CLR: Reg = core(0x064);

/// The binning thread's tile state data array, with [`QTS_ENABLE`].
pub const CLE_CT0QTS: Reg = core(0x15c);
/// The binning thread's list: its base, then its end, whose write starts it.
pub const CLE_CT0QBA: Reg = core(0x160);
/// The rendering thread's list base.
pub const CLE_CT1QBA: Reg = core(0x164);
/// The binning thread's list end.
pub const CLE_CT0QEA: Reg = core(0x168);
/// The rendering thread's list end.
pub const CLE_CT1QEA: Reg = core(0x16c);
/// The binning thread's tile allocation memory: its base, then its size.
pub const CLE_CT0QMA: Reg = core(0x170);
/// See [`CLE_CT0QMA`].
pub const CLE_CT0QMS: Reg = core(0x174);

/// The binner's overflow pool: its base, then its size.
pub const PTB_BPOA: Reg = core(0x308);
/// See [`PTB_BPOA`].
pub const PTB_BPOS: Reg = core(0x30c);

/// [`CLE_CT0QTS`]'s bit naming its address the tile state's.
pub const QTS_ENABLE: u32 = 1 << 1;

/// A rendering list reached its end.
pub const INT_FRDONE: u32 = 1 << 0;
/// A binning list reached its end.
pub const INT_FLDONE: u32 = 1 << 1;
/// The binner wants more memory than its pool holds.
pub const INT_OUTOMEM: u32 = 1 << 2;
/// Every core interrupt the driver serves; the rest stay masked.
pub const INT_SERVED: u32 = INT_FRDONE | INT_FLDONE | INT_OUTOMEM;
/// Every core interrupt the 4.2 raises: those served, the QPUs', the
/// performance counters', the GMP's and the CSD's.
pub const INT_ALL: u32 = 0x0fff_00ff;

/// [`CTL_L2TCACTL`]: a flush running, or one asked for.
pub const L2TCACTL_L2TFLS: u32 = 1 << 0;
/// [`CTL_L2TCACTL`]'s flush mode: drop every line.
pub const L2TCACTL_FLUSH: u32 = 0 << 1;
/// [`CTL_L2TCACTL`]'s flush mode: write dirty lines back, keeping them.
pub const L2TCACTL_CLEAN: u32 = 2 << 1;
/// [`CTL_L2TCACTL`]: the TMU's write combiner emptying, or asked to.
pub const L2TCACTL_TMUWCF: u32 = 1 << 8;

/// [`CTL_SLCACTL`] invalidating every slice cache of every slice.
pub const SLCACTL_ALL: u32 = 0x0f0f_0f0f;

/// The 4.2's technology version and revision, as [`HUB_IDENT1`] holds them.
pub const VERSION: (u32, u32) = (4, 2);

/// The technology version, revision and core count [`HUB_IDENT1`] states.
#[must_use]
pub const fn ident(word: u32) -> ((u32, u32), u32) {
    ((word & 0xf, (word >> 4) & 0xf), (word >> 8) & 0xf)
}
