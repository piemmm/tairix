//! Bus-aware `reg` decoding: the ancestor-bus state every device-tree
//! consumer needs to turn a node's raw `reg` into a CPU-physical window.
//!
//! Real boards put peripherals behind buses carrying their own
//! `#address-cells`/`#size-cells` and `ranges` (a system-on-chip's `/soc`, a PCIe
//! root complex), so a raw `reg` read is a *bus* address, never the address
//! a driver may map. Decoding it needs per-depth state the plain node
//! iterator does not carry, which is what this module adds: [`BusLevel`]
//! tracking, the ancestor-chain [`translate`] step, the per-entry
//! [`translated_reg`] reader, the `dma-ranges` decoder, the [`placed_nodes`]
//! walk over the nodes a consumer may use, and the early-returning
//! [`scan_translated`] walk over every node.
//!
//! It is pure Devicetree spec v0.4 §2.3 address translation, so it lives
//! beside the parser rather than in any one architecture port: every
//! FDT-based port decodes `reg` the same way, and only the interrupt
//! specifier differs.

use crate::pci::PCI_ADDRESS_CELLS;
use crate::{read_cells, Fdt, FdtError, Node, OperationalNodes};

/// Deepest device-tree nesting the shared walks track per-level state
/// for.
///
/// A validation bound on hostile input, not a device
/// capacity: real boards nest three or four levels deep, so sixteen is
/// generous, and a deeper tree ends the walk rather than reading state
/// the walker cannot track.
pub const MAX_WALK_DEPTH: usize = 16;

/// Per-depth walk state: what a node's children need to know about their
/// ancestor buses to decode and translate their own `reg`.
#[derive(Copy, Clone)]
pub struct BusLevel<'a> {
    /// `#address-cells` governing this node's children's `reg`.
    pub addr_cells: u32,
    /// `#size-cells` governing this node's children's `reg`.
    pub size_cells: u32,
    /// This node's raw `ranges` value, mapping its children's address
    /// space into its parent's (`None` when absent — untranslatable).
    pub ranges: Option<&'a [u8]>,
    /// This node's raw `dma-ranges` value: how its children reach memory by
    /// DMA (`None` when absent, which [`dma_reach`] reads as the identity).
    pub dma_ranges: Option<&'a [u8]>,
}

impl BusLevel<'_> {
    /// State before any node is visited: the devicetree-spec default cell
    /// counts (2 address, 1 size) with no `ranges`.
    pub const DEFAULT: Self = BusLevel {
        addr_cells: 2,
        size_cells: 1,
        ranges: None,
        dma_ranges: None,
    };
}

/// Read `node`'s own bus-level facts — the cell counts and `ranges` that
/// govern its *children* — applying the devicetree-spec defaults where a
/// property is absent.
#[must_use]
pub fn bus_level<'a>(node: &Node<'a>) -> BusLevel<'a> {
    BusLevel {
        addr_cells: cells_property(node, "#address-cells").unwrap_or(2),
        size_cells: cells_property(node, "#size-cells").unwrap_or(1),
        ranges: node.property("ranges").map(|p| p.value()),
        dma_ranges: node.property("dma-ranges").map(|p| p.value()),
    }
}

/// Read a `#address-cells` / `#size-cells` style single-cell property.
fn cells_property(node: &Node<'_>, name: &str) -> Option<u32> {
    node.property(name)?.read_be_u32(0).ok()
}

/// Translate the window of `len` bytes at `addr` from the address space of
/// the node at `depth` into a CPU-physical base by applying each ancestor
/// bus's `ranges`, child to root.
///
/// An ancestor with an *empty* `ranges` is an identity mapping; an
/// ancestor with *no* `ranges` cannot translate (the devicetree spec
/// forbids crossing it). A window no one range entry holds whole is refused,
/// as whichever entry holds its tail need not continue its head, and so is
/// one ending past the address space on either side of a bus — `None`, never
/// a guess. Nodes directly under the root need no translation.
#[must_use]
pub fn translate(levels: &[BusLevel<'_>], depth: usize, addr: u64, len: u64) -> Option<u64> {
    addr.checked_add(len)?;
    let mut translated = addr;
    for bus in (1..depth).rev() {
        let level = levels.get(bus)?;
        let ranges = level.ranges?;
        if ranges.is_empty() {
            continue;
        }
        translated = apply_ranges(
            ranges,
            RangeCells {
                child_address: level.addr_cells,
                parent_address: levels.get(bus - 1)?.addr_cells,
                child_size: level.size_cells,
            },
            translated,
            len,
        )?;
    }
    Some(translated)
}

/// The three cell counts decoding one `ranges` entry: the child bus's
/// address cells, the parent bus's address cells, and the child bus's
/// size cells (Devicetree Spec v0.4 §2.3.8).
#[derive(Copy, Clone)]
struct RangeCells {
    child_address: u32,
    parent_address: u32,
    child_size: u32,
}

/// Map the window of `len` bytes at `addr` through one `ranges` value: find
/// the first `(child, parent, size)` entry holding its base and rebase it
/// into the parent space, provided the window ends inside that entry, and
/// inside the parent space, too.
fn apply_ranges(ranges: &[u8], cells: RangeCells, addr: u64, len: u64) -> Option<u64> {
    let RangeCells {
        child_address,
        parent_address,
        child_size,
    } = cells;
    if child_address == 0
        || child_address > 2
        || parent_address == 0
        || parent_address > 2
        || child_size == 0
        || child_size > 2
    {
        return None;
    }
    let entry = ((child_address + parent_address + child_size) * 4) as usize;
    if !ranges.len().is_multiple_of(entry) {
        return None;
    }
    let mut off = 0;
    while off + entry <= ranges.len() {
        let child_base = read_cells(ranges, off, child_address)?;
        let parent_base = read_cells(ranges, off + (child_address as usize) * 4, parent_address)?;
        let size = read_cells(
            ranges,
            off + ((child_address + parent_address) as usize) * 4,
            child_size,
        )?;
        if let Some(delta) = addr.checked_sub(child_base) {
            if delta < size {
                return (len <= size - delta)
                    .then(|| parent_base.checked_add(delta))
                    .flatten()
                    .filter(|base| base.checked_add(len).is_some());
            }
        }
        off += entry;
    }
    None
}

/// One `dma-ranges` entry (Devicetree Spec v0.4 §2.3.9): `size` bytes of the
/// child bus from `child`, reaching the parent bus at `parent`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DmaRange {
    /// Child-bus base. A three-cell PCI address contributes its low 64 bits
    /// (`phys.mid`/`phys.lo`); its `phys.hi` cell carries flags, not address.
    pub child: u64,
    /// Parent-bus base.
    pub parent: u64,
    /// Window size in bytes.
    pub size: u64,
}

/// The entries of a `dma-ranges` value, in order; built by [`dma_ranges`].
#[derive(Clone)]
pub struct DmaRanges<'a> {
    value: &'a [u8],
    cells: RangeCells,
    off: usize,
}

impl DmaRanges<'_> {
    fn entry_len(&self) -> usize {
        ((self.cells.child_address + self.cells.parent_address + self.cells.child_size) * 4)
            as usize
    }
}

