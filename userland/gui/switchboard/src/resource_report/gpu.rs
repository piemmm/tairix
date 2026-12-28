//! A GPU's pane: how much of the time work is on it, the clocks it runs at,
//! and the memory its clients hold, as its own driver tells them.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::gpu::{GpuDeviceStats, GpuUsage};
use tairix_controls::PressureKind;
use tairix_procinfo::display::format_bytes;

use super::graphics::{busy_hero, busy_reading, clock_line, match_keys, Utilisation};
use crate::sample::Sample;
use crate::view::reading::{ReadingFact, Unmeasured};
use crate::view::resources::{
    BlockBody, DeviceAction, DeviceId, PaneBlock, RailGroup, ResourceControl, ResourceDevice, Trace,
};

/// The pane of the GPU `stats` tells of, the `at`th of `count`.
pub(super) fn device(
    sample: &Sample,
    stats: &GpuDeviceStats,
    utilisation: Utilisation<'_>,
    (at, count): (usize, usize),
) -> ResourceDevice {
    let role = PressureKind::Gpu.signal_role();
    let name = if count > 1 {
        format!("GPU {}", at + 1)
    } else {
        String::from("GPU")
    };
    ResourceDevice {
        id: DeviceId::Gpu(stats.node),
        group: RailGroup::Graphics,
        name,
        kind: PressureKind::Gpu,
        reading: busy_reading(utilisation.share),
        trend: Trace::single(role, utilisation.history.to_vec()),
        hero: busy_hero(utilisation, "% busy", "time work was on it")
            .with_context(context(&stats.usage)),
        blocks: alloc::vec![PaneBlock::full("GPU", facts(sample, stats))],
        banner: None,
        actions: alloc::vec![DeviceAction::absent(
            ResourceControl::CopyReadings,
            "Copy readings"
        )],
    }
}

/// The lines under the reading: how fast it runs, and what its clients hold.
fn context(usage: &GpuUsage) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(clock) = usage.clock {
        lines.push(format!("Running at {}", clock_line(clock)));
    }
    lines.push(format!("{} held by its clients", held(usage)));
    lines
}

/// The memory its clients hold, of all they may.
fn held(usage: &GpuUsage) -> String {
    format!(
        "{} of {}",
        format_bytes(usage.mem_used_bytes),
        format_bytes(usage.mem_total_bytes)
    )
}

/// What the device is and does, a row a fact.
fn facts(sample: &Sample, stats: &GpuDeviceStats) -> BlockBody {
    let usage = &stats.usage;
    let clock = |label, rate: Option<_>| match rate {
        Some(rate) => ReadingFact::text(label, clock_line(rate)),
        None => ReadingFact::absent(label, Unmeasured::NoInterface),
    };
    let mut facts = alloc::vec![
        ReadingFact::text("Hardware node", format!("node {}", stats.node)),
        clock("Clock", usage.clock),
        clock("Memory path clock", usage.memory_clock),
        ReadingFact::text("Contexts", usage.contexts.to_string()),
        ReadingFact::text("Memory held", held(usage)),
    ];
    let node = sample
        .hardware
        .iter()
        .flatten()
        .find(|node| node.id() == stats.node);
    if let Some(node) = node {
        facts.push(ReadingFact::text("Match keys", match_keys(node)));
    }
    BlockBody::Facts(facts)
}
