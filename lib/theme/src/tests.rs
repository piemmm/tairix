//! Unit tests for the theme definition and registry.

use alloc::string::String;

use tairix_abi::desktop::CURSOR_SET_NAME_MAX;
use tairix_abi::driver::display::RefreshRate;
use tairix_abi::sysinfo::VolumeHealth;
use tairix_abi::time::NANOS_PER_MILLI as MS;
use tairix_abi::window_ipc::WINDOW_BACKDROP_BLUR_MAX_PX;

use tairix_colour::legibility::contrast_hundredths;
use tairix_colour::Rgba;

use crate::motion::{ease_out, smoothstep, MotionInteraction};
use crate::palette::{CHROME_ALPHA, CHROME_PLATE_ALPHA, SELECTION_ALPHA, SELECTION_TINT_ALPHA};
use crate::{
    edge_weight, lifted, line_box_px, points_of, sixteenths_of, Accessibility, Appearance,
    Contrast, CursorKind, CursorSet, CursorSetId, Density, DesktopText, Fade, FamilyKey,
    FontWeight, Fonts, Glide, Metrics, Motion, MotionTheme, Palette, SignalRole, SurfaceGround,
    SyntaxPalette, SyntaxRole, TextRole, Theme, ThemeError, ThemeId, ThemeRegistry, Timeline,
    CURSOR_KINDS, TEXT_WEIGHT_LIFT,
};

#[test]
fn builtins_have_their_reserved_ids_and_appearance() {
    let dark = Theme::dark();
    let light = Theme::light();
    assert_eq!(dark.id(), ThemeId::DARK);
    assert_eq!(light.id(), ThemeId::LIGHT);
    assert_eq!(dark.appearance(), Appearance::Dark);
    assert_eq!(light.appearance(), Appearance::Light);
    assert_ne!(dark.name(), light.name());
}

/// The built-in palettes are defined once, so a surface keeping one
/// appearance whatever the desktop shows reads what the theme wears.
#[test]
fn the_built_in_themes_wear_the_built_in_palettes() {
    assert_eq!(Theme::dark().palette(), &Palette::DARK);
    assert_eq!(Theme::light().palette(), &Palette::LIGHT);
}

#[test]
fn dark_and_light_palettes_differ_on_every_role() {
    let d = *Theme::dark().palette();
    let l = *Theme::light().palette();
    // A theme switch must visibly change every colour role, otherwise the
    // switch would not apply consistently across the desktop.
    assert_ne!(d.desktop, l.desktop);
    assert_ne!(d.surface, l.surface);
    assert_ne!(d.surface_raised, l.surface_raised);
    assert_ne!(d.document, l.document);
    assert_ne!(d.title_band, l.title_band);
    assert_ne!(d.on_surface, l.on_surface);
    assert_ne!(d.on_surface_muted, l.on_surface_muted);
    assert_ne!(d.accent, l.accent);
    assert_ne!(d.selection_fill, l.selection_fill);
    assert_ne!(d.border, l.border);
    // The Reactive Alloy control roles and semantic signals also differ per
    // appearance, so a theme switch retunes them consistently.
    assert_ne!(d.surface_hover, l.surface_hover);
    assert_ne!(d.surface_pressed, l.surface_pressed);
    assert_ne!(d.rim, l.rim);
    assert_ne!(d.rim_active, l.rim_active);
    assert_ne!(d.danger, l.danger);
    assert_ne!(d.scroll_track, l.scroll_track);
    assert_ne!(d.scroll_thumb, l.scroll_thumb);
    assert_ne!(d.scroll_thumb_active, l.scroll_thumb_active);
    assert_ne!(d.selection_tint, l.selection_tint);
    assert_ne!(d.frame, l.frame);
    for role in [
        SignalRole::Cpu,
        SignalRole::Memory,
        SignalRole::Disk,
        SignalRole::Network,
        SignalRole::Power,
        SignalRole::Thermal,
        SignalRole::Gpu,
        SignalRole::Accelerator,
        SignalRole::Recovery,
        SignalRole::Success,
        SignalRole::Warning,
        SignalRole::Denied,
    ] {
        assert_ne!(
            d.signal(role),
            l.signal(role),
            "signal role {role:?} differs"
        );
    }
}

#[test]
fn volume_health_tones_are_distinct_and_ordered_by_alarm() {
    assert_eq!(
        SignalRole::for_volume_health(VolumeHealth::Healthy),
        SignalRole::Success
    );
    assert_eq!(
        SignalRole::for_volume_health(VolumeHealth::Degraded),
        SignalRole::Warning
    );
    assert_eq!(
        SignalRole::for_volume_health(VolumeHealth::Failing),
        SignalRole::Recovery
    );
    // No two bands share a role, so a reader scanning a row of pills never
    // has to read the word to tell a failing volume from a healthy one.
    for theme in [Theme::dark(), Theme::light()] {
        let colour = |health| {
            theme
                .palette()
                .signal(SignalRole::for_volume_health(health))
        };
        assert_ne!(
            colour(VolumeHealth::Healthy),
            colour(VolumeHealth::Degraded)
        );
        assert_ne!(
            colour(VolumeHealth::Degraded),
            colour(VolumeHealth::Failing)
        );
        assert_ne!(colour(VolumeHealth::Healthy), colour(VolumeHealth::Failing));
    }
}

#[test]
fn accent_labels_stay_legible_on_the_accent_fill() {
    // A primary action is one treatment on both appearances - a warm white
    // label on the alloy-orange plate - so `on_accent` is deliberately shared
    // and the invariant worth asserting is legibility, not difference.
    assert_eq!(
        Theme::dark().palette().on_accent,
        Theme::light().palette().on_accent
    );
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        assert!(
            luma(p.on_accent).abs_diff(luma(p.accent)) >= 96,
            "{}: accent label contrast too low",
            theme.name()
        );
        assert!(
            luma(p.on_surface).abs_diff(luma(p.surface)) >= 96,
            "{}: body text contrast too low",
            theme.name()
        );
        assert!(
            luma(p.on_surface_muted).abs_diff(luma(p.surface)) >= 48,
            "{}: muted text contrast too low",
            theme.name()
        );
    }
}

/// Rec. 601 luma, the cheap perceptual brightness the contrast checks compare.
fn luma(c: Rgba) -> u32 {
    (u32::from(c.r) * 299 + u32::from(c.g) * 587 + u32::from(c.b) * 114) / 1000
}

#[test]
fn both_curves_run_end_to_end_and_only_forwards() {
    for curve in [ease_out, smoothstep] {
        assert_eq!(curve(0), 0);
        assert_eq!(curve(u8::MAX), u8::MAX);
        let mut previous = 0;
        for t in 0..=u8::MAX {
            let eased = curve(t);
            assert!(eased >= previous, "a curve must not go backwards at {t}");
            previous = eased;
        }
    }
}

#[test]
fn the_ease_out_decelerates_and_the_smoothstep_is_symmetric() {
    // Past the half-way point in time, well past it in distance.
    assert!(ease_out(128) > 200, "{}", ease_out(128));
    for t in 0..=u8::MAX {
        let mirrored = u8::MAX - smoothstep(u8::MAX - t);
        assert!(smoothstep(t).abs_diff(mirrored) <= 1, "at {t}");
    }
}

#[test]
fn the_motion_table_is_indexed_by_the_interaction_it_times() {
    // `MotionTheme::new` takes a table indexed by the variant, so the order of
    // `ALL` is the meaning of every authored duration: a variant that moved
    // would silently retime every theme.
    for (slot, interaction) in MotionInteraction::ALL.into_iter().enumerate() {
        assert_eq!(interaction as usize, slot);
    }
    let mut authored = [0u16; MotionInteraction::COUNT];
    for (slot, value) in authored.iter_mut().enumerate() {
        *value = u16::try_from(slot).unwrap_or(0);
    }
    let motion = MotionTheme::new(authored);
    for (slot, interaction) in MotionInteraction::ALL.into_iter().enumerate() {
        assert_eq!(usize::from(motion.duration(interaction)), slot);
    }
}

#[test]
fn a_theme_draws_like_itself_at_any_motion_and_unlike_itself_on_any_other_axis() {
    let axes = |contrast, density, motion| Accessibility {
        contrast,
        density,
        motion,
    };
    let base = Theme::dark().floating();
    let still = base
        .clone()
        .with_axes(axes(Contrast::Normal, Density::Normal, Motion::Reduced));
    assert!(base.draws_like(&still) && still.draws_like(&base));
    assert_ne!(base, still, "the two are still different themes");
    for other in [
        base.clone()
            .with_axes(axes(Contrast::High, Density::Normal, Motion::Reduced)),
        base.clone()
            .with_axes(axes(Contrast::Normal, Density::Compact, Motion::Full)),
        Theme::light().floating(),
        Theme::dark().frosted(),
    ] {
        assert!(!base.draws_like(&other), "{other:?}");
    }
}

#[test]
fn every_interaction_is_timed_and_reduced_motion_silences_all_of_them() {
    for theme in [Theme::dark(), Theme::light()] {
        let motion = theme.motion();
        for interaction in MotionInteraction::ALL {
            assert!(
                motion.duration(interaction) > 0,
                "{}: {interaction:?} has no duration",
                theme.name()
            );
            assert_eq!(
                motion.with_reduced_motion(true).duration(interaction),
                0,
                "{}: {interaction:?} still animates under reduced motion",
                theme.name()
            );
        }
        // A selection mark moving between items is a quick change, not a
        // panel opening: the spec's band for it is 90-120 ms.
        let selection = motion.duration(MotionInteraction::SelectionChange);
        assert!(
            (90..=120).contains(&selection),
            "{}: a selection change takes {selection} ms",
            theme.name()
        );
    }
}

#[test]
fn pointer_plates_step_away_from_the_bar_fill_in_the_appearance_direction() {
    // A control seated in the taskbar wears no perimeter, so its plate is the
    // *only* thing that can report hover or press: a hover that resolved to
    // the bar's own fill would leave such an icon with no feedback at all.
    // Both plates must therefore separate from `surface_raised` (the bar) and
    // from each other, and the hover must move in the direction the
    // appearance calls for — brighter on a dark theme, deeper on a light one.
    //
    // The floor is what the token's own promise of "one clear step" means, not
    // the smallest difference a screen can resolve: a hover authored a few
    // luma off its ground is one a user reports as no highlight at all, which
    // is what a floor of four admitted. It is also the wash a list row, a tab
    // and a tile highlight with, so a whisper here is a whisper everywhere.
    const MIN_STEP: u32 = 12;
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        let (bar, hover, pressed) = (
            luma(p.surface_raised),
            luma(p.surface_hover),
            luma(p.surface_pressed),
        );
        assert!(
            hover.abs_diff(bar) >= MIN_STEP,
            "{}: hover plate too close to the bar fill",
            theme.name()
        );
        assert!(
            hover.abs_diff(pressed) >= MIN_STEP,
            "{}: hover plate too close to the pressed plate",
            theme.name()
        );
        assert!(
            pressed < bar,
            "{}: a press must read as compression, never as lift",
            theme.name()
        );
        match theme.appearance() {
            Appearance::Dark => assert!(
                hover > bar,
                "{}: a dark hover lifts off the bar",
                theme.name()
            ),
            Appearance::Light => assert!(
                hover < bar,
                "{}: a light hover deepens into the bar",
                theme.name()
            ),
        }
    }
}

