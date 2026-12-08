//! The guest's menu as the desktop's menu chain (`plans/RISCOS-EMULATOR.md`
//! §9.5, RO41): the tree the worker tells followed once a turn — opened,
//! its root restated, the plate the Wimp shows under a row given that row as
//! its child once the chain asks for it — and what the user does with the
//! chain answered to the Wimp, by the row's place on each plate as RISC OS
//! answers its task.
//!
//! A plate is at most what one of the desktop's plates holds: the rows past
//! it wait for plates that scroll (RO35), and a guest plate cut so is said.

use alloc::vec::Vec;

use tairix_abi::window_ipc::{
    AppMenu, AppMenuEntry, AppMenuEntryText, AppMenuItem, AppMenuItemId, AppMenuLabel, AppMenuMark,
    AppMenuRow, MenuChild, MenuOutcome, MenuOwner, WindowEvent, APP_MENU_ENTRY_MAX,
    APP_MENU_LABEL_MAX, APP_MENU_MAX_ROWS, MENU_OPEN_REVISION,
};
use tairix_abi::Errno;
use tairix_fsmeta::preset::acorn::latin1_byte;
use tairix_inline::ArrayVec;
use tairix_machines::title::shortened;
use tairix_riscos_kernel::desktop::menu::{
    MenuRowMarks, MENU_DEPTH_MOST, MENU_ROWS_MOST, MENU_TEXT_MOST,
};
use tairix_riscos_kernel::desktop::wimp::handle::BAR_LEFT;
use tairix_riscos_session::protocol::{
    Context, MenuAnswered, MenuPath, MenuShown, MenuText, ShownPlate, ShownRow, ShownRows,
};
use tairix_util::fallible::copied;

use crate::tasks::shown;

/// Where the guest's tree hangs, as its task opened it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Anchoring {
    /// Its task's context.
    pub context: Context,
    /// Its top left on the guest's screen, in OS units.
    pub at: [i32; 2],
    /// The `Menu` click its task opened it from.
    pub clicked: Clicked,
}

/// The `Menu` click a tree was opened from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Clicked {
    /// On icon-bar icon `icon`.
    Bar(u32),
    /// In Wimp window `window`.
    Window(u32),
    /// None: its task opened it by itself.
    Nothing,
}

/// What the chain is followed through: the window client, and the session's
/// windows and slots it hangs from.
pub trait Desk {
    /// A chain opened at `anchoring` showing `menu`: what it belongs to and
    /// the open it is.
    ///
    /// # Errors
    ///
    /// Why it was not.
    fn open(&mut self, anchoring: Anchoring, menu: &AppMenu) -> Result<(MenuOwner, u64), Errno>;

    /// The root of `owner`'s chain `open_id` shown as `menu` from now on,
    /// answered as `revision`.
    ///
    /// # Errors
    ///
    /// Why it was not.
    fn restate(
        &mut self,
        owner: MenuOwner,
        open_id: u64,
        revision: u32,
        menu: &AppMenu,
    ) -> Result<(), Errno>;

    /// `child` given row `item` of `owner`'s chain `open_id`.
    ///
    /// # Errors
    ///
    /// Why it was not.
    fn give(
        &mut self,
        owner: MenuOwner,
        at: (u64, AppMenuItemId),
        child: &MenuChild,
    ) -> Result<(), Errno>;

    /// `owner`'s chain `open_id` ended.
    ///
    /// # Errors
    ///
    /// Why it was not.
    fn end(&mut self, owner: MenuOwner, open_id: u64) -> Result<(), Errno>;

    /// The text committed into `owner`'s chain `open_id` asked for.
    ///
    /// # Errors
    ///
    /// Why it was not.
    fn ask_text(&mut self, owner: MenuOwner, open_id: u64) -> Result<(), Errno>;

    /// The desktop's window showing Wimp window `window`, where one does.
    fn window_of(&self, window: u32) -> Option<u64>;
}

