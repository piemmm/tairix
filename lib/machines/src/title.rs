//! A machine window's title, held to the desktop's bound on one: shortened at
//! a character boundary where it would not fit, and the hint a window holding
//! the pointer carries; and any text an emulator shows shortened so.

use alloc::format;
use alloc::string::String;

use tairix_abi::window_ipc::WINDOW_TITLE_MAX;

/// What a machine window's title says while the machine holds the pointer.
pub const HELD_HINT: &str = " \u{2014} tap Meta to release the mouse";

/// What a debugger window's title says after its machine's name.
#[cfg(any(all(freestanding, feature = "rt"), test))]
const DEBUGGER: &str = " \u{2014} Debugger";

/// What ends a title shortened to fit.
const ELLIPSIS: &str = "\u{2026}";

/// `name` as a window's title: whole where it fits, else shortened.
#[must_use]
pub fn fitted(name: &str) -> String {
    shortened(name, WINDOW_TITLE_MAX)
}

/// The title of `name`'s window while its machine holds the pointer: the
/// name, shortened where the hint would not fit after it, and the hint.
#[must_use]
pub fn held_title(name: &str) -> String {
    suffixed(name, HELD_HINT)
}

/// The title of the debugger window of `name`'s machine: the name,
/// shortened where it would not fit, and what the window is.
#[cfg(any(all(freestanding, feature = "rt"), test))]
#[must_use]
pub(crate) fn debugger_title(name: &str) -> String {
    suffixed(name, DEBUGGER)
}

/// `name`, shortened where `suffix` would not fit after it, then `suffix`.
fn suffixed(name: &str, suffix: &str) -> String {
    let room = WINDOW_TITLE_MAX.saturating_sub(suffix.len());
    format!("{}{suffix}", shortened(name, room))
}

/// `name` in `room` bytes: whole, or cut at a character boundary and ended
/// with an ellipsis.
#[must_use]
pub fn shortened(name: &str, room: usize) -> String {
    if name.len() <= room {
        return String::from(name);
    }
    let keep = name.floor_char_boundary(room.saturating_sub(ELLIPSIS.len()));
    format!("{}{ELLIPSIS}", name.get(..keep).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use tairix_abi::window_ipc::WindowTitle;

    use super::*;

    #[test]
    fn the_held_title_names_the_machine_and_always_fits() {
        assert_eq!(held_title("Turbo XT"), format!("Turbo XT{HELD_HINT}"));
        let long = "\u{e9}".repeat(WINDOW_TITLE_MAX / 2);
        let title = held_title(&long);
        assert!(title.len() <= WINDOW_TITLE_MAX, "{} bytes", title.len());
        assert!(
            title.ends_with(HELD_HINT) && title.contains('\u{2026}'),
            "{title}"
        );
        assert!(WindowTitle::new(&title).is_ok());
    }

    #[test]
    fn a_debugger_s_title_names_its_machine_and_always_fits() {
        assert_eq!(debugger_title("Turbo XT"), "Turbo XT \u{2014} Debugger");
        for long in [
            "x".repeat(WINDOW_TITLE_MAX),
            "\u{e9}".repeat(WINDOW_TITLE_MAX / 2),
        ] {
            let title = debugger_title(&long);
            assert!(title.len() <= WINDOW_TITLE_MAX, "{} bytes", title.len());
            assert!(
                title.ends_with(DEBUGGER) && title.contains('\u{2026}'),
                "{title}"
            );
            assert!(WindowTitle::new(&title).is_ok());
        }
    }

    #[test]
    fn a_title_past_the_bound_is_cut_at_a_character_and_still_taken() {
        assert_eq!(
            fitted("Run HostFS::Transfer.$.1.Elite"),
            "Run HostFS::Transfer.$.1.Elite"
        );
        let long = "\u{e9}".repeat(WINDOW_TITLE_MAX);
        let title = fitted(&long);
        assert!(
            title.len() <= WINDOW_TITLE_MAX && title.ends_with('\u{2026}'),
            "{title}"
        );
        assert!(WindowTitle::new(&title).is_ok());
    }
}
