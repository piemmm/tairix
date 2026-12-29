//! The Wimp's menus (`plans/RISCOS-EMULATOR.md` §9.5): the menu tree a task
//! opens, each plate read from its block in the task's memory as it is
//! shown, and what the user does with it given the task as RISC OS 5.30
//! gives it. The desktop draws the tree, reaching each child through the
//! Wimp, so a plate is read where it is when it is shown, as on RISC OS.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::menu::{
    MenuAnswer, MenuPath, MenuPlateView, MenuRowMarks, MenuRowView, MenuTree, MenuView,
    MENU_DEPTH_MOST, MENU_ROWS_MOST, MENU_TEXT_MOST,
};
use tairix_riscos_kernel::desktop::wimp::reason::MENU_SELECTION;
use tairix_riscos_kernel::desktop::{coord, held};
use tairix_riscos_kernel::input::buttons::{ADJUST, SELECT};
use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::icon::{flag, Icon};
use crate::message::{self, To};
use crate::rect::Rect;
use crate::render::{icon_text, TEXT_MOST};

/// A menu block's bytes before its items, and each item's.
const HEADER: u32 = 28;
const ITEM: u32 = 24;

/// A menu item's flags.
mod item {
    pub(super) const TICKED: u32 = 1 << 0;
    pub(super) const DOTTED: u32 = 1 << 1;
    pub(super) const WRITABLE: u32 = 1 << 2;
    pub(super) const WARNS: u32 = 1 << 3;
    pub(super) const OPENS_SHADED: u32 = 1 << 4;
    pub(super) const LAST: u32 = 1 << 7;
    /// On a menu's first item: its title is indirected.
    pub(super) const TITLE_INDIRECTED: u32 = 1 << 8;
}

/// `Message_MenuWarning` and `Message_MenusDeleted`.
const MENU_WARNING: u32 = 0x400C0;
const MENUS_DELETED: u32 = 0x400C9;

/// The most levels of a menu tree `Wimp_DecodeMenu` reads through: past any
/// menu, and a bound on one naming itself as its own submenu.
const DECODE_DEPTH_MOST: usize = 64;

/// `Wimp_GetMenuState`'s R0 asking for the rows leading to a window's icon.
const STATE_OF_ICON: u32 = 1;

/// A menu item as its block holds it.
struct Item {
    flags: u32,
    /// What it opens: a menu block, a window's handle, or nothing
    /// ([`names_child`]).
    child: u32,
    icon: Icon,
}

impl Item {
    fn shaded(&self) -> bool {
        self.icon.flags & flag::SHADED != 0
    }

    /// Whether its child may be reached: it has one, and it is not shaded
    /// unless its child opens though it is.
    fn opens(&self) -> bool {
        names_child(self.child) && (!self.shaded() || self.flags & item::OPENS_SHADED != 0)
    }

    /// The bytes of text the user may give it, where it is writable: its
    /// indirected buffer's, less its terminator.
    fn room(&self) -> Option<usize> {
        if self.flags & item::WRITABLE == 0 {
            return None;
        }
        crate::caret::room_of(&self.icon)
    }
}

/// A row of a plate shown: its item, and its text when it was read.
struct Row {
    item: Item,
    text: Vec<u8>,
}

/// A plate of the tree shown.
enum Plate {
    /// A menu block's: its title, its rows, the row last reached on it, and
    /// where it stands — its top left, its width and each row's pitch, in OS
    /// units — which places a child beside the row it hangs from.
    Rows {
        block: u32,
        title: Vec<u8>,
        rows: Vec<Row>,
        reached: Option<u32>,
        at: (i32, i32),
        width: i32,
        pitch: i32,
    },
    /// A dialogue box.
    Window(u32),
}

impl Plate {
    fn row(&self, n: u32) -> Option<&Row> {
        match self {
            Self::Rows { rows, .. } => rows.get(n as usize),
            Self::Window(_) => None,
        }
    }

    const fn reached(&self) -> Option<u32> {
        match self {
            Self::Rows { reached, .. } => *reached,
            Self::Window(_) => None,
        }
    }

