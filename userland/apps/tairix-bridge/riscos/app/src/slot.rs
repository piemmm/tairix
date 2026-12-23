//! The application's icon-bar slot (`plans/APPS.md` §10.2): the session's
//! information row, the machines running, each opening its status window, and
//! *Quit*. Closing every window leaves the application resident; a click on
//! the slot with none open opens a machine's window, and *Quit* alone ends it.

use alloc::string::String;

use tairix_abi::window_ipc::{
    AppBar, AppBarClick, AppMenu, AppMenuLabel, AppMenuMark, AppMenuReason, AppMenuRow,
    AppMenuSymbol, WindowEvent, APP_MENU_MAX_ROWS,
};
use tairix_abi::Errno;
use tairix_machines::menu::{item, submenu, Acts};

/// What a primary click on the slot does: the session raises a window, and
/// with none open the application is asked for one.
const CLICK: AppBarClick = AppBarClick::RaiseOrOpen;

/// The row whose plate lists the machines.
pub const MACHINES_LABEL: &str = "Machines";

/// The first machine's row; the rest follow in their order.
const FIRST_MACHINE: u16 = tairix_window::QUIT_ROW + 1;

/// The most machines the menu lists: a plate's rows, less the one that says
/// how many it has no room for.
const LISTED_MOST: usize = APP_MENU_MAX_ROWS - 1;
const _: () = assert!(FIRST_MACHINE as usize + LISTED_MOST < u16::MAX as usize);

/// What an icon-bar event asks of the application.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Asked {
    /// The slot was clicked with no window open: a machine's.
    Open,
    /// The status window of the machine in this place of the list declared.
    Machine(usize),
    /// End the application.
    Quit,
}

/// The slot declared for the application's event `endpoint`, listing
/// `machines` as their rows name them, as declaration `revision`.
///
/// # Errors
///
/// The menu builder's refusal.
pub fn declaration(endpoint: u64, revision: u32, machines: &[String]) -> Result<AppBar, Errno> {
    tairix_window::declaration_of(endpoint, CLICK, |menu| list(menu, machines))
        .map(|bar| AppBar { revision, ..bar })
}

fn list(menu: &mut AppMenu, machines: &[String]) -> Result<(), Errno> {
    if machines.is_empty() {
        return menu.push(AppMenuRow::Submenu {
            label: AppMenuLabel::new(MACHINES_LABEL)?,
            enabled: false,
            symbol: AppMenuSymbol::SystemMonitor,
            reason: AppMenuReason::new("No machine is running")?,
        });
    }
    let at = submenu(menu, MACHINES_LABEL, AppMenuSymbol::SystemMonitor)?;
    let plain = (AppMenuMark::None, Acts::Elsewhere);
    for (id, machine) in (FIRST_MACHINE..).zip(machines.iter().take(LISTED_MOST)) {
        menu.push_under(item(id, machine, AppMenuSymbol::SystemMonitor, plain)?, at)?;
    }
    let unlisted = machines.len().saturating_sub(LISTED_MOST);
    if unlisted > 0 {
        menu.push_under(
            AppMenuRow::Submenu {
                label: AppMenuLabel::new(&alloc::format!("{unlisted} more"))?,
                enabled: false,
                symbol: AppMenuSymbol::SystemMonitor,
                reason: AppMenuReason::new("A menu shows no more rows than these")?,
            },
            at,
        )?;
    }
    Ok(())
}

