//! The V3D 4.2's registers the driver drives: the hub's identity and
//! interrupts, and the core's identity, caches, interrupts, control list
//! executor, binner pool, compute shader dispatcher and activity counters,
//! with the status registers a hang report reads. Offsets and fields are read
//! from the GPL-2.0+ `v3d` driver's register header. The MMU's page of the
//! hub is the kernel's and appears nowhere here.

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

/// `N` core registers a word apart, the first at `first`.
const fn spaced<const N: usize>(first: usize) -> [Reg; N] {
    let mut regs = [core(first); N];
    let mut at = 1;
    while at < N {
        regs[at] = core(first + 4 * at);
        at += 1;
    }
    regs
}

/// The hub's AXI configuration: its longest burst in the low four bits.
pub const HUB_AXICFG: Reg = hub(0x000);
/// The hub's identity: the technology version and revision, and the cores.
pub const HUB_IDENT1: Reg = hub(0x00c);
/// The hub's interrupts raised, masked or not.
pub const HUB_INT_STS: Reg = hub(0x050);
/// Writing a bit clears that hub interrupt.
pub const HUB_INT_CLR: Reg = hub(0x058);
/// Writing a bit masks that hub interrupt.
pub const HUB_INT_MSK_SET: Reg = hub(0x060);

/// Every hub interrupt the 4.2 raises: the MMU's three, its error, and the
/// TFU's two.
pub const HUB_INT_ALL: u32 = 0x3f;

/// The core's identity: its slices and the QPUs each holds.
pub const CTL_IDENT1: Reg = core(0x004);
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

/// The binning thread's state: whether it runs, and its errors.
pub const CLE_CT0CS: Reg = core(0x100);
/// The rendering thread's state.
pub const CLE_CT1CS: Reg = core(0x104);
/// The address the binning thread reads next.
pub const CLE_CT0CA: Reg = core(0x110);
/// The address the rendering thread reads next.
pub const CLE_CT1CA: Reg = core(0x114);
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

/// Where the binner allocates its tile lists next, then the bytes left there.
pub const PTB_BPCA: Reg = core(0x300);
/// See [`PTB_BPCA`].
pub const PTB_BPCS: Reg = core(0x304);
/// The binner's overflow pool: its base, then its size.
pub const PTB_BPOA: Reg = core(0x308);
/// See [`PTB_BPOA`].
pub const PTB_BPOS: Reg = core(0x30c);

/// The activity counters counting, one bit each.
pub const PCTR_EN: Reg = core(0x650);
/// Writing a bit zeroes that counter.
pub const PCTR_CLR: Reg = core(0x654);
/// The counters that wrapped, one bit each: writing a bit clears it.
pub const PCTR_OVERFLOW: Reg = core(0x658);
/// What each counter counts: four counters' sources a register, a byte
/// apart, the first counter's lowest.
pub const PCTR_SRC: [Reg; 8] = spaced(0x660);
/// Each counter's count.
pub const PCTR: [Reg; 32] = spaced(0x680);

/// The core's memory protection unit, which every access it makes passes:
/// its reads and writes outstanding, and whether it refused one.
pub const GMP_STATUS: Reg = core(tairix_partids::bcm2711::V3D_GMP_STATUS);
/// Its protection, and a request to stop the core's traffic.
pub const GMP_CFG: Reg = core(0x804);
/// The address of the access it last refused.
pub const GMP_VIO_ADDR: Reg = core(0x808);

/// The compute shader dispatcher's state: the jobs it has completed, and
/// whether one runs and one is queued.
pub const CSD_STATUS: Reg = core(0x900);
/// The compute shader dispatcher's next job, its seven configuration words:
/// writing the first starts it.
pub const CSD_QUEUED_CFG: [Reg; 7] = spaced(0x904);
/// The configuration of the job it runs, its fifth word moving as the job's
/// batches are handed out.
pub const CSD_CURRENT_CFG: [Reg; 7] = spaced(0x920);
/// The workgroup it hands out next: its x, its place in its supergroup and
/// its first invocation.
pub const CSD_CURRENT_ID0: Reg = core(0x93c);
/// See [`CSD_CURRENT_ID0`]: its z and y.
pub const CSD_CURRENT_ID1: Reg = core(0x940);

/// The front-end pipeline's debug state.
pub const ERR_FDBGO: Reg = core(0xf04);
/// See [`ERR_FDBGO`].
pub const ERR_FDBGB: Reg = core(0xf08);
/// The front-end pipeline's stalls.
pub const ERR_FDBGS: Reg = core(0xf10);
/// The core's sticky errors.
pub const ERR_STAT: Reg = core(0xf20);

/// [`CLE_CT0QTS`]'s bit naming its address the tile state's.
pub const QTS_ENABLE: u32 = 1 << 1;

/// A rendering list reached its end.
pub const INT_FRDONE: u32 = 1 << 0;
/// A binning list reached its end.
pub const INT_FLDONE: u32 = 1 << 1;
/// The binner wants more memory than its pool holds.
pub const INT_OUTOMEM: u32 = 1 << 2;
/// A compute job ran to its end.
pub const INT_CSDDONE: u32 = 1 << 7;
/// Every core interrupt the driver serves; the rest stay masked.
pub const INT_SERVED: u32 = INT_FRDONE | INT_FLDONE | INT_OUTOMEM | INT_CSDDONE;
/// Every core interrupt the 4.2 raises: the eight of its low byte and the
/// QPUs' twelve.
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

/// The bytes of VPM [`CTL_IDENT1`] states.
#[must_use]
pub const fn vpm_bytes(word: u32) -> u32 {
    (word >> 28) * (8 << 10)
}

/// The QPUs [`CTL_IDENT1`] states: its slices, each of the QPUs it states.
#[must_use]
pub const fn qpus(word: u32) -> u32 {
    ((word >> 4) & 0xf) * ((word >> 8) & 0xf)
}
