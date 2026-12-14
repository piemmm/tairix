//! riscv64 device-tree access.
//!
//! The flattened-device-tree parser itself is architecture-neutral and
//! lives once in [`tairix_fdt`] (no duplication); this
//! module re-exports it so the riscv64 boot path and the QEMU integration
//! tests keep naming `tairix_arch_riscv64::fdt::Fdt`. The riscv64-specific
//! normalisation of the tree into [`tairix_abi::hwtree`] nodes lives in
//! [`crate::platform`].
//!
//! It also carries the riscv64-specific decode of a device's **PLIC**
//! interrupt line from its device-tree `interrupts` cell — the riscv64
//! analogue of the aarch64 port's `gic_device_intid`. The QEMU `virt`
//! board declares `#interrupt-cells = <1>` on the PLIC, so a device names
//! its PLIC source number directly in a single `interrupts` cell (there is
//! no GIC-style `<type number flags>` triple). The bootstrap-floor
//! virtio-MMIO discovery walks
//! ([`tairix_kernel::hwdiscovery`](../../tairix_kernel/hwdiscovery/index.html))
//! feed this decode as their per-slot `slot_irq` resolver, so an emitted
//! device node carries the PLIC line its interrupt-driven user-space driver
//! parks on — a discovered value, never a board constant.

use tairix_arch_api::CpuFeatureSet;
use tairix_fdt::{
    placed_nodes, read_int_cells, scan_translated, translated_reg, Node, PlacedNodes,
};
pub use tairix_fdt::{Fdt, FdtError};

use crate::cpufeatures::{
    features_from_isa_extensions, features_from_isa_string, runs_image, runs_image_listed,
};
use crate::sbi::HartId;

/// PLIC interrupt source `0` is the reserved "no interrupt" sentinel: a
/// device whose `interrupts` cell is `0` routes to no line. The RISC-V
/// PLIC numbers real sources from `1`.
pub const PLIC_SOURCE_NONE: u32 = 0;

/// Is `source` a routable PLIC interrupt line for a controller with
/// `ndev` sources?
///
/// A source is routable iff it is neither the [`PLIC_SOURCE_NONE`]
/// sentinel nor above the controller's discovered source count `ndev`
/// (PLIC sources are numbered `1..=ndev`). Everything else is refused so
/// a device is never bound to a line the controller cannot raise (fail
/// closed).
#[must_use]
pub fn plic_source_in_range(source: u32, ndev: u32) -> bool {
    source != PLIC_SOURCE_NONE && source <= ndev
}

/// The PLIC's `riscv,ndev` source count, read from the first PLIC node the
/// tree describes (`riscv,plic0` / `sifive,plic-1.0.0`).
///
/// [`None`] when the tree describes no PLIC node or its node carries no
/// readable `riscv,ndev` — the caller then falls back to the nonzero-only
/// check ([`plic_source_in_range`] is skipped), leaving the controller's
/// own arm-time range check as the backstop.
#[must_use]
pub fn plic_ndev(fdt: &Fdt<'_>) -> Option<u32> {
    plic_node(fdt)?.property("riscv,ndev")?.read_be_u32(0).ok()
}

/// The PLIC's phandle, read from the first PLIC node the tree describes: what
/// a device's effective `interrupt-parent` must name for its `interrupts`
/// cell to be a PLIC source.
#[must_use]
pub fn plic_phandle(fdt: &Fdt<'_>) -> Option<u32> {
    plic_node(fdt)?.phandle()
}

/// The `compatible` strings naming a PLIC.
const PLIC_COMPATIBLES: [&str; 2] = ["riscv,plic0", "sifive,plic-1.0.0"];

/// Whether `node` is a PLIC.
#[must_use]
pub fn is_plic(node: &Node<'_>) -> bool {
    PLIC_COMPATIBLES.iter().any(|name| node.is_compatible(name))
}

/// The first PLIC node the tree describes; a malformed node before it ends
/// the search.
fn plic_node<'a>(fdt: &Fdt<'a>) -> Option<Node<'a>> {
    for node in fdt.nodes() {
        let node = node.ok()?;
        if is_plic(&node) {
            return Some(node);
        }
    }
    None
}

/// The physical base and length of the PLIC register block: the first
/// `reg` window of the first PLIC node the tree describes (`riscv,plic0` /
/// `sifive,plic-1.0.0`), translated through the buses above it.
///
/// The `install_irq_dispatch` PLIC path maps the controller's registers at
/// this discovered window — values read from the firmware tree, never a
/// board constant. [`None`] when the tree describes no PLIC node or its
/// window cannot be read (the caller then wires no external-IRQ dispatch and
/// interrupt-driven bring-up fails closed).
#[must_use]
pub fn plic_window(fdt: &Fdt<'_>) -> Option<(u64, u64)> {
    scan_translated(fdt, |node, levels, depth| {
        is_plic(node).then(|| translated_reg(node, depth, levels, 0))
    })
    .flatten()
}

