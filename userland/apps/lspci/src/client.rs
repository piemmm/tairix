//! The `lspci` engine: fetch the hardware tree, select the PCI functions,
//! and render the listing.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use tairix_abi::driver::gpio::HeaderLines;
use tairix_abi::driver::supply::{IoRail, PowerRail};
use tairix_abi::driver::thermal::{ThermalCalibration, ThermalZone};
use tairix_abi::hwlink::LinkRole;
use tairix_abi::hwtree::{HwMatchKind, HwNode, HwProperty, HwResource, HwResourceKind};
use tairix_abi::stdinfo::{Human, Severity, StdInfoKind, StdInfoRecord, Suggestion};
use tairix_devids::DevIds;
use tairix_help::{own_short_help, HelpSource};
use tairix_procinfo::{hwtree, write_medium_facts, Transport};

use crate::command::{Command, NameMode, Options};
use crate::error::LspciError;
use crate::Output;

/// The one-line usage banner, printed as the fallback when the bundled help
/// document is unavailable.
pub const USAGE: &str = "usage: lspci [-n | -nn] [-v] [-t] [-d [<vendor>]:[<device>]] [-s <node>]";

/// The command word this bundle is named by, for the own-help lookup.
const OWN_WORD: &str = "lspci";

/// The fetched hardware tree in the shape the renderers need: the node
/// records, their stable bus-order traversal, and the per-node display
/// index those two derive. Grouped so the render paths take one view
/// rather than three parallel slices.
struct TreeView<'a> {
    nodes: &'a [HwNode],
    order: &'a [usize],
    index_of: &'a [u32],
}

/// One discovered PCI function: its stable listing index (a small,
/// bus-order sequence number, *not* the opaque hardware-tree node id),
/// its tree node, and the numeric identity its match key carries.
struct Function<'a> {
    node: &'a HwNode,
    index: u32,
    vendor: u16,
    device: u16,
    class24: u32,
}

/// Run a parsed `lspci` command against the injected seams.
///
/// `database` is the bundle's compiled `pci.ids` table when it loaded and
/// validated; `None` renders every identity numerically (the caller has
/// already reported why on standard error — the listing itself is never
/// withheld over a naming aid).
///
/// # Errors
///
/// * [`LspciError::PermissionDenied`] — the caller lacks `CAP_SYSINFO_HW`.
/// * [`LspciError::Service`] — the query failed or the reply was malformed.
/// * [`LspciError::Output`] — a line (or the short help) could not be
///   written.
pub fn run(
    command: Command,
    locale: Option<&str>,
    transport: &dyn Transport,
    database: Option<&DevIds<&[u8]>>,
    help: &dyn HelpSource,
    out: &dyn Output,
) -> Result<(), LspciError> {
    let options = match command {
        Command::Help => {
            let bytes = own_short_help(help, locale, OWN_WORD)
                .unwrap_or_else(|| format!("{USAGE}\n").into_bytes());
            out.write_all(&bytes).map_err(LspciError::Output)?;
            return Ok(());
        }
        Command::List(options) => options,
    };

    let nodes = hwtree::fetch_tree(transport).map_err(LspciError::from)?;
    let order = hwtree::bus_order(&nodes);
    // A small, stable, 1-based listing number per node, assigned in bus
    // order. This is the identifier the listing shows and `-s` selects
    // on — never the opaque hardware-tree node id, which a bootstrap-floor
    // probe or the boot-display shim mints from a high reserved space
    // (values like `#2147614721`) that means nothing to a user.
    let index_of = display_index(&nodes, &order);

    // The PCI functions, in stable bus order (parent-chain order from the
    // tree), then filtered by `-s` / `-d`.
    let mut functions: Vec<Function<'_>> = Vec::new();
    for &position in &order {
        let node = &nodes[position];
        let Some(key) = node
            .match_keys()
            .iter()
            .find(|key| key.kind() == Some(HwMatchKind::Pci))
        else {
            continue;
        };
        let function = Function {
            node,
            index: index_of[position],
            vendor: key.vendor(),
            device: key.product(),
            class24: key.class(),
        };
        if !selected(&options, &function) {
            continue;
        }
        functions.push(function);
    }

    let view = TreeView {
        nodes: &nodes,
        order: &order,
        index_of: &index_of,
    };
    let mut unnamed = 0u64;
    if options.tree {
        render_tree(&options, &view, &functions, database, out, &mut unnamed)?;
    } else {
        for function in &functions {
            let mut line = format!("#{} ", function.index);
            push_identity(&mut line, &options, function, database, &mut unnamed);
            line.push('\n');
            out.write_all(line.as_bytes()).map_err(LspciError::Output)?;
            if options.verbose {
                render_resources(function.node.resources(), 1, out)?;
            }
        }
    }
    if unnamed > 0 && options.names != NameMode::Numeric {
        emit_unnamed_record(out, unnamed, database.is_some());
    }
    Ok(())
}

/// A small, stable, 1-based listing number for every node, assigned in
/// bus order (`order` is the bus-order index list from
/// [`hwtree::bus_order`]). Indexed by a node's position in `nodes`, so a
/// node's number is looked up in O(1). This replaces surfacing the opaque
/// hardware-tree node id — which the bootstrap-floor probes and the
/// boot-display shim mint from a high reserved id space (huge values like
/// `2147614721`) — with the compact topological position a user expects,
/// exactly as `lsusb` shows small bus/device numbers rather than node ids.
fn display_index(nodes: &[HwNode], order: &[usize]) -> Vec<u32> {
    let mut index_of = alloc::vec![0u32; nodes.len()];
    for (rank, &position) in order.iter().enumerate() {
        // The node count is bounded by the discovered hardware and the
        // rank never exceeds it, so the 1-based number fits a `u32` on
        // every target; the saturating fallback is unreachable in
        // practice and simply avoids an unwrap on an infallible path.
        index_of[position] = u32::try_from(rank + 1).unwrap_or(u32::MAX);
    }
    index_of
}

/// A terse identity for a context (bus/bridge) node in a `-t` view,
/// drawn from its first informative match key: the `compatible` string
/// discovery recorded, or the `vendor:device` / virtio id a numeric key
/// carries. `None` when the node has no informative key, so the caller
/// shows only the class label rather than an empty bracket.
fn context_identity(node: &HwNode) -> Option<String> {
    for key in node.match_keys() {
        match key.kind() {
            Some(HwMatchKind::Compatible) => {
                if let Ok(text) = core::str::from_utf8(key.compatible_bytes()) {
                    if !text.is_empty() {
                        return Some(String::from(text));
                    }
                }
            }
            Some(HwMatchKind::Pci | HwMatchKind::Usb | HwMatchKind::Sdio) => {
                return Some(format!("{:04x}:{:04x}", key.vendor(), key.product()));
            }
            Some(HwMatchKind::Virtio) => return Some(format!("virtio {}", key.class())),
            None => {}
        }
    }
    None
}

