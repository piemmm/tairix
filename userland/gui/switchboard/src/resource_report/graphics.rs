//! The Compositor pane: how busy the display device is and how fast it runs,
//! what the last composited frame cost, the compositing path, and the device
//! itself (`plans/switchboard/06-graphics.png`).
//!
//! Named for the display path, not for a GPU: a framebuffer-only or headless
//! machine has no GPU and would read an empty *GPU* pane — but it still
//! composites, and that work is what a reader needs. A GPU a driver serves
//! has a pane of its own. A frame is told in counts of work alone, because a
//! duration is neither reproducible nor assertable.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::display_ipc::DisplayStats;
use tairix_abi::driver::clock::ClockRate;
use tairix_abi::hwtree::{HwDeviceClass, HwNode};
use tairix_abi::switchboard_ipc::FrameReport;
use tairix_controls::PressureKind;
use tairix_procinfo::display::{format_bytes, percent, whole_percent};

use crate::format::{format_clock, format_pixels, pixel_parts};
use crate::sample::{DegradedField, Sample};
use crate::view::reading::{absence_statement, Reading, ReadingFact, Unmeasured};
use crate::view::resources::{
    BlockBody, DeviceAction, DeviceId, HeroInstrument, PaneBlock, PaneHero, RailGroup,
    ResourceControl, ResourceDevice, Trace,
};

/// The graphics device's busy share over the last interval, and the shares
/// before it, oldest first.
#[derive(Copy, Clone, Debug)]
pub(super) struct Utilisation<'a> {
    pub share: Option<u16>,
    pub history: &'a [u16],
}

/// The display path's rail entry and pane.
pub(super) fn device(
    sample: &Sample,
    frame: Option<FrameReport>,
    stats: Option<&DisplayStats>,
    utilisation: Utilisation<'_>,
    history: &[u16],
) -> ResourceDevice {
    // A device whose driver answers is read for its own load; without one,
    // what the desktop counts of its frames is all there is to read.
    let (reading, trend, hero) = match stats {
        Some(stats) => (
            busy_reading(utilisation.share),
            utilisation.history,
            busy_hero(utilisation, "% utilised", measure(stats)).with_context(device_lines(stats)),
        ),
        None => (
            frame.map_or(Reading::Absent(Unmeasured::Unavailable), |frame| {
                Reading::measured(format_pixels(frame.damaged_px))
            }),
            history,
            frame_hero(frame, history),
        ),
    };
    ResourceDevice {
        id: DeviceId::Graphics,
        group: RailGroup::Graphics,
        name: String::from("Compositor"),
        kind: PressureKind::Gpu,
        reading,
        trend: Trace::single(PressureKind::Gpu.signal_role(), trend.to_vec()),
        hero,
        blocks: blocks(sample, frame, stats, utilisation.share, history),
        banner: None,
        actions: actions(),
    }
}

/// A busy share as a rail reads it: absent until an interval is measured.
pub(super) fn busy_reading(share: Option<u16>) -> Reading {
    share.map_or(Reading::Absent(Unmeasured::Unavailable), |permille| {
        Reading::measured(percent(permille))
    })
}

/// A device's busy share at the head of its pane, over the shares before it:
/// `unit` beside the figure, and `counts` what the share is of.
pub(super) fn busy_hero(utilisation: Utilisation<'_>, unit: &str, counts: &str) -> PaneHero {
    let hero = match utilisation.share {
        Some(permille) => PaneHero::facts(Reading::measured(whole_percent(permille)), unit),
        None => PaneHero::facts(Reading::Absent(Unmeasured::Unavailable), ""),
    };
    let role = PressureKind::Gpu.signal_role();
    hero.with_instrument(
        HeroInstrument::trend(Trace::single(role, utilisation.history.to_vec())),
        &format!("100% full scale · {counts}"),
    )
}