/// The line PLIC source `source` raises on a controller of `ndev` sources:
/// [`None`] for the reserved sentinel, or a source past the count. With no
/// count discovered any other source is taken, the controller's own
/// arm-time guard bounding it.
#[must_use]
pub fn plic_line(source: u32, ndev: Option<u32>) -> Option<u32> {
    match ndev {
        Some(ndev) => plic_source_in_range(source, ndev).then_some(source),
        None => (source != PLIC_SOURCE_NONE).then_some(source),
    }
}

/// The cause an IMSIC's `interrupts-extended` names for a hart's
/// supervisor-level interrupt file.
const SUPERVISOR_EXTERNAL: u32 = 9;

/// One interrupt file's page; a file with guest files holds its own first.
pub const FILE_PAGE: u64 = 0x1000;

/// The most guest index bits an IMSIC states (RISC-V AIA 1.0, 3.6): at most
/// 63 guest files beside a hart's own.
const MAX_GUEST_INDEX_BITS: u32 = 6;

/// The most interrupt identities an IMSIC file implements.
pub const MAX_IDENTITIES: u32 = 2047;

/// The most sources an APLIC domain has.
pub const MAX_APLIC_SOURCES: u32 = 1023;

/// Whether `node` is an APLIC domain.
#[must_use]
pub fn is_aplic(node: &Node<'_>) -> bool {
    node.is_compatible("riscv,aplic")
}

/// Whether `node` is an IMSIC.
#[must_use]
pub fn is_imsic(node: &Node<'_>) -> bool {
    node.is_compatible("riscv,imsics")
}

/// The supervisor-level interrupt file of one hart.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ImsicFile {
    /// The IMSIC's phandle, which an APLIC or host names as its MSI parent.
    pub phandle: u32,
    /// The file's page: writing an identity there raises it.
    pub page: u64,
    /// The identities it implements, `1..=ids`.
    pub ids: u32,
    /// The hart's index among the IMSIC's files, which an APLIC target names
    /// it by.
    pub hart_index: u32,
}

/// An APLIC domain delivering by MSI.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AplicDomain {
    /// The phandle devices name as their interrupt parent.
    pub phandle: u32,
    /// Its registers.
    pub base: u64,
    /// Their length.
    pub len: u64,
    /// Its sources, `1..=sources`.
    pub sources: u32,
}

/// A supervisor-level Advanced Interrupt Architecture: an APLIC domain
/// whose MSIs land in a hart's IMSIC file.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Aia {
    /// The wired sources' domain.
    pub aplic: AplicDomain,
    /// The hart's interrupt file.
    pub imsic: ImsicFile,
}

/// The APLIC domain that delivers by MSI to supervisor-level IMSIC files,
/// when the tree describes one.
#[must_use]
pub fn supervisor_aplic(fdt: &Fdt<'_>) -> Option<AplicDomain> {
    let mut walk = placed_nodes(fdt);
    while let Some(Ok(_)) = walk.next() {
        if let Some(domain) = supervisor_domain(fdt, &walk) {
            return Some(domain);
        }
    }
    None
}

/// The node `placed` last yielded as an APLIC domain delivering by MSI to
/// supervisor-level IMSIC files, its registers where the CPU reaches them.
fn supervisor_domain(fdt: &Fdt<'_>, placed: &PlacedNodes<'_>) -> Option<AplicDomain> {
    let node = placed.node()?;
    let parent = node.property("msi-parent")?.read_be_u32(0).ok()?;
    if !is_aplic(&node)
        || !fdt
            .node_by_phandle(parent)
            .is_some_and(|imsic| is_supervisor_imsic(&imsic))
    {
        return None;
    }
    let sources = node.property("riscv,num-sources")?.read_be_u32(0).ok()?;
    let (base, len) = placed.reg(0)?;
    Some(AplicDomain {
        phandle: node.phandle()?,
        base,
        len,
        sources: (1..=MAX_APLIC_SOURCES)
            .contains(&sources)
            .then_some(sources)?,
    })
}

/// The supervisor-level AIA delivering to hart `hart`: the
/// [`supervisor_aplic`] and the hart's file in the IMSIC it delivers to,
/// when its files are in one group.
#[must_use]
pub fn supervisor_aia(fdt: &Fdt<'_>, hart: HartId) -> Option<Aia> {
    let aplic = supervisor_aplic(fdt)?;
    let parent = fdt
        .node_by_phandle(aplic.phandle)?
        .property("msi-parent")?
        .read_be_u32(0)
        .ok()?;
    let intc = hart_intc(fdt, u64::from(hart.get()))?;
    let mut walk = placed_nodes(fdt);
    while let Some(Ok(node)) = walk.next() {
        if node.phandle() == Some(parent) {
            let imsic = imsic_file(&walk, intc)?;
            return Some(Aia { aplic, imsic });
        }
    }
    None
}

/// Whether `node` is an enabled IMSIC whose files are every hart's
/// supervisor level.
fn is_supervisor_imsic(node: &Node<'_>) -> bool {
    let Some(harts) = node.property("interrupts-extended") else {
        return false;
    };
    let (pairs, rest) = harts.value().as_chunks::<8>();
    is_imsic(node)
        && node.is_enabled()
        && rest.is_empty()
        && !pairs.is_empty()
        && pairs
            .iter()
            .all(|&pair| be_cell(pair, 1) == SUPERVISOR_EXTERNAL)
}