#[test]
fn the_selected_band_reads_as_a_choice_rather_than_a_wash() {
    // The row a menu will act on is a *selection*, not a hover: it is the only
    // thing distinguishing the command Enter runs from the rest of the plate,
    // so it is authored as a decisive band. The floor is well above the hover
    // wash's because two reports of "the highlight is not visible enough" were
    // both this token being treated as a wash.
    const MIN_BAND: u32 = 32;
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        let (plate, band, hover) = (
            luma(p.surface_raised),
            luma(p.surface_selected),
            luma(p.surface_hover),
        );
        assert!(
            band.abs_diff(plate) >= MIN_BAND,
            "{}: the selected band is a wash, not a choice ({} from the plate)",
            theme.name(),
            band.abs_diff(plate)
        );
        assert!(
            band.abs_diff(hover) >= 12,
            "{}: the band and the hover wash must not be mistaken for each other",
            theme.name()
        );
        // It separates in the appearance's own direction, exactly as the
        // pointer plates do, so a theme cannot invert one against the other.
        match theme.appearance() {
            Appearance::Dark => assert!(band > plate, "{}: the band lifts", theme.name()),
            Appearance::Light => assert!(band < plate, "{}: the band deepens", theme.name()),
        }
        assert!(
            p.surface_selected.is_opaque(),
            "{}: the band is a mark and is laid solid",
            theme.name()
        );
    }
    assert_ne!(
        Theme::dark().palette().surface_selected,
        Theme::light().palette().surface_selected
    );
}

#[test]
fn body_text_stays_legible_on_a_hovered_or_pressed_plate() {
    // A hovered list row and a hovered tab both draw `on_surface` on
    // `surface_hover`, so that pair is a real combination and not just an
    // incidental one — strengthening the wash must not be able to walk it into
    // the foreground it carries. The floor is the one body text already holds
    // against the base surface.
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        for (role, fill) in [
            ("hover", p.surface_hover),
            ("pressed", p.surface_pressed),
            ("selected", p.surface_selected),
        ] {
            assert!(
                luma(p.on_surface).abs_diff(luma(fill)) >= 96,
                "{}: body text on the {role} plate has too little contrast",
                theme.name()
            );
        }
    }
}

/// Every signal role a theme offers, so a test over the whole vocabulary
/// cannot silently miss one added later.
const EVERY_SIGNAL_ROLE: [SignalRole; 17] = [
    SignalRole::Cpu,
    SignalRole::Memory,
    SignalRole::Disk,
    SignalRole::Network,
    SignalRole::Power,
    SignalRole::Thermal,
    SignalRole::Gpu,
    SignalRole::Accelerator,
    SignalRole::Recovery,
    SignalRole::Success,
    SignalRole::Warning,
    SignalRole::Denied,
    SignalRole::Workload,
    SignalRole::DiskRead,
    SignalRole::DiskWrite,
    SignalRole::NetReceive,
    SignalRole::NetSend,
];

/// Two roles resolving to one colour are two signals a reader cannot tell
/// apart — which is the whole purpose of a role. Checked for both built-ins,
/// because a light theme's tuning is authored separately.
#[test]
fn no_two_signal_roles_resolve_to_the_same_colour() {
    for theme in [Theme::dark(), Theme::light()] {
        let palette = theme.palette();
        for (index, role) in EVERY_SIGNAL_ROLE.iter().enumerate() {
            for other in &EVERY_SIGNAL_ROLE[index + 1..] {
                assert_ne!(
                    palette.signal(*role),
                    palette.signal(*other),
                    "{role:?} and {other:?} are indistinguishable"
                );
            }
        }
    }
}

#[test]
fn signal_resolves_each_semantic_role_to_its_field() {
    let p = *Theme::dark().palette();
    assert_eq!(p.signal(SignalRole::Cpu), p.cpu_pressure);
    assert_eq!(p.signal(SignalRole::Memory), p.memory_pressure);
    assert_eq!(p.signal(SignalRole::Disk), p.disk_pressure);
    assert_eq!(p.signal(SignalRole::Network), p.network_activity);
    assert_eq!(p.signal(SignalRole::Power), p.power_pressure);
    assert_eq!(p.signal(SignalRole::Thermal), p.thermal_pressure);
    assert_eq!(p.signal(SignalRole::Gpu), p.gpu_pressure);
    assert_eq!(p.signal(SignalRole::Accelerator), p.accelerator_pressure);
    assert_eq!(p.signal(SignalRole::Workload), p.workload);
    assert_eq!(p.signal(SignalRole::DiskRead), p.disk_read);
    assert_eq!(p.signal(SignalRole::DiskWrite), p.disk_write);
    assert_eq!(p.signal(SignalRole::NetReceive), p.net_receive);
    assert_eq!(p.signal(SignalRole::NetSend), p.net_send);
    assert_eq!(p.signal(SignalRole::Recovery), p.recovery);
    assert_eq!(p.signal(SignalRole::Success), p.success);
    assert_eq!(p.signal(SignalRole::Warning), p.warning);
    assert_eq!(p.signal(SignalRole::Denied), p.denied);
}

#[test]
fn builtins_share_motion_and_default_density_contrast() {
    assert_eq!(Theme::dark().motion(), Theme::light().motion());
    assert_eq!(Theme::dark().density(), Density::Normal);
    assert_eq!(Theme::dark().contrast(), Contrast::Normal);
    // Tuned durations sit within the spec §9 bands.
    let m = Theme::dark().motion();
    assert_eq!(m.duration(MotionInteraction::HoverEnter), 100);
    assert!(!m.reduced_motion());
}

#[test]
fn reduced_motion_collapses_every_duration_to_zero() {
    let reduced = Theme::dark().motion().with_reduced_motion(true);
    assert!(reduced.reduced_motion());
    for interaction in [
        MotionInteraction::HoverEnter,
        MotionInteraction::HoverExit,
        MotionInteraction::PressCompress,
        MotionInteraction::ReleaseSettle,
        MotionInteraction::PanelOpen,
        MotionInteraction::PanelClose,
        MotionInteraction::MenuOpen,
        MotionInteraction::JobProgressPulse,
        MotionInteraction::RecoveryLatchReveal,
        MotionInteraction::WindowActivate,
        MotionInteraction::WindowSizeTransition,
        MotionInteraction::ScrollbarWake,
        MotionInteraction::SelectionChange,
        MotionInteraction::StageTransition,
        MotionInteraction::AttemptRejected,
        MotionInteraction::SessionFade,
    ] {
        assert_eq!(reduced.duration(interaction), 0);
    }
}

#[test]
fn a_settled_timeline_is_complete_and_asks_for_no_wake() {
    // Settled means finished, not pending: a reduced-motion theme answers zero
    // for every duration, and the state it was animating towards must be what
    // is drawn, with no timer armed to reach it.
    for timeline in [
        Timeline::SETTLED,
        Timeline::default(),
        Timeline::start(0, 0),
    ] {
        assert!(!timeline.running());
        assert_eq!(timeline.progress(0), u8::MAX);
        assert!(timeline.finished(0));
        assert_eq!(timeline.next_frame_in(0, RATE), None);
    }
}

#[test]
fn a_timeline_runs_from_nothing_to_complete_over_its_span() {
    let timeline = Timeline::start(5 * MS, 100);
    assert!(timeline.running());
    assert_eq!(timeline.progress(5 * MS), 0);
    assert!(!timeline.finished(5 * MS));
    // Half way through is half way along, within the rounding a byte allows.
    let half = timeline.progress(55 * MS);
    assert!((126..=129).contains(&half), "half way reads {half}");
    assert_eq!(timeline.progress(105 * MS), u8::MAX);
    assert!(timeline.finished(105 * MS));
    assert!(timeline.finished(500 * MS));
    // Never backwards: a frame can only ever be at least as far along as the
    // one before it.
    let mut last = 0;
    for step in 0..=100 {
        let now = timeline.progress((5 + step) * MS);
        assert!(now >= last, "{step} ms went backwards");
        last = now;
    }
}

#[test]
fn a_clock_that_jumped_backwards_settles_rather_than_stalling() {
    // An instant before the start would otherwise read as "not begun" for as
    // long as the clock stayed behind, freezing an animation on its first
    // frame. It reads complete instead, and the frame that puts that end state
    // on screen is owed at once.
    let timeline = Timeline::start(100 * MS, 100);
    assert_eq!(timeline.progress(40 * MS), u8::MAX);
    assert!(timeline.finished(40 * MS));
    assert_eq!(timeline.next_frame_in(40 * MS, RATE), Some(0));
}

/// The display the timeline tests pace against.
const RATE: RefreshRate = RefreshRate::ASSUMED;

#[test]
fn a_wake_follows_the_display_s_own_rate() {
    let timeline = Timeline::start(0, 1000);
    for mhz in [50_000, 60_000, 144_000, 240_000] {
        let rate = RefreshRate::from_mhz(mhz).expect("in bounds");
        assert_eq!(timeline.next_frame_in(0, rate), Some(rate.frame_ns()));
    }
}

#[test]
fn a_capped_animation_stands_whole_frames_of_its_display() {
    use crate::motion::whole_frames_ns;
    let fast = RefreshRate::from_mhz(144_000).expect("in bounds");
    assert_eq!(whole_frames_ns(fast, 20_000), 8 * fast.frame_ns());
    assert_eq!(
        whole_frames_ns(fast, 144_000),
        fast.frame_ns(),
        "a cap at the rate is every frame"
    );
    assert_eq!(
        whole_frames_ns(fast, 1_000_000),
        fast.frame_ns(),
        "never under one frame"
    );
    assert_eq!(
        whole_frames_ns(fast, 0),
        whole_frames_ns(fast, 1),
        "a cap of nothing is the slowest there is"
    );
}

#[test]
fn a_work_slice_leaves_half_of_every_frame_to_the_loop() {
    let ceiling = RefreshRate::ASSUMED.frame_ns();
    for mhz in (RefreshRate::MIN_MHZ..=RefreshRate::MAX_MHZ).step_by(4_999) {
        let rate = RefreshRate::from_mhz(mhz).expect("in bounds");
        let slice = crate::motion::work_slice_ns(rate);
        let frame = rate.frame_ns().min(ceiling);
        assert!(slice > 0 && 2 * slice <= frame, "{mhz}");
        assert!(
            frame - 2 * slice <= 1,
            "{mhz}: no more than rounding left over"
        );
    }
    let slow = RefreshRate::from_mhz(RefreshRate::MIN_MHZ).expect("in bounds");
    assert_eq!(
        crate::motion::work_slice_ns(slow),
        ceiling / 2,
        "a slow display does not slow the answer"
    );
}

