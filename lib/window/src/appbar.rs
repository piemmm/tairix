//! The icon-bar declaration most windowed applications make.
//!
//! An application declares its presence on the desktop's icon bar through
//! [`WindowClient::set_app_bar`](crate::WindowClient::set_app_bar), and the
//! declaration is an [`AppBar`]: whether it handles the slot's primary click,
//! and the menu a secondary press opens.
//!
//! # The convention, defined here
//!
//! Every icon-bar menu on this desktop reads the same way: the session-drawn
//! **information** row first, the application's own rows next, then a rule and
//! **Quit** last. That order is a desktop-wide convention, so it is written
//! once — in [`declaration`] — rather than restated by each application. An
//! application supplies only the rows in the middle; it cannot place the two
//! ends, so it cannot get them wrong.
//!
//! Most applications have no rows of their own and want the click left to the
//! session so it raises their window: [`info_and_quit`] is that case named.
//!
//! # Components declare differently
//!
//! A bundle the desktop autostarts as a *component of itself* — rather than as
//! an application the user started — makes a different declaration: a permanent
//! slot with the component's own rows, and no *Quit* row at all, because the
//! desktop's own parts are not the user's to close. The session asks for that
//! role with [`DESKTOP_ROLE_SWITCH`] on the command line, which is why the
//! switch is named here beside the declaration it selects: the session that
//! passes it and the bundle that parses it must agree on it exactly.

use core::fmt;

use tairix_abi::window_ipc::{
    AppBar, AppBarClick, AppMenu, AppMenuItem, AppMenuItemId, AppMenuLabel, AppMenuRow,
    AppMenuSymbol,
};
use tairix_abi::Errno;

use crate::client::{WindowClient, WindowTransport};

/// The row id the convention gives its *Quit* row.
///
/// An application matches the id it is handed back against this, so the row
/// the bar draws and the command it runs are named by one definition rather
/// than by a literal in each application. An application numbering its own
/// rows derives them from this id so the two can never collide.
pub const QUIT_ROW: u16 = 1;

/// The label the convention gives its *Quit* row, named once so a consumer
/// that must find the row (a test driving the menu) reads it rather than a
/// copy.
pub const QUIT_LABEL: &str = "Quit";

/// The command-line switch with which the desktop session asks a bundle to run
/// as a **component of the desktop** rather than as an ordinary application.
///
/// A component holds a permanent icon-bar slot from bring-up, offers its own
/// rows there instead of the convention's two, and is not the user's to quit.
/// The session passes it at bring-up, and to start a component that has ended
/// again, and hands what it opens to the instance it started.
pub const DESKTOP_ROLE_SWITCH: &str = "--desktop";

/// An icon-bar declaration carrying `rows` — the application's own top-level
/// rows, in the order it wants them — between the convention's fixed ends.
///
/// The menu is always the information row, then `rows`, then a rule and
/// *Quit*. `endpoint` is the application's own event mailbox, where the
/// session delivers the chosen row; `click` is what a primary press on the
/// slot does ([`AppBarClick`]). The declaration's [`AppBar::revision`] is
/// zero: an application whose row ids change meaning from one declaration to
/// the next sets its own.
///
/// # Errors
///
/// [`Errno::OutOfRange`] when `rows` holds an [`AppMenuRow::Submenu`]: a
/// submenu's children are parented rows ([`AppMenu::push_under`]) and a flat
/// list cannot express them, so a submenu declared here could only ever draw
/// a parent that opens nothing. An application that needs one declares with
/// [`declaration_of`].
///
/// Otherwise any [`Errno`] the bounded menu builder refuses — `rows` past the
/// row cap, a label the bounds reject, a repeated id. The caller reports it
/// and runs without a bar rather than showing one it could not describe.
pub fn declaration(
    endpoint: u64,
    click: AppBarClick,
    rows: &[AppMenuRow],
) -> Result<AppBar, Errno> {
    if rows
        .iter()
        .any(|row| matches!(row, AppMenuRow::Submenu { .. }))
    {
        return Err(Errno::OutOfRange);
    }
    declaration_of(endpoint, click, |menu| {
        rows.iter().try_for_each(|&row| menu.push(row))
    })
}

/// [`declaration`] with the application's own rows pushed by `rows` between
/// the convention's ends, submenus and what they open among them.
///
/// # Errors
///
/// `rows`'s own refusal, and any the bounded menu builder makes of the
/// convention's.
pub fn declaration_of(
    endpoint: u64,
    click: AppBarClick,
    rows: impl FnOnce(&mut AppMenu) -> Result<(), Errno>,
) -> Result<AppBar, Errno> {
    let mut menu = AppMenu::EMPTY;
    menu.push(AppMenuRow::Info)?;
    rows(&mut menu)?;
    menu.push(AppMenuRow::Separator)?;
    menu.push(AppMenuRow::Item(AppMenuItem::new(
        AppMenuItemId::new(QUIT_ROW)?,
        AppMenuLabel::new(QUIT_LABEL)?,
        AppMenuSymbol::Quit,
    )))?;
    Ok(AppBar {
        event_endpoint: endpoint,
        click,
        menu,
        revision: 0,
    })
}

/// The commonest icon-bar declaration: the convention's two rows and nothing
/// else, with the slot's click doing what `click` says.
///
/// An application stays on the bar with its last window closed and ends only
/// on *Quit*, so it declares [`AppBarClick::RaiseOrOpen`] and the slot is the
/// way back to a window. [`AppBarClick::Raise`] is only for a program that
/// ends with its window, so is never clicked windowless.
///
/// # Errors
///
/// As [`declaration`]. The rows are fixed, so a refusal can only mean the
/// shared bounds changed under this declaration.
pub fn info_and_quit(endpoint: u64, click: AppBarClick) -> Result<AppBar, Errno> {
    declaration(endpoint, click, &[])
}