/// What `event` asks, where it is the slot's, the slot last declared as
/// `revision`: a machine chosen from an earlier declaration names a place in a
/// list since gone, and asks nothing.
#[must_use]
pub fn asked(event: &WindowEvent, revision: u32) -> Option<Asked> {
    match *event {
        WindowEvent::AppBarDefault => Some(Asked::Open),
        WindowEvent::AppBarMenu { item, .. } if tairix_window::is_quit(item) => Some(Asked::Quit),
        WindowEvent::AppBarMenu {
            item,
            revision: chosen,
        } => {
            let place = usize::from(item.get().checked_sub(FIRST_MACHINE)?);
            (chosen == revision && place < LISTED_MOST).then_some(Asked::Machine(place))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;
    use alloc::vec::Vec;

    use tairix_abi::window_ipc::{AppMenuItemId, AppMenuRowView};

    use super::*;

    fn named(count: usize) -> Vec<String> {
        (1..=count).map(|n| alloc::format!("Machine {n}")).collect()
    }

    /// The rows under *Machines*, each with whether it can be chosen.
    fn listed(bar: &AppBar) -> Vec<(String, bool)> {
        bar.menu
            .rows()
            .filter(|(_, parent)| *parent == Some(1))
            .map(|(row, _)| match row {
                AppMenuRowView::Item(item) => (item.label.to_string(), item.enabled),
                AppMenuRowView::Submenu { label, enabled, .. } => (label.to_string(), enabled),
                other => panic!("{other:?} among the machines"),
            })
            .collect()
    }

    #[test]
    fn the_slot_offers_information_the_machines_and_quit() {
        let bar = declaration(7, 3, &named(2)).unwrap();
        assert_eq!((bar.event_endpoint, bar.revision), (7, 3));
        assert_eq!(bar.click, AppBarClick::RaiseOrOpen);
        let rows: Vec<(AppMenuRowView<'_>, Option<usize>)> = bar.menu.rows().collect();
        assert_eq!(rows.first(), Some(&(AppMenuRowView::Info, None)));
        assert!(matches!(
            rows[1],
            (
                AppMenuRowView::Submenu {
                    label: MACHINES_LABEL,
                    enabled: true,
                    ..
                },
                None
            )
        ));
        assert!(matches!(
            rows.last(),
            Some((AppMenuRowView::Item(item), None)) if tairix_window::is_quit(item.id)
        ));
        assert_eq!(
            listed(&bar),
            [
                ("Machine 1".to_string(), true),
                ("Machine 2".to_string(), true)
            ]
        );
    }

    #[test]
    fn with_no_machine_running_the_list_opens_nothing_and_says_why() {
        let bar = declaration(7, 0, &[]).unwrap();
        assert!(listed(&bar).is_empty());
        assert!(bar.menu.rows().any(|(row, _)| matches!(
            row,
            AppMenuRowView::Submenu { label: MACHINES_LABEL, enabled: false, reason, .. }
                if !reason.is_empty()
        )));
    }

    #[test]
    fn a_list_past_a_plates_rows_counts_those_it_has_no_room_for() {
        let full = declaration(7, 0, &named(LISTED_MOST)).unwrap();
        assert_eq!(listed(&full).len(), LISTED_MOST);
        assert!(listed(&full).iter().all(|&(_, enabled)| enabled));
        let past = listed(&declaration(7, 0, &named(LISTED_MOST + 5)).unwrap());
        assert_eq!(past.len(), APP_MENU_MAX_ROWS);
        assert_eq!(past.last(), Some(&("5 more".to_string(), false)));
    }

    #[test]
    fn a_row_opens_its_machine_quit_ends_the_application_and_closing_a_window_asks_nothing() {
        assert_eq!(asked(&WindowEvent::AppBarDefault, 4), Some(Asked::Open));
        let chosen = |id: u16, revision| WindowEvent::AppBarMenu {
            item: AppMenuItemId::new(id).unwrap(),
            revision,
        };
        let quit = tairix_window::QUIT_ROW;
        assert_eq!(
            asked(&chosen(quit, 1), 4),
            Some(Asked::Quit),
            "whenever chosen"
        );
        assert_eq!(asked(&chosen(FIRST_MACHINE, 4), 4), Some(Asked::Machine(0)));
        assert_eq!(
            asked(&chosen(FIRST_MACHINE + 6, 4), 4),
            Some(Asked::Machine(6))
        );
        assert_eq!(
            asked(&chosen(FIRST_MACHINE, 3), 4),
            None,
            "a place in a list since gone"
        );
        let past = FIRST_MACHINE + u16::try_from(LISTED_MOST).unwrap();
        assert_eq!(asked(&chosen(past, 4), 4), None);
        assert_eq!(
            asked(&WindowEvent::CloseRequested { window_id: 3 }, 4),
            None
        );
    }
}