/// A clock's rate against the most it runs at.
pub(super) fn clock_line(clock: ClockRate) -> String {
    let most = format_clock(clock.max_hz);
    if clock.hz == 0 {
        return format!("stopped · up to {most}");
    }
    format!("{} of {most}", format_clock(clock.hz))
}

/// The lines under the device's utilisation: how fast its own compositor
/// runs, and the memory it owns.
fn device_lines(stats: &DisplayStats) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(clock) = stats.clock {
        lines.push(format!("Running at {}", clock_line(clock)));
    }
    lines.push(format!("Video memory: {}", memory_line(stats)));
    lines
}

/// What a frame blended to change what it changed, at the head of the pane of
/// a device whose own load nobody answers for.
fn frame_hero(frame: Option<FrameReport>, history: &[u16]) -> PaneHero {
    let Some(frame) = frame else {
        // Only the desktop can count this, and it has not spoken yet: an
        // absent reading, never a zero that would read as an idle frame.
        return PaneHero::facts(Reading::Absent(Unmeasured::Unavailable), "")
            .with_context(alloc::vec![String::from(
                "No frame has been reported yet. Only the session that owns the compositor can count one.",
            )]);
    };
    let (blended, unit) = pixel_parts(frame.blended_px);
    PaneHero {
        value: Reading::measured(blended),
        unit: format!("{unit} blended"),
        context: alloc::vec![
            format!(
                "to recompose {} of {} on screen",
                format_pixels(frame.damaged_px),
                format_pixels(frame.screen_px)
            ),
            overdraw_line(&frame),
        ],
        instrument: HeroInstrument::trend(Trace::single(
            PressureKind::Gpu.signal_role(),
            history.to_vec(),
        )),
        caption: String::from("damaged pixels per frame"),
    }
}

/// How many layer contributions the frame paid for every pixel it changed.
///
/// Derived from the two counts beside it rather than sent, so the line can
/// never disagree with them. A frame with no damage to divide by says so.
fn overdraw_line(frame: &FrameReport) -> String {
    match frame
        .blended_px
        .saturating_mul(10)
        .checked_div(frame.damaged_px)
    {
        Some(tenths) => format!("{}.{}x overdraw", tenths / 10, tenths % 10),
        None => String::from("nothing damaged"),
    }
}

/// The compositor's trace, the frame-work breakdown, the compositing path,
/// and the device.
fn blocks(
    sample: &Sample,
    frame: Option<FrameReport>,
    stats: Option<&DisplayStats>,
    busy_permille: Option<u16>,
    history: &[u16],
) -> Vec<PaneBlock> {
    alloc::vec![
        PaneBlock::full("COMPOSITOR", compositor_block(frame, history)),
        PaneBlock::half("FRAME WORK — COUNTS ONLY", frame_block(frame)),
        PaneBlock::half(
            "COMPOSITING PATH",
            BlockBody::Facts(path_facts(sample, frame, stats)),
        ),
        PaneBlock::full(
            "GRAPHICS DEVICE",
            device_block(sample, stats, busy_permille)
        ),
    ]
}

/// What each of the last frames damaged, against the screen: nought for one
/// that recomposed nothing, so the trace runs on while the desktop is still.
fn compositor_block(frame: Option<FrameReport>, history: &[u16]) -> BlockBody {
    let Some(frame) = frame else {
        return BlockBody::Absence(absence_statement(
            "the desktop's frames",
            Unmeasured::Unavailable,
        ));
    };
    BlockBody::Trend {
        caption: format!(
            "{} damaged by the last frame · {} full scale",
            format_pixels(frame.damaged_px),
            format_pixels(frame.screen_px)
        ),
        trace: Trace::single(PressureKind::Gpu.signal_role(), history.to_vec()),
    }
}

/// What the device's busy time counts: its compositor's load, where its
/// driver accounts one, or the time its present calls spent.
const fn measure(stats: &DisplayStats) -> &'static str {
    if stats.engine_load {
        "compositing load"
    } else {
        "time presenting"
    }
}