/// `true` if `function` passes the `-s` / `-d` filters.
fn selected(options: &Options, function: &Function<'_>) -> bool {
    if let Some(slot) = options.slot {
        if function.index != slot {
            return false;
        }
    }
    if let Some(filter) = options.device {
        if filter.vendor.is_some_and(|v| v != function.vendor) {
            return false;
        }
        if filter.device.is_some_and(|d| d != function.device) {
            return false;
        }
    }
    true
}

/// Append `function`'s identity — class, vendor, and device, in the
/// selected [`NameMode`] — to `line`, counting an identity the database
/// could not fully name.
fn push_identity(
    line: &mut String,
    options: &Options,
    function: &Function<'_>,
    database: Option<&DevIds<&[u8]>>,
    unnamed: &mut u64,
) {
    // The 24-bit PCI class code: base class, sub-class, programming
    // interface. The listing names the sub-class (the `pci.ids` row
    // `lspci` also uses), falling back to the base class, then numeric.
    let base = ((function.class24 >> 16) & 0xFF) as u8;
    let sub = ((function.class24 >> 8) & 0xFF) as u8;
    let class_hex = format!("{base:02x}{sub:02x}");
    let vendor_hex = format!("{:04x}", function.vendor);
    let device_hex = format!("{:04x}", function.device);

    let class_name = database.and_then(|db| db.subclass(base, sub).or_else(|| db.class(base)));
    let vendor_name = database.and_then(|db| db.vendor(function.vendor));
    let device_name = database.and_then(|db| db.device(function.vendor, function.device));
    if matches!(options.names, NameMode::Names | NameMode::Both)
        && (class_name.is_none() || vendor_name.is_none() || device_name.is_none())
    {
        *unnamed += 1;
    }

    // `write!` to a `String` cannot fail; the results are discarded on
    // that basis.
    match options.names {
        NameMode::Numeric => {
            let _ = write!(line, "{class_hex}: {vendor_hex}:{device_hex}");
        }
        NameMode::Names | NameMode::Both => {
            let class_text = class_name.map_or_else(|| format!("Class {class_hex}"), String::from);
            let vendor_text =
                vendor_name.map_or_else(|| format!("Vendor {vendor_hex}"), String::from);
            let device_text =
                device_name.map_or_else(|| format!("Device {device_hex}"), String::from);
            if options.names == NameMode::Names {
                let _ = write!(line, "{class_text}: {vendor_text} {device_text}");
            } else {
                let _ = write!(
                    line,
                    "{class_text} [{class_hex}]: {vendor_text} {device_text} [{vendor_hex}:{device_hex}]"
                );
            }
        }
    }
}