    /// Where the child of row `n` stands: its top left against the plate's
    /// right edge, level with the row's top, as genuine RISC OS 5.30 places
    /// a submenu it warns of.
    fn child_at(&self, n: u32) -> (i32, i32) {
        match *self {
            Self::Rows {
                at, width, pitch, ..
            } => {
                let down = pitch.saturating_mul(i32::try_from(n).unwrap_or(i32::MAX));
                (
                    held(at.0.saturating_add(width)),
                    held(at.1.saturating_sub(down)),
                )
            }
            Self::Window(_) => (0, 0),
        }
    }
}

/// The menu tree open.
struct Open {
    /// The task whose tree it is.
    owner: u32,
    /// What `Wimp_CreateMenu` named: a menu block, or a dialogue box.
    root: u32,
    /// Its top left as asked, OS units on the screen.
    at: (i32, i32),
    /// The window and icon of the `Menu` click its task answered with it.
    from: Option<(u32, u32)>,
    serial: u32,
    /// Its plates shown, the root first, each the child of the row reached
    /// on the plate before it.
    plates: Vec<Plate>,
    /// Its task has polled since it was made, so it has been shown.
    shown: bool,
    /// A choice of it given its task: it closes as its task next polls,
    /// unless made again first.
    chosen: bool,
    /// The user closed it: it closes as its task next polls, in its place
    /// among the user's answers.
    dismissed: bool,
    /// The row last warned of, whose child `Wimp_CreateSubMenu` gives.
    warned: Option<MenuPath>,
    /// A writable row's text as the user left it, for the choice of `path`
    /// still to be given.
    entered: Option<(MenuPath, Vec<u8>)>,
}

impl Open {
    /// The row `path` names, along the plates shown.
    fn row(&self, path: &MenuPath) -> Option<&Row> {
        let mut rows = path.rows().iter().copied();
        let mut row = None;
        for (plate, n) in self.plates.iter().zip(&mut rows) {
            row = Some(plate.row(n)?);
        }
        if rows.next().is_some() {
            return None;
        }
        row
    }

    /// The plates past the one `path`'s row is on let go, each plate along
    /// it marked reached there: the dialogue boxes let go, to close.
    fn reach(&mut self, path: &MenuPath, closing: &mut Vec<u32>) -> bool {
        let depth = path.depth();
        if closing
            .try_reserve(self.plates.len().saturating_sub(depth))
            .is_err()
        {
            return false;
        }
        for plate in self.plates.drain(depth.min(self.plates.len())..) {
            if let Plate::Window(handle) = plate {
                closing.push(handle);
            }
        }
        for (plate, &n) in self.plates.iter_mut().zip(path.rows()) {
            if let Plate::Rows { reached, .. } = plate {
                *reached = Some(n);
            }
        }
        true
    }
}

/// The session's menus.
pub(crate) struct Menus {
    open: Option<Open>,
    generation: u64,
    serials: u32,
}

impl Menus {
    pub(crate) const fn new() -> Self {
        Self {
            open: None,
            generation: 0,
            serials: 0,
        }
    }

    fn changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// The tree open as long as it is opening `serial`: its task.
    fn owner_of(&self, serial: u32) -> Option<u32> {
        self.open
            .as_ref()
            .filter(|open| open.serial == serial)
            .map(|open| open.owner)
    }
}

/// Whether a submenu word names anything: neither -1 nor the nought older
/// programs leave there, which RISC OS 5.30 takes for it.
const fn names_child(word: u32) -> bool {
    word != u32::MAX && word != 0
}

/// Whether a submenu word names a menu block: word-aligned, as a window's
/// handle never is.
const fn is_menu(word: u32) -> bool {
    names_child(word) && word.is_multiple_of(4)
}

/// The item whose block is at `at`.
fn item_at(os: &mut Os<'_>, at: u32) -> Result<Item, Fail> {
    let mut words = [0; 6];
    os.read_words(at, &mut words)?;
    let [flags, child, icon_flags, data @ ..] = words;
    Ok(Item {
        flags,
        child,
        icon: Icon {
            bbox: Rect::default(),
            flags: icon_flags,
            data,
        },
    })
}