#[test]
fn a_wake_is_the_nearer_of_the_frame_cadence_and_what_is_left() {
    let timeline = Timeline::start(0, 1000);
    // Early on, the cadence is what limits it.
    assert_eq!(timeline.next_frame_in(0, RATE), Some(RATE.frame_ns()));
    // Near the end, the remainder is: the last wake lands on the end rather
    // than past it.
    let remaining = 4 * MS;
    assert_eq!(
        timeline.next_frame_in(1000 * MS - remaining, RATE),
        Some(remaining)
    );
    // On the end there is no span left, but the frame that draws the end state
    // still is: due now.
    assert_eq!(timeline.next_frame_in(1000 * MS, RATE), Some(0));
}

#[test]
fn a_span_that_ran_out_since_the_last_step_still_owes_its_terminal_frame() {
    // The stall this guards: an owner steps its animation, spends real time
    // presenting the frame, and only then asks when to wake. A span that ended
    // in between must not answer "nothing", or the end state is stranded
    // undrawn until some unrelated event wakes the owner.
    let timeline = Timeline::start(0, 100);
    let stepped = 99 * MS;
    assert!(timeline.progress(stepped) < u8::MAX, "a frame short");

    let asked = stepped + RATE.frame_ns();
    assert!(asked > 100 * MS, "the span ran out between the two");
    assert_eq!(timeline.next_frame_in(asked, RATE), Some(0));

    // Drawing that frame is what ends it, and the owner says so by settling.
    let mut drawn = timeline;
    drawn.settle();
    assert_eq!(drawn.next_frame_in(asked, RATE), None);
}

#[test]
fn settling_a_running_timeline_stops_it() {
    let mut timeline = Timeline::start(0, 500);
    assert!(timeline.running());
    timeline.settle();
    assert_eq!(timeline, Timeline::SETTLED);
    assert_eq!(timeline.next_frame_in(0, RATE), None);
}

#[test]
fn a_fade_carries_its_strength_from_one_end_of_the_span_to_the_other() {
    let covering = Fade::start(0, 100, 0, u8::MAX);
    assert_eq!(covering.strength(0), 0);
    assert_eq!(covering.strength(50 * MS), 127);
    assert_eq!(covering.strength(100 * MS), u8::MAX);
    assert_eq!(covering.target(), u8::MAX);

    // The other direction is the same machine with its ends swapped, so an
    // uncovering fade cannot be timed or shaped differently by accident.
    let uncovering = Fade::start(0, 100, u8::MAX, 0);
    assert_eq!(uncovering.strength(0), u8::MAX);
    assert_eq!(uncovering.strength(50 * MS), 128);
    assert_eq!(uncovering.strength(100 * MS), 0);
    assert_eq!(uncovering.target(), 0);
}

#[test]
fn a_fade_begun_part_way_starts_from_the_strength_it_was_given() {
    // What a session accepted mid-animation does: the screen is part-covered,
    // and the fade that takes over must continue from there rather than jump
    // to an end it never reached.
    let interrupted = Fade::start(0, 100, 60, u8::MAX);

    assert_eq!(interrupted.strength(0), 60);
    assert!(interrupted.strength(50 * MS) > 60);
    assert_eq!(interrupted.strength(100 * MS), u8::MAX);
}

#[test]
fn a_reduced_motion_fade_is_at_its_end_from_the_first_read() {
    assert_eq!(Fade::at(90), Fade::start(0, 0, 90, 90));
    assert_eq!(Fade::at(90).strength(7), 90);
    let instant = Fade::start(0, 0, 0, u8::MAX);
    assert_eq!(instant.strength(0), u8::MAX);
    assert!(!instant.running());
    assert_eq!(instant.next_frame_in(0, RATE), None);
}

#[test]
fn a_fade_is_finished_once_its_span_has_run_out() {
    let fade = Fade::start(10 * MS, 100, 0, u8::MAX);
    assert!(!fade.finished(10 * MS));
    assert!(!fade.finished(109 * MS));
    assert!(fade.finished(110 * MS));
    assert!(fade.finished(u64::MAX));
    assert!(
        Fade::start(0, 0, 0, u8::MAX).finished(0),
        "a reduced-motion fade is done at once"
    );
}

#[test]
fn settling_a_fade_lands_it_on_its_target_and_ends_the_asking() {
    let mut fade = Fade::start(0, 100, u8::MAX, 0);
    assert!(fade.running());
    // A span that ran out still owes the frame that draws the end state.
    assert_eq!(fade.next_frame_in(200 * MS, RATE), Some(0));

    fade.settle();

    assert_eq!(fade.strength(0), 0);
    assert!(!fade.running());
    assert_eq!(fade.next_frame_in(0, RATE), None);
}

#[test]
fn a_glide_eases_out_from_its_start_to_its_target() {
    let rising = Glide::start(0, 100, 16, 0);
    assert_eq!(rising.value(0), 16);
    assert_eq!(rising.value(100 * MS), 0);
    assert_eq!(rising.target(), 0);
    // Easing out covers most of the way in the first half.
    assert!(rising.value(50 * MS) < 8, "{}", rising.value(50 * MS));
    let mut last = rising.value(0);
    for ms in 0..=100 {
        let now = rising.value(ms * MS);
        assert!(now <= last, "moved backwards at {ms} ms");
        last = now;
    }
    // Upwards is the same machine with its ends swapped.
    let sinking = Glide::start(0, 100, 0, 8);
    assert_eq!(sinking.value(0), 0);
    assert_eq!(sinking.value(100 * MS), 8);
}

#[test]
fn a_glide_standing_still_or_unanimated_owes_no_frame() {
    let still = Glide::at(-3);
    assert_eq!(still.value(0), -3);
    assert!(!still.running());
    assert_eq!(still.next_frame_in(0, RATE), None);

    let instant = Glide::start(0, 0, 40, 2);
    assert_eq!(instant.value(0), 2);
    assert!(!instant.running());
    assert_eq!(instant.next_frame_in(0, RATE), None);
}

#[test]
fn a_retargeted_glide_sets_off_from_where_it_stands() {
    let mut glide = Glide::start(0, 100, 100, 0);
    let midway = glide.value(30 * MS);
    glide.retarget(30 * MS, 100, 200);
    assert_eq!(glide.value(30 * MS), midway);
    assert_eq!(glide.value(130 * MS), 200);
    assert_eq!(glide.target(), 200);
}

#[test]
fn settling_a_glide_lands_it_and_ends_the_asking() {
    let mut glide = Glide::start(0, 100, 10, 0);
    // A span that ran out still owes the frame that draws the end state, and a
    // clock behind the start reads as complete rather than stalling.
    assert_eq!(glide.next_frame_in(200 * MS, RATE), Some(0));
    assert!(glide.finished(200 * MS));
    glide.settle();
    assert_eq!(glide.value(0), 0);
    assert!(!glide.running());
    assert_eq!(glide.next_frame_in(0, RATE), None);
}

#[test]
fn a_selection_fill_only_tints_what_is_behind_it() {
    // The frosted backdrop is what marks a selected item; the accent tints it.
    // A fill this side of half opacity is deliberate, so both themes state it
    // and neither may quietly become a block of colour — nor drop the frost
    // that is carrying the mark on the fill's behalf.
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        assert_eq!(p.selection_fill, p.accent.with_alpha(SELECTION_ALPHA));
        assert!(
            u32::from(p.selection_fill.a) * 3 < u32::from(u8::MAX),
            "{}: the selection fill covers rather than tints",
            theme.name()
        );
        assert!(
            theme.metrics().selection_backdrop_blur > 0,
            "{}: a tinting fill over an unfrosted backdrop marks nothing",
            theme.name()
        );
    }
}

#[test]
fn floating_chrome_lets_the_desktop_through_and_raises_its_plates() {
    // Floating chrome is the theme's own surfaces at a lesser opacity, so a
    // frosted bar is the grey a solid one was. A plate raised on it is a step
    // more solid than the ground, or a button reads as a hole in the glass;
    // and the backdrop has to be blurred, or the icons sit on detail.
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        assert_eq!(p.chrome_alpha, CHROME_ALPHA);
        assert_eq!(p.chrome_plate_alpha, CHROME_PLATE_ALPHA);
        assert!(
            p.chrome_alpha < 255,
            "{}: a floating ground that covers frosts nothing, and leaves a \
             raised plate no room to be a step",
            theme.name()
        );
        assert!(
            p.chrome_alpha < p.chrome_plate_alpha,
            "{}: a raised plate is no more solid than its ground",
            theme.name()
        );
        assert!(
            p.chrome_plate_alpha < 255,
            "{}: a plate that covers frosts nothing",
            theme.name()
        );
        assert!(
            theme.metrics().chrome_backdrop_blur > 0,
            "{}: a see-through bar over a sharp backdrop has icons on rubble",
            theme.name()
        );
    }
}

#[test]
fn a_theme_draws_opaque_until_it_is_asked_for_floating_chrome() {
    // The ground rides on the theme a surface is drawn with, so a window's
    // controls cannot become see-through by accident.
    let theme = Theme::dark();
    assert_eq!(theme.ground(), SurfaceGround::Opaque);
    let floating = theme.clone().floating();
    assert_eq!(floating.ground(), SurfaceGround::Floating);
    assert_eq!(
        floating.palette(),
        theme.palette(),
        "floating chrome retunes no colour role"
    );
    assert_eq!(floating.id(), theme.id());
}

#[test]
fn a_frosted_window_retunes_no_colour_and_frosts_deeper_than_chrome() {
    for theme in [Theme::dark(), Theme::light()] {
        let frosted = theme.clone().frosted();
        assert_eq!(frosted.ground(), SurfaceGround::Frosted);
        assert_eq!(frosted.palette(), theme.palette());
        assert_eq!(frosted.id(), theme.id());
        // Each glass ground reads its own blur; an opaque surface shows none
        // of its backdrop and must not pay to blur it.
        let metrics = theme.metrics();
        let bar = u16::try_from(metrics.chrome_backdrop_blur).expect("fits the channel");
        let window = u16::try_from(metrics.window_backdrop_blur).expect("fits the channel");
        assert_eq!(theme.backdrop_blur(), 0);
        assert_eq!(theme.clone().floating().backdrop_blur(), bar);
        assert_eq!(frosted.backdrop_blur(), window);
        assert!(
            window > bar,
            "{}: a window's glass must dissolve what a strip of chrome may keep",
            theme.name()
        );
    }
}

/// The window channel refuses a frost wider than it carries, and a refused one
/// leaves the window drawn over a sharp backdrop, so every glass a built-in
/// theme draws must be one the channel accepts.
#[test]
fn every_built_in_glass_blur_is_one_the_window_channel_carries() {
    for theme in [Theme::dark(), Theme::light()] {
        for glass in [theme.clone().floating(), theme.clone().frosted()] {
            assert!(
                glass.backdrop_blur() <= WINDOW_BACKDROP_BLUR_MAX_PX,
                "{} on {:?}: {} > {WINDOW_BACKDROP_BLUR_MAX_PX}",
                theme.name(),
                glass.ground(),
                glass.backdrop_blur()
            );
        }
    }
}