/// Render the `-t` topology view: every PCI function under its ancestor
/// chain, ancestors that lead to a PCI function shown as
/// `#<index> <class> [<identity>]` context lines, indentation one step per
/// tree level.
///
/// A context (bus/bridge) line names the node's terse match-key identity
/// when it has one (its `compatible` string, or a numeric `vendor:device`),
/// so an intermediate bus is genuinely informative rather than a bare
/// `#<index> bus`. Under `-v` (`-tv`) a context node's declared resources
/// are shown too, exactly as a function's are.
fn render_tree(
    options: &Options,
    view: &TreeView<'_>,
    functions: &[Function<'_>],
    database: Option<&DevIds<&[u8]>>,
    out: &dyn Output,
    unnamed: &mut u64,
) -> Result<(), LspciError> {
    let nodes = view.nodes;
    // Which nodes are (or contain) a selected PCI function.
    let selected_ids: Vec<u32> = functions.iter().map(|f| f.node.id()).collect();
    let keep = hwtree::keep_with_ancestors(nodes, &selected_ids);

    // Depth-first over the kept nodes, in the same stable bus order.
    for &position in view.order {
        if !keep[position] {
            continue;
        }
        let node = &nodes[position];
        let depth = hwtree::depth_of(nodes, node);
        let mut line = String::new();
        for _ in 0..depth {
            line.push_str("  ");
        }
        if let Some(function) = functions.iter().find(|f| f.node.id() == node.id()) {
            let _ = write!(line, "#{} ", function.index);
            push_identity(&mut line, options, function, database, unnamed);
        } else {
            let _ = write!(
                line,
                "#{} {}",
                view.index_of[position],
                hwtree::class_label(node.class())
            );
            if let Some(identity) = context_identity(node) {
                let _ = write!(line, " [{identity}]");
            }
        }
        line.push('\n');
        out.write_all(line.as_bytes()).map_err(LspciError::Output)?;
        if options.verbose {
            render_resources(node.resources(), depth + 1, out)?;
        }
    }
    Ok(())
}

/// Render a function's declared resources — the capability-grant
/// *requests* the tree records, no live state and no secrets — one
/// indented line per resource, in the `-v` view.
fn render_resources(
    resources: &[HwResource],
    depth: usize,
    out: &dyn Output,
) -> Result<(), LspciError> {
    for resource in resources {
        let mut line = String::new();
        for _ in 0..depth {
            line.push_str("  ");
        }
        describe_resource(resource, &mut line);
        line.push('\n');
        out.write_all(line.as_bytes()).map_err(LspciError::Output)?;
    }
    Ok(())
}

/// Append what one declared resource grants to `line`.
fn describe_resource(resource: &HwResource, line: &mut String) {
    let base = resource.base();
    let len = resource.length();
    // `write!` to a `String` cannot fail; the results are discarded
    // on that basis.
    match resource.kind() {
        Some(HwResourceKind::Mmio) => {
            let _ = write!(line, "MMIO window at 0x{base:x} [size=0x{len:x}]");
        }
        Some(HwResourceKind::Irq) => {
            if len > 1 {
                let _ = write!(line, "IRQ lines {base} (count {len})");
            } else {
                let _ = write!(line, "IRQ line {base}");
            }
        }
        Some(HwResourceKind::Port) => {
            let _ = write!(line, "I/O ports at 0x{base:x} [count=0x{len:x}]");
        }
        Some(HwResourceKind::Dma) => describe_dma(resource, line),
        Some(HwResourceKind::BusWindow) => {
            let _ = write!(
                line,
                "Bus window at 0x{base:x} [size=0x{len:x}] -> bus 0x{:x}",
                resource.translated_base()
            );
        }
        Some(HwResourceKind::Endpoint) => {
            let _ = write!(line, "IPC endpoint {base}");
        }
        Some(HwResourceKind::Shared) => {
            let _ = write!(line, "Shared-memory region {base}");
        }
        Some(HwResourceKind::LinkAddress) => match resource.link_address_octets() {
            Some(mac) => {
                line.push_str("Link address ");
                line.push_str(&tairix_procinfo::render_mac(mac));
            }
            // An address naming no one interface — unspecified, or a group's
            // — is no device's; list the resource without inventing one.
            None => line.push_str("Link address (none of its own)"),
        },
        Some(HwResourceKind::Framebuffer) => describe_framebuffer(resource, line),
        Some(HwResourceKind::LinkDuty) => describe_link_duty(resource, line),
        Some(HwResourceKind::LinkRequest) => describe_link_request(resource, line),
        Some(HwResourceKind::IommuStream) => describe_iommu_stream(resource, line),
        Some(HwResourceKind::IommuAlias) => describe_iommu_alias(resource, line),
        Some(HwResourceKind::IommuGroup) => match resource.iommu_group() {
            Ok(group) => {
                let _ = write!(
                    line,
                    "DMA isolation group 0x{:x} on unit node {}",
                    group.id(),
                    group.unit()
                );
            }
            Err(_) => line.push_str("DMA isolation group (malformed)"),
        },
        Some(HwResourceKind::IommuReserved) => describe_iommu_reserved(resource, line),
        Some(HwResourceKind::MsiDoorbell) => describe_doorbell(resource, line),
        Some(HwResourceKind::Volume) => match resource.volume_id() {
            Some(id) => {
                let _ = write!(line, "served volume 0x{id:x}");
            }
            None => line.push_str("served volume (malformed)"),
        },
        Some(HwResourceKind::MemoryRegion) => match resource.memory_region_id() {
            Some(id) => {
                let _ = write!(line, "Memory region {id} at 0x{base:x} [size=0x{len:x}]");
            }
            None => line.push_str("memory region (malformed)"),
        },
        Some(HwResourceKind::Property) => describe_property(resource, line),
        Some(HwResourceKind::Reset) => describe_supply("Reset", resource.reset_provider(), line),
        Some(HwResourceKind::PowerDomain) => {
            describe_supply("Power domain", resource.power_domain_provider(), line);
        }
        Some(HwResourceKind::DmaContext) => match resource.dma_context() {
            Ok((context, _, _)) => {
                let _ = write!(line, "DMA context {context}");
            }
            Err(_) => line.push_str("DMA context (malformed)"),
        },
        Some(HwResourceKind::IrqQuiesce) => match resource.quiesce() {
            Ok(quiesce) => {
                let _ = write!(
                    line,
                    "Interrupt quiesce: 0x{:x} written at 0x{:x}",
                    quiesce.value, quiesce.address
                );
            }
            Err(_) => line.push_str("interrupt quiesce (malformed)"),
        },
        None => line.push_str("resource (unknown kind)"),
    }
}

/// Append a DMA constraint, and the bus a translating window rebases onto.
fn describe_dma(resource: &HwResource, line: &mut String) {
    let (base, len) = (resource.base(), resource.length());
    if base == 0 && len == 0 {
        line.push_str("DMA (no addressing constraint declared)");
        return;
    }
    let _ = write!(
        line,
        "DMA constraint: addresses below 0x{base:x} [size=0x{len:x}]"
    );
    if resource.is_translated_dma_window() {
        let _ = write!(line, " -> bus 0x{:x}", resource.translated_base());
    }
}

/// Append a scan-out surface; a malformed geometry still lists as a window,
/// its mode not shown rather than guessed.
fn describe_framebuffer(resource: &HwResource, line: &mut String) {
    let (base, len) = (resource.base(), resource.length());
    let _ = write!(line, "Framebuffer at 0x{base:x} [size=0x{len:x}]");
    if let Ok(mode) = resource.framebuffer_mode() {
        let _ = write!(
            line,
            " {}x{} stride {}",
            mode.width_px, mode.height_px, mode.stride_bytes
        );
    }
}

/// Append the reset or power domain a node names, as `label` calls it.
fn describe_supply(label: &str, supply: Result<(u32, u32), tairix_abi::Errno>, line: &mut String) {
    match supply {
        Ok((provider, index)) => {
            let _ = write!(line, "{label} {index} of node {provider}");
        }
        Err(_) => {
            let _ = write!(line, "{label} (malformed)");
        }
    }
}

fn describe_doorbell(resource: &HwResource, line: &mut String) {
    match resource.doorbell_window() {
        Ok(window) => {
            let _ = write!(
                line,
                "MSI doorbell at 0x{:x} [size=0x{:x}]",
                window.start,
                window.end - window.start
            );
        }
        Err(_) => line.push_str("MSI doorbell (malformed)"),
    }
}

fn describe_property(resource: &HwResource, line: &mut String) {
    match resource.property_value() {
        Ok((HwProperty::UsbInterface, number)) => {
            let _ = write!(line, "USB interface {number}");
        }
        Ok((HwProperty::FaultInterrupt, place)) => {
            let _ = write!(line, "Faults raised on interrupt {place} of the node");
        }
        Ok((HwProperty::KernelDriven, _)) => line.push_str("Driven by the kernel"),
        Ok((HwProperty::FixedClockRate, _)) => match resource.fixed_clock() {
            Some((index, hz)) => {
                let _ = write!(line, "Clock {index} fixed at {hz} Hz");
            }
            None => line.push_str("Fixed clock (malformed)"),
        },
        Ok((HwProperty::UsbSpeed, speed)) => {
            let name = u8::try_from(speed)
                .ok()
                .and_then(|byte| tairix_abi::usb_urb::UsbSpeed::from_u8(byte).ok())
                .map_or("unknown", |speed| match speed {
                    tairix_abi::usb_urb::UsbSpeed::Low => "low",
                    tairix_abi::usb_urb::UsbSpeed::Full => "full",
                    tairix_abi::usb_urb::UsbSpeed::High => "high",
                    tairix_abi::usb_urb::UsbSpeed::Super => "super",
                });
            let _ = write!(line, "USB {name} speed");
        }
        Ok((HwProperty::BusSpeed, hz)) => {
            let _ = write!(line, "Bus at {hz} Hz");
        }
        Ok((HwProperty::RadioCoexistence, _)) => {
            line.push_str("Keeps clear of the 2.4 GHz radio band");
        }
        Ok((HwProperty::ConsoleHost, _)) => {
            line.push_str("Shows the kernel console");
        }
        Ok((HwProperty::GpioHeaderLines, mask)) => {
            line.push_str("Lends header lines ");
            write_line_runs(HeaderLines::from_mask(mask), line);
        }
        Ok((HwProperty::ThermalCalibration, word)) => {
            let ThermalCalibration { slope, offset } = ThermalCalibration::from_word(word);
            let _ = write!(
                line,
                "Temperature calibrated at {slope} m°C a count from {offset} m°C"
            );
        }
        Ok((HwProperty::ThermalZone, zone)) => match ThermalZone::from_u64(zone) {
            Some(ThermalZone::Processor) => line.push_str("Measures the processor's temperature"),
            None => line.push_str("Thermal zone (unknown)"),
        },
        Ok((HwProperty::IoRail, word)) => match IoRail::from_word(word) {
            Some(rail) => {
                let _ = write!(
                    line,
                    "I/O voltage selected by firmware line {}, settling in {} µs",
                    rail.line, rail.settle_us
                );
            }
            None => line.push_str("I/O rail (malformed)"),
        },
        Ok((HwProperty::PowerRail, word)) => match PowerRail::from_word(word) {
            Some(rail) => {
                let level = if rail.active_low { "low" } else { "high" };
                let _ = write!(
                    line,
                    "Power switched by firmware line {}, on when {level}",
                    rail.line
                );
            }
            None => line.push_str("Power rail (malformed)"),
        },
        Ok((HwProperty::PhysicalAddressBits, bits)) => {
            let _ = write!(line, "Names {bits}-bit physical addresses");
        }
        Ok((HwProperty::BlockMedium, value)) => {
            match tairix_abi::blkio::BlkMedium::decode(&value.to_le_bytes()) {
                Some(medium) => {
                    line.push_str("Medium: ");
                    let _ = write_medium_facts(medium, line);
                }
                None => line.push_str("Medium (malformed)"),
            }
        }
        Err(_) => line.push_str("Property (malformed)"),
    }
}

/// Append `lines` as runs of consecutive lines: `2-27`, or `2-4, 9`.
fn write_line_runs(lines: HeaderLines, out: &mut String) {
    if lines.is_empty() {
        out.push_str("(none)");
        return;
    }
    let mut runs: Vec<(u8, u8)> = Vec::new();
    for number in lines.iter() {
        match runs.last_mut() {
            Some((_, end)) if end.checked_add(1) == Some(number) => *end = number,
            _ => runs.push((number, number)),
        }
    }
    for (index, &(start, end)) in runs.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        let _ = if start == end {
            write!(out, "{start}")
        } else {
            write!(out, "{start}-{end}")
        };
    }
}