/// Why an application has no icon-bar presence of its own.
///
/// An answer, not a death: the application carries on in the slot the session
/// derives from its windows, so it states this and goes on. The session's own
/// refusal of a declaration it was sent arrives later, as any posted request's
/// does.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AppBarRefused {
    /// The declaration could not be built.
    Invalid(Errno),
    /// It could not be sent to the session.
    Unsent(Errno),
}

impl fmt::Display for AppBarRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(err) => write!(
                f,
                "this application's icon-bar menu is invalid ({err}); carrying on without one"
            ),
            Self::Unsent(err) => write!(
                f,
                "this application's icon-bar presence could not be asked for ({err}); \
                 carrying on without one"
            ),
        }
    }
}

/// Declare `declared` — what [`declaration`] or [`info_and_quit`] built — as
/// this application's icon-bar presence.
///
/// # Errors
///
/// [`AppBarRefused`], saying why there is none.
pub fn declare_app_bar<T: WindowTransport>(
    client: &mut WindowClient<T>,
    declared: Result<AppBar, Errno>,
) -> Result<(), AppBarRefused> {
    let bar = declared.map_err(AppBarRefused::Invalid)?;
    client.set_app_bar(&bar).map_err(AppBarRefused::Unsent)
}

/// Whether `item` is the convention's *Quit* row.
///
/// An id the declaration never carried names no command and answers `false`
/// (fail closed — a menu outcome is never guessed at).
#[must_use]
pub fn is_quit(item: AppMenuItemId) -> bool {
    item.get() == QUIT_ROW
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_abi::window_ipc::AppMenuRowView;

    /// An enabled, unmarked row, for the declarations under test.
    fn row(id: u16, label: &str) -> AppMenuRow {
        AppMenuRow::Item(AppMenuItem::new(
            AppMenuItemId::new(id).expect("non-zero"),
            AppMenuLabel::new(label).expect("within bounds"),
            AppMenuSymbol::Open,
        ))
    }

    #[test]
    fn the_convention_puts_the_information_row_first_and_quit_last() {
        let bar = info_and_quit(7, AppBarClick::RaiseOrOpen).expect("the fixed rows fit");
        assert_eq!(bar.event_endpoint, 7);
        assert_eq!(
            bar.click,
            AppBarClick::RaiseOrOpen,
            "the session raises the window it has, and asks for one when it has none"
        );
        let rows: alloc::vec::Vec<AppMenuRowView<'_>> =
            bar.menu.rows().map(|(row, _)| row).collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], AppMenuRowView::Info);
        assert_eq!(rows[1], AppMenuRowView::Separator);
        assert!(matches!(
            rows[2],
            AppMenuRowView::Item(item) if item.id.get() == QUIT_ROW && item.enabled
        ));
    }

    #[test]
    fn an_applications_own_rows_land_between_the_conventions_ends() {
        let bar = declaration(9, AppBarClick::Open, &[row(QUIT_ROW + 1, "New window")])
            .expect("the declared rows fit");
        assert_eq!(bar.click, AppBarClick::Open);
        let rows: alloc::vec::Vec<AppMenuRowView<'_>> =
            bar.menu.rows().map(|(row, _)| row).collect();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0], AppMenuRowView::Info);
        assert!(matches!(
            rows[1],
            AppMenuRowView::Item(item) if item.id.get() == QUIT_ROW + 1
        ));
        assert_eq!(rows[2], AppMenuRowView::Separator);
        assert!(matches!(
            rows[3],
            AppMenuRowView::Item(item) if item.id.get() == QUIT_ROW
        ));
    }

    #[test]
    fn a_submenu_row_is_refused_rather_than_drawn_childless() {
        let submenu = AppMenuRow::Submenu {
            label: AppMenuLabel::new("Profile").expect("within bounds"),
            enabled: true,
            symbol: AppMenuSymbol::Settings,
            reason: tairix_abi::window_ipc::AppMenuReason::EMPTY,
        };
        assert_eq!(
            declaration(9, AppBarClick::Raise, &[submenu]),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn a_submenu_and_its_rows_are_declared_between_the_ends() {
        let bar = declaration_of(9, AppBarClick::Raise, |menu| {
            let at = menu.len();
            menu.push(AppMenuRow::Submenu {
                label: AppMenuLabel::new("Machines")?,
                enabled: true,
                symbol: AppMenuSymbol::Application,
                reason: tairix_abi::window_ipc::AppMenuReason::EMPTY,
            })?;
            menu.push_under(row(QUIT_ROW + 1, "Machine 1"), at)
        })
        .expect("the declared rows fit");
        let parents: alloc::vec::Vec<Option<usize>> =
            bar.menu.rows().map(|(_, parent)| parent).collect();
        assert_eq!(parents, [None, None, Some(1), None, None]);
        assert!(matches!(
            bar.menu.rows().last(),
            Some((AppMenuRowView::Item(item), None)) if is_quit(item.id)
        ));
        assert_eq!(
            declaration_of(9, AppBarClick::Raise, |_| Err(Errno::NoSpace)),
            Err(Errno::NoSpace)
        );
    }

    #[test]
    fn only_the_quit_row_is_recognised() {
        assert!(is_quit(AppMenuItemId::new(QUIT_ROW).expect("non-zero")));
        assert!(!is_quit(
            AppMenuItemId::new(QUIT_ROW + 1).expect("non-zero")
        ));
    }
}