impl Iterator for DmaRanges<'_> {
    type Item = DmaRange;

    fn next(&mut self) -> Option<DmaRange> {
        let RangeCells {
            child_address,
            parent_address,
            child_size,
        } = self.cells;
        let off = self.off;
        if off + self.entry_len() > self.value.len() {
            return None;
        }
        self.off += self.entry_len();
        // A three-cell child is a PCI address: its low two cells are the base.
        let child = if child_address == PCI_ADDRESS_CELLS {
            read_cells(self.value, off + 4, 2)?
        } else {
            read_cells(self.value, off, child_address)?
        };
        let parent_at = off + (child_address as usize) * 4;
        Some(DmaRange {
            child,
            parent: read_cells(self.value, parent_at, parent_address)?,
            size: read_cells(
                self.value,
                parent_at + (parent_address as usize) * 4,
                child_size,
            )?,
        })
    }
}

/// The entries of a `dma-ranges` `value`, decoded with the child bus's own
/// `#address-cells` and `#size-cells` and its parent's `#address-cells`.
///
/// Returns `None` — so every entry yielded is whole, and no two disagree —
/// when a cell count is outside `1..=2` (`1..=3` for the child address, the
/// PCI triple), the value is not a whole, non-empty number of at most
/// [`MAX_DMA_WINDOWS`] entries, an entry ends past the 64-bit address space
/// on either bus, or two entries send one bus address to different places,
/// which no grant could honour.
#[must_use]
pub fn dma_ranges(
    value: &[u8],
    child_address: u32,
    parent_address: u32,
    child_size: u32,
) -> Option<DmaRanges<'_>> {
    if child_address == 0
        || child_address > PCI_ADDRESS_CELLS
        || parent_address == 0
        || parent_address > 2
        || child_size == 0
        || child_size > 2
    {
        return None;
    }
    let ranges = DmaRanges {
        value,
        cells: RangeCells {
            child_address,
            parent_address,
            child_size,
        },
        off: 0,
    };
    let entry_len = ranges.entry_len();
    if value.is_empty()
        || !value.len().is_multiple_of(entry_len)
        || value.len() / entry_len > MAX_DMA_WINDOWS
    {
        return None;
    }
    let mut rest = ranges.clone();
    while let Some(entry) = rest.next() {
        if entry.child.checked_add(entry.size).is_none()
            || entry.parent.checked_add(entry.size).is_none()
            || rest.clone().any(|other| contradicts(entry, other))
        {
            return None;
        }
    }
    Some(ranges)
}

/// The `dma-ranges` of the bus at `bus`, sending its children's addresses
/// into its parent's (the root's into the CPU's): `Some(None)` where the
/// property is absent or empty, the identity, and `None` where it is
/// malformed ([`dma_ranges`]) or `bus` lies past `levels`.
#[must_use]
pub fn bus_dma_ranges<'a>(levels: &[BusLevel<'a>], bus: usize) -> Option<Option<DmaRanges<'a>>> {
    let level = levels.get(bus)?;
    let Some(value) = level.dma_ranges.filter(|value| !value.is_empty()) else {
        return Some(None);
    };
    let parent = match bus.checked_sub(1) {
        Some(above) => levels.get(above)?,
        None => level,
    };
    dma_ranges(value, level.addr_cells, parent.addr_cells, level.size_cells).map(Some)
}

/// Whether two `dma-ranges` entries overlap on the child bus at different
/// offsets.
fn contradicts(a: DmaRange, b: DmaRange) -> bool {
    let ((a_start, a_end), (b_start, b_end)) = (span(a.child, a.size), span(b.child, b.size));
    let offset = |entry: DmaRange| i128::from(entry.parent) - i128::from(entry.child);
    a_start < b_end && b_start < a_end && offset(a) != offset(b)
}

/// The most windows [`dma_reach`] composes, and the most entries one
/// `dma-ranges` may list. A bound on untrusted input: each bus's entries
/// multiply the windows of the buses below it, and are checked pairwise. A
/// composition past it maps nothing.
pub const MAX_DMA_WINDOWS: usize = 16;

/// One window a device reaches memory through: `size` bytes from bus address
/// `bus` on the device's own bus, landing at CPU-physical address `cpu`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DmaWindow {
    /// Where the window starts on the device's own bus.
    pub bus: u64,
    /// Where it lands in CPU-physical memory.
    pub cpu: u64,
    /// Its length in bytes.
    pub size: u64,
}

/// At most [`MAX_DMA_WINDOWS`] composed windows.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct DmaWindows {
    windows: [DmaWindow; MAX_DMA_WINDOWS],
    len: usize,
}

impl DmaWindows {
    const EMPTY: Self = Self {
        windows: [DmaWindow {
            bus: 0,
            cpu: 0,
            size: 0,
        }; MAX_DMA_WINDOWS],
        len: 0,
    };

    fn as_slice(&self) -> &[DmaWindow] {
        &self.windows[..self.len]
    }

    /// Keep `window`, or `None` where there is no room for it.
    fn push(&mut self, window: DmaWindow) -> Option<()> {
        *self.windows.get_mut(self.len)? = window;
        self.len += 1;
        Some(())
    }

    /// The first bus's entries, each a window of its own.
    fn of(entries: DmaRanges<'_>) -> Option<Self> {
        let mut out = Self::EMPTY;
        for entry in entries.filter(|entry| entry.size != 0) {
            out.push(DmaWindow {
                bus: entry.child,
                cpu: entry.parent,
                size: entry.size,
            })?;
        }
        Some(out)
    }

    /// These windows carried through one more bus: each clipped to that bus's
    /// entries, split where an entry boundary changes the offset, and rebased
    /// into its parent's space. A part no entry covers is dropped; `None`
    /// where the windows outnumber [`MAX_DMA_WINDOWS`].
    fn through(&self, entries: &DmaRanges<'_>) -> Option<Self> {
        let mut out = Self::EMPTY;
        for window in self.as_slice() {
            let (start, end) = span(window.cpu, window.size);
            for entry in entries.clone() {
                let (entry_start, entry_end) = span(entry.child, entry.size);
                let (lo, hi) = (start.max(entry_start), end.min(entry_end));
                if lo >= hi {
                    continue;
                }
                out.push(DmaWindow {
                    bus: window.bus.checked_add(u64::try_from(lo - start).ok()?)?,
                    cpu: entry
                        .parent
                        .checked_add(u64::try_from(lo - entry_start).ok()?)?,
                    size: u64::try_from(hi - lo).ok()?,
                })?;
            }
        }
        Some(out)
    }
}

/// `[start, start + size)` in a width that cannot overflow.
fn span(start: u64, size: u64) -> (u128, u128) {
    (u128::from(start), u128::from(start) + u128::from(size))
}

/// Where a device on a bus reaches memory by DMA; built by [`dma_reach`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DmaReach {
    windows: DmaWindows,
    translated: bool,
}

impl DmaReach {
    /// Memory reached untranslated and unbounded.
    pub const IDENTITY: Self = Self {
        windows: DmaWindows::EMPTY,
        translated: false,
    };

    /// The windows the device reaches memory through, in the order the buses
    /// list them, or `None` when no bus between it and the root translates or
    /// bounds an address.
    #[must_use]
    pub fn windows(&self) -> Option<&[DmaWindow]> {
        self.translated.then(|| self.windows.as_slice())
    }
}