/// What the last frame actually did.
fn frame_block(frame: Option<FrameReport>) -> BlockBody {
    let Some(frame) = frame else {
        return BlockBody::Absence(absence_statement(
            "the desktop's last frame",
            Unmeasured::Unavailable,
        ));
    };
    BlockBody::Facts(alloc::vec![
        ReadingFact::text("Damaged", format_pixels(frame.damaged_px)),
        ReadingFact::text("Blended contributions", format_pixels(frame.blended_px)),
        ReadingFact::text("Overdraw", overdraw_line(&frame)),
        ReadingFact::text("Opaque copies", format_pixels(frame.opaque_px)),
        ReadingFact::text("Screen", format_pixels(frame.screen_px)),
        ReadingFact::text("Dirty rectangles", frame.dirty_rects.to_string()),
        ReadingFact::text("Present calls", frame.present_calls.to_string()),
        ReadingFact::text(
            "Window furniture",
            format!(
                "{} cached · {} rendered",
                frame.chrome_hits, frame.chrome_misses
            ),
        ),
    ])
}

/// How the desktop composites, and what the device it composites onto can do
/// in hardware.
fn path_facts(
    sample: &Sample,
    frame: Option<FrameReport>,
    stats: Option<&DisplayStats>,
) -> Vec<ReadingFact> {
    let layers = frame.map_or(0, |frame| frame.layers);
    let path = if layers == 0 {
        String::from("software · lib/raster")
    } else {
        format!("hardware layers · {layers}")
    };
    let mut facts = alloc::vec![ReadingFact::text("Compositing path", path)];
    match stats.map(|stats| stats.device.accel) {
        // What the device offers and whether the last frame took it, in one
        // row, because a reader asking either question wants both.
        Some(Some(caps)) => {
            facts.push(ReadingFact::text(
                "Accelerated layers",
                if layers == 0 {
                    "available · not in use"
                } else {
                    "in use"
                },
            ));
            facts.push(ReadingFact::text(
                "Max hardware layers",
                caps.max_layers.to_string(),
            ));
            facts.push(ReadingFact::text(
                "Max layer size",
                format!("{}×{}", caps.max_width_px, caps.max_height_px),
            ));
            facts.push(ReadingFact::text(
                "Per-layer opacity",
                if caps.per_layer_opacity { "yes" } else { "no" },
            ));
            facts.push(ReadingFact::text(
                "Hardware scaling",
                if caps.hw_scaling { "yes" } else { "no" },
            ));
            facts.push(ReadingFact::text(
                "Band-free blending",
                if caps.band_free_blend { "yes" } else { "no" },
            ));
        }
        Some(None) => facts.push(ReadingFact::text(
            "Accelerated layers",
            "none · the device has no hardware compositor",
        )),
        None => {
            let absence =
                Unmeasured::from_absence(sample.absence(DegradedField::DisplayDeviceStats));
            facts.push(ReadingFact::absent("Accelerated layers", absence));
        }
    }
    match stats.map(|stats| stats.device.cursor) {
        Some(Some(cursor)) => facts.push(ReadingFact::text(
            "Cursor plane",
            format!("up to {}×{}", cursor.max_width_px, cursor.max_height_px),
        )),
        Some(None) => facts.push(ReadingFact::text("Cursor plane", "none")),
        None => {
            let absence =
                Unmeasured::from_absence(sample.absence(DegradedField::DisplayDeviceStats));
            facts.push(ReadingFact::absent("Cursor plane", absence));
        }
    }
    // Which flip model the scan-out uses is the driver's own business and no
    // reading publishes it, so it is marked rather than guessed.
    facts.push(ReadingFact::absent(
        "Vsync / flip model",
        Unmeasured::NoInterface,
    ));
    facts
}