/// Append the unit a function's DMA is translated by, and its streams.
fn describe_iommu_stream(resource: &HwResource, line: &mut String) {
    let Ok(streams) = resource.iommu_streams() else {
        line.push_str("DMA translation (malformed stream)");
        return;
    };
    let _ = write!(line, "DMA translated by unit node {} as ", streams.unit());
    describe_streams(streams, line);
}

/// Append the further streams the fabric delivers a function's DMA as.
fn describe_iommu_alias(resource: &HwResource, line: &mut String) {
    let Ok(streams) = resource.iommu_aliases() else {
        line.push_str("DMA alias (malformed stream)");
        return;
    };
    let _ = write!(line, "DMA aliased on unit node {} as ", streams.unit());
    describe_streams(streams, line);
}

fn describe_streams(streams: tairix_abi::IommuStreams, line: &mut String) {
    if streams.count() > 1 {
        let _ = write!(
            line,
            "streams 0x{:x} (count {})",
            streams.first(),
            streams.count()
        );
    } else {
        let _ = write!(line, "stream 0x{:x}", streams.first());
    }
}

/// Append a window firmware keeps reachable for one stream.
fn describe_iommu_reserved(resource: &HwResource, line: &mut String) {
    let Ok(window) = resource.iommu_reserved() else {
        line.push_str("Firmware DMA window (malformed)");
        return;
    };
    let _ = write!(
        line,
        "Firmware DMA window at 0x{:x} [size=0x{:x}] for stream 0x{:x}",
        window.base(),
        window.len(),
        window.stream()
    );
    match window.access() {
        tairix_abi::ReservedAccess::Read => line.push_str(", read only"),
        tairix_abi::ReservedAccess::Write => line.push_str(", write only"),
        tairix_abi::ReservedAccess::ReadWrite => {}
    }
}

/// What a supplier of `role` is called, and what a consumer's link to one.
const fn role_names(role: LinkRole) -> (&'static str, &'static str) {
    match role {
        LinkRole::Dma => ("DMA controller", "DMA request"),
        LinkRole::Clock => ("Clock controller", "Clock"),
        LinkRole::Codec => ("Audio codec", "Codec link"),
        LinkRole::InterruptLine => ("Interrupt controller", "Interrupt line"),
        LinkRole::I2c => ("I2C controller", "I2C link"),
        LinkRole::Encoder => ("Display encoder", "Encoder link"),
    }
}

/// Append a link supplier's duty: the endpoint it serves and, for a DMA
/// controller, its channels.
fn describe_link_duty(resource: &HwResource, line: &mut String) {
    let Ok(duty) = resource.link_duty() else {
        line.push_str("Link supplier (malformed duty)");
        return;
    };
    let _ = write!(
        line,
        "{} on endpoint {}",
        role_names(duty.role()).0,
        duty.endpoint()
    );
    if duty.role() == LinkRole::Dma {
        match duty.channels() {
            Some(mask) => {
                let _ = write!(line, " [channels=0x{mask:x}]");
            }
            None => line.push_str(" [channels not stated]"),
        }
    }
}

/// Append a consumer's link: its position, supplier, specifier and name.
fn describe_link_request(resource: &HwResource, line: &mut String) {
    let Ok(request) = resource.link_request() else {
        line.push_str("Link (malformed)");
        return;
    };
    let _ = write!(
        line,
        "{} {} on endpoint {} [specifier",
        role_names(request.role()).1,
        request.index(),
        request.endpoint()
    );
    for cell in request.selector() {
        let _ = write!(line, " 0x{cell:x}");
    }
    line.push(']');
    if let Ok(name) = core::str::from_utf8(request.name()) {
        if !name.is_empty() {
            let _ = write!(line, " \"{name}\"");
        }
    }
}