/// The file of the hart whose local controller is `intc` in the IMSIC
/// `placed` last yielded, its page where the CPU reaches it.
fn imsic_file(placed: &PlacedNodes<'_>, intc: u32) -> Option<ImsicFile> {
    let node = &placed.node()?;
    if !is_supervisor_imsic(node) {
        return None;
    }
    let harts = node.property("interrupts-extended")?;
    let hart_index = harts
        .value()
        .as_chunks::<8>()
        .0
        .iter()
        .position(|&pair| be_cell(pair, 0) == intc)?;
    let read = |name: &str| {
        node.property(name)
            .map_or(Some(0), |bits| bits.read_be_u32(0).ok())
    };
    let (groups, guests) = (
        read("riscv,group-index-bits")?,
        read("riscv,guest-index-bits")?,
    );
    let ids = node.property("riscv,num-ids")?.read_be_u32(0).ok()?;
    let (base, len) = placed.reg(0)?;
    // Past the AIA's bound a shift would drop the page's bits, folding every
    // hart onto the first.
    if guests > MAX_GUEST_INDEX_BITS {
        return None;
    }
    let offset = FILE_PAGE
        .checked_shl(guests)?
        .checked_mul(u64::try_from(hart_index).ok()?)?;
    let fits = offset.checked_add(FILE_PAGE).is_some_and(|end| end <= len);
    (groups == 0 && fits && (63..=MAX_IDENTITIES).contains(&ids)).then_some(ImsicFile {
        phandle: node.phandle()?,
        page: base.checked_add(offset)?,
        ids,
        hart_index: u32::try_from(hart_index).ok()?,
    })
}

/// The PLIC context in which hart `hart` takes supervisor external
/// interrupts: the index, in the PLIC's `interrupts-extended`, of the entry
/// naming the hart's local controller with the supervisor external cause.
/// Boards number contexts their own way (a SiFive FU740's hart 0 has a
/// machine context alone), so it is never derived from the hart id.
#[must_use]
pub fn plic_supervisor_context(fdt: &Fdt<'_>, hart: HartId) -> Option<usize> {
    let intc = hart_intc(fdt, u64::from(hart.get()))?;
    let contexts = plic_node(fdt)?.property("interrupts-extended")?;
    let (pairs, rest) = contexts.value().as_chunks::<8>();
    if !rest.is_empty() {
        return None;
    }
    pairs
        .iter()
        .position(|&pair| be_cell(pair, 0) == intc && be_cell(pair, 1) == SUPERVISOR_EXTERNAL)
}

/// A hart the kernel can run on, as the firmware tree describes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hart {
    /// Its id: the `cpu` node's `reg`.
    pub id: HartId,
    /// The extensions its ISA names that the kernel gates on.
    pub features: CpuFeatureSet,
}

/// The `mmu-type`s of a hart that translates Sv39, which the kernel runs
/// under: an Sv48 or Sv57 hart implements Sv39 as well.
const SV39_CAPABLE: [&[u8]; 3] = [b"riscv,sv39", b"riscv,sv48", b"riscv,sv57"];

/// The hart a `cpu` node describes, if the kernel can run on it: one that
/// may be started, translates Sv39, and runs the image's base ISA. Whether
/// it has a local interrupt controller is its children's to say.
fn runnable_hart(node: &Node<'_>) -> Option<Hart> {
    if !node.is_operational() {
        return None;
    }
    let mmu = node.property("mmu-type")?.iter_strings().next()?;
    if !SV39_CAPABLE.contains(&mmu) {
        return None;
    }
    let features = isa_features(node)?;
    let id = u32::try_from(read_int_cells(node.property("reg")?.value())?).ok()?;
    Some(Hart {
        id: HartId::new(id),
        features,
    })
}

/// The extensions the kernel gates on of a hart that runs the image's base
/// ISA, as its `riscv,isa-base` and `riscv,isa-extensions` state it or, in an
/// older tree, its `riscv,isa`; `None` for any other hart.
fn isa_features(node: &Node<'_>) -> Option<CpuFeatureSet> {
    fn text(bytes: &[u8]) -> Option<&str> {
        core::str::from_utf8(bytes).ok()
    }
    if let Some(extensions) = node.property("riscv,isa-extensions") {
        let base = text(node.property("riscv,isa-base")?.iter_strings().next()?)?;
        let names = || extensions.iter_strings().filter_map(text);
        return runs_image_listed(base, names()).then(|| features_from_isa_extensions(names()));
    }
    let isa = text(node.property("riscv,isa")?.iter_strings().next()?)?;
    runs_image(isa).then(|| features_from_isa_string(isa))
}

