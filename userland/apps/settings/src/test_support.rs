//! The scaffolding every pane's host tests drive the shell through.
//!
//! One definition of "a shell showing this pane", "what its rows say",
//! "press the band" and "the task it asked for", rather than a copy per test
//! module: six modules exercise the same seams, and six copies of the
//! pointer sequence a band press is made of would drift the moment the
//! band's anatomy moved.
//!
//! No transport and no desktop anywhere. The shell is *told* what a reading
//! answered and what a system task came to, which is exactly the seam the
//! production caller drives it through.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::hwtree::{HwDeviceClass, HwMatchKey, HwNode, HW_NODE_ROOT, HW_NODE_ROOT_ID};
use tairix_abi::sysinfo::PlatformCompatible;
use tairix_abi::window_ipc::SystemTask;
use tairix_controls::{FieldControl, FieldRow};
use tairix_font::install_test_transport;
use tairix_geometry::{to_i32, Point, Rect, Region, Scale};
use tairix_input::{InputEvent, PointerButton};
use tairix_theme::{Grounds, Theme};
use tairix_wallpaper::DesktopSettings;

use crate::registry::Board;
use crate::registry::{Pane, PaneRow, CATEGORIES};
use crate::shell::{Shell, ShellOutcome};

/// A window wide enough to seat the strip and a full content column.
pub(crate) const WIDE: Rect = Rect::new(0, 0, 900, 640);

/// The platform the hardware tree's root names with `names`.
pub(crate) fn platform(names: &[&[u8]]) -> PlatformCompatible {
    let mut root = HwNode::new(HW_NODE_ROOT_ID, HW_NODE_ROOT, HwDeviceClass::Root);
    for name in names {
        root.push_match_key(HwMatchKey::compatible(name).expect("a compatible key"))
            .expect("room for the key");
    }
    PlatformCompatible::of(&root)
}

/// A Raspberry Pi, known as the window knows one: from its platform.
pub(crate) fn raspberry_pi() -> Board {
    Board::of(&platform(&[b"raspberrypi,4-model-b"]))
}

/// The dark theme, with the solid test glyph transport installed so a
/// paint measures text without a running font service.
pub(crate) fn theme() -> Theme {
    install_test_transport();
    Theme::dark()
}

/// `theme` as both of the shell's grounds: the window drawn opaque, as the
/// tests that are not about the glass draw it.
pub(crate) fn opaque(theme: &Theme) -> Grounds<'_> {
    Grounds {
        window: theme,
        popups: theme,
    }
}

/// A damage sink to route an event into.
pub(crate) fn damage() -> Region {
    tairix_controls::damage::sink()
}

/// The fixture zone store of real zones and regions, kept for the process
/// as the delegated one is.
pub(crate) fn zones() -> &'static tairix_tz::ZoneInfo<'static> {
    let bytes: &'static [u8] =
        alloc::boxed::Box::leak(tairix_tz::testkit::store().into_boxed_slice());
    alloc::boxed::Box::leak(alloc::boxed::Box::new(
        tairix_tz::ZoneInfo::parse(bytes).expect("the fixture parses"),
    ))
}

/// A shell showing `pane`, laid out for [`WIDE`].
pub(crate) fn showing(pane: &str) -> Shell {
    let mut shell = Shell::new(DesktopSettings::default(), Board::default()).expect("a registry");
    let mut sink = damage();
    assert!(
        shell.go_to_pane(pane, WIDE, Scale::ONE, &theme(), &mut sink),
        "the registry carries the pane"
    );
    shell.lay_out(WIDE, Scale::ONE, &theme());
    shell
}

/// Every row the pane on show draws, whichever shape of body it is.
pub(crate) fn rows(shell: &Shell) -> Vec<FieldRow> {
    if let Some(facts) = shell.facts_for_test() {
        return facts.rows();
    }
    shell.form_for_test().map_or_else(Vec::new, |form| {
        form.groups()
            .iter()
            .flat_map(|group| group.rows().iter().cloned())
            .collect()
    })
}

/// Every value the pane on show states, in listing order: what a reading
/// says, what an entry holds, and what a list has chosen.
pub(crate) fn stated(shell: &Shell) -> Vec<String> {
    rows(shell).iter().map(value_of).collect()
}

/// What one row says.
pub(crate) fn value_of(row: &FieldRow) -> String {
    match row.control() {
        FieldControl::Reading(value) | FieldControl::Unmeasured(value) => value.clone(),
        FieldControl::Text(entry) => String::from(entry.text()),
        FieldControl::Secret(entry) => entry.secret().map(String::from).unwrap_or_default(),
        FieldControl::Combo(combo) => combo.selected_text().map(String::from).unwrap_or_default(),
        FieldControl::Status(pill) => String::from(pill.label()),
        _ => String::new(),
    }
}