/// Item `index` of the menu at `menu`: none past its last.
fn item(os: &mut Os<'_>, menu: u32, index: u32) -> Result<Option<Item>, Fail> {
    let mut at = menu.wrapping_add(HEADER);
    for _ in 0..index {
        if os.read_word(at)? & item::LAST != 0 {
            return Ok(None);
        }
        at = at.wrapping_add(ITEM);
    }
    item_at(os, at).map(Some)
}

/// The plate of the menu block at `block`, standing with its top left at
/// `at`, read where the caller's memory is: its title and its rows to the one
/// marked last, at most [`MENU_ROWS_MOST`] of them.
fn read_plate(os: &mut Os<'_>, block: u32, at: (i32, i32)) -> Result<Plate, Fail> {
    let mut rows: Vec<Row> = Vec::new();
    let mut next = block.wrapping_add(HEADER);
    loop {
        let item = item_at(os, next)?;
        let text = icon_text(os, &item.icon, MENU_TEXT_MOST)?;
        let last = item.flags & item::LAST != 0;
        if rows.try_reserve(1).is_err() {
            return Err(os.no_memory());
        }
        rows.push(Row { item, text });
        if last || rows.len() == MENU_ROWS_MOST {
            break;
        }
        next = next.wrapping_add(ITEM);
    }
    let indirected = rows
        .first()
        .is_some_and(|row| row.item.flags & item::TITLE_INDIRECTED != 0);
    let mut header = [0; 7];
    os.read_words(block, &mut header)?;
    let [data @ .., _, width, height, gap] = header;
    let title = Icon {
        bbox: Rect::default(),
        flags: flag::TEXT | if indirected { flag::INDIRECTED } else { 0 },
        data,
    };
    Ok(Plate::Rows {
        block,
        title: icon_text(os, &title, MENU_TEXT_MOST)?,
        rows,
        reached: None,
        at,
        width: width.cast_signed(),
        pitch: height.cast_signed().saturating_add(gap.cast_signed()),
    })
}

/// The plate `word` names, shown with its top left at `at`: a menu block
/// read, or a window opened as a dialogue box; none for a word naming
/// neither.
fn shown(os: &mut Os<'_>, word: u32, at: (i32, i32)) -> Result<Option<Plate>, Fail> {
    if is_menu(word) {
        return read_plate(os, word, at).map(Some);
    }
    if !crate::with(os, |wimp| wimp.windows.get(word).is_some())? {
        return Ok(None);
    }
    crate::window::open_at_front(os, word, at)?;
    Ok(Some(Plate::Window(word)))
}

/// Dialogue boxes a tree no longer shows, closed.
fn close_windows(os: &mut Os<'_>, handles: &[u32]) -> Result<(), Fail> {
    for &handle in handles {
        crate::window::close_handle(os, handle)?;
    }
    Ok(())
}

/// `Wimp_CreateMenu`: the tree whose root R1 names opened with its top left
/// at R2, R3 — a dialogue box where R1 is a window's handle — or, R1 -1,
/// the tree open closed. The caller's own tree made again keeps the plates
/// it still shows, each read again, where it stands. A tree closed by
/// either is told its task, as genuine RISC OS 5.30 tells it, once the task
/// has polled since making it.
pub(crate) fn create(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let Some(caller) = crate::caller_task(os)? else {
        return Err(crate::not_here(os));
    };
    let root = regs.r[1];
    if root == u32::MAX {
        return close(os, Told::IfShown);
    }
    let at = (coord(regs.r[2]), coord(regs.r[3]));
    let again = crate::with(os, |wimp| {
        wimp.menus
            .open
            .as_ref()
            .is_some_and(|open| (open.owner, open.root) == (caller, root))
    })?;
    if again {
        return made_again(os);
    }
    close(os, Told::IfShown)?;
    let Some(plate) = shown(os, root, at)? else {
        return Err(crate::window::bad_window(os));
    };
    let from = crate::with(os, |wimp| wimp.input.take_menu_click(caller))?;
    crate::with(os, |wimp| {
        let menus = &mut wimp.menus;
        menus.serials = menus.serials.wrapping_add(1);
        let mut plates = Vec::new();
        plates.try_reserve_exact(1).ok()?;
        plates.push(plate);
        menus.open = Some(Open {
            owner: caller,
            root,
            at,
            from,
            serial: menus.serials,
            plates,
            shown: false,
            chosen: false,
            dismissed: false,
            warned: None,
            entered: None,
        });
        menus.changed();
        Some(())
    })?
    .ok_or_else(|| os.no_memory())
}