/// Hand `visit` each hart the kernel can run on, in tree order: a `/cpus`
/// `cpu` node that may be started, translates Sv39, runs the image's base
/// ISA, and has the local interrupt controller its interrupts arrive
/// through. A hart it cannot run on, such as a board's FPU-less monitor
/// core, is passed over.
///
/// # Errors
///
/// [`FdtError::Malformed`] for a malformed tree, after which `visit` is
/// called no more.
pub fn each_hart(fdt: &Fdt<'_>, mut visit: impl FnMut(Hart)) -> Result<(), FdtError> {
    let mut in_cpus = false;
    // The hart whose node is open, and whether a local controller was met
    // among its children.
    let mut open: Option<(Hart, bool)> = None;
    for node in fdt.nodes() {
        let node = node?;
        let depth = node.depth();
        if depth <= 2 {
            if let Some((hart, true)) = open.take() {
                visit(hart);
            }
        }
        match depth {
            1 => in_cpus = tairix_fdt::name_stem(node.name()) == b"cpus",
            2 if in_cpus && tairix_fdt::name_stem(node.name()) == b"cpu" => {
                open = runnable_hart(&node).map(|hart| (hart, false));
            }
            3 if node.is_compatible("riscv,cpu-intc") => {
                if let Some((_, intc)) = open.as_mut() {
                    *intc = true;
                }
            }
            _ => {}
        }
    }
    if let Some((hart, true)) = open {
        visit(hart);
    }
    Ok(())
}

/// The first `compatible` of hart `hart`'s `cpu` node: what names the part.
/// A board's first `cpu` node may be another core than the one that boots,
/// as a SiFive FU740's monitor core is.
#[must_use]
pub fn hart_compatible<'a>(fdt: &Fdt<'a>, hart: HartId) -> Option<&'a str> {
    let mut in_cpus = false;
    for node in fdt.nodes() {
        let node = node.ok()?;
        match node.depth() {
            1 => in_cpus = tairix_fdt::name_stem(node.name()) == b"cpus",
            2 if in_cpus
                && tairix_fdt::name_stem(node.name()) == b"cpu"
                && node
                    .property("reg")
                    .and_then(|reg| read_int_cells(reg.value()))
                    == Some(u64::from(hart.get())) =>
            {
                let first = node.property("compatible")?.iter_strings().next()?;
                return core::str::from_utf8(first)
                    .ok()
                    .filter(|name| !name.is_empty());
            }
            _ => {}
        }
    }
    None
}

/// The phandle of hart `hart`'s local interrupt controller: the
/// `riscv,cpu-intc` child of the `cpu` node whose `reg` is the hart id.
fn hart_intc(fdt: &Fdt<'_>, hart: u64) -> Option<u32> {
    let mut in_hart = false;
    for node in fdt.nodes() {
        let node = node.ok()?;
        match node.depth() {
            2 => {
                in_hart = tairix_fdt::name_stem(node.name()) == b"cpu"
                    && node
                        .property("reg")
                        .and_then(|reg| read_int_cells(reg.value()))
                        == Some(hart);
            }
            3 if in_hart && node.is_compatible("riscv,cpu-intc") => return node.phandle(),
            _ => {}
        }
    }
    None
}

/// Hand `visit` each register window of a device the kernel drives itself
/// that the tree names, translated through its buses: every generic ECAM
/// host's configuration region and memory windows, every RISC-V IOMMU, and
/// the interrupt controllers. What the kernel reaches from a syscall must be
/// mapped in every root, so these are the windows the direct map carries.
pub fn kernel_register_windows(fdt: &Fdt<'_>, visit: &mut dyn FnMut(u64, u64)) {
    tairix_fdt::pci::each_pci_host(fdt, |host| {
        visit(host.ecam.0, host.ecam.1);
        for window in host
            .windows()
            .filter(|window| window.space != tairix_fdt::pci::PciSpace::Io)
        {
            visit(window.cpu, window.size);
        }
    });
    let _ = tairix_fdt::bus::scan_translated(fdt, |node, levels, depth| {
        if node.is_compatible("riscv,iommu") || is_plic(node) || is_aplic(node) || is_imsic(node) {
            let entries = tairix_fdt::bus::reg_entry_count(node, depth, levels).unwrap_or(0);
            for index in 0..entries {
                if let Some((base, len)) =
                    tairix_fdt::bus::translated_reg(node, depth, levels, index)
                {
                    visit(base, len);
                }
            }
        }
        None::<()>
    });
}

fn be_cell(cells: [u8; 8], index: usize) -> u32 {
    let at = index * 4;
    u32::from_be_bytes([cells[at], cells[at + 1], cells[at + 2], cells[at + 3]])
}

#[cfg(test)]
pub(crate) mod tests {
    //! Re-export of the shared DTB test fixtures so the `platform`
    //! discovery tests and the conformance handle drive the same builder
    //! as the parser's own tests. Enabled by the
    //! `tairix-fdt/test-fixtures` feature this crate turns on in its
    //! `[dev-dependencies]`.
    pub(crate) use tairix_fdt::fixture::{virt_like, virt_like_with_virtio};

    use super::{
        plic_ndev, plic_phandle, plic_source_in_range, plic_window, Fdt, PLIC_SOURCE_NONE,
    };
    use crate::platform::Riscv64Fdt;
    use tairix_arch_api::fdtwalk::FdtPlatform;

    use crate::sbi::HartId;
    use tairix_arch_api::{CpuFeature, CpuFeatureSet};