#[test]
fn a_blur_the_channel_cannot_carry_saturates_rather_than_wrapping() {
    let dark = Theme::dark();
    let mut metrics = *dark.metrics();
    metrics.chrome_backdrop_blur = u32::from(u16::MAX) + 7;
    metrics.window_backdrop_blur = u32::from(u16::MAX) + 14;
    let theme = Theme::new(
        ThemeId(100),
        "Wide",
        Appearance::Dark,
        *dark.palette(),
        metrics,
        *dark.fonts(),
        dark.cursors().clone(),
        dark.motion(),
        Density::Normal,
        Contrast::Normal,
    );
    assert_eq!(theme.clone().floating().backdrop_blur(), u16::MAX);
    assert_eq!(theme.frosted().backdrop_blur(), u16::MAX);
}

#[test]
fn a_grounded_form_follows_every_switch_of_the_theme_it_was_derived_from() {
    let mut themes = ThemeRegistry::with_builtins();
    for ground in [SurfaceGround::Floating, SurfaceGround::Frosted] {
        assert_eq!(themes.active_on(ground).ground(), ground);
        assert_eq!(
            themes.active_on(ground).palette(),
            themes.active().palette()
        );
    }
    assert_eq!(
        themes.active_on(SurfaceGround::Opaque).ground(),
        SurfaceGround::Opaque
    );

    themes.set_appearance(Appearance::Dark);
    let axes = Accessibility {
        contrast: Contrast::High,
        ..Accessibility::default()
    };
    assert!(themes.set_accessibility(axes));
    for ground in [SurfaceGround::Floating, SurfaceGround::Frosted] {
        let drawn = themes.active_on(ground);
        assert_eq!(drawn.appearance(), Appearance::Dark, "{ground:?}");
        assert_eq!(drawn.contrast(), Contrast::High, "{ground:?}");
        assert_eq!(drawn.ground(), ground);
    }
}

#[test]
fn a_registry_that_has_derived_a_grounded_form_is_still_the_same_registry() {
    let fresh = ThemeRegistry::with_builtins();
    let read = ThemeRegistry::with_builtins();
    let _ = read.active_on(SurfaceGround::Frosted);
    assert_eq!(fresh, read);
}

#[test]
fn the_taskbar_stands_off_the_screen_edges_it_faces() {
    // The margin is what makes the bar float; a theme that zeroed it would
    // put the wallpaper back under the bar's rounded corners.
    for theme in [Theme::dark(), Theme::light()] {
        assert!(
            theme.metrics().taskbar_margin > 0,
            "{}: the bar hugs the screen edge",
            theme.name()
        );
    }
}

#[test]
fn builtin_surfaces_are_opaque_and_distinct() {
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        assert!(p.desktop.is_opaque());
        assert!(p.surface.is_opaque());
        assert!(p.document.is_opaque());
        assert!(p.title_band.is_opaque());
        // The raised surface (taskbar/menus) must read as distinct from
        // the base surface in both themes.
        assert_ne!(p.surface, p.surface_raised);
        // A page and a title band are each their own ground; either
        // collapsing onto the window's would put the role back where it was.
        assert_ne!(p.surface, p.document);
        assert_ne!(p.surface, p.title_band);
        assert_ne!(p.document, p.title_band);
    }
}

#[test]
fn the_light_window_ground_is_a_neutral_grey_with_a_deeper_title_band() {
    // The authored ladder, at the two rungs the user asked for by name: a
    // window's ground at 15% and the band its furniture sits in at 25%. Held
    // to the value rather than to a relation, because "the light theme is too
    // bright" is a report about *these* two levels — a relative check would
    // pass on a ladder that had drifted back towards white together.
    let p = *Theme::light().palette();
    assert_eq!(p.surface, Rgba::rgb(0xd9, 0xd9, 0xd9));
    assert_eq!(p.title_band, Rgba::rgb(0xbf, 0xbf, 0xbf));
    assert_eq!(luma(p.surface), 217, "the window ground is a 15% grey");
    assert_eq!(luma(p.title_band), 191, "the title band is a 25% grey");
}

/// Every light-theme neutral, so a role retuned with a cast cannot slip in.
const LIGHT_NEUTRALS: [&str; 13] = [
    "desktop",
    "surface",
    "surface_raised",
    "document",
    "title_band",
    "surface_hover",
    "surface_pressed",
    "surface_selected",
    "rim",
    "border",
    "scroll_track",
    "scroll_thumb",
    "scroll_thumb_active",
];

#[test]
fn the_light_neutrals_are_neutral_and_descend_in_one_ladder() {
    // A warm cast on the greys is what made every app read as an off-white
    // sheet, and it is what the retune removed: a light-theme neutral is
    // r == g == b, so the only colour on the desktop is a signal hue.
    let p = *Theme::light().palette();
    for (name, role) in LIGHT_NEUTRALS.into_iter().zip([
        p.desktop,
        p.surface,
        p.surface_raised,
        p.document,
        p.title_band,
        p.surface_hover,
        p.surface_pressed,
        p.surface_selected,
        p.rim,
        p.border,
        p.scroll_track,
        p.scroll_thumb,
        p.scroll_thumb_active,
    ]) {
        assert_eq!(role.r, role.g, "light {name} carries a colour cast");
        assert_eq!(role.g, role.b, "light {name} carries a colour cast");
    }
    // The one place the ladder changes direction: raised chrome catches the
    // light *above* the window ground, and every interaction rung deepens
    // away from it. A raised plate that fell below the ground would leave a
    // menu reading as a hole rather than as a card.
    assert!(luma(p.document) > luma(p.surface_raised));
    assert!(luma(p.surface_raised) > luma(p.surface));
    assert!(luma(p.surface) > luma(p.title_band));
    assert!(luma(p.title_band) > luma(p.desktop));
}

#[test]
fn an_active_scrollbar_part_is_a_neutral_step_from_the_thumb_never_the_accent() {
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        assert_ne!(p.scroll_thumb_active, p.rim_active, "{}", theme.name());
        assert_ne!(p.scroll_thumb_active, p.accent, "{}", theme.name());
        assert!(
            luma(p.scroll_thumb_active).abs_diff(luma(p.scroll_thumb)) >= 32,
            "{}: an active part is a clearly defined step from the thumb",
            theme.name()
        );
        assert!(
            luma(p.scroll_thumb_active).abs_diff(luma(p.scroll_track))
                > luma(p.scroll_thumb).abs_diff(luma(p.scroll_track)),
            "{}: and stands further from the channel than the resting thumb",
            theme.name()
        );
    }
}

#[test]
fn a_selected_pictures_tint_is_the_accent_heavier_than_the_fill() {
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        assert_eq!(p.selection_tint, p.accent.with_alpha(SELECTION_TINT_ALPHA));
        assert!(p.selection_tint.a > p.selection_fill.a, "{}", theme.name());
        assert!(
            p.selection_tint.a < u8::MAX,
            "{}: a wash, never a cover",
            theme.name()
        );
    }
}

#[test]
fn a_document_is_paper_on_light_and_the_deepest_layer_on_dark() {
    // The ground an editor, a terminal page, or an editable field is drawn
    // on. It is not the window's ground: a page the user writes on is the
    // thing being looked at, so it goes the *other* way from the chrome
    // around it — white on light, below every surface on dark.
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        assert!(
            luma(p.on_surface).abs_diff(luma(p.document)) >= 96,
            "{}: body text on a page has too little contrast",
            theme.name()
        );
        match theme.appearance() {
            Appearance::Dark => assert!(
                luma(p.document) < luma(p.surface),
                "{}: a dark page is the deepest layer",
                theme.name()
            ),
            Appearance::Light => assert!(
                luma(p.document) > luma(p.surface),
                "{}: a light page is paper",
                theme.name()
            ),
        }
    }
    assert_eq!(
        Theme::light().palette().document,
        Rgba::rgb(0xff, 0xff, 0xff)
    );
}

#[test]
fn a_title_band_separates_from_the_window_ground_and_the_plate_it_caps() {
    // A window's furniture bar and a menu plate's heading band are one
    // control, so one role grounds both. It has to be tellable from the
    // window ground it borders — otherwise the furniture reads as more page —
    // and from the plate it caps, or a titled menu reads as a column of rows
    // with an odd centred one on top.
    const MIN_STEP: u32 = 12;
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        assert!(
            luma(p.title_band).abs_diff(luma(p.surface)) >= MIN_STEP,
            "{}: the title band is not tellable from the window ground",
            theme.name()
        );
        assert!(
            luma(p.title_band).abs_diff(luma(p.surface_raised)) >= MIN_STEP,
            "{}: the title band is not tellable from the plate it caps",
            theme.name()
        );
        assert!(
            luma(p.on_surface).abs_diff(luma(p.title_band)) >= 96,
            "{}: an active title has too little contrast on its band",
            theme.name()
        );
        assert!(
            luma(p.on_surface_muted).abs_diff(luma(p.title_band)) >= 48,
            "{}: an inactive title has too little contrast on its band",
            theme.name()
        );
        match theme.appearance() {
            Appearance::Dark => assert!(
                luma(p.title_band) > luma(p.surface),
                "{}: a dark band lifts off the window ground",
                theme.name()
            ),
            Appearance::Light => assert!(
                luma(p.title_band) < luma(p.surface),
                "{}: a light band deepens into the window ground",
                theme.name()
            ),
        }
    }
}

#[test]
fn the_bevel_lifts_and_deepens_with_neutral_translucent_washes() {
    // A bevel says which way an edge faces, not what colour it is: white over
    // the lit edges and black over the shaded ones, each translucent, so the
    // frame tone beneath keeps its hue on either appearance.
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        let (light, shade) = (p.bevel_light, p.bevel_shade);
        assert_eq!((light.r, light.g, light.b), (255, 255, 255));
        assert_eq!((shade.r, shade.g, shade.b), (0, 0, 0));
        for wash in [light, shade] {
            assert!(
                wash.a > 0 && wash.a < 255,
                "{}: a bevel wash must be translucent, not {}",
                theme.name(),
                wash.a
            );
        }
    }
}

#[test]
fn a_floating_surface_casts_a_translucent_shadow_darker_than_the_desktop() {
    for theme in [Theme::dark(), Theme::light()] {
        let shadow = theme.palette().drop_shadow;
        assert!(theme.metrics().drop_shadow_reach > 0, "{}", theme.name());
        assert!(
            shadow.a > 0 && shadow.a < 255,
            "{}: a shadow darkens what it falls on without hiding it",
            theme.name()
        );
        assert!(
            luma(shadow) < luma(theme.palette().desktop),
            "{}: a shadow must be darker than the desktop it falls on",
            theme.name()
        );
    }
}

/// A window resting behind the family in front casts a lesser shadow of the
/// same colour: lighter and shorter, so the window being worked in stands
/// above it, and never beyond the lifted one's reach, which is the footprint
/// every window's damage is bounded by.
#[test]
fn a_resting_window_casts_a_lighter_shorter_shadow_of_the_same_colour() {
    for theme in [Theme::dark(), Theme::light()] {
        let (palette, metrics) = (theme.palette(), theme.metrics());
        let (lifted, resting) = (palette.drop_shadow, palette.inactive_drop_shadow);
        assert_eq!(
            (resting.r, resting.g, resting.b),
            (lifted.r, lifted.g, lifted.b),
            "{}",
            theme.name()
        );
        assert!(resting.a > 0 && resting.a < lifted.a, "{}", theme.name());
        assert!(metrics.inactive_drop_shadow_reach > 0, "{}", theme.name());
        assert!(
            metrics.inactive_drop_shadow_reach < metrics.drop_shadow_reach,
            "{}",
            theme.name()
        );
    }
}