/// The caller's own tree made again: each plate shown read again, as long
/// as the row reached on the plate before it still opens it, keeping the row
/// reached on it.
fn made_again(os: &mut Os<'_>) -> Result<(), Fail> {
    let shown = crate::with(os, |wimp| {
        let open = wimp.menus.open.as_mut()?;
        open.chosen = false;
        let mut shown = Vec::new();
        shown.try_reserve_exact(open.plates.len()).ok()?;
        shown.extend(open.plates.iter().map(|plate| match plate {
            Plate::Rows {
                block, reached, at, ..
            } => (*block, *reached, *at),
            Plate::Window(handle) => (*handle, None, (0, 0)),
        }));
        Some(shown)
    })?
    .ok_or_else(|| os.no_memory())?;
    let mut plates: Vec<Plate> = Vec::new();
    plates
        .try_reserve_exact(shown.len())
        .map_err(|_| os.no_memory())?;
    for &(word, reached, at) in &shown {
        let opened = plates.last().is_none_or(|before| {
            before
                .reached()
                .and_then(|n| before.row(n))
                .is_some_and(|row| row.item.child == word && row.item.opens())
        });
        if !opened {
            break;
        }
        plates.push(if is_menu(word) {
            let mut plate = read_plate(os, word, at)?;
            if let Plate::Rows {
                reached: now, rows, ..
            } = &mut plate
            {
                *now = reached.filter(|&n| (n as usize) < rows.len());
            }
            plate
        } else {
            Plate::Window(word)
        });
    }
    let gone = &shown[plates.len()..];
    let mut closing = Vec::new();
    closing
        .try_reserve_exact(gone.len())
        .map_err(|_| os.no_memory())?;
    closing.extend(
        gone.iter()
            .map(|&(word, _, _)| word)
            .filter(|&word| !is_menu(word)),
    );
    crate::with(os, |wimp| {
        if let Some(open) = wimp.menus.open.as_mut() {
            open.plates = plates;
        }
        wimp.menus.changed();
    })?;
    close_windows(os, &closing)
}

/// Whether a tree's closing is told its task with `Message_MenusDeleted`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Told {
    /// Told: the user closed it.
    Always,
    /// Told where its task has polled since making it: a task's own closing,
    /// or another tree opened in its place.
    IfShown,
    /// Not told: a choice its task did not answer by making it again, or
    /// its task gone.
    Never,
}

/// The tree open closed, its dialogue boxes with it, its task told as
/// `told` says.
fn close(os: &mut Os<'_>, told: Told) -> Result<(), Fail> {
    let Some(open) = crate::with(os, |wimp| {
        let open = wimp.menus.open.take()?;
        wimp.menus.changed();
        Some(open)
    })?
    else {
        return Ok(());
    };
    for plate in &open.plates {
        if let Plate::Window(handle) = *plate {
            close_windows(os, &[handle])?;
        }
    }
    let tells = match told {
        Told::Always => true,
        Told::IfShown => open.shown,
        Told::Never => false,
    };
    if !tells {
        return Ok(());
    }
    let Some(deleted) = message::made(MENUS_DELETED, &open.root.to_le_bytes(), 0) else {
        return Err(os.no_memory());
    };
    crate::with_tasks(os, |tasks| {
        tasks.post_stamped(deleted, To::Task(open.owner));
    })
}