/// Compose the `dma-ranges` of every bus above the node at `depth`, the root
/// included, into the windows it reaches memory through (Devicetree Spec
/// v0.4 §2.3.9). The root, having no parent, maps into its own address space,
/// the CPU's. An empty or absent property is the identity at its bus and the
/// buses above it still apply: trees leave it out on a bus that passes
/// addresses through, though the spec reads that as mapping nothing. A
/// malformed one anywhere on the way, or a composition past
/// [`MAX_DMA_WINDOWS`] windows, maps nothing, so `None`.
#[must_use]
pub fn dma_reach(levels: &[BusLevel<'_>], depth: usize) -> Option<DmaReach> {
    let mut reach = DmaReach::IDENTITY;
    for bus in (0..depth).rev() {
        let Some(entries) = bus_dma_ranges(levels, bus)? else {
            continue;
        };
        let windows = if reach.translated {
            reach.windows.through(&entries)?
        } else {
            DmaWindows::of(entries)?
        };
        reach = DmaReach {
            windows,
            translated: true,
        };
    }
    Some(reach)
}

/// A node's raw `reg`, read with its parent bus's cell counts.
struct Reg<'a> {
    value: &'a [u8],
    address_cells: u32,
    size_cells: u32,
}

impl<'a> Reg<'a> {
    /// The `reg` of the node at `depth`, or `None` when it carries none, the
    /// parent's cell counts are outside `1..=2`, or the value is not a whole,
    /// non-empty number of entries.
    fn of(node: &Node<'a>, depth: usize, levels: &[BusLevel<'_>]) -> Option<Self> {
        let parent = levels.get(depth.checked_sub(1)?)?;
        let reg = Self {
            value: node.property("reg")?.value(),
            address_cells: parent.addr_cells,
            size_cells: parent.size_cells,
        };
        let decodable = (1..=2).contains(&reg.address_cells) && (1..=2).contains(&reg.size_cells);
        (decodable && !reg.value.is_empty() && reg.value.len().is_multiple_of(reg.entry_len()))
            .then_some(reg)
    }

    fn entry_len(&self) -> usize {
        ((self.address_cells + self.size_cells) * 4) as usize
    }

    fn count(&self) -> usize {
        self.value.len() / self.entry_len()
    }

    /// Entry `index` as its raw `(address, size)`.
    fn entry(&self, index: usize) -> Option<(u64, u64)> {
        if index >= self.count() {
            return None;
        }
        let off = index * self.entry_len();
        let address = read_cells(self.value, off, self.address_cells)?;
        let size = read_cells(
            self.value,
            off + (self.address_cells as usize) * 4,
            self.size_cells,
        )?;
        Some((address, size))
    }
}

/// Decode `reg` entry `index` of the node at `depth` with its parent
/// bus's cell counts and translate it through the ancestor buses'
/// `ranges` ([`translate`]), yielding the CPU-physical `(base, length)`
/// window, which ends inside the address space.
///
/// Returns `None` when the node carries no `reg`, the parent's cell counts
/// are outside the decodable `1..=2` range, the value is not a whole number
/// of entries, `index` is past the last entry, or the window cannot be
/// translated.
#[must_use]
pub fn translated_reg(
    node: &Node<'_>,
    depth: usize,
    levels: &[BusLevel<'_>],
    index: usize,
) -> Option<(u64, u64)> {
    let (base, len) = Reg::of(node, depth, levels)?.entry(index)?;
    Some((translate(levels, depth, base, len)?, len))
}

/// Number of whole `reg` entries the node at `depth` carries under its
/// parent bus's cell counts, so a caller can iterate [`translated_reg`]
/// over every window while still *skipping* the entries an ancestor
/// cannot translate (a skipped entry is dropped, never invented).
///
/// Returns `None` when the node carries no `reg`, the parent's cell
/// counts are outside the decodable `1..=2` range, or the value is not
/// a whole number of entries.
#[must_use]
pub fn reg_entry_count(node: &Node<'_>, depth: usize, levels: &[BusLevel<'_>]) -> Option<usize> {
    Reg::of(node, depth, levels).map(|reg| reg.count())
}

/// Walk `fdt` in document order, tracking each ancestor bus's cell
/// counts and `ranges`, handing every non-root node to `visit` together
/// with the [`BusLevel`] of every depth down to its own, whose entry governs
/// its children, and its depth (so `visit` can decode windows via
/// [`translated_reg`]). The walk returns at the first `Some` `visit` yields.
///
/// Like a port's own early boot-path queries, this is an early-returning
/// `Fdt::nodes` traversal that reads only the visited nodes' own properties, so a caller that returns at its matched node
/// stays safe with the MMU off (`plans/PI.md` P4/P5 watch-out — a
/// whole-tree scan faults there once the compiler widens the byte
/// reads). A malformed token or a tree nested beyond [`MAX_WALK_DEPTH`]
/// ends the walk — fail closed, never a guess.
pub fn scan_translated<'a, T>(
    fdt: &Fdt<'a>,
    mut visit: impl FnMut(&Node<'a>, &[BusLevel<'a>], usize) -> Option<T>,
) -> Option<T> {
    let mut levels = [BusLevel::DEFAULT; MAX_WALK_DEPTH];
    for node in fdt.nodes() {
        let Ok(node) = node else { break };
        let depth = node.depth() as usize;
        let Some(level) = levels.get_mut(depth) else {
            break;
        };
        *level = bus_level(&node);
        if depth == 0 {
            continue;
        }
        if let Some(found) = visit(&node, &levels[..=depth], depth) {
            return Some(found);
        }
    }
    None
}

/// Walk every node a consumer may use ([`Fdt::operational_nodes`]) in
/// document order, tracking the buses above each, so the node last yielded
/// can have its `reg` translated ([`PlacedNodes::reg`]) and its DMA reach
/// composed ([`PlacedNodes::reach`]). A malformed token, or a node nested
/// past [`MAX_WALK_DEPTH`], is yielded as an error and ends the walk.
#[must_use]
pub fn placed_nodes<'a>(fdt: &Fdt<'a>) -> PlacedNodes<'a> {
    PlacedNodes {
        nodes: Some(fdt.operational_nodes()),
        levels: [BusLevel::DEFAULT; MAX_WALK_DEPTH],
        last: None,
    }
}

/// Iterator produced by [`placed_nodes`].
#[derive(Clone)]
pub struct PlacedNodes<'a> {
    /// [`None`] once the walk has ended.
    nodes: Option<OperationalNodes<'a>>,
    levels: [BusLevel<'a>; MAX_WALK_DEPTH],
    last: Option<(Node<'a>, usize)>,
}

impl<'a> PlacedNodes<'a> {
    /// The bus state of every depth down to the node last yielded, whose own
    /// entry governs its children; the default root entry alone where there
    /// is none.
    #[must_use]
    pub fn levels(&self) -> &[BusLevel<'a>] {
        &self.levels[..=self.depth()]
    }

    /// The node last yielded; [`None`] before the first and once the walk
    /// has ended.
    #[must_use]
    pub fn node(&self) -> Option<Node<'a>> {
        self.last.map(|(node, _)| node)
    }

    /// The depth of the node last yielded; `0` where there is none.
    #[must_use]
    pub fn depth(&self) -> usize {
        self.last.map_or(0, |(_, depth)| depth)
    }

    /// `reg` entry `index` of the node last yielded, as the CPU reaches it
    /// ([`translated_reg`]).
    #[must_use]
    pub fn reg(&self, index: usize) -> Option<(u64, u64)> {
        let (node, depth) = self.last?;
        translated_reg(&node, depth, self.levels(), index)
    }

    /// Where the node last yielded reaches memory by DMA ([`dma_reach`]).
    #[must_use]
    pub fn reach(&self) -> Option<DmaReach> {
        let (_, depth) = self.last?;
        dma_reach(self.levels(), depth)
    }
}