/// An icon's shadow stays within the inset a tile keeps around its picture,
/// so it never paints outside the tile it belongs to.
#[test]
fn an_icon_casts_a_shadow_inside_its_tiles_inset() {
    for theme in [Theme::dark(), Theme::light()] {
        for density in Density::ALL {
            let metrics = theme.metrics().at_density(density);
            assert!(metrics.icon_shadow_reach > 0, "{}", theme.name());
            assert!(
                metrics.icon_shadow_reach < metrics.control_inset / 2,
                "{} at {density:?}: the shadow reaches past the gap below a tile's picture",
                theme.name()
            );
        }
    }
}

#[test]
fn builtins_share_metrics_fonts_and_cursors() {
    // Corner radii, fonts, and cursors are appearance-independent house
    // style, shared by both built-ins rather than restated.
    assert_eq!(Theme::dark().metrics(), Theme::light().metrics());
    assert_eq!(Theme::dark().fonts(), Theme::light().fonts());
    assert_eq!(Theme::dark().cursors(), Theme::light().cursors());
}

#[test]
fn instrument_lines_stay_thinner_than_the_row_that_carries_them() {
    for density in Density::ALL {
        let m = Theme::dark().metrics().at_density(density);

        // A slider's groove is the thinnest track: the thumb marks the value,
        // so the line only has to be visible.
        assert!(m.measured_thickness < m.progress_thickness);
        // A chart is a box, not an instrument line: it must have room a track
        // does not, or a trend cannot rise far enough to be read.
        assert!(m.progress_thickness < m.chart_height);
        // A progress bar has no thumb, so it reads a little broader — but it
        // stays an instrument line, nowhere near a plate.
        assert!(m.progress_thickness < m.selector_extent);
        assert!(m.selector_extent < m.control_height, "{density:?}");
        // A composition band is broader still: each of its runs has to be
        // identifiable against the key under it, which a progress line's
        // breadth cannot carry. It stays below a plate.
        assert!(m.progress_thickness < m.composition_thickness);
        assert!(m.composition_thickness < m.control_height, "{density:?}");
        // Every track survives the thinnest sensible rounding.
        assert!(m.measured_thickness >= 1);
        // A slider's knob stands well clear of its groove and well inside its
        // row, with room above and below it for the ring that marks focus.
        assert!(m.slider_knob >= m.measured_thickness * 3);
        assert!(
            m.slider_knob + 4 * m.border_thickness < m.control_height,
            "{density:?}"
        );
    }
}

/// The key a test names a family by.
fn key(name: &str) -> FamilyKey {
    FamilyKey::new(name).expect("a well-formed family key")
}

#[test]
fn the_ladder_derives_every_role_from_one_base_size() {
    let fonts = Fonts::ladder(key("board-sans"), key("board-mono"), 18);

    assert_eq!(fonts.base_size_px(), 18);
    // Body is the base by definition, so a theme authors one number.
    assert_eq!(fonts.spec(TextRole::Body).size_px, 18);
    // The boards' ladder is tight but strictly ordered around the base.
    assert!(fonts.spec(TextRole::Display).size_px > fonts.spec(TextRole::Heading).size_px);
    assert!(fonts.spec(TextRole::Heading).size_px > fonts.spec(TextRole::ItemTitle).size_px);
    assert!(fonts.spec(TextRole::ItemTitle).size_px > fonts.spec(TextRole::Body).size_px);
    assert!(fonts.spec(TextRole::Body).size_px > fonts.spec(TextRole::Caption).size_px);
    // Item names and window titles are set at the body's size.
    for role in [TextRole::ItemLabel, TextRole::WindowTitle] {
        assert_eq!(fonts.spec(role).size_px, 18, "{role:?}");
    }
    // A header is the interface size and carries its hierarchy on weight
    // alone: a group header set smaller than the rows it heads reads as a
    // caption, which is what a smaller rung made of it.
    assert_eq!(
        fonts.spec(TextRole::SectionHeader).size_px,
        fonts.spec(TextRole::Body).size_px
    );
    assert_eq!(
        fonts.spec(TextRole::SectionHeader).weight,
        lifted(FontWeight::BOLD)
    );
    // The display rung breaks out of the cluster: a screen-filling readout is
    // dominant, not merely one step up from a panel heading.
    assert!(fonts.spec(TextRole::Display).size_px >= fonts.spec(TextRole::Body).size_px * 2);
    // Every rung is legible: no role rounds away to nothing.
    for role in TextRole::ALL {
        assert!(fonts.spec(role).size_px >= 1, "{role:?} rounded to zero");
    }
}

#[test]
fn the_ladder_carries_the_boards_weights_and_families() {
    let fonts = Fonts::ladder(key("board-sans"), key("board-mono"), 18);

    // On the boards the hierarchy is carried mostly by weight: titling text
    // is medium, column headers and metric readouts are bold, and running
    // text stays regular — each set the one lift heavier.
    let rung = |role| fonts.spec(role).weight;
    assert_eq!(rung(TextRole::Heading), lifted(FontWeight::MEDIUM));
    assert_eq!(rung(TextRole::ItemTitle), lifted(FontWeight::MEDIUM));
    // The display rung is the exception: at that size a medium weight reads
    // heavy, so it states its hierarchy on size alone.
    assert_eq!(rung(TextRole::Display), lifted(FontWeight::REGULAR));
    assert_eq!(rung(TextRole::WindowTitle), lifted(FontWeight::MEDIUM));
    assert_eq!(rung(TextRole::SectionHeader), lifted(FontWeight::BOLD));
    assert_eq!(rung(TextRole::Metric), lifted(FontWeight::BOLD));
    assert_eq!(rung(TextRole::Body), lifted(FontWeight::REGULAR));
    assert_eq!(rung(TextRole::ItemLabel), lifted(FontWeight::REGULAR));
    assert_eq!(rung(TextRole::Caption), lifted(FontWeight::REGULAR));
    assert_eq!(rung(TextRole::Monospace), lifted(FontWeight::REGULAR));

    // Only the fixed-width role leaves the UI family.
    assert_eq!(fonts.ui_family(), key("board-sans"));
    assert_eq!(fonts.monospace_family(), key("board-mono"));
    assert_eq!(fonts.spec(TextRole::Monospace).family, key("board-mono"));
    for role in TextRole::ALL {
        if role != TextRole::Monospace {
            assert_eq!(fonts.spec(role).family, key("board-sans"), "{role:?}");
        }
    }
}

#[test]
fn the_lift_sets_every_role_heavier_and_keeps_the_hierarchy() {
    for named in [FontWeight::REGULAR, FontWeight::MEDIUM, FontWeight::BOLD] {
        assert_eq!(
            lifted(named).axis_value(),
            named.axis_value() + TEXT_WEIGHT_LIFT,
            "{named:?}"
        );
    }
    // One step for every rung, so a heavier rung stays heavier by as much as
    // the boards made it, and none crosses into the next named weight.
    assert!(lifted(FontWeight::REGULAR) > FontWeight::REGULAR);
    assert!(lifted(FontWeight::REGULAR) < FontWeight::MEDIUM);
    assert!(lifted(FontWeight::MEDIUM) < lifted(FontWeight::BOLD));
    // A weight the axis cannot lift that far is left where it was rather than
    // clamped to a point nobody named.
    let heaviest = FontWeight::new(tairix_abi::font_ipc::FONT_MAX_WEIGHT).expect("in range");
    assert_eq!(lifted(heaviest), heaviest);
}

#[test]
fn a_chosen_text_replaces_every_role_but_the_fixed_width_one() {
    let chosen = key("noto-serif");
    let dark = Theme::dark();
    let shipped = *dark.fonts();
    let size = shipped.base_size_px();
    let text = DesktopText::new(chosen, size).expect("a non-zero size");
    let fonts = shipped.with_text(text);

    assert_eq!(fonts.ui_family(), chosen);
    assert_eq!(fonts.monospace_family(), shipped.monospace_family());
    assert_eq!(fonts.base_size_px(), size);
    for role in TextRole::ALL {
        let expected = if role == TextRole::Monospace {
            shipped.monospace_family()
        } else {
            chosen
        };
        assert_eq!(fonts.spec(role).family, expected, "{role:?}");
        // A family at the shipped size retunes nothing else about the ladder.
        assert_eq!(fonts.spec(role).size_px, shipped.spec(role).size_px);
        assert_eq!(fonts.spec(role).weight, shipped.spec(role).weight);
    }
    // A size rebuilds every rung in proportion, the fixed-width one too.
    let larger = shipped.with_text(DesktopText::new(chosen, 24).expect("non-zero"));
    assert_eq!(larger.spec(TextRole::Body).size_px, 24);
    assert_eq!(larger.spec(TextRole::Monospace).size_px, 24);
    assert_eq!(larger.spec(TextRole::Heading).size_px, 32);
}

#[test]
fn the_shipped_base_is_ten_points_of_inter() {
    let fonts = *Theme::dark().fonts();
    // Inter's `hhea` puts 1984 units above and 494 below a 2048-unit em.
    let inter = 1210;
    assert_eq!(fonts.base_size_px(), 16);
    assert_eq!(points_of(fonts.base_size_px(), inter), 10);
    assert_eq!(line_box_px(10, inter), 16);
    // Item names and window titles keep the 16 px they had beside an 18 px
    // body, which is eleven points.
    assert_eq!(fonts.spec(TextRole::ItemLabel).size_px, 16);
    assert_eq!(fonts.spec(TextRole::WindowTitle).size_px, 16);
    assert_eq!(line_box_px(11, inter), 18);
}

#[test]
fn a_size_in_sixteenths_of_a_point_reads_its_points_finely() {
    let inter = 1210;
    // 16 px of Inter's 1.21-em line is 9.917 points.
    assert_eq!(sixteenths_of(16, inter), 159);
    assert_eq!(sixteenths_of(12, 1000), 144, "nine points exactly");
    // Within half a sixteenth of the em: 3/4 of a point a pixel, the line
    // `line_box` thousandths of the em.
    for line_box in [1000u16, 1110, 1210, 1362] {
        for px in 6u16..=64 {
            let fine = i64::from(sixteenths_of(px, line_box)) * i64::from(line_box) * 4;
            let exact = i64::from(px) * 3 * 1000 * 16;
            assert!(
                (fine - exact).abs() <= i64::from(line_box) * 2,
                "{px} px at {line_box}"
            );
        }
    }
    assert_eq!(sixteenths_of(u16::MAX, 1), u16::MAX, "held to the field");
    assert_eq!(sixteenths_of(16, 0), sixteenths_of(16, 1), "no line is one");
}