/// `Wimp_CreateSubMenu`: R1's menu block, or dialogue box, opened with its
/// top left at R2, R3 as the child of the row last warned of, or else of
/// the row last reached; a tree of its own where none is open.
pub(crate) fn create_sub_menu(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    if crate::with(os, |wimp| wimp.menus.open.is_none())? {
        return create(os, regs);
    }
    let Some(caller) = crate::caller_task(os)? else {
        return Err(crate::not_here(os));
    };
    let (word, at) = (regs.r[1], (coord(regs.r[2]), coord(regs.r[3])));
    let under = crate::with(os, |wimp| {
        let open = wimp.menus.open.as_ref()?;
        let mut rows = [0; MENU_DEPTH_MOST];
        let mut depth = 0;
        for (slot, plate) in rows.iter_mut().zip(&open.plates) {
            let Some(n) = plate.reached() else {
                break;
            };
            *slot = n;
            depth += 1;
        }
        open.warned.or_else(|| MenuPath::of(&rows[..depth]))
    })?;
    let Some(under) = under else {
        return Ok(());
    };
    let Some(plate) = shown(os, word, at)? else {
        return Err(crate::window::bad_window(os));
    };
    hang(os, caller, &under, plate)
}

/// `plate` shown as the child of `under`'s row in task `owner`'s tree.
fn hang(os: &mut Os<'_>, owner: u32, under: &MenuPath, plate: Plate) -> Result<(), Fail> {
    let mut closing = Vec::new();
    let refused = crate::with(os, |wimp| {
        let Some(open) = wimp.menus.open.as_mut().filter(|open| open.owner == owner) else {
            return Some(plate);
        };
        // Room first, so a tree that cannot take the plate is left as it was.
        if open.row(under).is_none()
            || under.depth() >= MENU_DEPTH_MOST
            || open.plates.try_reserve(1).is_err()
            || !open.reach(under, &mut closing)
        {
            return Some(plate);
        }
        open.warned = None;
        open.plates.push(plate);
        wimp.menus.changed();
        None
    })?;
    close_windows(os, &closing)?;
    if let Some(Plate::Window(handle)) = refused {
        close_windows(os, &[handle])?;
    }
    Ok(())
}

/// `Wimp_GetMenuState`: R1's block the row reached on each plate shown, -1
/// for a plate on which none is, then -1 — with R0 1, only the plates
/// before the dialogue box R2 names — and -1 alone where no tree is open.
pub(crate) fn get_state(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (asked, block, window) = (regs.r[0], regs.r[1], regs.r[2]);
    let words = crate::with(os, |wimp| {
        let mut words = Vec::new();
        let plates = wimp
            .menus
            .open
            .as_ref()
            .map_or(&[][..], |open| &open.plates);
        let plates = if asked & STATE_OF_ICON == 0 {
            plates
        } else {
            let found = plates
                .iter()
                .position(|plate| matches!(plate, Plate::Window(handle) if *handle == window));
            found.map_or(&[][..], |at| &plates[..at])
        };
        words.try_reserve_exact(plates.len() + 1).ok()?;
        words.extend(
            plates
                .iter()
                .map(|plate| plate.reached().unwrap_or(u32::MAX)),
        );
        words.push(u32::MAX);
        Some(words)
    })?
    .ok_or_else(|| os.no_memory())?;
    os.write_words(block, &words)
}

