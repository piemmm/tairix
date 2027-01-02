//! What whoever watches asks for: by a key, or by a row of the icon bar's menu.

use tairix_abi::input::{KeyInput, KeyValue, NamedKeyCode, PhysicalKey};
use tairix_abi::window_ipc::{
    AppBar, AppBarClick, AppMenuItem, AppMenuItemId, AppMenuLabel, AppMenuMark, AppMenuRow,
    AppMenuSymbol,
};
use tairix_abi::Errno;
use tairix_window::QUIT_ROW;

/// The seconds an arrow skips.
pub const SKIP: f64 = 5.0;

/// One thing asked for.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Asked {
    /// The journey held, or let go on.
    Hold,
    /// So many seconds further on, or back.
    Skip(f64),
    /// The journey from its start.
    Restart,
    /// All of the screen, or the window again.
    FullScreen,
    /// The window again.
    Windowed,
    /// How fast it runs told, or not.
    Statistics,
    /// The hours' colours, or the scene's own.
    Grading,
    /// Frames drawn smaller and enlarged where that keeps them coming, or never.
    Upscaling,
    /// The end.
    Quit,
}

/// The keys that ask for something. A window's text repeats a key held down as further
/// presses of it, and what is asked for but a skip is asked once.
#[derive(Copy, Clone, Debug, Default)]
pub struct Keys {
    /// The last that went down, until it comes up.
    down: Option<PhysicalKey>,
}

impl Keys {
    /// What `input` asks for: a key as it goes down, and one that skips for as long as it is
    /// held.
    pub fn take(&mut self, input: &KeyInput) -> Option<Asked> {
        let physical = Some(input.physical());
        if !input.is_press() {
            self.down = self.down.filter(|_| self.down != physical);
            return None;
        }
        let held = core::mem::replace(&mut self.down, physical) == physical;
        let asked = input.key().and_then(by_key)?;
        (!held || matches!(asked, Asked::Skip(_))).then_some(asked)
    }

    /// All of them are up, as far as is known: whatever comes up from here is not heard of.
    pub fn let_go(&mut self) {
        self.down = None;
    }
}

/// What `key` going down asks for.
fn by_key(key: KeyValue) -> Option<Asked> {
    match key {
        KeyValue::Char(' ') => Some(Asked::Hold),
        KeyValue::Named(NamedKeyCode::Right) => Some(Asked::Skip(SKIP)),
        KeyValue::Named(NamedKeyCode::Left) => Some(Asked::Skip(-SKIP)),
        KeyValue::Named(NamedKeyCode::Home) => Some(Asked::Restart),
        KeyValue::Named(NamedKeyCode::F11) => Some(Asked::FullScreen),
        KeyValue::Named(NamedKeyCode::Escape) => Some(Asked::Windowed),
        KeyValue::Char(letter) => match letter.to_ascii_lowercase() {
            'f' => Some(Asked::FullScreen),
            's' => Some(Asked::Statistics),
            'g' => Some(Asked::Grading),
            'u' => Some(Asked::Upscaling),
            _ => None,
        },
        KeyValue::Named(_) => None,
    }
}

/// What a slot's click does: raise the window, or open one. The demo is its slot, and goes
/// on with no window until it is asked to quit.
pub const SLOT_CLICK: AppBarClick = AppBarClick::RaiseOrOpen;

/// The menu's rows, in order: what each asks for, its words and its picture.
const ROWS: [(Asked, &str, AppMenuSymbol); 5] = [
    (Asked::Hold, "Pause", AppMenuSymbol::Pause),
    (Asked::FullScreen, "Full screen", AppMenuSymbol::Display),
    (
        Asked::Statistics,
        "Statistics",
        AppMenuSymbol::SystemMonitor,
    ),
    (Asked::Grading, "Colour grading", AppMenuSymbol::Curves),
    (Asked::Upscaling, "Upscaling", AppMenuSymbol::Resize),
];

/// The id of the row at `at`, after the convention's own.
fn row_id(at: usize) -> Result<AppMenuItemId, Errno> {
    let at = u16::try_from(at).map_err(|_| Errno::OutOfRange)?;
    AppMenuItemId::new(QUIT_ROW + 1 + at)
}

/// The demo's slot on the icon bar, addressed to `endpoint`, each row ticked where what it asks
/// for is `set`.
///
/// # Errors
///
/// What the shared bounds refuse. The rows are fixed, so a refusal means those have changed:
/// the caller says so and goes on without a slot of its own.
pub fn declaration(endpoint: u64, set: impl Fn(Asked) -> bool) -> Result<AppBar, Errno> {
    let mut rows = [AppMenuRow::Separator; ROWS.len()];
    for (at, (row, (asks, words, symbol))) in rows.iter_mut().zip(ROWS).enumerate() {
        let mark = if set(asks) {
            AppMenuMark::Check
        } else {
            AppMenuMark::None
        };
        let item = AppMenuItem::new(row_id(at)?, AppMenuLabel::new(words)?, symbol);
        *row = AppMenuRow::Item(item.with_mark(mark));
    }
    tairix_window::declaration(endpoint, SLOT_CLICK, &rows)
}

/// What the row `item` asks for, or nothing for a row that was never declared.
#[must_use]
pub fn by_row(item: AppMenuItemId) -> Option<Asked> {
    if tairix_window::is_quit(item) {
        return Some(Asked::Quit);
    }
    let at = ROWS
        .iter()
        .enumerate()
        .position(|(at, _)| row_id(at) == Ok(item))?;
    ROWS.get(at).map(|row| row.0)
}

#[cfg(test)]
#[path = "asked_tests.rs"]
mod tests;