/// The graphics device the display path runs on: what discovery reports about
/// the node, and what the service driving it measured.
fn device_block(
    sample: &Sample,
    stats: Option<&DisplayStats>,
    busy_permille: Option<u16>,
) -> BlockBody {
    let Some(nodes) = sample.hardware.as_ref() else {
        return BlockBody::Absence(absence_statement(
            "the graphics device",
            Unmeasured::from_absence(sample.absence(DegradedField::HardwareTree)),
        ));
    };
    let Some(node) = nodes
        .iter()
        .find(|node| node.class() == Some(HwDeviceClass::Display))
    else {
        return BlockBody::Absence(String::from(
            "Discovery reports no display device: this machine composites to a framebuffer the firmware handed over.",
        ));
    };
    let mut facts = alloc::vec![
        ReadingFact::text("Hardware node", format!("node {}", node.id())),
        ReadingFact::text("Device class", "display"),
        ReadingFact::text("Match keys", match_keys(node)),
        ReadingFact::text(
            "Resource requests",
            format!("{} declared", node.resources().len()),
        ),
    ];
    // Which driver bound to the node is the device manager's own record, and
    // no query publishes it, so the pane states that rather than naming a
    // driver it inferred from the class.
    facts.push(ReadingFact::absent("Bound driver", Unmeasured::NoInterface));
    let absence = Unmeasured::from_absence(sample.absence(DegradedField::DisplayDeviceStats));
    if let Some(stats) = stats {
        facts.push(ReadingFact::text(
            "Scan-out",
            stats.mode.map_or_else(
                || String::from("No output connected"),
                |mode| {
                    format!(
                        "{}×{} · {}",
                        mode.width_px,
                        mode.height_px,
                        mode.format.name()
                    )
                },
            ),
        ));
        // The share of the *interval*, not of the service's lifetime: a
        // cumulative total presented as utilisation would read as busy long
        // after the work stopped. A first sample has nothing to delta against
        // and says so.
        facts.push(match busy_permille {
            Some(permille) => ReadingFact::text("Device utilisation", percent(permille)),
            None => ReadingFact::absent("Device utilisation", Unmeasured::Unavailable),
        });
        facts.push(ReadingFact::text("Measured as", measure(stats)));
        facts.push(match stats.clock {
            Some(clock) => ReadingFact::text("Clock", clock_line(clock)),
            None => ReadingFact::absent("Clock", Unmeasured::NoInterface),
        });
        facts.push(ReadingFact::text("Video memory", memory_line(stats)));
    } else {
        facts.push(ReadingFact::absent("Scan-out", absence));
        facts.push(ReadingFact::absent("Device utilisation", absence));
        facts.push(ReadingFact::absent("Clock", absence));
        facts.push(ReadingFact::absent("Video memory", absence));
    }
    // A per-engine split needs a device that reports its engines separately;
    // no display driver does, so the row states the absence rather than
    // folding one device's occupancy into an invented engine.
    facts.push(ReadingFact::absent(
        "Decode / encode engines",
        Unmeasured::NoInterface,
    ));
    BlockBody::Facts(facts)
}

/// The device's own memory, or the statement that it has none.
///
/// `0` total means the device owns no memory — a firmware framebuffer scans
/// out of system RAM — which is a different statement from none being free,
/// so it is spelled in words rather than as `0 B of 0 B`.
fn memory_line(stats: &DisplayStats) -> String {
    if stats.device.mem_total_bytes == 0 {
        return String::from("none of its own · scans out of system RAM");
    }
    format!(
        "{} of {}",
        format_bytes(stats.device.mem_resident_bytes),
        format_bytes(stats.device.mem_total_bytes)
    )
}

/// The keys the device manager binds this node against.
pub(super) fn match_keys(node: &HwNode) -> String {
    let keys = node.match_keys();
    if keys.is_empty() {
        return String::from("none declared");
    }
    format!("{} declared", keys.len())
}

/// The commands the rail offers for the display path.
fn actions() -> Vec<DeviceAction> {
    alloc::vec![
        DeviceAction::absent(ResourceControl::DamageOverlay, "Damage overlay"),
        DeviceAction::absent(ResourceControl::CopyReadings, "Copy readings"),
    ]
}