/// Every label the pane on show states, in listing order.
pub(crate) fn labels(shell: &Shell) -> Vec<String> {
    rows(shell)
        .iter()
        .map(|row| String::from(row.label()))
        .collect()
}

/// Each plate's caption, in listing order.
pub(crate) fn captions(shell: &Shell) -> Vec<String> {
    shell.form_for_test().map_or_else(Vec::new, |form| {
        form.groups()
            .iter()
            .map(|group| String::from(group.caption()))
            .collect()
    })
}

/// Which row of which plate carries `label`.
pub(crate) fn row_at(shell: &Shell, caption: &str, label: &str) -> (usize, usize) {
    let form = shell.form_for_test().expect("a composed pane");
    for (group, plate) in form.groups().iter().enumerate() {
        if plate.caption() != caption {
            continue;
        }
        for (row, held) in plate.rows().iter().enumerate() {
            if held.label() == label {
                return (group, row);
            }
        }
    }
    panic!("no `{label}` row on the `{caption}` plate");
}

/// Press the band's command at `index` (`0` Revert, `1` Apply on a staged
/// band; `0` the one command on a reading band), where the band actually
/// drew it.
pub(crate) fn press_band(shell: &mut Shell, index: usize) -> ShellOutcome {
    let theme = theme();
    let rects = shell.action_rects(WIDE, Scale::ONE, &theme);
    let rect = rects[index];
    let at = Point::new(
        rect.left() + to_i32(rect.width / 2),
        rect.top() + to_i32(rect.height / 2),
    );
    clicked(shell, at, WIDE, &theme, &mut damage())
}

/// Move to `at`, then press and release the primary button there, handing
/// back what the release concluded.
pub(crate) fn clicked(
    shell: &mut Shell,
    at: Point,
    viewport: Rect,
    theme: &Theme,
    sink: &mut Region,
) -> ShellOutcome {
    let mut outcome = ShellOutcome::Idle;
    for event in [
        InputEvent::PointerMoved { to: at },
        InputEvent::PointerPressed {
            button: PointerButton::Primary,
        },
        InputEvent::PointerReleased {
            button: PointerButton::Primary,
        },
    ] {
        outcome = shell.on_pointer(&event, viewport, Scale::ONE, theme, sink);
    }
    outcome
}

/// [`clicked`], for a test that asks only what the click left behind.
pub(crate) fn click(shell: &mut Shell, at: Point, viewport: Rect, theme: &Theme) {
    let _ = clicked(shell, at, viewport, theme, &mut damage());
}

/// Press the band's command at `index` and hand back the system task the
/// shell asked the desktop for.
pub(crate) fn asked_task(shell: &mut Shell, index: usize) -> SystemTask {
    match press_band(shell, index) {
        ShellOutcome::Authorise(task) => *task,
        // The worker's part, done here: derive the record, hand it back.
        ShellOutcome::DerivePassword => {
            let mut job = shell.take_password_job().expect("a staged password");
            shell
                .adopt_derived(job.derive())
                .expect("the derived record is asked for")
        }
        other => panic!("the band asks the desktop for a task, not {other:?}"),
    }
}

/// The words `task` hands its program.
pub(crate) fn task_words(task: &SystemTask) -> Vec<String> {
    task.words()
        .map(|words| words.argv().iter().map(String::from).collect())
        .unwrap_or_default()
}

/// What the pane's action band is saying.
pub(crate) fn band_line(shell: &Shell) -> String {
    shell.band_line_for_test().unwrap_or_default()
}

/// The registry row for `pane`.
pub(crate) fn row_for(pane: Pane) -> &'static PaneRow {
    CATEGORIES
        .iter()
        .flat_map(|category| category.panes)
        .find(|row| row.pane == pane)
        .expect("every pane has a row")
}

/// Adopt `volumes`, a walk of the whole mount table, as the run loop does at
/// the seat these tests lay out at.
pub(crate) fn walked(
    shell: &mut crate::shell::Shell,
    volumes: alloc::vec::Vec<crate::volumes::VolumeReading>,
) -> bool {
    shell.adopt_volumes(
        volumes,
        true,
        (WIDE, tairix_geometry::Scale::ONE, &theme()),
        &mut damage(),
    )
}

/// What `form` would write, as the `(key, value)` pairs an apply carries.
pub(crate) fn writes(form: &crate::form::Form) -> Vec<(String, String)> {
    form.pending()
        .into_iter()
        .map(|change| (change.key, change.value))
        .collect()
}