/// What of a chain the desktop refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// Its opening.
    Open,
    /// Its root restated.
    Restate,
    /// A child given a row.
    Give,
    /// Its end.
    End,
}

/// What following the tree could not do, to be said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unfollowed {
    /// The chain could not be opened, so the tree was closed.
    Unopened(Errno),
    /// A plate held more rows than one of the desktop's plates shows.
    Cut,
    /// There was no memory to keep the tree.
    NoMemory,
}

/// Item ids are `1 + plate * MENU_ROWS_MOST + row`; a writable row's field
/// numbers its place from here.
const FIELDS: u16 = 0x4000;

const _: () = assert!(MENU_DEPTH_MOST * MENU_ROWS_MOST < FIELDS as usize);
const _: () = assert!(FIELDS as usize + MENU_DEPTH_MOST * MENU_ROWS_MOST <= u16::MAX as usize);

/// The id of row `row` on plate `depth`.
fn row_id(depth: usize, row: usize) -> Option<AppMenuItemId> {
    let raw = depth
        .checked_mul(MENU_ROWS_MOST)?
        .checked_add(row)?
        .checked_add(1)?;
    AppMenuItemId::new(u16::try_from(raw).ok()?).ok()
}

/// The id of the field of writable row `row` on plate `depth`.
fn field_id(depth: usize, row: usize) -> Option<AppMenuItemId> {
    let raw = depth
        .checked_mul(MENU_ROWS_MOST)?
        .checked_add(row)?
        .checked_add(usize::from(FIELDS))?;
    AppMenuItemId::new(u16::try_from(raw).ok()?).ok()
}

/// The plate and row an item or field id names.
fn place_of(item: AppMenuItemId) -> Option<(usize, u32)> {
    let raw = usize::from(item.get());
    let place = raw
        .checked_sub(usize::from(FIELDS))
        .or_else(|| raw.checked_sub(1))?;
    let depth = place / MENU_ROWS_MOST;
    (depth < MENU_DEPTH_MOST).then_some((depth, u32::try_from(place % MENU_ROWS_MOST).ok()?))
}

/// RISC OS text as a label: shown as the desktop shows untrusted text, and
/// shortened to fit.
fn label(text: &[u8]) -> AppMenuLabel {
    AppMenuLabel::new(&shortened(&shown(text), APP_MENU_LABEL_MAX)).unwrap_or(AppMenuLabel::EMPTY)
}

/// RISC OS text as a row's label, which is never empty: a row with none
/// shows as a blank one.
fn row_label(text: &[u8]) -> AppMenuLabel {
    if text.is_empty() {
        AppMenuLabel::new(" ").unwrap_or(AppMenuLabel::EMPTY)
    } else {
        label(text)
    }
}

/// RISC OS text as a field's first text, cut to fit.
fn field_text(text: &[u8]) -> AppMenuEntryText {
    let text = shown(text);
    let cut = text
        .get(..text.floor_char_boundary(APP_MENU_ENTRY_MAX))
        .unwrap_or_default();
    AppMenuEntryText::new(cut).unwrap_or(AppMenuEntryText::EMPTY)
}

/// The text the user left in a field as the Wimp takes it: each character
/// in RISC OS's Latin-1, one it has none for a question mark, cut to the
/// most a row holds.
fn guest_text(text: &str) -> Option<MenuText> {
    let bytes: Vec<u8> = text
        .chars()
        .filter(|ch| !ch.is_control())
        .map(|ch| latin1_byte(ch).filter(|&byte| byte >= b' ').unwrap_or(b'?'))
        .take(MENU_TEXT_MOST)
        .collect();
    MenuText::of(&bytes)
}

