//! The application's icon-bar slot (`plans/APPS.md` §10.2): the session's
//! information row and *Quit*. Closing every window leaves the application
//! resident; a click on the slot with none open opens the shared session's
//! window again, and *Quit* alone ends it.

use tairix_abi::window_ipc::{AppBar, AppBarClick, WindowEvent};
use tairix_abi::Errno;

/// What a primary click on the slot does: the session raises a window, and
/// with none open the application is asked for one.
const CLICK: AppBarClick = AppBarClick::RaiseOrOpen;

/// What an icon-bar event asks of the application.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Asked {
    /// The slot was clicked with no window open: the shared session's again.
    Open,
    /// End the application.
    Quit,
}

/// The slot declared for the application's event `endpoint`.
///
/// # Errors
///
/// The menu builder's refusal of the convention's fixed rows.
pub fn declaration(endpoint: u64) -> Result<AppBar, Errno> {
    tairix_window::info_and_quit(endpoint, CLICK)
}

/// What `event` asks, where it is the slot's.
#[must_use]
pub fn asked(event: &WindowEvent) -> Option<Asked> {
    match *event {
        WindowEvent::AppBarDefault => Some(Asked::Open),
        WindowEvent::AppBarMenu { item, .. } if tairix_window::is_quit(item) => Some(Asked::Quit),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use tairix_abi::window_ipc::{AppMenuItemId, AppMenuRowView};

    use super::*;

    #[test]
    fn the_slot_offers_information_and_quit_and_a_window_when_none_is_open() {
        let bar = declaration(7).unwrap();
        assert_eq!(bar.event_endpoint, 7);
        assert_eq!(bar.click, AppBarClick::RaiseOrOpen);
        let rows: Vec<AppMenuRowView<'_>> = bar.menu.rows().map(|(row, _)| row).collect();
        assert_eq!(rows.first(), Some(&AppMenuRowView::Info));
        assert!(matches!(
            rows.last(),
            Some(AppMenuRowView::Item(item)) if tairix_window::is_quit(item.id)
        ));
    }

    #[test]
    fn only_quit_ends_the_application_and_closing_a_window_asks_nothing() {
        assert_eq!(asked(&WindowEvent::AppBarDefault), Some(Asked::Open));
        let quit = AppMenuItemId::new(tairix_window::QUIT_ROW).unwrap();
        let chosen = |item| WindowEvent::AppBarMenu { item, revision: 0 };
        assert_eq!(asked(&chosen(quit)), Some(Asked::Quit));
        let other = AppMenuItemId::new(tairix_window::QUIT_ROW + 1).unwrap();
        assert_eq!(asked(&chosen(other)), None);
        assert_eq!(asked(&WindowEvent::CloseRequested { window_id: 3 }), None);
    }
}