/// Emit the `pci.names_unresolved` advisory (fd 3) when identities were
/// rendered numerically because the database has no entry (or did not
/// load): a tool or user then knows the numeric forms are not omissions
/// from the inventory itself. Advisory only — never affects the listing,
/// the exit status, or ordering.
fn emit_unnamed_record(out: &dyn Output, unnamed: u64, database_loaded: bool) {
    let message = if unnamed == 1 {
        String::from("1 device rendered with numeric ids.")
    } else {
        format!("{unnamed} devices rendered with numeric ids.")
    };
    let ai = format!(
        "{{\"subject\":\"pci_listing\",\
         \"omission\":{{\"reason\":\"name_not_in_database\",\
         \"entry_class\":\"device_name\",\"omitted_count\":{unnamed},\
         \"database_loaded\":{database_loaded},\
         \"stdout_is_exhaustive\":true}},\
         \"suggestion\":{}}}",
        Suggestion::new(&["lspci", "-nn"])
    );
    let record = StdInfoRecord::new(
        OWN_WORD,
        StdInfoKind::Omission,
        "pci.names_unresolved",
        Severity::Info,
        Human::with_suggestion(&message, "Use `lspci -nn` to see names and ids together."),
    )
    .with_ai(&ai);
    let mut buf = [0u8; 512];
    if let Ok(len) = record.write_jsonl(&mut buf) {
        out.info(&buf[..len]);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use alloc::string::{String, ToString};
    use alloc::vec::Vec;
    use core::cell::RefCell;

    use tairix_abi::hwtree::{HwDeviceClass, HwMatchKey, HwTreeHeader, HW_NODE_ROOT};
    use tairix_abi::Errno;
    use tairix_devids::{textdb, DbKind};
    use tairix_help::SourceError;

    use super::*;
    use crate::command::parse;

    /// A `pci.ids`-grammar fixture compiled through the real import
    /// pipeline: one named vendor+device, one named class table. Intel and
    /// the SATA class are deliberately absent so the numeric fallbacks and
    /// the advisory record are exercised.
    const FIXTURE_DB: &str = "\
1af4  Red Hat, Inc.
\t1000  Virtio network device
C 02  Network controller
\t00  Ethernet controller
";

    fn fixture_table() -> Vec<u8> {
        textdb::parse(DbKind::Pci, FIXTURE_DB.as_bytes())
            .expect("fixture text vets")
            .encode()
    }

    /// The canned tree: a root bus (#1) carrying a PCI host bridge (#2)
    /// with two functions — a named virtio NIC (#3) and an unnamed AHCI
    /// controller (#4, with declared resources) — plus a non-PCI timer
    /// (#5) the listing must ignore.
    fn fixture_tree() -> Vec<u8> {
        let mut root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Bus);
        root.push_match_key(HwMatchKey::compatible(b"fixture,root").expect("fits"))
            .expect("key fits");
        let mut bridge = HwNode::new(2, 1, HwDeviceClass::Bus);
        bridge
            .push_match_key(HwMatchKey::compatible(b"fixture,pcie").expect("fits"))
            .expect("key fits");
        let mut nic = HwNode::new(3, 2, HwDeviceClass::Network);
        nic.push_match_key(HwMatchKey::pci(0x1af4, 0x1000, 0x02_00_00))
            .expect("key fits");
        let mut ahci = HwNode::new(4, 2, HwDeviceClass::Storage);
        ahci.push_match_key(HwMatchKey::pci(0x8086, 0x2922, 0x01_06_01))
            .expect("key fits");
        ahci.push_resource(HwResource::mmio(0xfe00_0000, 0x1000))
            .expect("resource fits");
        ahci.push_resource(HwResource::irq(33, 1))
            .expect("resource fits");
        let mut timer = HwNode::new(5, 1, HwDeviceClass::Timer);
        timer
            .push_match_key(HwMatchKey::compatible(b"fixture,timer").expect("fits"))
            .expect("key fits");

        let nodes = [root, bridge, nic, ahci, timer];
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&HwTreeHeader::new(1, nodes.len() as u64).to_le_bytes());
        for node in nodes {
            bytes.extend_from_slice(&node.to_le_bytes());
        }
        bytes
    }

    /// A transport serving one canned `HARDWARE_TREE` reply (or refusal).
    /// The fixture tree fits one page, so the paged fetch issues exactly
    /// one request.
    struct Fixture {
        reply: Result<Vec<u8>, Errno>,
    }

    impl Transport for Fixture {
        fn query(&self, _request: &[u8]) -> Result<Vec<u8>, Errno> {
            self.reply.clone()
        }
    }

    /// Captures listing bytes and fd-3 advisory records.
    struct Recorder {
        text: RefCell<String>,
        infos: RefCell<Vec<String>>,
    }

    impl Recorder {
        fn new() -> Self {
            Self {
                text: RefCell::new(String::new()),
                infos: RefCell::new(Vec::new()),
            }
        }

        fn lines(&self) -> Vec<String> {
            self.text
                .borrow()
                .lines()
                .map(ToString::to_string)
                .collect()
        }
    }

    impl Output for Recorder {
        fn write_all(&self, bytes: &[u8]) -> Result<(), Errno> {
            self.text
                .borrow_mut()
                .push_str(core::str::from_utf8(bytes).expect("output is UTF-8"));
            Ok(())
        }

        fn info(&self, record: &[u8]) {
            self.infos
                .borrow_mut()
                .push(String::from_utf8_lossy(record).into_owned());
        }
    }

    /// A bundle with no help documents: the engine falls back to `USAGE`.
    struct NoHelp;

    impl HelpSource for NoHelp {
        fn locale_dirs(&self) -> Result<Vec<String>, SourceError> {
            Ok(Vec::new())
        }

        fn read(&self, _locale: &str, _file: &str) -> Result<Option<Vec<u8>>, SourceError> {
            Ok(None)
        }
    }

    fn run_case(
        args: &[&str],
        reply: Result<Vec<u8>, Errno>,
        with_db: bool,
    ) -> (Recorder, Result<(), LspciError>) {
        let command = parse(args).expect("arguments parse");
        let transport = Fixture { reply };
        let table = fixture_table();
        let database = if with_db {
            Some(DevIds::parse(DbKind::Pci, table.as_slice()).expect("fixture table decodes"))
        } else {
            None
        };
        let out = Recorder::new();
        let result = run(command, None, &transport, database.as_ref(), &NoHelp, &out);
        (out, result)
    }

    #[test]
    fn a_link_address_naming_no_one_interface_is_listed_as_none_of_its_own() {
        for octets in [[0u8; 6], [0x01, 0x00, 0x5e, 0, 0, 1]] {
            let mut line = String::new();
            describe_resource(&HwResource::link_address(octets), &mut line);
            assert_eq!(line, "Link address (none of its own)", "{octets:x?}");
        }
        let mut line = String::new();
        describe_resource(
            &HwResource::link_address([0x02, 0xaa, 0, 0, 0, 1]),
            &mut line,
        );
        assert_eq!(line, "Link address 02:aa:00:00:00:01");
    }

    #[test]
    fn default_listing_names_what_the_database_knows() {
        let (out, result) = run_case(&[], Ok(fixture_tree()), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines(),
            [
                "#3 Ethernet controller: Red Hat, Inc. Virtio network device",
                "#4 Class 0106: Vendor 8086 Device 2922",
            ]
        );
        // The unnamed AHCI controller is advised on fd 3, and only it.
        let infos = out.infos.borrow();
        assert_eq!(infos.len(), 1, "{infos:?}");
        assert!(
            infos[0].contains("\"pci.names_unresolved\""),
            "{}",
            infos[0]
        );
        assert!(infos[0].contains("\"omitted_count\":1"), "{}", infos[0]);
    }

    #[test]
    fn numeric_and_both_modes_render_ids() {
        let (out, result) = run_case(&["-n"], Ok(fixture_tree()), true);
        result.expect("listing succeeds");
        assert_eq!(out.lines(), ["#3 0200: 1af4:1000", "#4 0106: 8086:2922"]);
        // Numeric mode shows every id already; no advisory is emitted.
        assert!(out.infos.borrow().is_empty());

        let (out, result) = run_case(&["-nn"], Ok(fixture_tree()), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines(),
            [
                "#3 Ethernet controller [0200]: Red Hat, Inc. Virtio network device [1af4:1000]",
                "#4 Class 0106 [0106]: Vendor 8086 Device 2922 [8086:2922]",
            ]
        );
    }

    #[test]
    fn a_missing_database_degrades_to_numeric_forms() {
        let (out, result) = run_case(&[], Ok(fixture_tree()), false);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines(),
            [
                "#3 Class 0200: Vendor 1af4 Device 1000",
                "#4 Class 0106: Vendor 8086 Device 2922",
            ]
        );
        let infos = out.infos.borrow();
        assert_eq!(infos.len(), 1, "{infos:?}");
        assert!(
            infos[0].contains("\"database_loaded\":false"),
            "{}",
            infos[0]
        );
    }

    #[test]
    fn slot_and_device_filters_select() {
        let (out, result) = run_case(&["-s", "4"], Ok(fixture_tree()), true);
        result.expect("listing succeeds");
        assert_eq!(out.lines(), ["#4 Class 0106: Vendor 8086 Device 2922"]);

        let (out, result) = run_case(&["-d", "1af4:"], Ok(fixture_tree()), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines(),
            ["#3 Ethernet controller: Red Hat, Inc. Virtio network device"]
        );

        let (out, result) = run_case(&["-d", ":2922"], Ok(fixture_tree()), true);
        result.expect("listing succeeds");
        assert_eq!(out.lines(), ["#4 Class 0106: Vendor 8086 Device 2922"]);
    }

    #[test]
    fn verbose_appends_the_declared_resources() {
        let (out, result) = run_case(&["-v", "-s", "4"], Ok(fixture_tree()), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines(),
            [
                "#4 Class 0106: Vendor 8086 Device 2922",
                "  MMIO window at 0xfe000000 [size=0x1000]",
                "  IRQ line 33",
            ]
        );
    }

    /// The row `describe_resource` writes for `resource`.
    fn described(resource: &HwResource) -> String {
        let mut line = String::new();
        describe_resource(resource, &mut line);
        line
    }

    #[test]
    fn verbose_names_a_memory_region_by_its_id_and_span() {
        assert_eq!(
            described(&HwResource::memory_region(0x1_0000_0000, 0x400_0000, 1)),
            "Memory region 1 at 0x100000000 [size=0x4000000]"
        );
    }

    #[test]
    fn verbose_names_a_reset_and_a_power_domain_by_the_node_providing_them() {
        assert_eq!(described(&HwResource::reset(7, 0)), "Reset 0 of node 7");
        assert_eq!(
            described(&HwResource::power_domain(7, 1)),
            "Power domain 1 of node 7"
        );
        let mut wire = HwResource::reset(7, 0).to_le_bytes();
        wire[16] = 2;
        let malformed = HwResource::from_bytes(&wire).expect("the kind is known");
        assert_eq!(described(&malformed), "Reset (malformed)");
    }

    #[test]
    fn verbose_names_a_dma_context_by_its_id() {
        let context = HwResource::dma_context_grant(3, 0x41, 0x2000);
        assert_eq!(described(&context), "DMA context 3");
        let mut wire = context.to_le_bytes();
        wire[4] = 1;
        let malformed = HwResource::from_bytes(&wire).expect("the kind is known");
        assert_eq!(described(&malformed), "DMA context (malformed)");
    }

    #[test]
    fn verbose_names_an_interrupt_quiesce_by_its_write() {
        let quiesce = HwResource::irq_quiesce(tairix_abi::IrqQuiesce {
            address: 0xFE30_0038,
            value: 0,
        });
        assert_eq!(
            described(&quiesce),
            "Interrupt quiesce: 0x0 written at 0xfe300038"
        );
        let mut wire = quiesce.to_le_bytes();
        wire[8] = 0x3A;
        let malformed = HwResource::from_bytes(&wire).expect("the kind is known");
        assert_eq!(described(&malformed), "interrupt quiesce (malformed)");
    }

    #[test]
    fn verbose_names_each_link_resource_by_what_it_grants() {
        use tairix_abi::driver::clock::CLOCK_CONTROLLER_ENDPOINTS;
        use tairix_abi::driver::codec::CODEC_ENDPOINTS;
        use tairix_abi::driver::dmaengine::DMA_CONTROLLER_ENDPOINTS;
        use tairix_abi::hwlink::{LinkDuty, LinkRequest};
        let endpoint = DMA_CONTROLLER_ENDPOINTS.endpoint(9);
        let clock = CLOCK_CONTROLLER_ENDPOINTS.endpoint(4);
        let codec = CODEC_ENDPOINTS.endpoint(6);
        let mut function = HwNode::new(2, HW_NODE_ROOT, HwDeviceClass::Dma);
        function
            .push_match_key(HwMatchKey::pci(0x8086, 0x3483, 0x08_01_00))
            .expect("key fits");
        for resource in [
            HwResource::dma_translated(
                0x4000_0000,
                0x4000_0000,
                0xc000_0000,
                tairix_abi::DmaCoherence::Snooped,
            ),
            HwResource::duty(&LinkDuty::new(endpoint, Some(0x7f5)).expect("valid")),
            HwResource::duty(&LinkDuty::new(endpoint, None).expect("valid")),
            HwResource::request(&LinkRequest::new(endpoint, 1, &[3], b"rx").expect("valid")),
            HwResource::duty(&LinkDuty::new(clock, None).expect("valid")),
            HwResource::request(&LinkRequest::new(clock, 0, &[0x1e], b"pwm").expect("valid")),
            HwResource::request(&LinkRequest::new(codec, 0, &[1, 0], b"").expect("valid")),
            HwResource::fixed_clock_rate(1, 54_000_000).expect("fits"),
        ] {
            function.push_resource(resource).expect("resource fits");
        }
        let mut blob = HwTreeHeader::new(1, 1).to_le_bytes().to_vec();
        blob.extend_from_slice(&function.to_le_bytes());
        let (out, result) = run_case(&["-v"], Ok(blob), true);
        result.expect("listing succeeds");
        let lines = out.lines();
        assert_eq!(
            lines[1..],
            [
                "  DMA constraint: addresses below 0x40000000 [size=0x40000000] -> bus 0xc0000000"
                    .to_string(),
                std::format!("  DMA controller on endpoint {endpoint} [channels=0x7f5]"),
                std::format!("  DMA controller on endpoint {endpoint} [channels not stated]"),
                std::format!("  DMA request 1 on endpoint {endpoint} [specifier 0x3] \"rx\""),
                std::format!("  Clock controller on endpoint {clock}"),
                std::format!("  Clock 0 on endpoint {clock} [specifier 0x1e] \"pwm\""),
                std::format!("  Codec link 0 on endpoint {codec} [specifier 0x1 0x0]"),
                "  Clock 1 fixed at 54000000 Hz".to_string(),
            ]
        );
    }

    #[test]
    fn verbose_names_the_unit_a_function_is_translated_by() {
        let mut function = HwNode::new(2, HW_NODE_ROOT, HwDeviceClass::Storage);
        function
            .push_match_key(HwMatchKey::pci(0x1af4, 0x1042, 0x01_00_00))
            .expect("key fits");
        for resource in [
            HwResource::iommu_stream(tairix_abi::IommuStreams::new(40, 0x18, 1).expect("valid")),
            HwResource::iommu_stream(tairix_abi::IommuStreams::new(40, 0x20, 4).expect("valid")),
            HwResource::iommu_alias(tairix_abi::IommuStreams::new(40, 0x0200, 1).expect("valid")),
            HwResource::iommu_group_member(tairix_abi::IommuGroup::new(40, 0x10)),
            HwResource::iommu_reserved_window(
                tairix_abi::IommuReservedWindow::new(
                    0x18,
                    0x7b80_0000,
                    0x10_0000,
                    tairix_abi::ReservedAccess::Read,
                )
                .expect("valid"),
            ),
        ] {
            function.push_resource(resource).expect("resource fits");
        }
        let mut blob = HwTreeHeader::new(1, 1).to_le_bytes().to_vec();
        blob.extend_from_slice(&function.to_le_bytes());
        let (out, result) = run_case(&["-v"], Ok(blob), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines()[1..],
            [
                "  DMA translated by unit node 40 as stream 0x18",
                "  DMA translated by unit node 40 as streams 0x20 (count 4)",
                "  DMA aliased on unit node 40 as stream 0x200",
                "  DMA isolation group 0x10 on unit node 40",
                "  Firmware DMA window at 0x7b800000 [size=0x100000] for stream 0x18, read only",
            ]
        );
    }

    #[test]
    fn verbose_names_the_usb_interface_a_node_is() {
        let mut interface = HwNode::new(2, HW_NODE_ROOT, HwDeviceClass::Input);
        interface
            .push_match_key(HwMatchKey::pci(0x1af4, 0x1042, 0x0C_03_30))
            .expect("key fits");
        interface
            .push_resource(HwResource::property(HwProperty::UsbInterface, 1))
            .expect("resource fits");
        let mut blob = HwTreeHeader::new(1, 1).to_le_bytes().to_vec();
        blob.extend_from_slice(&interface.to_le_bytes());
        let (out, result) = run_case(&["-v"], Ok(blob), true);
        result.expect("listing succeeds");
        assert_eq!(out.lines()[1..], ["  USB interface 1"]);
    }

    #[test]
    fn verbose_names_a_unit_s_fault_interrupt_and_address_width() {
        let mut unit = HwNode::new(2, HW_NODE_ROOT, HwDeviceClass::Iommu);
        unit.push_match_key(HwMatchKey::pci(0x1022, 0x1419, 0x08_06_00))
            .expect("key fits");
        unit.push_resource(HwResource::property(HwProperty::FaultInterrupt, 1))
            .expect("resource fits");
        unit.push_resource(HwResource::property(HwProperty::PhysicalAddressBits, 48))
            .expect("resource fits");
        let mut blob = HwTreeHeader::new(1, 1).to_le_bytes().to_vec();
        blob.extend_from_slice(&unit.to_le_bytes());
        let (out, result) = run_case(&["-v"], Ok(blob), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines()[1..],
            [
                "  Faults raised on interrupt 1 of the node",
                "  Names 48-bit physical addresses",
            ]
        );
    }

    #[test]
    fn verbose_says_the_kernel_drives_an_interrupt_controller() {
        let mut gic = HwNode::new(2, HW_NODE_ROOT, HwDeviceClass::InterruptController);
        gic.push_match_key(HwMatchKey::pci(0x1af4, 0x1000, 0x08_00_00))
            .expect("key fits");
        gic.push_resource(HwResource::property(HwProperty::KernelDriven, 1))
            .expect("resource fits");
        let mut blob = HwTreeHeader::new(1, 1).to_le_bytes().to_vec();
        blob.extend_from_slice(&gic.to_le_bytes());
        let (out, result) = run_case(&["-v"], Ok(blob), true);
        result.expect("listing succeeds");
        assert_eq!(out.lines()[1..], ["  Driven by the kernel"]);
    }

    #[test]
    fn every_link_role_is_named_for_its_supplier_and_its_consumers() {
        for &role in tairix_abi::hwlink::LinkRole::ALL {
            let (supplier, link) = super::role_names(role);
            assert!(!supplier.is_empty() && !link.is_empty(), "{role:?}");
        }
    }

    #[test]
    fn verbose_names_the_speed_a_bus_is_declared_to_run_at() {
        let mut ddc = HwNode::new(2, HW_NODE_ROOT, HwDeviceClass::Bus);
        ddc.push_match_key(HwMatchKey::pci(0x1af4, 0x1000, 0x0c_80_00))
            .expect("key fits");
        ddc.push_resource(HwResource::property(HwProperty::BusSpeed, 97_500))
            .expect("resource fits");
        let mut blob = HwTreeHeader::new(1, 1).to_le_bytes().to_vec();
        blob.extend_from_slice(&ddc.to_le_bytes());
        let (out, result) = run_case(&["-v"], Ok(blob), true);
        result.expect("listing succeeds");
        assert_eq!(out.lines()[1..], ["  Bus at 97500 Hz"]);
    }

    #[test]
    fn verbose_says_a_transmitter_keeps_clear_of_the_radio_band() {
        let mut hdmi = HwNode::new(2, HW_NODE_ROOT, HwDeviceClass::Display);
        hdmi.push_match_key(HwMatchKey::pci(0x1af4, 0x1000, 0x03_00_00))
            .expect("key fits");
        hdmi.push_resource(HwResource::property(HwProperty::RadioCoexistence, 1))
            .expect("resource fits");
        let mut blob = HwTreeHeader::new(1, 1).to_le_bytes().to_vec();
        blob.extend_from_slice(&hdmi.to_le_bytes());
        let (out, result) = run_case(&["-v"], Ok(blob), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines()[1..],
            ["  Keeps clear of the 2.4 GHz radio band"]
        );
    }

    #[test]
    fn verbose_states_a_header_s_lines_and_a_sensor_s_zone_and_calibration() {
        let mut gpio = HwNode::new(2, HW_NODE_ROOT, HwDeviceClass::Other);
        gpio.push_match_key(HwMatchKey::pci(0x1af4, 0x1000, 0x08_80_00))
            .expect("key fits");
        let lent = HeaderLines::span(2, 4).mask() | HeaderLines::span(9, 9).mask();
        gpio.push_resource(HwResource::property(HwProperty::GpioHeaderLines, lent))
            .expect("resource fits");
        let calibration = ThermalCalibration {
            slope: -487,
            offset: 410_040,
        };
        gpio.push_resource(HwResource::property(
            HwProperty::ThermalCalibration,
            calibration.to_word(),
        ))
        .expect("resource fits");
        gpio.push_resource(HwResource::property(
            HwProperty::ThermalZone,
            ThermalZone::Processor.as_u64(),
        ))
        .expect("resource fits");
        let mut blob = HwTreeHeader::new(1, 1).to_le_bytes().to_vec();
        blob.extend_from_slice(&gpio.to_le_bytes());
        let (out, result) = run_case(&["-v"], Ok(blob), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines()[1..],
            [
                "  Lends header lines 2-4, 9",
                "  Temperature calibrated at -487 m°C a count from 410040 m°C",
                "  Measures the processor's temperature",
            ]
        );
    }

    #[test]
    fn verbose_states_the_rails_the_firmware_switches_for_a_device() {
        let mut host = HwNode::new(2, HW_NODE_ROOT, HwDeviceClass::Other);
        host.push_match_key(HwMatchKey::pci(0x1af4, 0x1001, 0x01_80_00))
            .expect("key fits");
        host.push_resource(HwResource::io_rail(IoRail {
            line: 4,
            level_1v8: Some(true),
            level_3v3: Some(false),
            settle_us: 5000,
        }))
        .expect("resource fits");
        let power = PowerRail {
            line: 6,
            active_low: false,
            startup_us: 0,
            off_on_us: 0,
        };
        host.push_resource(HwResource::power_rail(power).expect("fits"))
            .expect("resource fits");
        host.push_resource(HwResource::property(HwProperty::IoRail, u64::MAX))
            .expect("resource fits");
        let mut blob = HwTreeHeader::new(1, 1).to_le_bytes().to_vec();
        blob.extend_from_slice(&host.to_le_bytes());
        let (out, result) = run_case(&["-v"], Ok(blob), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines()[1..],
            [
                "  I/O voltage selected by firmware line 4, settling in 5000 µs",
                "  Power switched by firmware line 6, on when high",
                "  I/O rail (malformed)",
            ]
        );
    }

    #[test]
    fn verbose_says_which_display_shows_the_kernel_console() {
        let mut gpu = HwNode::new(2, HW_NODE_ROOT, HwDeviceClass::Display);
        gpu.push_match_key(HwMatchKey::pci(0x1af4, 0x1050, 0x03_80_00))
            .expect("key fits");
        gpu.push_resource(HwResource::property(HwProperty::ConsoleHost, 1))
            .expect("resource fits");
        let mut blob = HwTreeHeader::new(1, 1).to_le_bytes().to_vec();
        blob.extend_from_slice(&gpu.to_le_bytes());
        let (out, result) = run_case(&["-v"], Ok(blob), true);
        result.expect("listing succeeds");
        assert_eq!(out.lines()[1..], ["  Shows the kernel console"]);
    }

    #[test]
    fn verbose_shows_where_a_function_s_messages_are_written() {
        let mut nic = HwNode::new(2, HW_NODE_ROOT, HwDeviceClass::Network);
        nic.push_match_key(HwMatchKey::pci(0x1af4, 0x1041, 0x02_00_00))
            .expect("key fits");
        nic.push_resource(HwResource::msi_doorbell(0x0809_0000, 0x1000).expect("a page"))
            .expect("resource fits");
        let mut blob = HwTreeHeader::new(1, 1).to_le_bytes().to_vec();
        blob.extend_from_slice(&nic.to_le_bytes());
        let (out, result) = run_case(&["-v"], Ok(blob), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines()[1..],
            ["  MSI doorbell at 0x8090000 [size=0x1000]"]
        );
    }

    #[test]
    fn tree_view_shows_the_parent_chain() {
        let (out, result) = run_case(&["-t"], Ok(fixture_tree()), true);
        result.expect("listing succeeds");
        // Context (bus) nodes name their match-key identity so an
        // intermediate bus is informative, not a bare `#n bus`.
        assert_eq!(
            out.lines(),
            [
                "#1 bus [fixture,root]",
                "  #2 bus [fixture,pcie]",
                "    #3 Ethernet controller: Red Hat, Inc. Virtio network device",
                "    #4 Class 0106: Vendor 8086 Device 2922",
            ]
        );
    }

    /// A tree whose nodes carry the *huge* synthetic ids the bootstrap-floor
    /// probes and the boot-display shim mint (a reserved space based at
    /// `0x8000_0000`): a root bus at `0x8002_0000` and a PCI function at
    /// `0x8002_0001` — the exact shape that used to print as `#2147614721`.
    fn synthetic_id_tree() -> Vec<u8> {
        let synthetic_root = 0x8002_0000;
        let synthetic_fn = 0x8002_0001;
        let mut root = HwNode::new(synthetic_root, HW_NODE_ROOT, HwDeviceClass::Bus);
        root.push_match_key(HwMatchKey::compatible(b"synthetic,bus").expect("fits"))
            .expect("key fits");
        let mut nic = HwNode::new(synthetic_fn, synthetic_root, HwDeviceClass::Network);
        nic.push_match_key(HwMatchKey::pci(0x1af4, 0x1000, 0x02_00_00))
            .expect("key fits");

        let nodes = [root, nic];
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&HwTreeHeader::new(1, nodes.len() as u64).to_le_bytes());
        for node in nodes {
            bytes.extend_from_slice(&node.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn huge_synthetic_node_ids_render_as_small_sequential_numbers() {
        // The regression: a function on a node with a huge reserved
        // synthetic id must list as a small `#n`, never the raw id.
        let (out, result) = run_case(&[], Ok(synthetic_id_tree()), true);
        result.expect("listing succeeds");
        // The root bus is #1, the PCI function is #2 — no huge number.
        assert_eq!(
            out.lines(),
            ["#2 Ethernet controller: Red Hat, Inc. Virtio network device"]
        );

        // `-s` selects on that displayed number, not the node id.
        let (out, result) = run_case(&["-s", "2"], Ok(synthetic_id_tree()), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines(),
            ["#2 Ethernet controller: Red Hat, Inc. Virtio network device"]
        );

        // The tree view numbers the context bus small too and names its
        // identity.
        let (out, result) = run_case(&["-t"], Ok(synthetic_id_tree()), true);
        result.expect("listing succeeds");
        assert_eq!(
            out.lines(),
            [
                "#1 bus [synthetic,bus]",
                "  #2 Ethernet controller: Red Hat, Inc. Virtio network device",
            ]
        );
    }

    #[test]
    fn a_refused_query_is_fatal_with_the_reason() {
        let (out, result) = run_case(&[], Err(Errno::PermissionDenied), true);
        assert_eq!(result, Err(LspciError::PermissionDenied));
        assert!(out.lines().is_empty(), "nothing is fabricated");
    }

    #[test]
    fn a_malformed_reply_fails_closed() {
        // Not a whole number of node records after the snapshot header.
        let (out, result) = run_case(&[], Ok(alloc::vec![0u8; HwNode::WIRE_LEN + 1]), true);
        assert_eq!(result, Err(LspciError::Service(Errno::BadMagic)));
        assert!(out.lines().is_empty(), "no partial inventory is rendered");
    }

    #[test]
    fn an_empty_tree_lists_nothing_cleanly() {
        let empty = HwTreeHeader::new(1, 0).to_le_bytes().to_vec();
        let (out, result) = run_case(&[], Ok(empty), true);
        result.expect("an empty inventory is not an error");
        assert!(out.lines().is_empty());
        assert!(out.infos.borrow().is_empty());
    }

    #[test]
    fn help_falls_back_to_the_usage_banner() {
        let (out, result) = run_case(&["-?"], Ok(Vec::new()), true);
        result.expect("help renders");
        assert_eq!(out.lines(), [USAGE]);
    }

    /// Every locale's `OPTIONS` section documents exactly the switches this
    /// parser accepts (`plans/APPS.md` §3.1): the flag tokens are
    /// language-neutral, so each translated document must carry the same
    /// keys as the canonical one. The documents are read from the bundle's
    /// own on-disk `Help/` tree — the single source the image builder
    /// plants — never a copy embedded in this crate.
    #[test]
    fn help_documents_the_parser_switches() {
        use std::fs;

        let help_root = alloc::format!("{}/Help", env!("CARGO_MANIFEST_DIR"));
        for locale in tairix_help::REQUIRED_LOCALES {
            let path = alloc::format!("{help_root}/{locale}/lspci.md");
            let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
            for switch in [
                "`-n`",
                "`-nn`",
                "`-v`",
                "`-t`",
                "`-d [<vendor>]:[<device>]`",
                "`-s <node>`",
                "`-?, --help`",
            ] {
                assert!(
                    text.contains(switch),
                    "{locale}/lspci.md must document {switch}"
                );
            }
        }
    }
}