/// Row `n` of plate `depth` as the chain shows it.
fn item(depth: usize, n: usize, row: &ShownRow<'_>) -> Option<AppMenuItem> {
    let mut item = AppMenuItem::unstated(row_id(depth, n)?, row_label(row.text)).repeatable();
    if row.marks.has(MenuRowMarks::TICKED) {
        item = item.with_mark(AppMenuMark::Check);
    }
    if row.marks.has(MenuRowMarks::SHADED) {
        item = item.disabled();
    }
    if row.writable.is_some() {
        item = item.with_entry(AppMenuEntry::new(field_id(depth, n)?, field_text(row.text)));
    } else if row.marks.has(MenuRowMarks::CHILD) && depth + 1 < MENU_DEPTH_MOST {
        item = item.giving_its_child();
    }
    Some(item)
}

/// Plate `depth`, titled `title`, as the chain shows it, and whether all of
/// it is: a rule after a row only while the rows after it still have room.
fn made(depth: usize, title: &[u8], rows: ShownRows<'_>) -> (AppMenu, bool) {
    let mut menu = AppMenu::titled(label(title));
    let count = rows.len();
    for (n, row) in rows.iter().enumerate() {
        let pushed =
            item(depth, n, &row).is_some_and(|item| menu.push(AppMenuRow::Item(item)).is_ok());
        if !pushed {
            return (menu, false);
        }
        let after = count - n - 1;
        if row.marks.has(MenuRowMarks::DOTTED)
            && after > 0
            && menu.len() + 1 + after <= APP_MENU_MAX_ROWS
        {
            let _ = menu.push(AppMenuRow::Separator);
        }
    }
    (menu, true)
}

/// What a plate the chain shows was made from: the guest's title and rows,
/// or the dialogue box lent it.
#[derive(Debug, PartialEq, Eq)]
enum Made {
    Rows {
        title: Vec<u8>,
        rows: Vec<u8>,
    },
    Window(u32),
    /// Rows there was no memory to keep, which match none.
    Unkept,
}

impl Made {
    /// What `plate` is.
    fn of(plate: ShownPlate<'_>) -> Self {
        match plate {
            ShownPlate::Rows { title, rows, .. } => match (copied(title), copied(rows.bytes())) {
                (Some(title), Some(rows)) => Self::Rows { title, rows },
                _ => Self::Unkept,
            },
            ShownPlate::Window(window) => Self::Window(window),
        }
    }

    /// Whether it was made from `plate`.
    fn is(&self, plate: ShownPlate<'_>) -> bool {
        match (self, plate) {
            (
                Self::Rows { title, rows },
                ShownPlate::Rows {
                    title: now,
                    rows: shown,
                    ..
                },
            ) => title == now && rows == shown.bytes(),
            (Self::Window(window), ShownPlate::Window(now)) => *window == now,
            _ => false,
        }
    }
}

/// A plate the chain shows: the row on the plate before it hangs from, and
/// what it was made from.
#[derive(Debug)]
struct Plate {
    from: u32,
    made: Made,
}

/// The chain up.
#[derive(Debug)]
struct Up {
    owner: MenuOwner,
    open_id: u64,
    context: Context,
    serial: u32,
    /// The revision its root was last restated as.
    revision: u32,
    /// Its plates, the root first.
    plates: ArrayVec<Plate, MENU_DEPTH_MOST>,
    /// The row whose child it asked for: its plate, and its place there.
    wanted: Option<(usize, u32)>,
    /// The plate last given a row, to be let go where the gift is refused.
    given: Option<usize>,
    /// A dialogue box under the row it asked for that no window shows yet,
    /// given once one does.
    awaiting: bool,
}

impl Up {
    /// The path to row `row` of plate `depth`, which it shows.
    fn path(&self, depth: usize, row: u32) -> Option<MenuPath> {
        let mut rows: ArrayVec<u32, MENU_DEPTH_MOST> = ArrayVec::new();
        for plate in self.plates.get(1..=depth)? {
            rows.try_push(plate.from).ok()?;
        }
        rows.try_push(row).ok()?;
        MenuPath::of(&rows)
    }
}