impl<'a> Iterator for PlacedNodes<'a> {
    type Item = Result<Node<'a>, FdtError>;

    fn next(&mut self) -> Option<Self::Item> {
        let node = match self.nodes.as_mut()?.next() {
            Some(Ok(node)) => node,
            ended => {
                self.end();
                return ended;
            }
        };
        let depth = node.depth() as usize;
        let Some(level) = self.levels.get_mut(depth) else {
            self.end();
            return Some(Err(FdtError::Malformed));
        };
        *level = bus_level(&node);
        self.last = Some((node, depth));
        Some(Ok(node))
    }
}

impl PlacedNodes<'_> {
    /// Nothing stays placed once the walk ends, so no reader describes a node
    /// it did not just yield.
    fn end(&mut self) {
        self.nodes = None;
        self.last = None;
    }
}

impl core::iter::FusedIterator for PlacedNodes<'_> {}

#[cfg(test)]
mod tests {
    use super::{dma_ranges, dma_reach, scan_translated};
    use super::{placed_nodes, translate, BusLevel, DmaRange, DmaReach, DmaWindow, Fdt, Node};
    use super::{MAX_DMA_WINDOWS, MAX_WALK_DEPTH};
    use crate::pci::{bridge_windows, PciSpace, PciWindow};
    use crate::write::FdtWriter;
    use crate::FdtError;
    use alloc::format;
    use alloc::vec;
    use alloc::vec::Vec;

    /// A one-cell child, two-cell parent, one-cell size `dma-ranges`, the
    /// shape of an on-chip bus under a 64-bit root.
    fn soc_dma_ranges(entries: &[(u32, u64, u32)]) -> Vec<u8> {
        let mut v = Vec::new();
        for &(child, parent, size) in entries {
            v.extend_from_slice(&child.to_be_bytes());
            v.extend_from_slice(&parent.to_be_bytes());
            v.extend_from_slice(&size.to_be_bytes());
        }
        v
    }

    #[test]
    fn each_dma_ranges_entry_is_decoded_on_its_own() {
        let value = soc_dma_ranges(&[
            (0xc000_0000, 0x0, 0x4000_0000),
            (0x7c00_0000, 0xfc00_0000, 0x0380_0000),
        ]);
        let entries: Vec<DmaRange> = dma_ranges(&value, 1, 2, 1).expect("whole").collect();
        assert_eq!(
            entries,
            [
                DmaRange {
                    child: 0xc000_0000,
                    parent: 0x0,
                    size: 0x4000_0000,
                },
                DmaRange {
                    child: 0x7c00_0000,
                    parent: 0xfc00_0000,
                    size: 0x0380_0000,
                },
            ]
        );
    }

    /// A one-cell child, one-cell parent, one-cell size `dma-ranges`: a
    /// sub-bus inside the soc.
    fn sub_dma_ranges(entries: &[(u32, u32, u32)]) -> Vec<u8> {
        entries
            .iter()
            .flat_map(|&(child, parent, size)| [child, parent, size])
            .flat_map(u32::to_be_bytes)
            .collect()
    }