/// What the user did with the tree: a choice and a row reached done in its
/// task's poll, where its blocks are, a dismissal at once.
pub(crate) fn answer(os: &mut Os<'_>, answer: MenuAnswer<'_>) -> Result<(), Fail> {
    match answer {
        MenuAnswer::Chosen {
            serial,
            path,
            adjust,
            text,
        } => {
            let owner = crate::with(os, |wimp| {
                let menus = &mut wimp.menus;
                let owner = menus.owner_of(serial)?;
                if let (Some(open), Some(text)) = (menus.open.as_mut(), text) {
                    let mut kept = Vec::new();
                    let cut = text.len().min(TEXT_MOST);
                    kept.try_reserve_exact(cut).ok()?;
                    kept.extend_from_slice(&text[..cut]);
                    open.entered = Some((path, kept));
                }
                Some(owner)
            })?;
            if let Some(owner) = owner {
                crate::input::queue(
                    os,
                    crate::input::Act::MenuChosen {
                        owner,
                        serial,
                        path,
                        adjust,
                    },
                )?;
            }
        }
        MenuAnswer::Reached { serial, path } => {
            let owner = crate::with(os, |wimp| wimp.menus.owner_of(serial))?;
            if let Some(owner) = owner {
                crate::input::queue(
                    os,
                    crate::input::Act::MenuReached {
                        owner,
                        serial,
                        path,
                    },
                )?;
            }
        }
        MenuAnswer::Left { serial, path } => {
            let owner = crate::with(os, |wimp| wimp.menus.owner_of(serial))?;
            if let Some(owner) = owner {
                crate::input::queue(
                    os,
                    crate::input::Act::MenuLeft {
                        owner,
                        serial,
                        path,
                    },
                )?;
            }
        }
        MenuAnswer::Dismissed { serial } => {
            // Told closing at once, so the desktop does not show again a
            // tree the user closed while it waits for its task to poll.
            let owner = crate::with(os, |wimp| {
                let owner = wimp.menus.owner_of(serial)?;
                if let Some(open) = wimp.menus.open.as_mut() {
                    open.dismissed = true;
                }
                wimp.menus.changed();
                Some(owner)
            })?;
            if let Some(owner) = owner {
                crate::input::queue(os, crate::input::Act::MenuDismissed { owner, serial })?;
            }
        }
    }
    crate::poll::reschedule(os);
    Ok(())
}

/// The choice of `path` in opening `serial`, in its task `owner`'s poll: a
/// writable row's text written to its buffer, then `Menu_Selection` given
/// it, the pointer's buttons read as the choice was made.
pub(crate) fn chosen(
    os: &mut Os<'_>,
    owner: u32,
    (serial, path): (u32, MenuPath),
    adjust: bool,
) -> Result<(), Fail> {
    let found = crate::with(os, |wimp| {
        let open = wimp
            .menus
            .open
            .as_mut()
            .filter(|open| open.serial == serial)?;
        let entered = open.entered.take_if(|(at, _)| *at == path);
        let row = open.row(&path)?;
        if row.item.shaded() {
            return None;
        }
        let written = entered.and_then(|(_, text)| {
            let room = row.item.room()?;
            Some((row.item.icon.data[0], text, room))
        });
        let mut closing = Vec::new();
        open.reach(&path, &mut closing).then_some(())?;
        open.chosen = true;
        Some((written, closing))
    })?;
    let Some((written, closing)) = found else {
        return Ok(());
    };
    close_windows(os, &closing)?;
    if let Some((buffer, mut text, room)) = written {
        text.truncate(room);
        text.try_reserve(1).map_err(|_| os.no_memory())?;
        text.push(crate::caret::TERMINATOR);
        os.write_bytes(buffer, &text)?;
    }
    crate::with(os, |wimp| {
        wimp.input.chosen_with(if adjust { ADJUST } else { SELECT });
        wimp.menus.changed();
    })?;
    let mut words: Vec<u32> = Vec::new();
    words
        .try_reserve_exact(path.depth() + 1)
        .map_err(|_| os.no_memory())?;
    words.extend_from_slice(path.rows());
    words.push(u32::MAX);
    crate::input::tell_task(os, owner, MENU_SELECTION, &words)
}

/// The user's closing of opening `serial`, in its task's poll.
pub(crate) fn dismissed(os: &mut Os<'_>, serial: u32) -> Result<(), Fail> {
    if crate::with(os, |wimp| wimp.menus.owner_of(serial).is_some())? {
        close(os, Told::Always)?;
    }
    Ok(())
}

/// The plates past the one row `path` of opening `serial` is on let go, and
/// that row reached no longer: the user left its child.
pub(crate) fn left(os: &mut Os<'_>, serial: u32, path: &MenuPath) -> Result<(), Fail> {
    let mut closing = Vec::new();
    crate::with(os, |wimp| {
        let open = wimp
            .menus
            .open
            .as_mut()
            .filter(|open| open.serial == serial)?;
        open.row(path)?;
        if open
            .warned
            .is_some_and(|warned| warned.depth() >= path.depth())
        {
            open.warned = None;
        }
        open.reach(path, &mut closing).then_some(())?;
        if let Some(Plate::Rows { reached, .. }) = open.plates.last_mut() {
            *reached = None;
        }
        wimp.menus.changed();
        Some(())
    })?;
    close_windows(os, &closing)
}