/// A writable row's choice waiting for the text its field was left holding.
#[derive(Clone, Copy, Debug)]
struct Entering {
    owner: MenuOwner,
    open_id: u64,
    serial: u32,
    path: MenuPath,
}

/// The guest's menu as the desktop shows it.
#[derive(Debug, Default)]
pub struct GuestMenu {
    /// The tree last told, encoded, and its task's context: empty for none.
    told: Vec<u8>,
    context: Context,
    /// Told since the chain last followed it.
    owed: bool,
    up: Option<Up>,
    /// A tree whose root is a dialogue box: its window and its opening.
    dialogue: Option<(u32, u32)>,
    entering: Option<Entering>,
    /// The opening last said to be cut, which is said once.
    said_cut: Option<u32>,
}

impl GuestMenu {
    /// `shown`, `context`'s task's tree, told: followed at the next settle.
    ///
    /// # Errors
    ///
    /// [`Unfollowed::NoMemory`] where it could not be kept, the tree told
    /// before followed still.
    pub fn told(&mut self, context: Context, shown: MenuShown<'_>) -> Result<(), Unfollowed> {
        let bytes = shown.bytes();
        let more = bytes.len().saturating_sub(self.told.len());
        if self.told.try_reserve(more).is_err() {
            return Err(Unfollowed::NoMemory);
        }
        self.told.clear();
        self.told.extend_from_slice(bytes);
        self.context = context;
        self.owed = true;
        Ok(())
    }

    /// The tree told gone.
    pub fn gone(&mut self) {
        self.told.clear();
        self.owed = true;
    }

    /// The Wimp window the chain shows as a dialogue box, which the desktop
    /// places and the session leaves where it is put.
    #[must_use]
    pub fn lent(&self) -> Option<u32> {
        self.up
            .as_ref()?
            .plates
            .iter()
            .find_map(|plate| match plate.made {
                Made::Window(window) => Some(window),
                Made::Rows { .. } | Made::Unkept => None,
            })
    }

    /// The tree told since the last settle followed, the guest `answer`ed
    /// where the chain cannot show what it shows.
    ///
    /// # Errors
    ///
    /// What could not be followed, which the session says.
    pub fn settle(
        &mut self,
        desk: &mut dyn Desk,
        answer: &mut dyn FnMut(MenuAnswered),
    ) -> Result<(), Unfollowed> {
        if !core::mem::take(&mut self.owed) {
            return Ok(());
        }
        let told = core::mem::take(&mut self.told);
        let followed = if let Ok(tree) = MenuShown::of(&told) {
            self.follow(tree, desk, answer)
        } else {
            self.end(desk);
            self.dialogue = None;
            Ok(())
        };
        self.told = told;
        self.owed = self.up.as_ref().is_some_and(|up| up.awaiting);
        followed
    }

    /// The chain ended where one is up.
    fn end(&mut self, desk: &mut dyn Desk) {
        if let Some(up) = self.up.take() {
            // One already closed ends nothing; a transport failure ends the
            // session, which the client says.
            let _ = desk.end(up.owner, up.open_id);
        }
    }

    fn follow(
        &mut self,
        tree: MenuShown<'_>,
        desk: &mut dyn Desk,
        answer: &mut dyn FnMut(MenuAnswered),
    ) -> Result<(), Unfollowed> {
        let Some(root) = tree.plates().next() else {
            return Ok(());
        };
        let reached = match root {
            ShownPlate::Window(window) => {
                self.end(desk);
                self.dialogue = Some((window, tree.serial()));
                return Ok(());
            }
            ShownPlate::Rows { reached, .. } => reached,
        };
        self.dialogue = None;
        let mut whole = true;
        let same = self
            .up
            .as_ref()
            .is_some_and(|up| (up.serial, up.context) == (tree.serial(), self.context));
        if !same {
            self.end(desk);
            // A tree chosen from closes at its task's next poll unless the
            // task makes it again; the choice already closed what showed it.
            if tree.closing() {
                return Ok(());
            }
            whole = self.open(tree, root, desk, answer)?;
            if let Some(row) = reached {
                // The chain shows the root alone, so the Wimp's plates under
                // it are let go: reaching the row again shows them.
                if let Some(path) = MenuPath::of(&[row]) {
                    answer(MenuAnswered::Left {
                        serial: tree.serial(),
                        path,
                    });
                }
            }
        } else if let Some(up) = self.up.as_mut() {
            whole &= restate(up, root, desk);
            whole &= give_children(up, tree, desk, answer);
        }
        let serial = tree.serial();
        if whole || self.said_cut == Some(serial) {
            return Ok(());
        }
        self.said_cut = Some(serial);
        Err(Unfollowed::Cut)
    }