    /// One `cpu` node of a [`harts_tree`].
    struct Cpu {
        reg: u32,
        status: Option<&'static str>,
        mmu: Option<&'static str>,
        isa: Option<&'static str>,
        /// `riscv,isa-base` and `riscv,isa-extensions`, as a newer tree has.
        listed: Option<(&'static str, &'static [&'static str])>,
        intc: bool,
    }

    /// A hart the kernel runs on, as QEMU's `virt` board describes one.
    const fn runnable(reg: u32) -> Cpu {
        Cpu {
            reg,
            status: Some("okay"),
            mmu: Some("riscv,sv39"),
            isa: Some("rv64imafdc_zicsr_zifencei"),
            listed: None,
            intc: true,
        }
    }

    /// A tree of `cpus`, each local controller phandle `0x10 + reg`, and a
    /// PLIC whose contexts are `(hart, cause)`.
    fn harts_tree(cpus: &[Cpu], contexts: &[(u32, u32)]) -> std::vec::Vec<u8> {
        let mut b = tairix_fdt::write::FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        b.begin_node("cpus");
        b.prop_u32("#address-cells", 1);
        b.prop_u32("#size-cells", 0);
        b.prop_u32("timebase-frequency", 10_000_000);
        for cpu in cpus {
            b.begin_node(&std::format!("cpu@{}", cpu.reg));
            b.prop("device_type", b"cpu\0");
            b.prop_u32("reg", cpu.reg);
            if let Some(status) = cpu.status {
                b.prop_str("status", status);
            }
            if let Some(mmu) = cpu.mmu {
                b.prop_str("mmu-type", mmu);
            }
            if let Some(isa) = cpu.isa {
                b.prop_str("riscv,isa", isa);
            }
            if let Some((base, extensions)) = cpu.listed {
                b.prop_str("riscv,isa-base", base);
                b.prop_strs("riscv,isa-extensions", extensions);
            }
            if cpu.intc {
                b.begin_node("interrupt-controller");
                b.prop_str("compatible", "riscv,cpu-intc");
                b.prop("interrupt-controller", &[]);
                b.prop_u32("#interrupt-cells", 1);
                b.prop_u32("phandle", 0x10 + cpu.reg);
                b.end_node();
            }
            b.end_node();
        }
        b.begin_node("cpu-map");
        b.end_node();
        b.end_node();
        b.begin_node("plic@c000000");
        b.prop_str("compatible", "riscv,plic0");
        let mut reg = std::vec::Vec::new();
        reg.extend_from_slice(&0x0c00_0000u64.to_be_bytes());
        reg.extend_from_slice(&0x60_0000u64.to_be_bytes());
        b.prop("reg", &reg);
        b.prop_u32("riscv,ndev", 53);
        let extended: std::vec::Vec<u8> = contexts
            .iter()
            .flat_map(|&(hart, cause)| [0x10 + hart, cause])
            .flat_map(u32::to_be_bytes)
            .collect();
        b.prop("interrupts-extended", &extended);
        b.end_node();
        b.end_node();
        b.build()
    }

    fn harts(blob: &[u8]) -> std::vec::Vec<super::Hart> {
        let fdt = Fdt::new(blob).expect("valid fdt");
        let mut harts = std::vec::Vec::new();
        super::each_hart(&fdt, |hart| harts.push(hart)).expect("a well-formed tree");
        harts
    }

    fn ids(blob: &[u8]) -> std::vec::Vec<u32> {
        harts(blob).iter().map(|hart| hart.id.get()).collect()
    }

    /// A SiFive FU740: hart 0 is a monitor core with no MMU or FPU, and the
    /// four application cores are harts 1–4.
    #[test]
    fn the_harts_are_those_the_kernel_runs_on() {
        let monitor = Cpu {
            reg: 0,
            status: Some("disabled"),
            mmu: None,
            isa: Some("rv64imac"),
            listed: None,
            intc: true,
        };
        let blob = harts_tree(
            &[monitor, runnable(1), runnable(2), runnable(3), runnable(4)],
            &[],
        );
        assert_eq!(ids(&blob), [1, 2, 3, 4]);
    }

    /// A newer tree states the ISA as a base and a list, which wins over an
    /// older string beside it.
    #[test]
    fn a_hart_s_isa_listed_as_the_newer_binding_has_it_is_read() {
        const RV64GCV_ZBB: &[&str] = &["i", "m", "a", "f", "d", "c", "v", "zicsr", "zbb"];
        let listed = Cpu {
            isa: None,
            listed: Some(("rv64i", RV64GCV_ZBB)),
            ..runnable(1)
        };
        let fpu_less = Cpu {
            isa: Some("rv64imafdc"),
            listed: Some(("rv64i", &["i", "m", "a", "c"])),
            ..runnable(2)
        };
        let rv32 = Cpu {
            isa: None,
            listed: Some(("rv32i", RV64GCV_ZBB)),
            ..runnable(3)
        };
        let found = harts(&harts_tree(&[listed, fpu_less, rv32], &[]));
        assert_eq!(
            found
                .iter()
                .map(|hart| hart.id.get())
                .collect::<std::vec::Vec<_>>(),
            [1]
        );
        let features = found[0].features;
        assert!(features.contains(CpuFeature::VectorV) && features.contains(CpuFeature::Zbb));
    }

    #[test]
    fn a_hart_is_passed_over_for_each_thing_it_lacks() {
        let quiescent = Cpu {
            status: Some("disabled"),
            ..runnable(1)
        };
        let failed = Cpu {
            status: Some("fail"),
            ..runnable(2)
        };
        let reserved = Cpu {
            status: Some("reserved"),
            ..runnable(3)
        };
        let untranslating = Cpu {
            mmu: Some("riscv,none"),
            ..runnable(4)
        };
        let unnamed_mmu = Cpu {
            mmu: None,
            ..runnable(5)
        };
        let fpu_less = Cpu {
            isa: Some("rv64imac"),
            ..runnable(6)
        };
        let no_isa = Cpu {
            isa: None,
            ..runnable(7)
        };
        let no_intc = Cpu {
            intc: false,
            ..runnable(8)
        };
        let sv57 = Cpu {
            mmu: Some("riscv,sv57"),
            ..runnable(9)
        };
        let blob = harts_tree(
            &[
                runnable(0),
                quiescent,
                failed,
                reserved,
                untranslating,
                unnamed_mmu,
                fpu_less,
                no_isa,
                no_intc,
                sv57,
            ],
            &[],
        );
        assert_eq!(ids(&blob), [0, 1, 9]);
    }

    #[test]
    fn a_harts_features_are_its_own_isa_strings() {
        let zbb = Cpu {
            isa: Some("rv64imafdc_zbb"),
            ..runnable(1)
        };
        let blob = harts_tree(&[runnable(0), zbb], &[]);
        let harts = harts(&blob);
        assert_eq!(harts[0].features, CpuFeatureSet::EMPTY);
        assert_eq!(
            harts[1].features,
            CpuFeatureSet::EMPTY.with(CpuFeature::Zbb)
        );
    }

    #[test]
    fn a_harts_part_is_its_own_nodes_compatible() {
        let mut b = tairix_fdt::write::FdtWriter::new();
        b.begin_node("");
        b.begin_node("cpus");
        for (reg, part) in [(0, "sifive,bullet0"), (1, "sifive,u74-mc")] {
            b.begin_node(&std::format!("cpu@{reg}"));
            b.prop("device_type", b"cpu\0");
            b.prop_u32("reg", reg);
            b.prop_strs("compatible", &[part, "riscv"]);
            b.end_node();
        }
        b.end_node();
        b.end_node();
        let blob = b.build();
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(
            super::hart_compatible(&fdt, HartId::new(1)),
            Some("sifive,u74-mc")
        );
        assert_eq!(
            super::hart_compatible(&fdt, HartId::new(0)),
            Some("sifive,bullet0")
        );
        assert_eq!(super::hart_compatible(&fdt, HartId::new(2)), None);
    }

    /// QEMU `virt` interleaves each hart's machine and supervisor contexts; an
    /// FU740 gives its monitor core a machine context alone.
    #[test]
    fn a_harts_supervisor_context_is_the_plics_own_numbering() {
        let blob = harts_tree(
            &[runnable(0), runnable(1)],
            &[(0, 11), (0, 9), (1, 11), (1, 9)],
        );
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(
            super::plic_supervisor_context(&fdt, HartId::new(0)),
            Some(1)
        );
        assert_eq!(
            super::plic_supervisor_context(&fdt, HartId::new(1)),
            Some(3)
        );
        assert_eq!(super::plic_supervisor_context(&fdt, HartId::new(2)), None);

        let blob = harts_tree(
            &[runnable(0), runnable(1), runnable(2)],
            &[(0, 11), (1, 11), (1, 9), (2, 11), (2, 9)],
        );
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(super::plic_supervisor_context(&fdt, HartId::new(0)), None);
        assert_eq!(
            super::plic_supervisor_context(&fdt, HartId::new(1)),
            Some(2)
        );
        assert_eq!(
            super::plic_supervisor_context(&fdt, HartId::new(2)),
            Some(4)
        );
    }

    #[test]
    fn the_supervisor_aia_is_the_aplic_whose_msis_reach_a_harts_supervisor_file() {
        use tairix_fdt::fixture::{
            virt_like_aia, VIRT_APLIC_PHANDLE, VIRT_APLIC_S_BASE, VIRT_IMSIC_PHANDLE,
            VIRT_IMSIC_S_BASE,
        };
        let blob = virt_like_aia(2, &[]);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        let aia = super::supervisor_aia(&fdt, HartId::new(1)).expect("an AIA");
        assert_eq!(aia.aplic.phandle, VIRT_APLIC_PHANDLE);
        assert_eq!(aia.aplic.base, VIRT_APLIC_S_BASE);
        assert_eq!(aia.aplic.len, 0x8000);
        assert_eq!(aia.aplic.sources, 96);
        assert_eq!(aia.imsic.phandle, VIRT_IMSIC_PHANDLE);
        assert_eq!(aia.imsic.ids, 255);
        assert_eq!(aia.imsic.hart_index, 1, "the second hart's file");
        assert_eq!(aia.imsic.page, VIRT_IMSIC_S_BASE + 0x1000);
        assert_eq!(
            super::supervisor_aia(&fdt, HartId::new(2)),
            None,
            "no such hart"
        );
        let blob = virt_like(0x8000_0000, 0x1000_0000, 10_000_000);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(
            super::supervisor_aia(&fdt, HartId::new(0)),
            None,
            "a tree with no AIA"
        );
    }

    /// A hart's file lies past the guest files of the harts before it, and a
    /// guest index wider than the AIA allows names no file rather than
    /// folding every hart onto the first.
    #[test]
    fn a_harts_file_lies_past_the_guest_files_before_it() {
        use tairix_fdt::fixture::{virt_like_aia_with_guest_bits, VIRT_IMSIC_S_BASE};
        let blob = virt_like_aia_with_guest_bits(2, 2);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        let aia = super::supervisor_aia(&fdt, HartId::new(1)).expect("an AIA");
        assert_eq!(aia.imsic.page, VIRT_IMSIC_S_BASE + 4 * 0x1000);
        for bits in [7, 52, 63] {
            let blob = virt_like_aia_with_guest_bits(2, bits);
            let fdt = Fdt::new(&blob).expect("valid fdt");
            assert_eq!(
                super::supervisor_aia(&fdt, HartId::new(1)),
                None,
                "{bits} guest index bits"
            );
        }
    }

    #[test]
    fn the_plic_phandle_is_what_devices_name_as_their_interrupt_parent() {
        let blob = tree_with(96, &[(0x1000_1000, 1)]);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(
            plic_phandle(&fdt),
            Some(tairix_fdt::fixture::VIRT_PLIC_PHANDLE)
        );
        let blob = virt_like(0x8000_0000, 0x1000_0000, 10_000_000);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(plic_phandle(&fdt), None);
    }

    /// A `virt`-shaped tree with the given virtio-MMIO slots and PLIC
    /// source count, ready for the resolver assertions.
    fn tree_with(ndev: u32, slots: &[(u64, u32)]) -> std::vec::Vec<u8> {
        virt_like_with_virtio(0x8000_0000, 0x1000_0000, 10_000_000, ndev, slots)
    }

    /// The source the node whose registers start at `base` raises, as the
    /// boot path resolves it.
    fn source_at(fdt: &Fdt<'_>, base: u64) -> Option<u32> {
        let node = fdt.nodes().filter_map(Result::ok).find(|node| {
            node.property("reg").and_then(|reg| reg.read_be_u64(0).ok()) == Some(base)
        })?;
        Riscv64Fdt::from_tree(fdt)
            .node_line(&node)
            .map(|line| line.line)
    }

    #[test]
    fn resolves_a_slots_declared_plic_source() {
        // The `virtio,mmio` slot at 0x1000_1000 declares PLIC source 1, so
        // the resolver returns exactly that discovered line.
        let blob = tree_with(96, &[(0x1000_1000, 1), (0x1000_2000, 2)]);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(source_at(&fdt, 0x1000_1000), Some(1));
        assert_eq!(source_at(&fdt, 0x1000_2000), Some(2));
    }

    #[test]
    fn the_no_source_sentinel_is_rejected() {
        // A slot whose `interrupts` cell is the PLIC "no interrupt"
        // sentinel routes to no line, so it is refused rather than bound to
        // source 0 (fail closed).
        let blob = tree_with(96, &[(0x1000_1000, PLIC_SOURCE_NONE)]);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(source_at(&fdt, 0x1000_1000), None);
    }

    #[test]
    fn a_source_above_ndev_is_rejected() {
        // A source the controller cannot raise (above its discovered
        // `riscv,ndev` count) is refused, never guessed.
        let blob = tree_with(4, &[(0x1000_1000, 5)]);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(source_at(&fdt, 0x1000_1000), None);
        // The exact-boundary source is accepted.
        let blob = tree_with(5, &[(0x1000_1000, 5)]);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(source_at(&fdt, 0x1000_1000), Some(5));
    }

    #[test]
    fn plic_ndev_reads_the_controller_source_count() {
        let blob = tree_with(53, &[(0x1000_1000, 1)]);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(plic_ndev(&fdt), Some(53));
    }

    #[test]
    fn plic_window_reads_the_controller_register_window() {
        // The `virt`-shaped fixture places the PLIC at `plic@c000000`, so the
        // resolver reads exactly that discovered register window.
        let blob = tree_with(53, &[(0x1000_1000, 1)]);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(plic_window(&fdt), Some((0x0c00_0000, 0x60_0000)));
    }

    /// The interrupt controllers' registers are where the CPU reaches them
    /// through the bus above them, decoded with that bus's own cell counts:
    /// a one-cell `soc` mapping its address 0 to the CPU's 4 GiB.
    #[test]
    fn interrupt_controllers_are_where_the_cpu_reaches_them() {
        const INTC: u32 = 1;
        const IMSIC: u32 = 2;
        const APLIC: u32 = 3;
        let mut b = tairix_fdt::write::FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        b.begin_node("cpus");
        b.prop_u32("#address-cells", 1);
        b.prop_u32("#size-cells", 0);
        b.begin_node("cpu@0");
        b.prop("device_type", b"cpu\0");
        b.prop_u32("reg", 0);
        b.begin_node("interrupt-controller");
        b.prop_str("compatible", "riscv,cpu-intc");
        b.prop_u32("phandle", INTC);
        b.end_node();
        b.end_node();
        b.end_node();
        b.begin_node("soc");
        b.prop_u32("#address-cells", 1);
        b.prop_u32("#size-cells", 1);
        b.prop_cells("ranges", &[0, 1, 0, 0x4000_0000]);
        b.begin_node("plic@c000000");
        b.prop_str("compatible", "riscv,plic0");
        b.prop_cells("reg", &[0x0c00_0000, 0x60_0000]);
        b.end_node();
        b.begin_node("imsics@8000000");
        b.prop_str("compatible", "riscv,imsics");
        b.prop_u32("riscv,num-ids", 255);
        b.prop_cells("reg", &[0x0800_0000, 0x1000]);
        b.prop_cells("interrupts-extended", &[INTC, 9]);
        b.prop_u32("phandle", IMSIC);
        b.end_node();
        b.begin_node("aplic@d000000");
        b.prop_str("compatible", "riscv,aplic");
        b.prop_u32("riscv,num-sources", 96);
        b.prop_cells("reg", &[0x0d00_0000, 0x8000]);
        b.prop_u32("msi-parent", IMSIC);
        b.prop_u32("phandle", APLIC);
        b.end_node();
        b.end_node();
        b.end_node();
        let blob = b.build();
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(plic_window(&fdt), Some((0x1_0c00_0000, 0x60_0000)));
        let aia = super::supervisor_aia(&fdt, HartId::new(0)).expect("an AIA");
        assert_eq!((aia.aplic.base, aia.aplic.len), (0x1_0d00_0000, 0x8000));
        assert_eq!(aia.imsic.page, 0x1_0800_0000);
    }

    #[test]
    fn plic_window_on_a_tree_without_a_plic_is_none() {
        // A bare board (no PLIC node) yields no window, so the caller wires no
        // external-IRQ dispatch rather than guessing an address (fail closed).
        let blob = virt_like(0x8000_0000, 0x1000_0000, 10_000_000);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(plic_window(&fdt), None);
    }

    /// Every register window of a device the kernel drives is named, wherever
    /// the tree puts it: a generic ECAM host and its memory windows above 4
    /// GiB, its I/O window not, a RISC-V IOMMU above 4 GiB, and the
    /// interrupt controllers; a device a driver process drives is not.
    #[test]
    fn every_register_window_the_kernel_drives_is_named_wherever_it_lies() {
        let cells = |values: &[u32]| -> std::vec::Vec<u8> {
            values.iter().flat_map(|v| v.to_be_bytes()).collect()
        };
        let mut b = tairix_fdt::write::FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        b.begin_node("pcie@2000000000");
        b.prop_str("compatible", "pci-host-ecam-generic");
        b.prop("device_type", b"pci\0");
        b.prop_u32("#address-cells", 3);
        b.prop_u32("#size-cells", 2);
        b.prop("reg", &cells(&[0x20, 0, 0, 0x1000_0000]));
        b.prop("bus-range", &cells(&[0, 0xFF]));
        b.prop(
            "ranges",
            &cells(&[
                0x0100_0000,
                0,
                0,
                0,
                0x0300_0000,
                0,
                0x1_0000, // I/O
                0x0300_0000,
                4,
                0,
                4,
                0,
                4,
                0, // 16 GiB of 64-bit memory at 16 GiB
            ]),
        );
        b.end_node();
        b.begin_node("iommu@1000000000");
        b.prop_str("compatible", "riscv,iommu");
        b.prop("reg", &cells(&[0x10, 0, 0, 0x1000]));
        b.end_node();
        b.begin_node("plic@c000000");
        b.prop_str("compatible", "riscv,plic0");
        b.prop("reg", &cells(&[0, 0x0c00_0000, 0, 0x60_0000]));
        b.end_node();
        b.begin_node("virtio_mmio@10001000");
        b.prop_str("compatible", "virtio,mmio");
        b.prop("reg", &cells(&[0, 0x1000_1000, 0, 0x1000]));
        b.end_node();
        b.end_node();
        let blob = b.build();
        let fdt = Fdt::new(&blob).expect("valid fdt");
        let mut named = std::vec::Vec::new();
        super::kernel_register_windows(&fdt, &mut |base, len| named.push((base, len)));
        named.sort_unstable();
        assert_eq!(
            named,
            [
                (0x0c00_0000, 0x60_0000),
                (0x4_0000_0000, 0x4_0000_0000),
                (0x10_0000_0000, 0x1000),
                (0x20_0000_0000, 0x1000_0000),
            ]
        );
    }

    #[test]
    fn source_range_boundaries() {
        // 0 is the sentinel (out), 1..=ndev in, ndev+1 out.
        assert!(!plic_source_in_range(0, 8));
        assert!(plic_source_in_range(1, 8));
        assert!(plic_source_in_range(8, 8));
        assert!(!plic_source_in_range(9, 8));
    }
}