#[test]
fn a_point_size_draws_one_em_whatever_the_family() {
    // Noto's line is 1.362 of its em, Inter's 1.210: the same point size is
    // a taller line box in Noto, so its glyphs are not a tenth smaller.
    assert_eq!(line_box_px(10, 1362), 18);
    assert_eq!(line_box_px(10, 1210), 16);
    for points in [6u16, 9, 12, 18, 24, 36] {
        for line_box in [1000u16, 1110, 1210, 1362] {
            let px = line_box_px(points, line_box);
            if (Fonts::MIN_BASE_SIZE_PX + 1..Fonts::MAX_BASE_SIZE_PX).contains(&px) {
                assert!(
                    points_of(px, line_box).abs_diff(points) <= 1,
                    "{points} pt at {line_box} reads back as {}",
                    points_of(px, line_box)
                );
            }
        }
    }
    // A size the ladder cannot author is held to its bounds.
    assert_eq!(line_box_px(1, 1210), Fonts::MIN_BASE_SIZE_PX);
    assert_eq!(line_box_px(u16::MAX, 3000), Fonts::MAX_BASE_SIZE_PX);
    assert_eq!(line_box_px(u16::MAX, u16::MAX), Fonts::MAX_BASE_SIZE_PX);
}

#[test]
fn the_registry_lays_the_text_over_every_theme_and_keeps_it_across_a_switch() {
    let mut themes = ThemeRegistry::with_builtins();
    let shipped = *themes.active().fonts();
    let text = DesktopText::new(key("noto-sans"), 20).expect("non-zero");
    assert!(themes.set_text(Some(text)));
    assert!(
        !themes.set_text(Some(text)),
        "an unchanged choice is no change"
    );
    assert_eq!(themes.text(), Some(text));
    assert_eq!(themes.active().fonts().ui_family(), key("noto-sans"));
    assert_eq!(themes.active().fonts().base_size_px(), 20);
    // What a theme registered is unchanged: the choice is the desktop's.
    assert_eq!(*themes.selected().fonts(), shipped);
    themes.toggle_appearance();
    assert_eq!(themes.active().fonts().base_size_px(), 20);
    assert!(themes.set_text(None));
    assert_eq!(*themes.active().fonts(), shipped);
}

#[test]
fn the_shipped_themes_name_families_the_store_installs() {
    let dark = Theme::dark();
    let fonts = dark.fonts();
    // The spellings must survive the key grammar, or the desktop would fall
    // back to the fixed-pitch family for its interface text.
    assert_eq!(fonts.ui_family().as_str(), "inter");
    assert_eq!(fonts.monospace_family().as_str(), "mono");
    let light = Theme::light();
    assert_eq!(light.fonts(), fonts);
}

#[test]
fn an_out_of_range_base_size_is_clamped_rather_than_accepted() {
    assert_eq!(
        Fonts::ladder(key("s"), key("m"), 0).base_size_px(),
        Fonts::MIN_BASE_SIZE_PX
    );
    assert_eq!(
        Fonts::ladder(key("s"), key("m"), u16::MAX).base_size_px(),
        Fonts::MAX_BASE_SIZE_PX
    );
}

#[test]
fn the_tallest_rung_survives_the_largest_base_at_a_high_dpi_scale() {
    // The bound on the base size exists so the ladder's tallest rung still
    // rasterises whole at a doubled density instead of being clamped short.
    let fonts = Fonts::ladder(key("s"), key("m"), Fonts::MAX_BASE_SIZE_PX);
    let tallest = u32::from(fonts.spec(TextRole::Display).size_px);
    assert!(
        tallest * 2 <= 512,
        "tallest rung {tallest} outgrows the ceiling"
    );
}

#[test]
fn every_window_command_highlights_in_its_own_translucent_hue() {
    // A traffic-light vocabulary: red to close, yellow to minimize, green to
    // the size toggle, blue to put-to-back, so the lit command says which one
    // it is before its glyph is read. Each wash is translucent so it tints the
    // title bar rather than covering it.
    for theme in [Theme::dark(), Theme::light()] {
        let palette = theme.palette();
        let name = theme.name();
        let washes = [
            palette.window_close,
            palette.window_minimize,
            palette.window_maximize,
            palette.window_put_to_back,
        ];
        for wash in washes {
            assert!(wash.a > 0, "{name}: an invisible highlight is no highlight");
            assert!(
                !wash.is_opaque(),
                "{name}: a solid highlight would cover the title bar"
            );
        }
        for (i, wash) in washes.iter().enumerate() {
            for other in &washes[i + 1..] {
                assert_ne!(wash, other, "{name}: two commands share a hue");
            }
        }

        let close = palette.window_close;
        assert!(
            close.r > close.g && close.r > close.b,
            "{name}: close is red"
        );
        let minimize = palette.window_minimize;
        assert!(
            minimize.r > minimize.b && minimize.g > minimize.b,
            "{name}: minimize is yellow"
        );
        let maximize = palette.window_maximize;
        assert!(
            maximize.g > maximize.r && maximize.g > maximize.b,
            "{name}: the size toggle is green"
        );
        let back = palette.window_put_to_back;
        assert!(
            back.b > back.r && back.b > back.g,
            "{name}: put-to-back is blue"
        );
    }
}

/// The shipped themes name the canonical assets, so a shipped cursor set
/// authored against `CursorSet::canonical` is what either theme asks for.
#[test]
fn both_shipped_themes_name_the_canonical_cursor_assets() {
    let canonical = CursorSet::canonical();
    assert_eq!(Theme::dark().cursors(), &canonical);
    assert_eq!(Theme::light().cursors(), &canonical);
    for kind in CURSOR_KINDS {
        assert_eq!(canonical.asset(kind), kind.asset_id());
    }
}

/// Every kind's asset id is its own, or two kinds would resolve to one
/// file and a set could not ship artwork for both.
#[test]
fn every_cursor_kind_has_its_own_asset_id() {
    for (at, kind) in CURSOR_KINDS.into_iter().enumerate() {
        assert!(!kind.asset_id().is_empty());
        for other in CURSOR_KINDS.into_iter().skip(at + 1) {
            assert_ne!(kind.asset_id(), other.asset_id(), "{kind:?} vs {other:?}");
        }
    }
}

/// The built-in id is spelled directly rather than through the validated
/// constructor, so the two must agree.
#[test]
fn the_builtin_cursor_set_id_is_one_the_constructor_would_accept() {
    assert_eq!(
        CursorSetId::new(CursorSetId::BUILTIN_NAME),
        Some(CursorSetId::builtin())
    );
    assert_eq!(CursorSetId::builtin().name(), CursorSetId::BUILTIN_NAME);
    assert!(CursorSetId::builtin().is_builtin());
}

/// A name spliced into a store path, so anything that could widen that
/// path — or that a reply frame could not carry — is refused.
#[test]
fn a_cursor_set_id_refuses_a_name_no_set_could_carry() {
    for name in ["", ".", "..", "a/b", "C:", "a\u{7f}b"] {
        assert_eq!(CursorSetId::new(name), None, "`{name}` must not name a set");
    }
    let widest = "s".repeat(CURSOR_SET_NAME_MAX);
    assert_eq!(
        CursorSetId::new(&widest).map(|id| String::from(id.name())),
        Some(widest)
    );
    assert_eq!(CursorSetId::new(&"s".repeat(CURSOR_SET_NAME_MAX + 1)), None);
    // The name is the label a chooser draws, verbatim.
    let named = CursorSetId::new("High Visibility").expect("a legal set name");
    assert_eq!(named.name(), "High Visibility");
    assert!(!named.is_builtin());
}

#[test]
fn cursor_set_resolves_every_kind() {
    let dark = Theme::dark();
    let cursors = dark.cursors();
    for kind in CURSOR_KINDS {
        assert!(!cursors.asset(kind).is_empty());
    }
    assert_eq!(cursors.asset(CursorKind::Arrow), "cursor.arrow");
    assert_eq!(cursors.asset(CursorKind::Move), "cursor.move");
    assert_eq!(
        cursors.asset(CursorKind::ResizeDiagonalRising),
        "cursor.resize-diagonal-rising"
    );
}

#[test]
fn registry_defaults_to_light_and_holds_both_builtins() {
    let themes = ThemeRegistry::with_builtins();
    assert_eq!(themes.active_id(), ThemeId::LIGHT);
    assert_eq!(themes.active().appearance(), Appearance::Light);
    assert_eq!(themes.len(), 2);
    assert!(!themes.is_empty());
    assert!(themes.get(ThemeId::DARK).is_some());
    assert!(themes.get(ThemeId::LIGHT).is_some());
    assert!(themes.get(ThemeId(999)).is_none());
}

#[test]
fn runtime_switch_changes_the_active_theme() {
    let mut themes = ThemeRegistry::with_builtins();
    assert_eq!(
        themes.active().palette().desktop,
        Theme::light().palette().desktop
    );

    themes.set_active(ThemeId::DARK).expect("dark is built in");
    assert_eq!(themes.active_id(), ThemeId::DARK);
    assert_eq!(
        themes.active().palette().desktop,
        Theme::dark().palette().desktop
    );

    themes
        .set_active(ThemeId::LIGHT)
        .expect("light is built in");
    assert_eq!(themes.active().appearance(), Appearance::Light);
}

#[test]
fn set_active_unknown_fails_closed() {
    let mut themes = ThemeRegistry::with_builtins();
    let err = themes.set_active(ThemeId(42)).unwrap_err();
    assert_eq!(err, ThemeError::UnknownTheme(ThemeId(42)));
    // The active theme is unchanged by the rejected switch.
    assert_eq!(themes.active_id(), ThemeId::LIGHT);
}

#[test]
fn register_custom_theme_then_activate_it() {
    let mut themes = ThemeRegistry::with_builtins();
    let custom = sample_theme(ThemeId(100));
    themes.register(custom.clone()).expect("fresh id");
    assert_eq!(themes.len(), 3);
    assert_eq!(themes.get(ThemeId(100)), Some(&custom));

    themes.set_active(ThemeId(100)).expect("registered");
    assert_eq!(themes.active().name(), "Test");
    // Custom themes follow the built-ins in iteration order.
    let ids: alloc::vec::Vec<ThemeId> = themes.themes().map(Theme::id).collect();
    assert_eq!(ids, [ThemeId::DARK, ThemeId::LIGHT, ThemeId(100)]);
}

#[test]
fn register_duplicate_id_fails_closed() {
    let mut themes = ThemeRegistry::with_builtins();

    // A built-in id is already taken.
    let dup_builtin = themes.register(sample_theme(ThemeId::DARK)).unwrap_err();
    assert_eq!(dup_builtin, ThemeError::DuplicateId(ThemeId::DARK));

    // A custom id cannot be reused either.
    themes.register(sample_theme(ThemeId(7))).expect("fresh id");
    let dup_custom = themes.register(sample_theme(ThemeId(7))).unwrap_err();
    assert_eq!(dup_custom, ThemeError::DuplicateId(ThemeId(7)));
    assert_eq!(themes.len(), 3);
}

#[test]
fn default_registry_matches_with_builtins() {
    assert_eq!(ThemeRegistry::default(), ThemeRegistry::with_builtins());
}