    /// A chain opened showing `root`, `tree`'s root: whether all of it.
    fn open(
        &mut self,
        tree: MenuShown<'_>,
        root: ShownPlate<'_>,
        desk: &mut dyn Desk,
        answer: &mut dyn FnMut(MenuAnswered),
    ) -> Result<bool, Unfollowed> {
        let ShownPlate::Rows { title, rows, .. } = root else {
            return Ok(true);
        };
        let (menu, whole) = made(0, title, rows);
        let anchoring = Anchoring {
            context: self.context,
            at: tree.at(),
            clicked: match tree.from() {
                Some((BAR_LEFT, icon)) => Clicked::Bar(icon),
                Some((window, _)) => Clicked::Window(window),
                None => Clicked::Nothing,
            },
        };
        let (owner, open_id) = desk.open(anchoring, &menu).map_err(|errno| {
            answer(MenuAnswered::Dismissed {
                serial: tree.serial(),
            });
            Unfollowed::Unopened(errno)
        })?;
        let mut plates = ArrayVec::new();
        let _ = plates.try_push(Plate {
            from: 0,
            made: Made::of(root),
        });
        self.up = Some(Up {
            owner,
            open_id,
            context: self.context,
            serial: tree.serial(),
            revision: MENU_OPEN_REVISION,
            plates,
            wanted: None,
            given: None,
            awaiting: false,
        });
        Ok(whole)
    }

    /// `event`, where it is one of the chain up's: what the user did,
    /// `answer`ed; whether it was.
    pub fn event(
        &mut self,
        event: &WindowEvent,
        desk: &mut dyn Desk,
        answer: &mut dyn FnMut(MenuAnswered),
    ) -> bool {
        let (WindowEvent::MenuClosed { owner, open_id, .. }
        | WindowEvent::MenuChosen { owner, open_id, .. }
        | WindowEvent::MenuChildWanted { owner, open_id, .. }
        | WindowEvent::MenuChildLeft { owner, open_id, .. }) = *event
        else {
            return false;
        };
        let Some(up) = self
            .up
            .as_mut()
            .filter(|up| (up.owner, up.open_id) == (owner, open_id))
        else {
            return false;
        };
        let serial = up.serial;
        match *event {
            WindowEvent::MenuChildWanted { item, .. } => {
                let Some((depth, row)) = place_of(item) else {
                    return true;
                };
                if let Some(path) = up.path(depth, row) {
                    up.wanted = Some((depth, row));
                    answer(MenuAnswered::Reached { serial, path });
                }
            }
            WindowEvent::MenuChildLeft { item, .. } => {
                let Some((depth, row)) = place_of(item) else {
                    return true;
                };
                let path = up.path(depth, row);
                if up
                    .plates
                    .get(depth + 1)
                    .is_some_and(|child| child.from == row)
                {
                    up.plates.truncate(depth + 1);
                }
                if up.wanted == Some((depth, row)) {
                    up.wanted = None;
                }
                if let Some(path) = path {
                    answer(MenuAnswered::Left { serial, path });
                }
            }
            WindowEvent::MenuChosen { item, .. } => {
                if let Some(path) = place_of(item).and_then(|(depth, row)| up.path(depth, row)) {
                    answer(MenuAnswered::Chosen {
                        serial,
                        path,
                        adjust: true,
                        text: None,
                    });
                }
            }
            WindowEvent::MenuClosed { outcome, .. } => {
                let path = |item: AppMenuItemId| {
                    place_of(item).and_then(|(depth, row)| up.path(depth, row))
                };
                match outcome {
                    MenuOutcome::Chosen(item) => {
                        if let Some(path) = path(item) {
                            answer(MenuAnswered::Chosen {
                                serial,
                                path,
                                adjust: false,
                                text: None,
                            });
                        }
                    }
                    MenuOutcome::Entered(field) => {
                        if let Some(path) = path(field) {
                            self.entering = Some(Entering {
                                owner,
                                open_id,
                                serial,
                                path,
                            });
                            if desk.ask_text(owner, open_id).is_err() {
                                self.text(owner, open_id, None, answer);
                            }
                        }
                    }
                    MenuOutcome::Dismissed | MenuOutcome::Refused(_) => {
                        answer(MenuAnswered::Dismissed { serial });
                    }
                }
                self.up = None;
            }
            _ => {}
        }
        true
    }