/// Row `path` of opening `serial` reached, in its task `owner`'s poll: the
/// plates past its own let go, and its child shown beside it — the task
/// warned, where its row asks that, to give the child itself.
pub(crate) fn reached(
    os: &mut Os<'_>,
    owner: u32,
    (serial, path): (u32, MenuPath),
) -> Result<(), Fail> {
    let mut closing = Vec::new();
    let child = crate::with(os, |wimp| {
        let open = wimp
            .menus
            .open
            .as_mut()
            .filter(|open| open.serial == serial)?;
        let row = open.row(&path)?;
        let (opens, warns, word) = (
            row.item.opens(),
            row.item.flags & item::WARNS != 0,
            row.item.child,
        );
        let last = *path.rows().last()?;
        let at = open.plates.get(path.depth() - 1)?.child_at(last);
        open.reach(&path, &mut closing).then_some(())?;
        wimp.menus.changed();
        if !opens || path.depth() >= MENU_DEPTH_MOST {
            return None;
        }
        if warns {
            wimp.menus.open.as_mut()?.warned = Some(path);
        }
        Some((warns, word, at))
    })?;
    close_windows(os, &closing)?;
    match child {
        None => Ok(()),
        Some((true, word, at)) => warn(os, owner, word, at, &path),
        Some((false, word, at)) => match shown(os, word, at)? {
            Some(plate) => hang(os, owner, &path, plate),
            None => Ok(()),
        },
    }
}

/// `Message_MenuWarning` to task `owner`: the child `word` its row at the
/// end of `path` asks to give, to stand with its top left at `at`.
fn warn(
    os: &mut Os<'_>,
    owner: u32,
    word: u32,
    at: (i32, i32),
    path: &MenuPath,
) -> Result<(), Fail> {
    let mut data: Vec<u8> = Vec::new();
    let words = [word, at.0.cast_unsigned(), at.1.cast_unsigned()]
        .into_iter()
        .chain(path.rows().iter().copied())
        .chain([u32::MAX]);
    data.try_reserve_exact(4 * (path.depth() + 4))
        .map_err(|_| os.no_memory())?;
    for word in words {
        data.extend_from_slice(&word.to_le_bytes());
    }
    let Some(warning) = message::made(MENU_WARNING, &data, 0) else {
        return Err(os.no_memory());
    };
    crate::with_tasks(os, |tasks| {
        tasks.post_stamped(warning, To::Task(owner));
    })
}

/// Task `owner` polling: a tree of its whose choice it was given closes,
/// untold, unless it made it again; any other of its trees is now shown.
pub(crate) fn polled(os: &mut Os<'_>, owner: u32) -> Result<(), Fail> {
    let chosen = crate::with(os, |wimp| {
        let open = wimp
            .menus
            .open
            .as_mut()
            .filter(|open| open.owner == owner)?;
        open.shown = true;
        Some(open.chosen)
    })?;
    if chosen == Some(true) {
        close(os, Told::Never)?;
    }
    Ok(())
}

/// Task `owner` closing down: its tree closed, as it goes.
pub(crate) fn task_gone(os: &mut Os<'_>, owner: u32) -> Result<(), Fail> {
    if crate::with(os, |wimp| {
        wimp.menus
            .open
            .as_ref()
            .is_some_and(|open| open.owner == owner)
    })? {
        close(os, Told::Never)?;
    }
    Ok(())
}