    /// Root, an on-chip bus carrying `soc`, and a sub-bus carrying `sub`, so a
    /// device on the sub-bus sits at depth 3.
    fn soc_levels<'a>(soc: Option<&'a [u8]>, sub: Option<&'a [u8]>) -> [BusLevel<'a>; 3] {
        let level = |dma_ranges| BusLevel {
            addr_cells: 1,
            size_cells: 1,
            ranges: Some(&[][..]),
            dma_ranges,
        };
        let root = BusLevel {
            addr_cells: 2,
            ..BusLevel::DEFAULT
        };
        [root, level(soc), level(sub)]
    }

    fn translated(reach: Option<&DmaReach>) -> Vec<DmaWindow> {
        reach
            .and_then(DmaReach::windows)
            .map(<[DmaWindow]>::to_vec)
            .expect("translated windows")
    }

    fn windows(levels: &[BusLevel<'_>], depth: usize) -> Vec<DmaWindow> {
        translated(dma_reach(levels, depth).as_ref())
    }

    #[test]
    fn an_identity_bus_keeps_the_translation_of_the_buses_above_it() {
        let soc = soc_dma_ranges(&[(0xc000_0000, 0x0, 0x4000_0000)]);
        let expected = [DmaWindow {
            bus: 0xc000_0000,
            cpu: 0x0,
            size: 0x4000_0000,
        }];
        assert_eq!(windows(&soc_levels(Some(&soc), Some(&[])), 3), expected);
        assert_eq!(
            windows(&soc_levels(Some(&soc), None), 3),
            expected,
            "an absent property is the identity too"
        );
    }

    #[test]
    fn a_window_under_an_identity_bus_lands_where_its_bus_maps_it() {
        let sub = sub_dma_ranges(&[(0x0, 0x8000_0000, 0x1000_0000)]);
        let expected = [DmaWindow {
            bus: 0x0,
            cpu: 0x8000_0000,
            size: 0x1000_0000,
        }];
        assert_eq!(windows(&soc_levels(None, Some(&sub)), 3), expected);
        assert_eq!(windows(&soc_levels(Some(&[]), Some(&sub)), 3), expected);
    }

    #[test]
    fn an_inner_window_is_clipped_to_the_outer_one_and_rebased_through_it() {
        let soc = soc_dma_ranges(&[(0xc000_0000, 0x0, 0x4000_0000)]);
        // The inner bus reaches 0x3000_0000..0x5000_0000 on the soc; only the
        // lower half lies in the soc's window to memory.
        let sub = sub_dma_ranges(&[(0x0, 0xf000_0000, 0x2000_0000)]);
        assert_eq!(
            windows(&soc_levels(Some(&soc), Some(&sub)), 3),
            [DmaWindow {
                bus: 0x0,
                cpu: 0x3000_0000,
                size: 0x1000_0000,
            }]
        );
    }

    #[test]
    fn a_window_spanning_two_outer_entries_is_split_where_the_offset_changes() {
        let soc = soc_dma_ranges(&[
            (0xc000_0000, 0x0, 0x1000_0000),
            (0xd000_0000, 0x8000_0000, 0x1000_0000),
        ]);
        let sub = sub_dma_ranges(&[(0x0, 0xc800_0000, 0x1000_0000)]);
        assert_eq!(
            windows(&soc_levels(Some(&soc), Some(&sub)), 3),
            [
                DmaWindow {
                    bus: 0x0,
                    cpu: 0x0800_0000,
                    size: 0x0800_0000,
                },
                DmaWindow {
                    bus: 0x0800_0000,
                    cpu: 0x8000_0000,
                    size: 0x0800_0000,
                },
            ]
        );
    }

    #[test]
    fn a_window_outside_every_outer_entry_is_dropped() {
        let soc = soc_dma_ranges(&[(0xc000_0000, 0x0, 0x4000_0000)]);
        let sub = sub_dma_ranges(&[(0x0, 0x1000, 0x1000)]);
        assert_eq!(windows(&soc_levels(Some(&soc), Some(&sub)), 3), []);
    }

    #[test]
    fn buses_that_translate_nothing_bound_nothing() {
        for (soc, sub) in [(None, None), (Some(&[][..]), Some(&[][..]))] {
            for depth in 1..=3 {
                let reach = dma_reach(&soc_levels(soc, sub), depth).expect("an identity reach");
                assert_eq!(reach, DmaReach::IDENTITY);
                assert_eq!(reach.windows(), None);
            }
        }
    }

    #[test]
    fn a_malformed_dma_ranges_anywhere_maps_nothing() {
        let soc = soc_dma_ranges(&[(0xc000_0000, 0x0, 0x4000_0000)]);
        let sub = sub_dma_ranges(&[(0x0, 0x8000_0000, 0x1000_0000)]);
        let (ragged_soc, ragged_sub) = (&soc[..soc.len() - 4], &sub[..sub.len() - 4]);
        for (soc, sub) in [
            (Some(ragged_soc), None),
            (Some(ragged_soc), Some(&sub[..])),
            (None, Some(ragged_sub)),
            (Some(&soc[..]), Some(ragged_sub)),
        ] {
            assert_eq!(dma_reach(&soc_levels(soc, sub), 3), None);
        }
        assert_eq!(
            dma_reach(&soc_levels(Some(ragged_soc), None), 2),
            None,
            "the soc's own devices reach through it too"
        );
        assert!(
            dma_reach(&soc_levels(Some(ragged_soc), None), 1).is_some(),
            "a bus's property does not govern its siblings"
        );
    }

    #[test]
    fn a_composition_past_the_window_bound_maps_nothing() {
        let soc_entries: Vec<(u32, u64, u32)> = (0..8u32)
            .map(|i| {
                (
                    0xc000_0000 + i * 0x0100_0000,
                    u64::from(i) * 0x1000_0000,
                    0x0100_0000,
                )
            })
            .collect();
        let soc = soc_dma_ranges(&soc_entries);
        // Each sub-bus entry lands on all eight of the soc's.
        let sub_entries = |count: u32| -> Vec<(u32, u32, u32)> {
            (0..count)
                .map(|i| (i * 0x1000_0000, 0xc000_0000, 0x0800_0000))
                .collect()
        };
        let sub = sub_dma_ranges(&sub_entries(2));
        let composed = windows(&soc_levels(Some(&soc), Some(&sub)), 3);
        assert_eq!(composed.len(), MAX_DMA_WINDOWS);
        let sub = sub_dma_ranges(&sub_entries(3));
        assert_eq!(dma_reach(&soc_levels(Some(&soc), Some(&sub)), 3), None);
    }

    #[test]
    fn a_dma_ranges_entry_ending_past_64_bits_decodes_to_nothing() {
        let entry = |child: u64, parent: u64, size: u64| -> Vec<u8> {
            [child, parent, size]
                .into_iter()
                .flat_map(u64::to_be_bytes)
                .collect()
        };
        let top = 0xffff_ffff_ffff_e000;
        assert!(
            dma_ranges(&entry(top, 0, 0x2000), 2, 2, 2).is_none(),
            "child"
        );
        assert!(
            dma_ranges(&entry(0, top, 0x2000), 2, 2, 2).is_none(),
            "parent"
        );
        assert!(dma_ranges(&entry(top, top - 0x1000, 0x1000), 2, 2, 2).is_some());
    }

    #[test]
    fn a_dma_ranges_value_that_is_not_whole_decodes_to_nothing() {
        let value = soc_dma_ranges(&[(0xc000_0000, 0x0, 0x4000_0000)]);
        assert!(dma_ranges(&value[..value.len() - 4], 1, 2, 1).is_none());
        assert!(dma_ranges(&[], 1, 2, 1).is_none());
        for (child, parent, size) in [
            (0, 2, 1),
            (4, 2, 1),
            (1, 0, 1),
            (1, 3, 1),
            (1, 2, 0),
            (1, 2, 3),
        ] {
            assert!(
                dma_ranges(&value, child, parent, size).is_none(),
                "{child}/{parent}/{size}"
            );
        }
    }

    /// One bus in [`pci_host_tree`]: its cells and the properties it carries,
    /// a `None` one left out.
    #[derive(Clone, Copy)]
    struct Bus<'a> {
        address_cells: u32,
        size_cells: u32,
        ranges: Option<&'a [u8]>,
        dma_ranges: Option<&'a [u8]>,
    }

    /// A two-cell bus passing CPU addresses through.
    const SCB: Bus<'static> = Bus {
        address_cells: 2,
        size_cells: 2,
        ranges: Some(&[]),
        dma_ranges: None,
    };

    /// A PCI host bridge declaring no windows.
    const HOST: Bus<'static> = Bus {
        address_cells: 3,
        size_cells: 2,
        ranges: None,
        dma_ranges: None,
    };

    const HOST_NAME: &str = "pcie@7d500000";

    /// `phys.hi` of a 32-bit memory-space entry.
    const MEMORY_32: u32 = 0x0200_0000;

    /// `phys.hi` of an I/O-space entry.
    const IO_SPACE: u32 = 0x0100_0000;

    /// A two-cell root holding `bus`, which holds the host bridge `host`.
    fn pci_host_tree(bus: Bus<'_>, host: Bus<'_>) -> Vec<u8> {
        let mut b = FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        for (name, level) in [("scb", bus), (HOST_NAME, host)] {
            b.begin_node(name);
            b.prop_u32("#address-cells", level.address_cells);
            b.prop_u32("#size-cells", level.size_cells);
            if let Some(ranges) = level.ranges {
                b.prop("ranges", ranges);
            }
            if let Some(dma_ranges) = level.dma_ranges {
                b.prop("dma-ranges", dma_ranges);
            }
        }
        b.end_node();
        b.end_node();
        b.end_node();
        b.build()
    }

    /// `f` applied to the host bridge in `tree` as the walk reaches it.
    fn at_host<T>(tree: &[u8], f: impl Fn(&Node<'_>, usize, &[BusLevel<'_>]) -> T) -> T {
        let fdt = Fdt::new(tree).expect("valid fdt");
        scan_translated(&fdt, |node, levels, depth| {
            (node.name() == HOST_NAME.as_bytes()).then(|| f(node, depth, levels))
        })
        .expect("the host bridge")
    }

    /// Where the children of the bridge the walk reached reach memory.
    fn children_reach(_: &Node<'_>, depth: usize, levels: &[BusLevel<'_>]) -> Option<DmaReach> {
        dma_reach(levels, depth + 1)
    }

    /// The windows the bridge the walk reached forwards, in order.
    fn forwarded(node: &Node<'_>, depth: usize, levels: &[BusLevel<'_>]) -> Option<Vec<PciWindow>> {
        bridge_windows(node, depth, levels).map(|windows| windows.into_iter().flatten().collect())
    }

    fn memory_32(pci: u64, cpu: u64, size: u64) -> PciWindow {
        PciWindow {
            space: PciSpace::Memory32,
            prefetchable: false,
            pci,
            cpu,
            size,
        }
    }

    /// One three-cell PCI `ranges` or `dma-ranges` entry: `phys.hi`, the
    /// 64-bit PCI address, a two-cell parent address and a two-cell size.
    fn pci_entry(phys_hi: u32, pci: u64, parent: u64, size: u64) -> Vec<u8> {
        let mut v = phys_hi.to_be_bytes().to_vec();
        for cells in [pci, parent, size] {
            v.extend_from_slice(&cells.to_be_bytes());
        }
        v
    }

    /// One `ranges` or `dma-ranges` entry of [`SCB`]: two cells each.
    fn scb_entry(child: u64, parent: u64, size: u64) -> Vec<u8> {
        [child, parent, size]
            .iter()
            .flat_map(|cells| cells.to_be_bytes())
            .collect()
    }

    #[test]
    fn a_host_bridges_dma_ranges_are_its_childrens_windows() {
        for pci in [0x0, 0x4000_0000] {
            let dma = pci_entry(MEMORY_32, pci, 0x0, 0xc000_0000);
            let host = Bus {
                dma_ranges: Some(&dma),
                ..HOST
            };
            assert_eq!(
                translated(at_host(&pci_host_tree(SCB, host), children_reach).as_ref()),
                [DmaWindow {
                    bus: pci,
                    cpu: 0x0,
                    size: 0xc000_0000,
                }]
            );
        }
    }

    #[test]
    fn each_host_bridge_entry_stays_a_window_of_its_own() {
        let mut dma = pci_entry(MEMORY_32, 0x0, 0x1_0000_0000, 0x4000_0000);
        dma.extend_from_slice(&pci_entry(MEMORY_32, 0x4000_0000, 0x8000_0000, 0x4000_0000));
        let host = Bus {
            dma_ranges: Some(&dma),
            ..HOST
        };
        assert_eq!(
            translated(at_host(&pci_host_tree(SCB, host), children_reach).as_ref()),
            [
                DmaWindow {
                    bus: 0x0,
                    cpu: 0x1_0000_0000,
                    size: 0x4000_0000,
                },
                DmaWindow {
                    bus: 0x4000_0000,
                    cpu: 0x8000_0000,
                    size: 0x4000_0000,
                },
            ],
            "never one span across the seam between them"
        );
    }

    #[test]
    fn a_host_bridges_windows_are_carried_through_the_buses_above_it() {
        // The scb reaches 2 GiB of memory, from 0x1_0000_0000.
        let scb_dma = scb_entry(0x0, 0x1_0000_0000, 0x8000_0000);
        let scb = Bus {
            dma_ranges: Some(&scb_dma),
            ..SCB
        };
        let dma = pci_entry(MEMORY_32, 0x4000_0000, 0x0, 0xc000_0000);
        let host = Bus {
            dma_ranges: Some(&dma),
            ..HOST
        };
        assert_eq!(
            translated(at_host(&pci_host_tree(scb, host), children_reach).as_ref()),
            [DmaWindow {
                bus: 0x4000_0000,
                cpu: 0x1_0000_0000,
                size: 0x8000_0000,
            }]
        );
        assert_eq!(
            translated(at_host(&pci_host_tree(scb, HOST), children_reach).as_ref()),
            [DmaWindow {
                bus: 0x0,
                cpu: 0x1_0000_0000,
                size: 0x8000_0000,
            }],
            "a host bridge declaring nothing passes the scb's windows on"
        );
    }

    #[test]
    fn a_host_bridge_declaring_no_dma_ranges_passes_addresses_through() {
        assert_eq!(
            at_host(&pci_host_tree(SCB, HOST), children_reach),
            Some(DmaReach::IDENTITY)
        );
    }

    #[test]
    fn a_host_bridge_dma_ranges_that_cannot_be_decoded_maps_nothing() {
        let mut partial = pci_entry(MEMORY_32, 0x0, 0x0, 0xc000_0000);
        partial.truncate(partial.len() - 4);
        let host = Bus {
            dma_ranges: Some(&partial),
            ..HOST
        };
        assert_eq!(at_host(&pci_host_tree(SCB, host), children_reach), None);
        let dma = pci_entry(MEMORY_32, 0x0, 0x0, 0xc000_0000);
        for (bus, host) in [
            (
                SCB,
                Bus {
                    address_cells: 4,
                    ..HOST
                },
            ),
            (
                SCB,
                Bus {
                    size_cells: 0,
                    ..HOST
                },
            ),
            (
                Bus {
                    address_cells: 3,
                    ..SCB
                },
                HOST,
            ),
        ] {
            let host = Bus {
                dma_ranges: Some(&dma),
                ..host
            };
            assert_eq!(at_host(&pci_host_tree(bus, host), children_reach), None);
        }
    }

    #[test]
    fn reads_the_windows_a_host_bridge_forwards() {
        let memory = pci_entry(MEMORY_32, 0xc000_0000, 0x6_0000_0000, 0x4000_0000);
        let mut after_io = pci_entry(IO_SPACE, 0x0, 0x6_f000_0000, 0x1000);
        after_io.extend_from_slice(&memory);
        let window = memory_32(0xc000_0000, 0x6_0000_0000, 0x4000_0000);
        let io = PciWindow {
            space: PciSpace::Io,
            pci: 0x0,
            cpu: 0x6_f000_0000,
            size: 0x1000,
            ..window
        };
        for (ranges, expected) in [
            (&memory[..], vec![window]),
            (&after_io[..], vec![io, window]),
        ] {
            let host = Bus {
                ranges: Some(ranges),
                ..HOST
            };
            assert_eq!(
                at_host(&pci_host_tree(SCB, host), forwarded),
                Some(expected)
            );
        }
    }

    #[test]
    fn a_forwarded_window_is_translated_through_the_buses_above_the_host_bridge() {
        let ranges = pci_entry(MEMORY_32, 0xc000_0000, 0x6_0000_0000, 0x4000_0000);
        let host = Bus {
            ranges: Some(&ranges),
            ..HOST
        };
        let moved = scb_entry(0x6_0000_0000, 0x7_0000_0000, 0x1_0000_0000);
        let scb = Bus {
            ranges: Some(&moved),
            ..SCB
        };
        assert_eq!(
            at_host(&pci_host_tree(scb, host), forwarded),
            Some(vec![memory_32(0xc000_0000, 0x7_0000_0000, 0x4000_0000)])
        );
        let elsewhere = scb_entry(0x0, 0x0, 0x1_0000_0000);
        let short = scb_entry(0x6_0000_0000, 0x7_0000_0000, 0x2000_0000);
        for ranges in [None, Some(&elsewhere[..]), Some(&short[..])] {
            let scb = Bus { ranges, ..SCB };
            assert_eq!(
                at_host(&pci_host_tree(scb, host), forwarded),
                None,
                "a bus that cannot carry the window refuses it"
            );
        }
    }

    #[test]
    fn a_host_bridge_forwards_whole_entries_and_nothing_for_an_empty_one() {
        let mut partial = pci_entry(MEMORY_32, 0xc000_0000, 0x6_0000_0000, 0x4000_0000);
        partial.truncate(partial.len() - 4);
        for (case, ranges) in [("absent", None), ("partial", Some(&partial[..]))] {
            let host = Bus { ranges, ..HOST };
            assert_eq!(
                at_host(&pci_host_tree(SCB, host), forwarded),
                None,
                "{case}"
            );
        }
        let empty = pci_entry(MEMORY_32, 0xc000_0000, 0x6_0000_0000, 0x0);
        let host = Bus {
            ranges: Some(&empty),
            ..HOST
        };
        assert_eq!(
            at_host(&pci_host_tree(SCB, host), forwarded),
            Some(vec![]),
            "an entry forwarding nothing names no window"
        );
    }

    #[test]
    fn a_host_bridge_s_windows_need_decodable_cells() {
        let ranges = pci_entry(MEMORY_32, 0xc000_0000, 0x6_0000_0000, 0x4000_0000);
        for (bus, host) in [
            (
                SCB,
                Bus {
                    address_cells: 2,
                    ..HOST
                },
            ),
            (
                SCB,
                Bus {
                    size_cells: 0,
                    ..HOST
                },
            ),
            (
                SCB,
                Bus {
                    size_cells: 3,
                    ..HOST
                },
            ),
            (
                Bus {
                    address_cells: 3,
                    ..SCB
                },
                HOST,
            ),
        ] {
            let host = Bus {
                ranges: Some(&ranges),
                ..host
            };
            assert_eq!(at_host(&pci_host_tree(bus, host), forwarded), None);
        }
        let wide = Bus {
            address_cells: 0x3FFF_FFFB,
            ..SCB
        };
        let empty = Bus {
            ranges: Some(&[][..]),
            ..HOST
        };
        assert_eq!(
            at_host(&pci_host_tree(wide, empty), forwarded),
            None,
            "an entry size past 32 bits frames nothing, even an empty ranges"
        );
    }

    /// A window crosses a bus only whole: one running past the range entry
    /// holding its base would land wherever the bus maps the next entry.
    #[test]
    fn a_window_crosses_a_bus_only_whole() {
        let ranges = scb_entry(0x7e00_0000, 0xfe00_0000, 0x0180_0000);
        let levels = [
            BusLevel {
                addr_cells: 2,
                size_cells: 2,
                ranges: None,
                dma_ranges: None,
            },
            BusLevel {
                addr_cells: 2,
                size_cells: 2,
                ranges: Some(&ranges),
                dma_ranges: None,
            },
        ];
        let at = |addr, len| translate(&levels, 2, addr, len);
        assert_eq!(at(0x7e20_0000, 0x1000), Some(0xfe20_0000));
        assert_eq!(
            at(0x7f7f_f000, 0x1000),
            Some(0xff7f_f000),
            "to the last byte"
        );
        assert_eq!(at(0x7f7f_f000, 0x1001), None, "a byte past it");
        assert_eq!(at(0x7f80_0000, 0x1000), None, "no entry holds it");
    }

    /// The walk yields the nodes a consumer may use, each where its buses put
    /// it: a disabled bus's subtree is passed over, and the node last yielded
    /// has its `reg` translated and its DMA reach composed through the buses
    /// the walk tracked.
    #[test]
    fn the_placed_walk_yields_each_usable_node_where_its_buses_put_it() {
        let mut b = FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        b.begin_node("off");
        b.prop_str("status", "disabled");
        b.prop_u32("#address-cells", 1);
        b.prop_u32("#size-cells", 1);
        b.prop("ranges", &[]);
        b.begin_node("hidden@0");
        b.prop_cells("reg", &[0, 0x100]);
        b.end_node();
        b.end_node();
        b.begin_node("soc");
        b.prop_u32("#address-cells", 1);
        b.prop_u32("#size-cells", 1);
        b.prop_cells("ranges", &[0, 1, 0, 0x4000_0000]);
        b.prop_cells("dma-ranges", &[0x8000_0000, 0, 0, 0x4000_0000]);
        b.begin_node("dev@1000");
        b.prop_cells("reg", &[0x1000, 0x100]);
        b.end_node();
        b.end_node();
        b.end_node();
        let blob = b.build();
        let fdt = Fdt::new(&blob).expect("valid fdt");
        let mut walk = placed_nodes(&fdt);
        assert!(
            walk.node().is_none() && walk.reg(0).is_none() && walk.reach().is_none(),
            "nothing is placed before the first node"
        );
        let mut seen = Vec::new();
        while let Some(node) = walk.next() {
            let node = node.expect("well formed");
            assert_eq!(walk.node().map(|last| last.name()), Some(node.name()));
            seen.push((node.name(), walk.depth(), walk.reg(0), walk.reach()));
        }
        let window = [DmaWindow {
            bus: 0x8000_0000,
            cpu: 0,
            size: 0x4000_0000,
        }];
        assert_eq!(
            seen.iter()
                .map(|(name, depth, reg, _)| (*name, *depth, *reg))
                .collect::<Vec<_>>(),
            [
                (&b""[..], 0, None),
                (b"soc", 1, None),
                (b"dev@1000", 2, Some((0x1_0000_1000, 0x100))),
            ]
        );
        assert_eq!(seen[1].3, Some(DmaReach::IDENTITY));
        assert_eq!(
            seen[2].3.as_ref().and_then(DmaReach::windows),
            Some(&window[..])
        );
    }

    /// A node nested past what the walk tracks ends it with an error, never a
    /// node read against bus state the walk did not keep.
    #[test]
    fn the_placed_walk_ends_at_a_node_nested_past_its_depth() {
        let mut b = FdtWriter::new();
        b.begin_node("");
        for depth in 1..=MAX_WALK_DEPTH + 1 {
            b.begin_node(&format!("n{depth}"));
        }
        for _ in 0..=MAX_WALK_DEPTH {
            b.end_node();
        }
        b.begin_node("after");
        b.end_node();
        b.end_node();
        let blob = b.build();
        let fdt = Fdt::new(&blob).expect("valid fdt");
        let walked: Vec<_> = placed_nodes(&fdt).collect();
        assert_eq!(walked.len(), MAX_WALK_DEPTH + 1);
        assert!(walked[..MAX_WALK_DEPTH].iter().all(Result::is_ok));
        assert_eq!(walked[MAX_WALK_DEPTH].err(), Some(FdtError::Malformed));

        let mut walk = placed_nodes(&fdt);
        for _ in 0..MAX_WALK_DEPTH {
            assert!(walk.next().is_some_and(|node| node.is_ok()));
        }
        assert_eq!(walk.depth(), MAX_WALK_DEPTH - 1);
        assert!(walk.next().is_some_and(|node| node.is_err()));
        assert!(walk.node().is_none(), "nothing is placed past the error");
        assert_eq!(walk.depth(), 0);
    }

    #[test]
    fn nothing_is_placed_once_the_walk_has_ended() {
        let mut b = FdtWriter::new();
        b.begin_node("");
        b.begin_node("dev");
        b.end_node();
        b.end_node();
        let blob = b.build();
        let fdt = Fdt::new(&blob).expect("valid fdt");
        let mut walk = placed_nodes(&fdt);
        assert!(walk.node().is_none());
        while walk.next().is_some() {
            assert!(walk.node().is_some());
        }
        assert!(walk.node().is_none());
        assert_eq!(walk.levels().len(), 1);
    }

    /// A root `dma-ranges` governs the devices on the root bus and every bus
    /// below it.
    #[test]
    fn a_root_dma_ranges_bounds_every_device_below_it() {
        let mut b = FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        b.prop_cells("dma-ranges", &[0, 0, 0, 0x8000_0000, 0, 0x4000_0000]);
        b.begin_node("dev@1000");
        b.end_node();
        b.begin_node("soc");
        b.prop_u32("#address-cells", 1);
        b.prop_u32("#size-cells", 1);
        b.prop("ranges", &[]);
        b.prop_cells("dma-ranges", &[0x1000_0000, 0, 0, 0x1000_0000]);
        b.begin_node("dev@2000");
        b.end_node();
        b.end_node();
        b.end_node();
        let blob = b.build();
        let fdt = Fdt::new(&blob).expect("valid fdt");
        let mut walk = placed_nodes(&fdt);
        let mut reached = Vec::new();
        while let Some(node) = walk.next() {
            let windows = walk.reach().expect("decodable");
            reached.push((
                node.expect("well formed").name(),
                windows.windows().map(<[DmaWindow]>::to_vec),
            ));
        }
        let root_bus = vec![DmaWindow {
            bus: 0x0,
            cpu: 0x8000_0000,
            size: 0x4000_0000,
        }];
        let soc_bus = vec![DmaWindow {
            bus: 0x1000_0000,
            cpu: 0x8000_0000,
            size: 0x1000_0000,
        }];
        assert_eq!(
            reached,
            [
                (&b""[..], None),
                (b"dev@1000", Some(root_bus.clone())),
                (b"soc", Some(root_bus)),
                (b"dev@2000", Some(soc_bus)),
            ]
        );
    }

    #[test]
    fn entries_sending_one_bus_address_to_two_places_are_refused() {
        let decoded = |entries: &[(u32, u64, u32)]| {
            dma_ranges(&soc_dma_ranges(entries), 1, 2, 1).map(Iterator::count)
        };
        for (entries, case) in [
            (
                &[(0x0, 0x0, 0x2000), (0x1000, 0x8000, 0x2000)][..],
                "overlapping",
            ),
            (
                &[
                    (0x0, 0x0, 0x1000),
                    (0x2000, 0x8000, 0x1000),
                    (0x2800, 0x100, 0x100),
                ],
                "any two",
            ),
        ] {
            assert_eq!(decoded(entries), None, "{case}");
        }
        for (entries, case) in [
            (
                &[(0x0, 0x8000, 0x2000), (0x1000, 0x9000, 0x2000)],
                "at one offset",
            ),
            (&[(0x0, 0x0, 0x1000), (0x1000, 0x8000, 0x1000)], "abutting"),
            (
                &[(0x0, 0x8000, 0x1000), (0x4000, 0x8000, 0x1000)],
                "aliasing memory",
            ),
        ] {
            assert_eq!(decoded(entries), Some(2), "{case}");
        }
    }

    #[test]
    fn a_dma_ranges_listing_more_entries_than_windows_is_refused() {
        let entries: Vec<(u32, u64, u32)> = (0..=MAX_DMA_WINDOWS)
            .map(|i| u32::try_from(i).expect("small"))
            .map(|i| (i * 0x1000, u64::from(i) * 0x1_0000, 0x1000))
            .collect();
        let value = soc_dma_ranges(&entries);
        let entry_len = value.len() / entries.len();
        assert_eq!(
            dma_ranges(&value[..MAX_DMA_WINDOWS * entry_len], 1, 2, 1).map(Iterator::count),
            Some(MAX_DMA_WINDOWS)
        );
        assert!(dma_ranges(&value, 1, 2, 1).is_none());
    }

    /// A window ending past the address space, on the device's own bus or
    /// once a bus has rebased it, is refused rather than wrapped.
    #[test]
    fn a_window_ending_past_the_address_space_is_refused() {
        let ranges = scb_entry(0x0, 0xffff_ffff_ffff_f000, 0x2000);
        let level = |ranges| BusLevel {
            addr_cells: 2,
            size_cells: 2,
            ranges,
            dma_ranges: None,
        };
        let levels = [level(None), level(Some(&ranges[..]))];
        assert_eq!(
            translate(&levels, 1, u64::MAX - 0x1fff, 0x1000),
            Some(u64::MAX - 0x1fff)
        );
        assert_eq!(translate(&levels, 1, u64::MAX - 0xfff, 0x1000), None);
        assert_eq!(
            translate(&levels, 2, 0x0, 0x800),
            Some(0xffff_ffff_ffff_f000)
        );
        assert_eq!(
            translate(&levels, 2, 0x0, 0x1000),
            None,
            "rebased past the end"
        );
    }

    #[test]
    fn a_reg_index_past_the_last_entry_is_refused() {
        let mut b = FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 1);
        b.prop_u32("#size-cells", 1);
        b.begin_node("dev@1000");
        b.prop_cells("reg", &[0x1000, 0x100]);
        b.end_node();
        b.end_node();
        let blob = b.build();
        let fdt = Fdt::new(&blob).expect("valid fdt");
        let mut walk = placed_nodes(&fdt);
        assert!(walk.nth(1).is_some_and(|dev| dev.is_ok()));
        assert_eq!(walk.reg(0), Some((0x1000, 0x100)));
        for index in [1, usize::MAX / 4, usize::MAX] {
            assert_eq!(walk.reg(index), None, "{index}");
        }
    }

    /// Both walks hand a node the bus state of every depth down to its own.
    #[test]
    fn the_walks_hand_a_node_the_bus_state_down_to_its_own() {
        let mut b = FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.begin_node("bus");
        b.prop_u32("#address-cells", 1);
        b.begin_node("dev");
        b.prop_u32("#address-cells", 3);
        b.end_node();
        b.end_node();
        b.end_node();
        let blob = b.build();
        let fdt = Fdt::new(&blob).expect("valid fdt");
        let own = |levels: &[BusLevel<'_>]| (levels.len(), levels.last().map(|own| own.addr_cells));
        let mut scanned = Vec::new();
        scan_translated(&fdt, |node, levels, _| {
            scanned.push((node.name(), own(levels)));
            None::<()>
        });
        assert_eq!(
            scanned,
            [(&b"bus"[..], (2, Some(1))), (b"dev", (3, Some(3)))]
        );
        let mut walk = placed_nodes(&fdt);
        let mut placed = vec![(&b"-"[..], own(walk.levels()))];
        while let Some(node) = walk.next() {
            placed.push((node.expect("well formed").name(), own(walk.levels())));
        }
        assert_eq!(
            placed,
            [
                (&b"-"[..], (1, Some(2))),
                (b"", (1, Some(2))),
                (b"bus", (2, Some(1))),
                (b"dev", (3, Some(3))),
            ]
        );
    }
}