    /// The text `owner`'s chain `open_id` had committed into a writable
    /// row's field, none where none was held: its choice `answer`ed; whether
    /// it was one waited for.
    pub fn text(
        &mut self,
        owner: MenuOwner,
        open_id: u64,
        text: Option<&str>,
        answer: &mut dyn FnMut(MenuAnswered),
    ) -> bool {
        let Some(entering) = self
            .entering
            .filter(|entering| (entering.owner, entering.open_id) == (owner, open_id))
        else {
            return false;
        };
        self.entering = None;
        answer(MenuAnswered::Chosen {
            serial: entering.serial,
            path: entering.path,
            adjust: false,
            text: text.and_then(guest_text),
        });
        true
    }

    /// The desktop refused `asked` of chain `open_id`: a chain that never
    /// opened closes the tree, a child it would not take is its row's no
    /// longer, and a root it would not restate is restated at the next
    /// change. Whether the chain was the one up.
    pub fn refused(
        &mut self,
        open_id: u64,
        asked: Refused,
        answer: &mut dyn FnMut(MenuAnswered),
    ) -> bool {
        let Some(up) = self.up.as_mut().filter(|up| up.open_id == open_id) else {
            return false;
        };
        match asked {
            Refused::Open => {
                let serial = up.serial;
                self.up = None;
                answer(MenuAnswered::Dismissed { serial });
            }
            Refused::Give => {
                if let Some(depth) = up.given.take() {
                    up.plates.truncate(depth);
                }
            }
            Refused::Restate => {
                if let Some(root) = up.plates.first_mut() {
                    root.made = Made::Unkept;
                }
            }
            Refused::End => {}
        }
        true
    }

    /// The Wimp window a tree's root shows as a dialogue box, where one
    /// does: it shows as the window it is, outside any chain.
    #[must_use]
    pub fn dialogue(&self) -> Option<u32> {
        self.dialogue.map(|(window, _)| window)
    }

    /// The user left Wimp window `window` — it lost the focus, or Escape was
    /// pressed in it: a dialogue box the tree's root is dismissed, as a click
    /// outside it or Escape dismisses it on RISC OS.
    pub fn dialogue_left(&mut self, window: u32, answer: &mut dyn FnMut(MenuAnswered)) {
        if let Some((_, serial)) = self.dialogue.filter(|&(shown, _)| shown == window) {
            self.dialogue = None;
            answer(MenuAnswered::Dismissed { serial });
        }
    }
}