/// Window `handle` closed or gone: the plates from the dialogue box it was
/// let go, the tree closed where it was the root.
pub(crate) fn window_gone(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let closing = crate::with(os, |wimp| {
        let open = wimp.menus.open.as_mut()?;
        let at = open
            .plates
            .iter()
            .position(|plate| matches!(plate, Plate::Window(shown) if *shown == handle))?;
        let mut closing = Vec::new();
        for plate in open.plates.drain(at..) {
            if let Plate::Window(shown) = plate {
                if shown != handle && closing.try_reserve(1).is_ok() {
                    closing.push(shown);
                }
            }
        }
        if let Some(Plate::Rows { reached, .. }) = open.plates.last_mut() {
            *reached = None;
        }
        let emptied = open.plates.is_empty();
        if emptied {
            wimp.menus.open = None;
        }
        wimp.menus.changed();
        Some(closing)
    })?;
    close_windows(os, &closing.unwrap_or_default())
}

pub(crate) fn generation(os: &mut Os<'_>) -> u64 {
    crate::with(os, |wimp| wimp.menus.generation).unwrap_or(0)
}

/// The tree open, handed to `each`.
pub(crate) fn each(os: &mut Os<'_>, each: &mut dyn FnMut(&MenuView<'_>)) {
    let _ = crate::with(os, |wimp| {
        let open = wimp.menus.open.as_ref()?;
        let task = wimp.tasks.task(open.owner)?.context;
        let mut rows: Vec<Vec<MenuRowView<'_>>> = Vec::new();
        rows.try_reserve_exact(open.plates.len()).ok()?;
        for plate in &open.plates {
            let mut shown = Vec::new();
            if let Plate::Rows { rows: held, .. } = plate {
                shown.try_reserve_exact(held.len()).ok()?;
                shown.extend(held.iter().map(row_view));
            }
            rows.push(shown);
        }
        let mut plates = Vec::new();
        plates.try_reserve_exact(open.plates.len()).ok()?;
        plates.extend(
            open.plates
                .iter()
                .zip(&rows)
                .map(|(plate, rows)| match plate {
                    Plate::Rows { title, reached, .. } => MenuPlateView::Rows {
                        title,
                        rows,
                        reached: *reached,
                    },
                    Plate::Window(handle) => MenuPlateView::Window(*handle),
                }),
        );
        each(&MenuView {
            task,
            tree: MenuTree {
                serial: open.serial,
                at: [open.at.0, open.at.1],
                from: open.from,
                closing: open.chosen || open.dismissed,
                plates: &plates,
            },
        });
        Some(())
    });
}

fn row_view(row: &Row) -> MenuRowView<'_> {
    let flags = row.item.flags;
    MenuRowView {
        text: &row.text,
        marks: MenuRowMarks::default()
            .with(MenuRowMarks::TICKED, flags & item::TICKED != 0)
            .with(MenuRowMarks::DOTTED, flags & item::DOTTED != 0)
            .with(MenuRowMarks::SHADED, row.item.shaded())
            .with(MenuRowMarks::CHILD, row.item.opens()),
        writable: row
            .item
            .room()
            .map(|room| crate::len32(room.min(MENU_TEXT_MOST))),
    }
}

/// `Wimp_DecodeMenu`: the items R2's selections choose through menu R1
/// written at R3 as their texts, joined by full stops and ended by a
/// return, as genuine RISC OS 5.30 writes them: a selection past its menu's
/// last item ends the text there.
pub(crate) fn decode(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (mut menu, mut selection) = (regs.r[1], regs.r[2]);
    let mut text = Vec::new();
    for depth in 0..DECODE_DEPTH_MOST {
        let index = os.read_word(selection)?;
        if index.cast_signed() < 0 || (depth > 0 && !is_menu(menu)) {
            break;
        }
        let Some(item) = item(os, menu, index)? else {
            break;
        };
        let words = icon_text(os, &item.icon, TEXT_MOST)?;
        if text
            .try_reserve(words.len() + usize::from(depth > 0))
            .is_err()
        {
            return Err(os.no_memory());
        }
        if depth > 0 {
            text.push(b'.');
        }
        text.extend_from_slice(&words);
        menu = item.child;
        selection = selection.wrapping_add(4);
    }
    if text.try_reserve(1).is_err() {
        return Err(os.no_memory());
    }
    text.push(b'\r');
    os.write_bytes(regs.r[3], &text)
}