#[test]
fn set_appearance_selects_the_matching_builtin() {
    let mut themes = ThemeRegistry::with_builtins();

    assert_eq!(themes.set_appearance(Appearance::Light), ThemeId::LIGHT);
    assert_eq!(themes.active_id(), ThemeId::LIGHT);
    assert_eq!(themes.active().appearance(), Appearance::Light);

    assert_eq!(themes.set_appearance(Appearance::Dark), ThemeId::DARK);
    assert_eq!(themes.active_id(), ThemeId::DARK);
    assert_eq!(themes.active().appearance(), Appearance::Dark);
}

#[test]
fn toggle_appearance_flips_between_builtins() {
    let mut themes = ThemeRegistry::with_builtins();
    assert_eq!(themes.active().appearance(), Appearance::Light);

    assert_eq!(themes.toggle_appearance(), ThemeId::DARK);
    assert_eq!(themes.active().appearance(), Appearance::Dark);

    assert_eq!(themes.toggle_appearance(), ThemeId::LIGHT);
    assert_eq!(themes.active().appearance(), Appearance::Light);
}

#[test]
fn toggle_appearance_from_a_custom_theme_lands_on_the_opposite_builtin() {
    let mut themes = ThemeRegistry::with_builtins();
    // A custom dark-appearance theme becomes the active one.
    themes
        .register(sample_theme(ThemeId(100)))
        .expect("fresh id");
    themes.set_active(ThemeId(100)).expect("registered");
    assert_eq!(themes.active().appearance(), Appearance::Dark);

    // Toggling from a (custom) dark theme lands on the light built-in.
    assert_eq!(themes.toggle_appearance(), ThemeId::LIGHT);
    assert_eq!(themes.active().appearance(), Appearance::Light);
}

fn sample_theme(id: ThemeId) -> Theme {
    Theme::new(
        id,
        "Test",
        Appearance::Dark,
        sample_palette(),
        sample_metrics(),
        Fonts::ladder(key("test-sans"), key("test-mono"), 15),
        CursorSet {
            arrow: String::from("c.arrow"),
            text: String::from("c.text"),
            pointer: String::from("c.pointer"),
            move_: String::from("c.move"),
            busy: String::from("c.busy"),
            resize_horizontal: String::from("c.resize-h"),
            resize_vertical: String::from("c.resize-v"),
            resize_diagonal_rising: String::from("c.resize-rising"),
            resize_diagonal_falling: String::from("c.resize-falling"),
            crosshair: String::from("c.crosshair"),
            drag_copy: String::from("c.drag-copy"),
            drag_move: String::from("c.drag-move"),
            drag_link: String::from("c.drag-link"),
        },
        MotionTheme::new([
            90, 80, 60, 90, 180, 120, 120, 120, 180, 90, 160, 70, 90, 200, 380, 900, 500, 140, 320,
            1400, 200, 300,
        ]),
        Density::Normal,
        Contrast::Normal,
    )
}

fn sample_palette() -> Palette {
    Palette {
        desktop: Rgba::rgb(0, 0, 0),
        surface: Rgba::rgb(10, 10, 10),
        surface_raised: Rgba::rgb(20, 20, 20),
        document: Rgba::rgb(4, 4, 4),
        title_band: Rgba::rgb(36, 36, 36),
        chrome_alpha: 128,
        chrome_plate_alpha: 192,
        on_surface: Rgba::rgb(240, 240, 240),
        on_surface_muted: Rgba::rgb(160, 160, 160),
        accent: Rgba::rgb(80, 140, 255),
        on_accent: Rgba::rgb(0, 0, 0),
        selection_fill: Rgba::new(80, 140, 255, 128),
        selection_tint: Rgba::new(80, 140, 255, 160),
        border: Rgba::rgb(60, 60, 60),
        surface_hover: Rgba::rgb(30, 30, 30),
        surface_pressed: Rgba::rgb(5, 5, 5),
        surface_selected: Rgba::rgb(60, 60, 60),
        rim: Rgba::rgb(70, 70, 70),
        rim_active: Rgba::rgb(120, 170, 255),
        danger: Rgba::rgb(255, 90, 90),
        cpu_pressure: Rgba::rgb(240, 160, 48),
        memory_pressure: Rgba::rgb(176, 108, 240),
        disk_pressure: Rgba::rgb(48, 192, 176),
        network_activity: Rgba::rgb(64, 176, 255),
        power_pressure: Rgba::rgb(139, 212, 80),
        thermal_pressure: Rgba::rgb(255, 122, 60),
        gpu_pressure: Rgba::rgb(34, 184, 166),
        accelerator_pressure: Rgba::rgb(217, 79, 140),
        recovery: Rgba::rgb(255, 106, 176),
        success: Rgba::rgb(76, 208, 122),
        warning: Rgba::rgb(245, 197, 66),
        denied: Rgba::rgb(200, 90, 90),
        workload: Rgba::rgb(63, 185, 80),
        disk_read: Rgba::rgb(98, 207, 122),
        disk_write: Rgba::rgb(219, 74, 58),
        net_receive: Rgba::rgb(47, 159, 224),
        net_send: Rgba::rgb(123, 108, 232),
        scroll_track: Rgba::rgb(35, 40, 48),
        scroll_thumb: Rgba::rgb(74, 81, 92),
        scroll_thumb_active: Rgba::rgb(110, 116, 124),
        frame: Rgba::rgb(60, 60, 60),
        bevel_light: Rgba::new(255, 255, 255, 40),
        bevel_shade: Rgba::new(0, 0, 0, 80),
        drop_shadow: Rgba::new(0, 0, 0, 120),
        inactive_drop_shadow: Rgba::new(0, 0, 0, 72),
        window_close: Rgba::new(255, 64, 64, 128),
        window_minimize: Rgba::new(255, 200, 32, 128),
        window_maximize: Rgba::new(64, 200, 96, 128),
        window_put_to_back: Rgba::new(32, 150, 230, 128),
        title_hue_alpha: 48,
        syntax: SyntaxPalette::dark(),
    }
}

fn sample_metrics() -> Metrics {
    Metrics {
        window_corner_radius: 4,
        taskbar_margin: 3,
        chrome_backdrop_blur: 5,
        window_backdrop_blur: 10,
        popup_corner_radius: 4,
        drop_shadow_reach: 5,
        inactive_drop_shadow_reach: 3,
        icon_shadow_reach: 2,
        border_thickness: 1,
        scrollbar_breadth: 12,
        min_thumb_length: 20,
        control_height: 24,
        control_inset: 8,
        control_gap: 6,
        control_corner_radius: 4,
        selection_backdrop_blur: 5,
        seam_thickness: 2,
        rail_thickness: 2,
        bead_size: 6,
        measured_thickness: 4,
        slider_knob: 14,
        progress_thickness: 6,
        composition_thickness: 16,
        chart_height: 40,
        selector_extent: 14,
        toggle_track_length: 24,
        sidebar_icon_extent: 20,
        picture_width: 120,
        title_bar_height: 24,
        tool_title_bar_height: 18,
        frame_inset: 1,
        resize_grabber_extent: 14,
        resize_edge_grab: 7,
        resize_corner_grab: 13,
        hit_slop: 3,
        title_hue_reach: 400,
    }
}

#[test]
fn easing_starts_and_ends_gently_but_still_spans_the_whole_range() {
    let timeline = Timeline::start(0, 100);
    assert_eq!(timeline.eased(0), 0);
    assert_eq!(timeline.eased(100 * MS), u8::MAX);
    // Half way along is half way through, within the step a byte's worth of
    // linear progress rounds to, and the curve is symmetric about it.
    let mid = timeline.eased(50 * MS);
    assert!((125..=130).contains(&mid), "the midpoint reads {mid}");
    for step in 0..=50 {
        let early = u32::from(timeline.eased(step * MS));
        let late = u32::from(timeline.eased((100 - step) * MS));
        let sum = early + late;
        assert!(
            (252..=258).contains(&sum),
            "{step} ms is not symmetric: {sum}"
        );
    }
    // Slower than linear leaving, faster than linear arriving.
    assert!(timeline.eased(20 * MS) < timeline.progress(20 * MS));
    assert!(timeline.eased(80 * MS) > timeline.progress(80 * MS));
    let mut last = 0;
    for step in 0..=100 {
        let now = timeline.eased(step * MS);
        assert!(now >= last, "{step} ms eased backwards");
        last = now;
    }
    // A settled timeline is complete on either curve.
    assert_eq!(Timeline::SETTLED.eased(0), u8::MAX);
}

#[test]
fn density_moves_the_spacing_metrics_and_nothing_else() {
    let normal = *Theme::dark().metrics();
    let compact = normal.at_density(Density::Compact);
    let comfortable = normal.at_density(Density::Comfortable);

    assert!(compact.control_height < normal.control_height);
    assert!(compact.control_inset < normal.control_inset);
    assert!(compact.control_gap < normal.control_gap);
    assert!(comfortable.control_height > normal.control_height);
    assert!(comfortable.control_inset > normal.control_inset);
    assert!(comfortable.control_gap > normal.control_gap);

    // What a control *is* does not move with how much room it gets: a
    // compact desktop packs the same controls closer, it does not draw
    // different ones.
    for derived in [compact, comfortable] {
        assert_eq!(derived.control_corner_radius, normal.control_corner_radius);
        assert_eq!(derived.border_thickness, normal.border_thickness);
        assert_eq!(derived.selector_extent, normal.selector_extent);
        assert_eq!(derived.sidebar_icon_extent, normal.sidebar_icon_extent);
        assert_eq!(derived.picture_width, normal.picture_width);
        assert_eq!(derived.toggle_track_length, normal.toggle_track_length);
        assert_eq!(derived.bead_size, normal.bead_size);
        assert_eq!(derived.slider_knob, normal.slider_knob);
        assert_eq!(derived.title_bar_height, normal.title_bar_height);
        assert_eq!(derived.tool_title_bar_height, normal.tool_title_bar_height);
        assert_eq!(derived.scrollbar_breadth, normal.scrollbar_breadth);
        assert_eq!(derived.drop_shadow_reach, normal.drop_shadow_reach);
        assert_eq!(derived.icon_shadow_reach, normal.icon_shadow_reach);
    }
    assert_eq!(normal.at_density(Density::Normal), normal);
}

/// Each density's control height, inset and gap.
#[test]
fn the_density_ladder_steps_from_compact_to_comfortable() {
    let normal = *Theme::dark().metrics();
    let step = |m: Metrics| (m.control_height, m.control_inset, m.control_gap);
    assert_eq!(step(normal.at_density(Density::Compact)), (21, 8, 6));
    assert_eq!(step(normal), (24, 9, 7));
    assert_eq!(step(normal.at_density(Density::Comfortable)), (28, 10, 8));
}