/// `up`'s root shown as `root` where it changed: whether all of it is.
fn restate(up: &mut Up, root: ShownPlate<'_>, desk: &mut dyn Desk) -> bool {
    let (Some(shown), ShownPlate::Rows { title, rows, .. }) = (up.plates.first_mut(), root) else {
        return true;
    };
    if shown.made.is(root) {
        return true;
    }
    let (menu, whole) = made(0, title, rows);
    // An open's own rows answer as its revision, so a restate never does.
    up.revision = up.revision.wrapping_add(1).max(MENU_OPEN_REVISION + 1);
    if desk
        .restate(up.owner, up.open_id, up.revision, &menu)
        .is_ok()
    {
        shown.made = Made::of(root);
    }
    whole
}

/// The plate the Wimp shows under each row the chain shows a child of, or
/// asked for, given that row: again where it changed. A child the chain
/// shows that the Wimp's tree no longer has is asked of the Wimp again where
/// its row still has one, and is let go with its row's where it has none.
/// Whether every plate given was whole.
fn give_children(
    up: &mut Up,
    tree: MenuShown<'_>,
    desk: &mut dyn Desk,
    answer: &mut dyn FnMut(MenuAnswered),
) -> bool {
    let mut whole = true;
    let mut depth = 0;
    let mut above: Option<ShownPlate<'_>> = None;
    up.awaiting = false;
    for plate in tree.plates() {
        if depth > 0 {
            let Some(ShownPlate::Rows {
                reached: Some(from),
                ..
            }) = above
            else {
                break;
            };
            if !give(up, (depth, from), plate, desk, &mut whole) {
                break;
            }
        }
        above = Some(plate);
        depth += 1;
    }
    let (Some(parent), Some(lost)) = (depth.checked_sub(1), up.plates.get(depth)) else {
        return whole;
    };
    let from = lost.from;
    let still_gives = above.is_some_and(|plate| match plate {
        ShownPlate::Rows { rows, .. } => rows
            .iter()
            .nth(from as usize)
            .is_some_and(|row| row.marks.has(MenuRowMarks::CHILD)),
        ShownPlate::Window(_) => false,
    });
    match up.path(parent, from) {
        Some(path) if still_gives => answer(MenuAnswered::Reached {
            serial: up.serial,
            path,
        }),
        // Its row restated or given again without its child, which the chain
        // let go with it.
        _ => up.plates.truncate(depth),
    }
    whole
}

/// `plate`, the Wimp's at `depth` under row `from` of the plate above, given
/// the chain where it shows that row's child or asked for it, `whole` cleared
/// where some of it would not fit: whether the plates past it may be given
/// too.
fn give(
    up: &mut Up,
    (depth, from): (usize, u32),
    plate: ShownPlate<'_>,
    desk: &mut dyn Desk,
    whole: &mut bool,
) -> bool {
    let Some(item) = row_id(depth - 1, from as usize) else {
        return false;
    };
    let wanted = up.wanted == Some((depth - 1, from)) && up.plates.len() == depth;
    match up.plates.get(depth) {
        Some(shown) if shown.from == from && shown.made.is(plate) => return true,
        Some(shown) if shown.from != from => return false,
        None if !wanted => return false,
        _ => {}
    }
    let child = match plate {
        ShownPlate::Rows { title, rows, .. } => {
            let (menu, all) = made(depth, title, rows);
            *whole &= all;
            MenuChild::Rows(menu)
        }
        ShownPlate::Window(window) => {
            let Some(id) = desk.window_of(window) else {
                up.awaiting = true;
                return false;
            };
            MenuChild::Window(id)
        }
    };
    if desk.give(up.owner, (up.open_id, item), &child).is_err() {
        return false;
    }
    let given = Plate {
        from,
        made: Made::of(plate),
    };
    match up.plates.get_mut(depth) {
        Some(shown) => *shown = given,
        None => {
            if up.plates.try_push(given).is_err() {
                return false;
            }
        }
    }
    up.wanted = None;
    up.given = Some(depth);
    true
}

#[cfg(test)]
#[path = "guestmenu_tests.rs"]
mod tests;