/// Under either heavier contrast every rim is twice as heavy, and a row still
/// holds a slider's knob with its focus ring, two rims wide, above and below
/// it, at every density; normal contrast leaves the ladder as it is.
#[test]
fn every_row_holds_a_ringed_knob_at_every_density_and_contrast() {
    for density in Density::ALL {
        for contrast in [Contrast::Normal, Contrast::High, Contrast::Monochrome] {
            let theme = Theme::dark().with_axes(Accessibility {
                contrast,
                density,
                ..Accessibility::default()
            });
            let m = theme.metrics();
            let rim = m.border_thickness * edge_weight(contrast);
            assert!(
                m.slider_knob + 4 * rim <= m.control_height,
                "{density:?} at {contrast:?}"
            );
        }
        let plain = Theme::dark().with_axes(Accessibility {
            density,
            ..Accessibility::default()
        });
        assert_eq!(
            *plain.metrics(),
            Theme::dark().metrics().at_density(density),
            "{density:?}"
        );
    }
}

#[test]
fn a_spacing_metric_never_rounds_away_to_nothing() {
    let mut metrics = *Theme::dark().metrics();
    metrics.control_gap = 1;
    metrics.control_inset = 1;
    metrics.control_height = 1;
    let compact = metrics.at_density(Density::Compact);
    assert_eq!(compact.control_gap, 1);
    assert_eq!(compact.control_inset, 1);
    assert_eq!(compact.control_height, 1);
}

#[test]
fn the_axes_reach_the_theme_a_surface_actually_draws_with() {
    let mut themes = ThemeRegistry::with_builtins();
    let plain = themes.active().clone();
    let axes = Accessibility {
        contrast: Contrast::High,
        density: Density::Comfortable,
        motion: Motion::Reduced,
    };
    assert!(themes.set_accessibility(axes));
    assert_eq!(themes.accessibility(), axes);

    let drawn = themes.active();
    assert_eq!(drawn.contrast(), Contrast::High);
    assert_eq!(drawn.density(), Density::Comfortable);
    assert!(drawn.motion().reduced_motion());
    assert_eq!(
        *drawn.metrics(),
        plain
            .metrics()
            .at_density(Density::Comfortable)
            .at_contrast(Contrast::High)
    );
    // The selection itself is untouched: the axes are the desktop's, not
    // the theme's, so a surface editing them still reads what the theme
    // declares.
    assert_eq!(themes.selected().contrast(), Contrast::Normal);
    assert_eq!(themes.selected().density(), Density::Normal);
    assert!(!themes.selected().motion().reduced_motion());

    // Setting the same axes again changes nothing, so a republished
    // desktop does not cost a repaint.
    assert!(!themes.set_accessibility(axes));
}

#[test]
fn the_axes_survive_an_appearance_switch() {
    let mut themes = ThemeRegistry::with_builtins();
    themes.set_accessibility(Accessibility {
        contrast: Contrast::Monochrome,
        density: Density::Compact,
        motion: Motion::Reduced,
    });
    themes.set_appearance(Appearance::Dark);
    assert_eq!(themes.active().appearance(), Appearance::Dark);
    assert_eq!(themes.active().contrast(), Contrast::Monochrome);
    assert_eq!(themes.active().density(), Density::Compact);
    assert!(themes.active().motion().reduced_motion());
}

#[test]
fn a_custom_theme_is_drawn_on_the_desktops_axes_too() {
    let mut themes = ThemeRegistry::with_builtins();
    let id = ThemeId(77);
    let custom = Theme::new(
        id,
        String::from("Custom"),
        Appearance::Dark,
        *Theme::dark().palette(),
        *Theme::dark().metrics(),
        *Theme::dark().fonts(),
        Theme::dark().cursors().clone(),
        Theme::dark().motion(),
        Density::Normal,
        Contrast::Normal,
    );
    assert!(themes.register(custom).is_ok());
    themes.set_accessibility(Accessibility {
        contrast: Contrast::High,
        density: Density::Compact,
        motion: Motion::Full,
    });
    assert!(themes.set_active(id).is_ok());
    assert_eq!(themes.active().id(), id);
    assert_eq!(themes.active().contrast(), Contrast::High);
    assert_eq!(themes.active().density(), Density::Compact);
}

#[test]
fn every_syntax_role_is_legible_on_the_document_in_both_themes() {
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        for role in SyntaxRole::ALL {
            let colour = p.syntax(role);
            assert!(colour.is_opaque(), "{}: {role:?} is opaque", theme.name());
            let ratio = contrast_hundredths(colour.without_alpha(), p.document.without_alpha());
            assert!(
                ratio >= 450,
                "{}: {role:?} reaches {ratio}/100 against the document, under 4.5:1",
                theme.name()
            );
        }
    }
}

#[test]
fn a_theme_switch_retunes_every_syntax_role() {
    let (d, l) = (*Theme::dark().palette(), *Theme::light().palette());
    for role in SyntaxRole::ALL {
        assert_ne!(
            d.syntax(role),
            l.syntax(role),
            "{role:?} differs per appearance"
        );
    }
}

#[test]
fn plain_text_is_the_surface_foreground() {
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        assert_eq!(p.syntax(SyntaxRole::Plain), p.on_surface);
    }
}

#[test]
fn the_attention_roles_never_share_a_colour() {
    // A control byte, an invalid byte, an invisible character and a refusal
    // must be told apart at a glance: each is a different thing to fix.
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        let attention = [
            SyntaxRole::Control,
            SyntaxRole::Invalid,
            SyntaxRole::Invisible,
            SyntaxRole::Error,
            SyntaxRole::Plain,
        ];
        for (i, a) in attention.iter().enumerate() {
            for b in &attention[i + 1..] {
                assert_ne!(
                    p.syntax(*a),
                    p.syntax(*b),
                    "{}: {a:?} vs {b:?}",
                    theme.name()
                );
            }
        }
    }
}

#[test]
fn syntax_role_indices_round_trip_and_close_the_set() {
    for (at, role) in SyntaxRole::ALL.iter().enumerate() {
        assert_eq!(usize::from(role.index()), at);
        assert_eq!(SyntaxRole::from_index(role.index()), Some(*role));
    }
    assert_eq!(SyntaxRole::from_index(21), None);
    assert_eq!(SyntaxRole::from_index(u8::MAX), None);
    assert_eq!(SyntaxPalette::dark(), Theme::dark().palette().syntax);
    assert_eq!(SyntaxPalette::light(), Theme::light().palette().syntax);
}

/// The clock an idle scene moves by: the frames it asks for, how far each
/// moves it, and that a still scene asks for none.
mod scene_clock {
    use tairix_abi::driver::display::RefreshRate;
    use tairix_abi::time::NANOS_PER_SEC_U64;

    use super::RATE;
    use crate::motion::{seconds, SceneClock, CAP_SLACK_DIVISOR};

    fn frame() -> u64 {
        SceneClock::frame_on(RATE)
    }

    /// A scene frame is a whole number of display frames, the fewest that
    /// keep the scene from drawing faster than its fastest.
    #[test]
    fn a_scene_frame_is_the_fewest_display_frames_that_reach_its_pace() {
        for (mhz, frames) in [
            (60_000, 2),
            (59_940, 2),
            // Real "60 Hz" timings: 1024x768 and 1280x1024 compute just over.
            (60_003, 2),
            (60_019, 2),
            (50_000, 2),
            (75_000, 3),
            (144_000, 5),
            (30_000, 1),
            (24_000, 1),
            (RefreshRate::MIN_MHZ, 1),
            (RefreshRate::MAX_MHZ, 34),
        ] {
            let rate = RefreshRate::from_mhz(mhz).expect("in bounds");
            assert_eq!(
                SceneClock::frame_on(rate),
                frames * rate.frame_ns(),
                "{mhz}"
            );
        }
        let fastest = u64::from(SceneClock::FASTEST_MHZ);
        let cap = fastest + fastest / u64::from(CAP_SLACK_DIVISOR);
        for mhz in (RefreshRate::MIN_MHZ..=RefreshRate::MAX_MHZ).step_by(997) {
            let rate = RefreshRate::from_mhz(mhz).expect("in bounds");
            let frames = SceneClock::frame_on(rate) / rate.frame_ns();
            assert_eq!(SceneClock::frame_on(rate) % rate.frame_ns(), 0, "{mhz}");
            assert!(u64::from(mhz) <= frames * cap, "{mhz}");
            assert!(u64::from(mhz) > (frames - 1) * cap, "{mhz}");
        }
    }

    #[test]
    fn a_moving_scene_asks_for_a_frame_a_frame_on() {
        let mut clock = SceneClock::new(0, false, RATE);
        assert_eq!(clock.due_ns(), Some(frame()));
        assert!(!clock.frame_due(frame() - 1), "an early wake draws nothing");
        assert!(clock.frame_due(frame()));

        let moved = clock.advance(frame(), RATE);
        assert!((moved - seconds(frame())).abs() < 1e-12, "{moved} s moved");
        assert!(
            (clock.moved() - moved).abs() < f64::EPSILON,
            "it stands where it moved to"
        );
        assert_eq!(clock.due_ns(), Some(2 * frame()));
    }

    #[test]
    fn a_still_scene_asks_for_nothing_and_never_moves() {
        let mut clock = SceneClock::new(0, true, RATE);
        assert_eq!(clock.due_ns(), None);
        assert!(!clock.frame_due(u64::MAX));
        assert!(clock.advance(u64::MAX, RATE).abs() < f64::EPSILON);
        assert!(clock.moved().abs() < f64::EPSILON);
        assert_eq!(clock.due_ns(), None);
    }

    /// A wake that came late — a busy machine, or a screen coming back from
    /// sleep — moves the scene a few frames on, never all the way to the clock.
    #[test]
    fn a_late_wake_moves_the_scene_no_more_than_a_few_frames() {
        let mut clock = SceneClock::new(0, false, RATE);
        clock.advance(frame(), RATE);
        let late = 50 * NANOS_PER_SEC_U64;
        let moved = clock.advance(late, RATE);
        let most = seconds((1 + SceneClock::MOST_FRAMES) * frame());
        assert!((moved - most).abs() < 1e-9, "{moved} s moved");
        assert_eq!(clock.due_ns(), Some(late + frame()));
    }

    /// A display whose rate changes under a moving scene sets its next frame
    /// on the new rate's cadence.
    #[test]
    fn a_scene_follows_a_display_whose_rate_changed() {
        let mut clock = SceneClock::new(0, false, RATE);
        let fast = RefreshRate::from_mhz(144_000).expect("in bounds");
        clock.advance(frame(), fast);
        assert_eq!(clock.frame_ns(), SceneClock::frame_on(fast));
        assert_eq!(clock.due_ns(), Some(frame() + SceneClock::frame_on(fast)));
    }

    /// Time only ever runs forward: a clock that stepped back moves nothing.
    #[test]
    fn a_clock_that_ran_backwards_moves_nothing() {
        let mut clock = SceneClock::new(10 * frame(), false, RATE);
        let moved = clock.advance(frame(), RATE);
        assert!(moved.abs() < f64::EPSILON, "{moved} s moved");
    }
}

#[test]
fn a_mini_title_band_is_shallower_than_a_windows_and_holds_its_caption() {
    for theme in [Theme::dark(), Theme::light()] {
        let metrics = theme.metrics();
        assert!(metrics.tool_title_bar_height < metrics.title_bar_height);
        let caption = theme.fonts().spec(TextRole::Caption).size_px;
        assert!(u32::from(caption) < metrics.tool_title_bar_height);
    }
}
