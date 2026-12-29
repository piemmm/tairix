//! The Wimp's windows (`plans/RISCOS-EMULATOR.md` §9.3): each a task's, made
//! from the block `Wimp_CreateWindow` is given, opened into the session's
//! stack at the place its task gives it on the virtual screen, closed and
//! deleted, and read back as genuine RISC OS 5.30 gives it. A handle is odd,
//! as RISC OS 5's are, so it is never a task's, and names its window only
//! while it lives.

use alloc::vec::Vec;

use tairix_collections::{BitVec, OrderedMap};
use tairix_riscos_kernel::desktop::wimp::{handle, BAR_HEIGHT};
use tairix_riscos_kernel::desktop::{coord, held, DesktopScreen, Furniture, OPEN_MOST};
use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::backdrop::Backdrop;
use crate::colour::GROUND;
use crate::icon::{self, Icon};
use crate::messages::{BAD_WINDOW, NESTED_IN_ITSELF, NESTED_TOO_DEEP, NO_WINDOW_ROOM};
use crate::rect::{Rect, Region};
use crate::surface::{self, Surface};

/// A window block's bytes before its icons.
pub(crate) const DEFINITION: u32 = 88;

/// Where a window definition holds each of its parts, in bytes.
pub(crate) mod at {
    pub(crate) const VISIBLE: u32 = 0;
    pub(crate) const SCROLL: u32 = 16;
    pub(crate) const BEHIND: u32 = 24;
    pub(crate) const FLAGS: u32 = 28;
    pub(crate) const COLOURS: u32 = 32;
    pub(crate) const EXTENT: u32 = 40;
    pub(crate) const TITLE_FLAGS: u32 = 56;
    pub(crate) const WORK_FLAGS: u32 = 60;
    pub(crate) const SPRITE_AREA: u32 = 64;
    pub(crate) const MIN_SIZE: u32 = 68;
    pub(crate) const TITLE: u32 = 72;
    pub(crate) const ICON_COUNT: u32 = 84;
}
/// The most icons a window holds: a bound on what one block may make the
/// session keep.
pub(crate) const ICONS_MOST: usize = 4096;

/// The icon bar's handle: odd, as a window's is, and a byte past no block
/// the RMA gives, its address the RMA heap's own header or outside it.
pub(crate) const BAR: u32 = 0x2000_0001;
/// The most windows at once: a containment bound on what tasks may make
/// the session keep.
const SLOTS_MOST: usize = 0x7FFE;
/// What a window's record in the RMA starts with, a byte below its handle,
/// as RISC OS 5.30's does: the word "Wind", then its task's number.
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"Wind");
/// The words of the record written: the rest of the block is the charge
/// for the window's definition.
const RECORD_WORDS: usize = 4;

/// `Wimp_OpenWindow`'s and `Wimp_GetWindowState`'s word in R2 naming their
/// nested forms, R3 a parent and R4 its linkage.
const NESTED: u32 = crate::task::TASK;
/// R4's bit naming new window flags at R1 + 32, and its linkage.
const NEW_FLAGS: u32 = 1;
const LINKAGE: u32 = 0x0FFF_0000;
/// The title colour of a window with no one-pixel border.
const NO_BORDER: u8 = 0xFF;
/// The work-area colour that leaves a window's background undrawn.
const NO_BACKGROUND: u8 = 0xFF;
/// How far above the icon bar a window may end and still cover the screen as
/// far as it, in OS units.
const BAR_CLEARANCE: i32 = 32;
/// What a title bar shows about its text, or beside its icons at the least,
/// in OS units.
const TITLE_MARGIN: u32 = 8;
/// What a window with no least size of its own shows at the least of a title
/// that is not text, and down where it has no vertical scroll bar.
const BARE: u32 = 4;

pub(crate) use tairix_riscos_kernel::desktop::wimp::window as flag;

/// A window.
#[derive(Debug)]
pub(crate) struct Window {
    pub(crate) handle: u32,
    /// The task it is the window of.
    pub(crate) owner: u32,
    /// Where it shows on the virtual screen.
    pub(crate) visible: Rect,
    pub(crate) scroll: (i32, i32),
    pub(crate) flags: u32,
    pub(crate) colours: [u8; 8],
    pub(crate) extent: Rect,
    pub(crate) title_flags: u32,
    pub(crate) work_flags: u32,
    pub(crate) sprite_area: u32,
    pub(crate) min_size: [u16; 2],
    pub(crate) title: [u32; 3],
    /// Its icons by number, a deleted one's place and block kept until no
    /// icon after it is left.
    pub(crate) icons: Vec<Icon>,
    /// What of its work area is to be drawn again, in work-area units.
    pub(crate) invalid: Region,
    /// What it shows held while it is open.
    pub(crate) surface: Option<Surface>,
    /// The visible area and scroll offsets its surface holds the view of.
    pub(crate) shown: Option<(Rect, (i32, i32))>,
    /// Its title's text, read where its task's memory is.
    pub(crate) title_text: Vec<u8>,
    /// How wide that is in the desktop's face, in OS units, as it was last
    /// opened, where that bounds how narrow it is made.
    title_width: u32,
    /// The rows of its surface drawn on since the desktop was last told.
    pub(crate) damaged: BitVec,
    /// What is drawn on it, all the desktop shows of it where it stands for
    /// the desktop itself.
    pub(crate) backdrop: Option<Backdrop>,
    /// The caret it last held, which the input focus coming back gives it.
    pub(crate) kept_caret: Option<crate::caret::Caret>,
    /// The window it is nested in, none for a top-level one.
    pub(crate) parent: Option<u32>,
    /// How its edges and scroll offsets follow its parent's: R4's bits 16 to
    /// 27 at its `Wimp_OpenWindow`, a pair each.
    pub(crate) linkage: u32,
    /// The windows open in it, the frontmost first.
    pub(crate) children: Vec<u32>,
    /// The desktop's number of the latest open asked of it.
    pub(crate) asked: u32,
    /// That of the latest its task has answered: polled again after being
    /// given.
    pub(crate) answered: u32,
    /// The blocks of the RMA its definition and icons are charged to, as a
    /// RISC OS Wimp keeps them there: a task holds no more of them than the
    /// RMA has room for.
    pub(crate) workspace: Workspace,
}

/// A window's charge to the RMA: its record and definition, a block that
/// never moves, a byte below its handle; and the block its icons take,
/// none while it has room for none, and how many it has room for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Workspace {
    pub(crate) record: u32,
    pub(crate) icons_at: Option<u32>,
    pub(crate) icons: usize,
}

impl Workspace {
    /// A window's charge for room for `icons` icons, claimed.
    ///
    /// # Errors
    ///
    /// The RMA's refusal.
    fn claim(os: &mut Os<'_>, icons: usize) -> Result<Self, Fail> {
        let record = os.rma_claim(DEFINITION)?;
        if icons == 0 {
            return Ok(Self {
                record,
                icons_at: None,
                icons,
            });
        }
        match os.rma_claim(crate::len32(icons) * crate::icon::BYTES) {
            Ok(block) => Ok(Self {
                record,
                icons_at: Some(block),
                icons,
            }),
            Err(fail) => {
                os.free_rma_quietly(record);
                Err(fail)
            }
        }
    }

    /// Its blocks given back.
    pub(crate) fn free(self, os: &mut Os<'_>) {
        os.free_rma_quietly(self.record);
        if let Some(block) = self.icons_at {
            os.free_rma_quietly(block);
        }
    }
}

/// A new-format window's furniture bits, which either form is kept with.
const FURNITURE_BITS: u32 = 0x7F00_0000;
/// An old-format window's furniture bits.
const OLD_FURNITURE: u32 =
    flag::TITLE_OLD | flag::VSCROLL_OLD | flag::HSCROLL_OLD | flag::NO_BACK_CLOSE_OLD;

/// The furniture an old-format window of `flags` has, as RISC OS 5.30 gives
/// it: its toggle-size icon goes with its vertical scroll bar.
const fn furniture_of_old(flags: u32) -> u32 {
    let mut furniture = 0;
    if flags & flag::TITLE_OLD != 0 {
        furniture |= flag::TITLE;
        if flags & flag::NO_BACK_CLOSE_OLD == 0 {
            furniture |= flag::BACK | flag::CLOSE;
        }
    }
    if flags & flag::VSCROLL_OLD != 0 {
        furniture |= flag::VSCROLL | flag::TOGGLE;
    }
    if flags & flag::HSCROLL_OLD != 0 {
        furniture |= flag::HSCROLL;
    }
    if flags & (flag::VSCROLL_OLD | flag::HSCROLL_OLD) != 0 {
        furniture |= flag::ADJUST;
    }
    furniture
}

/// The flags a window given `flags` keeps, as RISC OS 5.30 keeps them: its
/// furniture in the new form's bits, an old-format window's own bits for it
/// too, and none of either where it is not `bordered`.
const fn kept(flags: u32, bordered: bool) -> u32 {
    let bare = flags & !(FURNITURE_BITS | OLD_FURNITURE);
    if !bordered {
        bare
    } else if flags & flag::NEW_FORMAT != 0 {
        bare | flags & FURNITURE_BITS
    } else {
        bare | flags & OLD_FURNITURE | furniture_of_old(flags)
    }
}

/// Whether a window of `colours` has a border, and so furniture: its title
/// colour is not 255.
const fn bordered(colours: [u8; 8]) -> bool {
    colours[0] != NO_BORDER
}

impl Window {
    /// Its icon `n`, unless that is deleted.
    pub(crate) fn icon(&self, n: u32) -> Option<Icon> {
        self.icons
            .get(n as usize)
            .copied()
            .filter(|icon| !icon.deleted())
    }

    /// Which of the furniture it has.
    pub(crate) const fn furniture(&self) -> u32 {
        self.flags & FURNITURE_BITS
    }

    /// Whether it has a border.
    pub(crate) const fn bordered(&self) -> bool {
        bordered(self.colours)
    }

    /// The width of its one-pixel border, none where it has none.
    pub(crate) const fn border(&self, furniture: Furniture) -> u32 {
        if self.bordered() {
            furniture.border
        } else {
            0
        }
    }

    /// The Wimp colour its task draws in its work area with.
    pub(crate) const fn work_area_ink(&self) -> u8 {
        self.colours[2]
    }

    /// The Wimp colour its work area is drawn in; none where it is left
    /// undrawn.
    pub(crate) const fn work_area_colour(&self) -> Option<u8> {
        match self.colours[3] {
            NO_BACKGROUND => None,
            colour => Some(colour),
        }
    }

    /// The Wimp colour that shows in its work area where nothing is drawn.
    pub(crate) fn ground(&self) -> u8 {
        self.work_area_colour().unwrap_or(GROUND)
    }

    /// Whether it stands for the desktop itself on `screen`: at the back,
    /// with nothing of its own but its work area and a border, over all of
    /// the screen above the icon bar.
    fn stands_for_desktop(&self, screen: &DesktopScreen) -> bool {
        let whole = crate::canvas::whole(screen);
        let shows = self.outline(screen.furniture);
        self.flags & flag::BACKDROP != 0
            && self.furniture() == 0
            && self.children.is_empty()
            && shows.x0 <= whole.x0
            && shows.y0 <= BAR_HEIGHT + BAR_CLEARANCE
            && shows.x1 >= whole.x1
            && shows.y1 >= whole.y1
    }

    /// Where the desktop shows it, a pixel `1 << eig` OS units, and in how
    /// many pixels across and down: where what is drawn on it lies for one
    /// standing for the desktop. None where nothing shows.
    pub(crate) fn shows_at(&self, eig: u32) -> Option<(Rect, [u32; 2])> {
        let surface = self.surface?;
        let Some(backdrop) = &self.backdrop else {
            return Some((self.visible, [surface.width, surface.height]));
        };
        let picture = backdrop.picture()?;
        let units = |pixels: u32| pixels.cast_signed().saturating_mul(1 << eig);
        let left = self.visible.x0.saturating_add(units(picture.x));
        let top = self.visible.y1.saturating_sub(units(picture.y));
        let shows = Rect::new(
            left,
            top.saturating_sub(units(picture.height)),
            left.saturating_add(units(picture.width)),
            top,
        );
        Some((shows, [picture.width, picture.height]))
    }

    /// The top left corner of what the desktop shows of it, which the desktop
    /// measures places in it from.
    pub(crate) fn shown_corner(&self, eig: u32) -> (i32, i32) {
        let shows = self.shows_at(eig).map_or(self.visible, |(shows, _)| shows);
        (shows.x0, shows.y1)
    }

    /// Its work area's extent on the screen.
    pub(crate) const fn work_on_screen(&self) -> Rect {
        let (dx, dy) = self.work_to_screen();
        self.extent.moved(dx, dy)
    }

    pub(crate) const fn is_open(&self) -> bool {
        self.flags & flag::OPEN != 0
    }

    /// Its visible area in work-area units.
    pub(crate) const fn visible_work(&self) -> Rect {
        let (sx, sy) = self.scroll;
        Rect::new(
            sx,
            sy - self.visible.height(),
            sx + self.visible.width(),
            sy,
        )
    }

    /// The offset that takes a work-area point to the screen.
    pub(crate) const fn work_to_screen(&self) -> (i32, i32) {
        work_origin(self.visible, self.scroll)
    }

    /// What of its visible area lies on the screen `screen`, in work-area
    /// units: none where none does.
    pub(crate) fn on_screen_work(&self, screen: Rect) -> Option<Rect> {
        let (dx, dy) = self.work_to_screen();
        Some(self.visible.intersection(screen)?.moved(-dx, -dy))
    }

    /// Whether it is put wholly on the screen when next opened, wherever an
    /// open window may go: one opening is, as RISC OS 5.30 puts it.
    const fn brought_on(&self) -> bool {
        self.flags & flag::OPEN == 0 || self.flags & (flag::FORCE_ONCE | flag::ON_SCREEN) != 0
    }

    /// The outline its furniture gives it on a desktop of `furniture`.
    pub(crate) fn outline(&self, furniture: Furniture) -> Rect {
        self.outlined(self.visible, furniture)
    }

    /// The outline its furniture gives it there, showing at `shows`.
    pub(crate) fn outlined(&self, shows: Rect, furniture: Furniture) -> Rect {
        around(shows, self.sides(furniture))
    }

    /// What its furniture takes to the left of its visible area, below it, to
    /// its right and above it.
    fn sides(&self, furniture: Furniture) -> [i32; 4] {
        let has = self.furniture();
        let border = self.border(furniture);
        let side = |bit: u32, bar: u32| if has & bit == 0 { border } else { bar };
        [
            border,
            side(flag::HSCROLL, furniture.horizontal_bar),
            side(flag::VSCROLL, furniture.vertical_bar),
            side(flag::TITLE, furniture.title),
        ]
        .map(u32::cast_signed)
    }

    /// Whether its title's width bounds how narrow it is made: it names no
    /// least width of its own.
    fn as_wide_as_its_title(&self) -> bool {
        self.min_size[0] == 0 && self.furniture() & flag::TITLE != 0
    }

    /// The least its visible area is made, across and down, as RISC OS 5.30
    /// was probed making it: what it names, or room for its title and for its
    /// scroll bars where it names nothing that way; and room for the icons at
    /// their ends whatever it names.
    pub(crate) fn least(&self, furniture: Furniture) -> (i32, i32) {
        let has = |bit: u32| self.furniture() & bit != 0;
        let icon = |present: bool, bar: u32| {
            if present {
                bar.saturating_sub(furniture.border)
            } else {
                0
            }
        };
        // Its two arrows, and a well as long as it is wide.
        let bar = |named: u32, wide: u32| {
            if named == 0 {
                2 * icon(true, wide) + wide + furniture.border
            } else {
                0
            }
        };
        let [across, down] = self.min_size.map(u32::from);
        let (upright, level) = (has(flag::VSCROLL), has(flag::HSCROLL));
        let title = if has(flag::TITLE) {
            let icons: u32 = [
                has(flag::BACK),
                has(flag::CLOSE),
                has(flag::TOGGLE) && !upright,
            ]
            .map(|had| icon(had, furniture.title))
            .iter()
            .sum();
            let shown = match (across, self.title_flags & icon::flag::TEXT) {
                (0, 0) => BARE,
                (0, _) => self.title_width + TITLE_MARGIN,
                _ => 0,
            };
            let beside = if icons == 0 { 0 } else { TITLE_MARGIN };
            icons + shown.max(beside)
        } else {
            0
        };
        let along = if level {
            bar(across, furniture.horizontal_bar)
                + icon(has(flag::ADJUST) && !upright, furniture.vertical_bar)
        } else {
            0
        };
        let beside = if upright {
            bar(down, furniture.vertical_bar)
                + icon(has(flag::ADJUST) && !level, furniture.horizontal_bar)
                + icon(has(flag::TOGGLE) && !has(flag::TITLE), furniture.title)
        } else if down == 0 {
            BARE
        } else {
            0
        };
        (
            across.max(title).max(along).cast_signed(),
            down.max(beside).cast_signed(),
        )
    }

    /// How large it is made asked to be `asked`, across and down: no larger
    /// than its extent nor smaller than its least, in whole pixels of `unit`
    /// OS units, and, `within` a rectangle its sides are to fit in, no larger
    /// than leaves them room.
    pub(crate) fn sized(
        &self,
        asked: (i32, i32),
        (furniture, unit): (Furniture, i32),
        within: Option<([i32; 4], Rect)>,
    ) -> (i32, i32) {
        let least = self.least(furniture);
        let whole = |units: i32| units & !(unit - 1);
        let mut width = asked.0.min(self.extent.width()).max(whole(least.0));
        let mut height = asked.1.min(self.extent.height()).max(whole(least.1));
        if let Some(([left, below, right, above], bounds)) = within {
            width = width.min(bounds.width().saturating_sub(left + right));
            height = height.min(bounds.height().saturating_sub(below + above));
        }
        (width.max(0), height.max(0))
    }

    /// What it is kept within as `keep` says, by the edges given, its sides
    /// around it: none where it may leave it.
    pub(crate) fn kept(&self, keep: Keep, furniture: Furniture) -> Option<([i32; 4], Rect, Edges)> {
        if self.flags & flag::NO_BOUNDS != 0 {
            return None;
        }
        let sides = self.sides(furniture);
        Some(match keep {
            Keep::Screen(bounds, _) if self.brought_on() => (sides, bounds, Edges::ALL),
            Keep::Screen(bounds, edges) => (sides, bounds, edges),
            // Its border alone may lie past its parent's work area.
            Keep::Within(bounds) => {
                let border = self.border(furniture).cast_signed();
                (sides.map(|side| side - border), bounds, Edges::ALL)
            }
        })
    }

    /// The definition's 88 bytes, its state as it stands, its flags `flags`.
    const fn definition(&self, behind: u32, flags: u32) -> Definition {
        Definition {
            visible: self.visible,
            scroll: self.scroll,
            behind,
            flags,
            colours: self.colours,
            extent: self.extent,
            title_flags: self.title_flags,
            work_flags: self.work_flags,
            sprite_area: self.sprite_area,
            min_size: self.min_size,
            title: self.title,
            icons: crate::len32(self.icons.len()),
        }
    }
}

/// A window's definition, as `Wimp_GetWindowInfo` gives it after its handle.
pub(crate) struct Definition {
    pub(crate) visible: Rect,
    pub(crate) scroll: (i32, i32),
    pub(crate) behind: u32,
    pub(crate) flags: u32,
    pub(crate) colours: [u8; 8],
    pub(crate) extent: Rect,
    pub(crate) title_flags: u32,
    pub(crate) work_flags: u32,
    pub(crate) sprite_area: u32,
    pub(crate) min_size: [u16; 2],
    pub(crate) title: [u32; 3],
    pub(crate) icons: u32,
}

impl Definition {
    /// Its block's bytes.
    pub(crate) fn bytes(&self) -> [u8; DEFINITION as usize] {
        let mut out = [0; DEFINITION as usize];
        let mut put = |place: u32, word: u32| {
            let place = place as usize;
            out[place..place + 4].copy_from_slice(&word.to_le_bytes());
        };
        for (n, word) in (0..).zip(self.visible.words()) {
            put(at::VISIBLE + 4 * n, word);
        }
        put(at::SCROLL, self.scroll.0.cast_unsigned());
        put(at::SCROLL + 4, self.scroll.1.cast_unsigned());
        put(at::BEHIND, self.behind);
        put(at::FLAGS, self.flags);
        for (n, word) in (0..).zip(self.extent.words()) {
            put(at::EXTENT + 4 * n, word);
        }
        put(at::TITLE_FLAGS, self.title_flags);
        put(at::WORK_FLAGS, self.work_flags);
        put(at::SPRITE_AREA, self.sprite_area);
        put(
            at::MIN_SIZE,
            u32::from(self.min_size[0]) | u32::from(self.min_size[1]) << 16,
        );
        for (n, word) in (0..).zip(self.title) {
            put(at::TITLE + 4 * n, word);
        }
        put(at::ICON_COUNT, self.icons);
        let colours = at::COLOURS as usize;
        out[colours..colours + 8].copy_from_slice(&self.colours);
        out
    }
}

/// Every window, and the stack of those open, the frontmost first.
pub(crate) struct Windows {
    slots: Vec<Option<Window>>,
    /// Each window's slot, by handle.
    handles: OrderedMap<u32, usize>,
    /// No slot below this one is free, so a new window's search starts here.
    first_free: usize,
    stack: Vec<u32>,
    /// What changes as the desktop's view of the windows does.
    generation: u64,
}

impl Windows {
    pub(crate) const fn new() -> Self {
        Self {
            slots: Vec::new(),
            handles: OrderedMap::new(),
            first_free: 0,
            stack: Vec::new(),
            generation: 0,
        }
    }

    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    /// The desktop's view of the windows changed.
    pub(crate) const fn changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn all_mut(&mut self) -> impl Iterator<Item = &mut Window> {
        self.slots.iter_mut().filter_map(Option::as_mut)
    }

    fn index_of(&self, handle: u32) -> Option<usize> {
        self.handles.get(&handle).copied()
    }

    pub(crate) fn get(&self, handle: u32) -> Option<&Window> {
        self.slots.get(self.index_of(handle)?)?.as_ref()
    }

    pub(crate) fn get_mut(&mut self, handle: u32) -> Option<&mut Window> {
        let index = self.index_of(handle)?;
        self.slots.get_mut(index)?.as_mut()
    }

    /// The open windows, the frontmost first.
    pub(crate) fn stack(&self) -> &[u32] {
        &self.stack
    }

    /// Every window.
    pub(crate) fn all(&self) -> impl Iterator<Item = &Window> {
        self.slots.iter().filter_map(Option::as_ref)
    }

    /// The handles of `owner`'s windows onto `out`: false where there is no
    /// room for them.
    pub(crate) fn owned_by(&self, owner: u32, out: &mut Vec<u32>) -> bool {
        self.all()
            .filter(|window| window.owner == owner)
            .all(|window| tairix_util::fallible::push(out, window.handle))
    }

    /// `window` kept, its record the RMA block at `record`: its handle, a
    /// byte above the record as RISC OS 5.30's is; none where there is no
    /// room.
    fn add(&mut self, mut window: Window, record: u32) -> Option<u32> {
        let after = self
            .slots
            .iter()
            .skip(self.first_free)
            .position(Option::is_none);
        let index = match after {
            Some(after) => self.first_free + after,
            None if self.slots.len() < SLOTS_MOST => {
                self.slots.try_reserve(1).ok()?;
                self.slots.push(None);
                self.slots.len() - 1
            }
            None => return None,
        };
        let handle = record.checked_add(1)?;
        self.handles.try_insert(handle, index).ok()?;
        self.first_free = index + 1;
        window.handle = handle;
        self.slots[index] = Some(window);
        Some(handle)
    }

    /// The window in front of `handle` in its stack, [`handle::NONE`] for none, as
    /// `Wimp_GetWindowState` gives it so the block opens it where it is.
    pub(crate) fn in_front_of(&self, handle: u32) -> u32 {
        let stack = self.siblings_of(handle);
        match stack.iter().position(|&open| open == handle) {
            Some(0) | None => handle::NONE,
            Some(at) => stack[at - 1],
        }
    }

    /// What a window nested in `parent`, or top-level, is kept within: that
    /// parent's work area, or `screen` above its icon bar by `edges`.
    pub(crate) fn keep(
        &self,
        parent: Option<u32>,
        edges: Edges,
        screen: &DesktopScreen,
    ) -> Option<Keep> {
        Some(match parent {
            Some(parent) => Keep::Within(self.get(parent)?.work_on_screen()),
            None => Keep::Screen(crate::canvas::above_bar(screen), edges),
        })
    }

    /// The stack window `handle` is placed in: its parent's nested windows,
    /// or the top-level stack.
    pub(crate) fn siblings_of(&self, handle: u32) -> &[u32] {
        match self.get(handle).and_then(|window| window.parent) {
            Some(parent) => self.get(parent).map_or(&[], |parent| &parent.children),
            None => &self.stack,
        }
    }

    /// The stack windows nested in `parent` are placed in, the top-level
    /// stack for none.
    fn stack_mut(&mut self, parent: Option<u32>) -> Option<&mut Vec<u32>> {
        match parent {
            Some(parent) => self.get_mut(parent).map(|window| &mut window.children),
            None => Some(&mut self.stack),
        }
    }

    /// `handle` placed in its stack as `behind` asks, as RISC OS 5.30 was
    /// probed placing it, room for it there already kept: behind itself, it
    /// stays where it is; behind every window, in front of the first of those
    /// at the back; behind none there is, frontmost.
    fn restack(&mut self, handle: u32, behind: u32) {
        let stack = self.siblings_of(handle);
        let at = stack.iter().position(|&open| open == handle);
        if behind == handle && at.is_some() {
            return;
        }
        let at_back = |other: u32| {
            self.get(other)
                .is_some_and(|window| window.flags & flag::BACKDROP != 0)
        };
        let mut others = stack.iter().copied().filter(|&open| open != handle);
        let place = match behind {
            handle::NONE => 0,
            handle::BENEATH => others.count(),
            handle::BACKMOST => others.take_while(|&open| !at_back(open)).count(),
            other => others.position(|open| open == other).map_or(0, |at| at + 1),
        };
        let parent = self.get(handle).and_then(|window| window.parent);
        let Some(stack) = self.stack_mut(parent) else {
            return;
        };
        if let Some(at) = at {
            stack.remove(at);
        }
        stack.insert(place, handle);
        // One with a window nested in it no longer stands for the desktop,
        // whether or not what follows finds the memory to show it.
        if let Some(parent) = parent.and_then(|parent| self.get_mut(parent)) {
            parent.backdrop = None;
        }
    }

    /// `handle` taken out of its stack.
    fn detach(&mut self, handle: u32) {
        let parent = self.get(handle).and_then(|window| window.parent);
        if let Some(stack) = self.stack_mut(parent) {
            stack.retain(|&open| open != handle);
        }
    }

    /// The top-level window that window `handle` is nested in, itself for
    /// one at the top: none where a window above it is gone.
    pub(crate) fn top_of(&self, handle: u32) -> Option<u32> {
        let mut at = handle;
        for _ in 0..=SLOTS_MOST {
            match self.get(at)?.parent {
                None => return Some(at),
                Some(parent) => at = parent,
            }
        }
        None
    }

    /// Whether window `handle` shows: open, and nested only in windows that
    /// are.
    pub(crate) fn shows(&self, handle: u32) -> bool {
        let mut at = handle;
        for _ in 0..=SLOTS_MOST {
            let Some(window) = self.get(at).filter(|window| window.is_open()) else {
                return false;
            };
            match window.parent {
                None => return true,
                Some(parent) => at = parent,
            }
        }
        false
    }

    /// Whether `within` is window `handle` or a window nested in it.
    /// How deep `handle` and the windows open in it would stand nested in
    /// `parent`: the windows from the top of `parent`'s tree down through
    /// the deepest of `handle`'s.
    fn depth_in(&self, handle: u32, parent: u32) -> usize {
        let mut above = 0;
        let mut at = Some(parent);
        while let Some(window) = at.filter(|_| above <= crate::nest::NESTING_MOST) {
            above += 1;
            at = self.get(window).and_then(|window| window.parent);
        }
        above + self.height(handle, 0)
    }

    /// The windows from `handle` down through the deepest open in it, no
    /// further than past the most the Wimp nests below `from` levels.
    fn height(&self, handle: u32, from: usize) -> usize {
        if from > crate::nest::NESTING_MOST {
            return 1;
        }
        let below = self.get(handle).map_or(0, |window| {
            window
                .children
                .iter()
                .map(|&child| self.height(child, from + 1))
                .max()
                .unwrap_or(0)
        });
        1 + below
    }

    fn holds(&self, handle: u32, within: u32) -> bool {
        let mut at = Some(within);
        for _ in 0..=SLOTS_MOST {
            match at {
                Some(window) if window == handle => return true,
                Some(window) => at = self.get(window).and_then(|window| window.parent),
                None => return false,
            }
        }
        false
    }

    /// The state flags of open windows brought up to date: fully visible
    /// for one no window in front of it on the virtual screen overlaps, and,
    /// nested, none in its tree either, its parent's visible area holding it.
    fn restate(&mut self, furniture: Furniture) {
        let mut covered: Vec<Rect> = Vec::new();
        for at in 0..self.stack.len() {
            let handle = self.stack[at];
            let Some(window) = self.get(handle) else {
                continue;
            };
            let hidden_by = |outline: Rect| {
                covered
                    .iter()
                    .any(|over| over.intersection(outline).is_some())
            };
            let outline = window.outline(furniture);
            let mut states = Vec::new();
            if window.children.is_empty() {
                let _ = tairix_util::fallible::push(&mut states, (handle, !hidden_by(outline)));
            } else if let Some(tree) = crate::nest::tree(self, handle, furniture) {
                for shown in tree {
                    let fully = shown.fully_visible
                        && self
                            .get(shown.handle)
                            .is_some_and(|window| !hidden_by(window.outline(furniture)));
                    if !tairix_util::fallible::push(&mut states, (shown.handle, fully)) {
                        break;
                    }
                }
            }
            for (window, fully) in states {
                if let Some(window) = self.get_mut(window) {
                    window.flags = if fully {
                        window.flags | flag::FULLY_VISIBLE
                    } else {
                        window.flags & !flag::FULLY_VISIBLE
                    };
                }
            }
            if covered.try_reserve(1).is_ok() {
                covered.push(outline);
            }
        }
    }

    /// Window `handle`'s flags as a task reads them: with the input focus
    /// where `caret` is in it or a window nested in it, as genuine RISC OS
    /// 5.30 sets it, whether or not the caret is drawn.
    pub(crate) fn flags_of(&self, handle: u32, caret: Option<crate::caret::Caret>) -> u32 {
        let Some(window) = self.get(handle) else {
            return 0;
        };
        if caret.is_some_and(|caret| self.holds(handle, caret.window)) {
            window.flags | flag::FOCUS
        } else {
            window.flags
        }
    }

    /// Window `handle` and the windows open in it onto `order`, the
    /// frontmost first and each after those nested in it: none where there
    /// is no room.
    pub(crate) fn tree_order(&self, handle: u32, order: &mut Vec<u32>) -> Option<()> {
        for &child in &self.get(handle)?.children {
            self.tree_order(child, order)?;
        }
        tairix_util::fallible::push(order, handle).then_some(())
    }

    /// How many windows are open.
    fn open_count(&self) -> usize {
        self.all().filter(|window| window.is_open()).count()
    }
}

/// The window the block at `at` names in its first word.
fn handle_at(os: &mut Os<'_>, at: u32) -> Result<u32, Fail> {
    os.read_word(at)
}

/// Whether a window's `handle` names the icon bar: its own, or -2, as RISC
/// OS 5.30 reads -2 in a window's place; -1 names none.
pub(crate) const fn names_bar(handle: u32) -> bool {
    handle == BAR || handle == crate::icon::BAR_LEFT
}

/// The refusal of a handle that names no window.
pub(crate) fn bad_window(os: &mut Os<'_>) -> Fail {
    os.own_error(crate::own, BAD_WINDOW, &[])
}

/// The window `handle` names, `work` done with it.
pub(crate) fn with_window<T>(
    os: &mut Os<'_>,
    handle: u32,
    work: impl FnOnce(&mut Window) -> T,
) -> Result<T, Fail> {
    match crate::with(os, |wimp| wimp.windows.get_mut(handle).map(work))? {
        Some(done) => Ok(done),
        None => Err(bad_window(os)),
    }
}

/// `Wimp_CreateWindow`: the window R1's block defines, its icons with it, the
/// caller's task's: R0 its handle.
pub(crate) fn create(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let Some(owner) = crate::caller_task(os)? else {
        return Err(crate::not_here(os));
    };
    let at = regs.r[1];
    let mut header = [0; DEFINITION as usize];
    os.read_bytes(at, &mut header)?;
    let count = header_word(&header, at::ICON_COUNT) as usize;
    if count > ICONS_MOST {
        return Err(os.buffer_overflow());
    }
    let mut icons = Vec::new();
    icons.try_reserve_exact(count).map_err(|_| os.no_memory())?;
    for n in 0..count {
        let block = at + DEFINITION + crate::len32(n) * icon::BYTES;
        icons.push(icon::read(os, block)?);
    }
    let workspace = Workspace::claim(os, count)?;
    let made = made_window(os, &header, owner, icons, workspace);
    if made.is_err() {
        workspace.free(os);
    }
    regs.r[0] = made?;
    Ok(())
}

/// The word of a window definition `header` at byte `offset`.
fn header_word(header: &[u8; DEFINITION as usize], offset: u32) -> u32 {
    let offset = offset as usize;
    u32::from_le_bytes([
        header[offset],
        header[offset + 1],
        header[offset + 2],
        header[offset + 3],
    ])
}

/// The window `header` defines, holding `icons` and charged `workspace`,
/// kept for `owner`: its handle.
fn made_window(
    os: &mut Os<'_>,
    header: &[u8; DEFINITION as usize],
    owner: u32,
    icons: Vec<Icon>,
    workspace: Workspace,
) -> Result<u32, Fail> {
    let word = |offset: u32| header_word(header, offset);
    let words = |from: u32| [0, 4, 8, 12].map(|n| word(from + n));
    let min = word(at::MIN_SIZE);
    let mut colours = [0; 8];
    let colours_at = at::COLOURS as usize;
    colours.copy_from_slice(&header[colours_at..colours_at + 8]);
    let title = [word(at::TITLE), word(at::TITLE + 4), word(at::TITLE + 8)];
    let title_text = crate::shown::title_text(
        os,
        word(at::TITLE_FLAGS),
        title,
        crate::shown::Reading::Aborting,
    )?
    .unwrap_or_default();
    let window = Window {
        handle: 0,
        owner,
        visible: Rect::from_words(words(at::VISIBLE)),
        scroll: (coord(word(at::SCROLL)), coord(word(at::SCROLL + 4))),
        flags: kept(word(at::FLAGS) & !flag::STATE, bordered(colours)) | flag::FORCE_ONCE,
        colours,
        extent: Rect::from_words(words(at::EXTENT)),
        title_flags: word(at::TITLE_FLAGS),
        work_flags: word(at::WORK_FLAGS),
        sprite_area: word(at::SPRITE_AREA),
        min_size: [(min & 0xFFFF) as u16, (min >> 16) as u16],
        title,
        icons,
        invalid: Region::new(),
        surface: None,
        backdrop: None,
        shown: None,
        title_text,
        title_width: 0,
        damaged: BitVec::new(),
        kept_caret: None,
        parent: None,
        linkage: 0,
        children: Vec::new(),
        asked: 0,
        answered: 0,
        workspace,
    };
    let record = window.workspace.record;
    let mut words = [0; RECORD_WORDS];
    words[..2].copy_from_slice(&[RECORD_MAGIC, owner & 0xFFFF]);
    os.write_words(record, &words)?;
    let made = crate::with(os, |wimp| {
        let windows = &mut wimp.windows;
        if windows.stack.try_reserve(1).is_err() {
            return None;
        }
        windows.add(window, record)
    })?;
    made.ok_or_else(|| os.no_memory())
}

/// `Wimp_OpenWindow`: R1's block, a window, its visible area, scroll offsets
/// and the window to open it behind: the window opened there, kept to its
/// extent and, unless it may leave them, the screen or, nested, its parent's
/// work area; the block then telling where it opened. With R2 "TASK", R3
/// names the window to open it in, -1 for none, and R4 its linkage, bit 0
/// set for new flags at R1 + 32; without, it stays where it was nested.
pub(crate) fn open(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let at = regs.r[1];
    let mut block = [0; 8];
    os.read_words(at, &mut block)?;
    let [handle, x0, y0, x1, y1, sx, sy, behind] = block;
    let nested_form = regs.r[2] == NESTED;
    let flags = if nested_form && regs.r[4] & NEW_FLAGS != 0 {
        Some(os.read_word(at + 32)?)
    } else {
        None
    };
    let (asked_parent, asked_linkage) = (regs.r[3], regs.r[4] & LINKAGE);
    let checked = crate::with(os, |wimp| {
        let windows = &wimp.windows;
        let window = windows.get(handle)?;
        let (parent, linkage) = if nested_form {
            (
                (asked_parent != handle::NONE).then_some(asked_parent),
                asked_linkage,
            )
        } else {
            (window.parent, window.linkage)
        };
        let refusal = match parent {
            Some(parent) if windows.get(parent).is_none() => Some(BAD_WINDOW),
            Some(parent) if windows.holds(handle, parent) => Some(NESTED_IN_ITSELF),
            Some(parent) if windows.depth_in(handle, parent) > crate::nest::NESTING_MOST => {
                Some(NESTED_TOO_DEEP)
            }
            _ if !window.is_open() && windows.open_count() >= OPEN_MOST => Some(NO_WINDOW_ROOM),
            _ => None,
        };
        Some((parent, linkage, refusal))
    })?;
    let Some((parent, linkage, refusal)) = checked else {
        return Err(bad_window(os));
    };
    if let Some(refusal) = refusal {
        return Err(os.own_error(crate::own, refusal, &[]));
    }
    let placing = Placing {
        asked: Rect::from_words([x0, y0, x1, y1]),
        scroll: (coord(sx), coord(sy)),
        behind,
        parent,
        linkage,
        flags,
        edges: crate::configure::screen_edges(os)?,
    };
    measure_title(os, handle)?;
    retree(os, handle, parent, |windows, screen| {
        reopen(windows, handle, placing, screen)
    })?;
    let opened = with_window(os, handle, |window| {
        let [x0, y0, x1, y1] = window.visible.words();
        [
            x0,
            y0,
            x1,
            y1,
            window.scroll.0.cast_unsigned(),
            window.scroll.1.cast_unsigned(),
        ]
    })?;
    os.write_words(at + 4, &opened)
}

/// Window `handle`'s title measured, where it bounds how narrow it is made.
fn measure_title(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let title = with_window(os, handle, |window| {
        window
            .as_wide_as_its_title()
            .then(|| tairix_util::fallible::copied(&window.title_text))
    })?;
    let Some(text) = title else {
        return Ok(());
    };
    let text = text.ok_or_else(|| os.no_memory())?;
    let width = crate::render::desktop_text_width(os, &text)?;
    with_window(os, handle, |window| window.title_width = width)
}

/// What `Wimp_OpenWindow` asks of a window.
#[derive(Clone, Copy)]
struct Placing {
    asked: Rect,
    scroll: (i32, i32),
    behind: u32,
    parent: Option<u32>,
    linkage: u32,
    flags: Option<u32>,
    /// The screen's edges it is kept within once open.
    edges: Edges,
}

/// `change` made to the windows, with window `handle`'s tree, and `also`'s
/// where it names one, compared before and after it.
///
/// What each window of the trees newly shows is left to be drawn, the state
/// flags are brought up to date, and each window is given the surface it
/// now needs — `handle`'s telling the copy filter what it copied — before the
/// trees' nested windows are copied into their top-level windows' surfaces.
fn retree<T>(
    os: &mut Os<'_>,
    handle: u32,
    also: Option<u32>,
    change: impl FnOnce(&mut Windows, DesktopScreen) -> Option<T>,
) -> Result<T, Fail> {
    let screen = os.desktop_screen();
    let furniture = screen.furniture;
    let done = crate::with(os, |wimp| {
        let windows = &mut wimp.windows;
        let mut tops: Vec<u32> = Vec::new();
        let named = [
            windows
                .shows(handle)
                .then(|| windows.top_of(handle))
                .flatten(),
            also.and_then(|also| windows.top_of(also)),
        ];
        for top in named.into_iter().flatten() {
            if !tops.contains(&top) && !tairix_util::fallible::push(&mut tops, top) {
                return Err(Retree::NoRoom);
            }
        }
        let before = shown_trees(windows, &tops, furniture).ok_or(Retree::NoRoom)?;
        let changed = change(windows, screen).ok_or(Retree::Refused)?;
        if let Some(top) = windows
            .shows(handle)
            .then(|| windows.top_of(handle))
            .flatten()
        {
            if !tops.contains(&top) && !tairix_util::fallible::push(&mut tops, top) {
                return Err(Retree::NoRoom);
            }
        }
        let after = shown_trees(windows, &tops, furniture).ok_or(Retree::NoRoom)?;
        if !crate::nest::expose(windows, &before, &after) {
            for shown in &after {
                if let Some(window) = windows.get_mut(shown.handle) {
                    let (all, extent) = (window.visible_work(), window.extent);
                    window.invalid.add(all, extent);
                }
            }
        }
        windows.restate(furniture);
        windows.changed();
        let mut touched = Vec::new();
        touched
            .try_reserve_exact(before.len() + after.len() + 1)
            .map_err(|_| Retree::NoRoom)?;
        touched.extend(
            before
                .iter()
                .chain(&after)
                .map(|shown| shown.handle)
                .filter(|&shown| shown != handle),
        );
        touched.sort_unstable();
        touched.dedup();
        // The window asked about first, the copy filter told of its change.
        touched.insert(0, handle);
        Ok((changed, touched, tops))
    })?;
    let (changed, touched, tops) = match done {
        Ok(done) => done,
        Err(Retree::NoRoom) => return Err(os.no_memory()),
        Err(Retree::Refused) => return Err(bad_window(os)),
    };
    for window in touched {
        if crate::with(os, |wimp| wimp.windows.get(window).is_some())? {
            sync(os, window, window == handle)?;
        }
    }
    for top in tops {
        crate::nest::composite(os, top)?;
    }
    Ok(changed)
}

/// Why a change to the windows was not made.
enum Retree {
    NoRoom,
    Refused,
}

/// The trees of `tops` that show, each as [`crate::nest::tree`] gives it,
/// one after another: none where there is no room.
fn shown_trees(
    windows: &Windows,
    tops: &[u32],
    furniture: Furniture,
) -> Option<Vec<crate::nest::Shown>> {
    let mut shown = Vec::new();
    for &top in tops {
        if windows
            .get(top)
            .is_some_and(|window| window.is_open() && window.parent.is_none())
        {
            let tree = crate::nest::tree(windows, top, furniture)?;
            shown.try_reserve(tree.len()).ok()?;
            shown.extend(tree);
        }
    }
    Some(shown)
}

/// The pixels a length of `units` OS units takes at `eig`, a part one
/// whole.
fn pixels(units: i32, eig: u32) -> u32 {
    let unit = 1 << eig;
    (units.max(0).cast_unsigned() + unit - 1) >> eig
}

/// Window `handle`'s surface made to hold what it now shows: what it showed
/// moved with its work area, all of it to be drawn again where that could
/// not be kept; one that no longer shows given its back. Where `tell` says,
/// the copy filter is told of what the change copies on the screen first.
pub(crate) fn sync(os: &mut Os<'_>, handle: u32, tell: bool) -> Result<(), Fail> {
    if tell {
        tell_copy(os, handle)?;
    }
    let screen = os.desktop_screen();
    let eig = screen.eig;
    let open = crate::with(os, |wimp| wimp.windows.shows(handle))?;
    let ground = with_window(os, handle, |window| window.ground())?;
    // A pixel of a surface is `&00BBGGRR`.
    let ground = crate::colour::shown(os, ground.into())? >> 8;
    let (held, visible, scroll, shown) = with_window(os, handle, |window| {
        (
            window.surface.take(),
            window.visible,
            window.scroll,
            window.shown.take(),
        )
    })?;
    if !open {
        with_window(os, handle, |window| window.backdrop = None)?;
        crate::redraw::end_for(os, handle)?;
        return held.map_or(Ok(()), |held| surface::release(os, held));
    }
    let size = (pixels(visible.width(), eig), pixels(visible.height(), eig));
    let shift = shown.map_or((0, 0), |(_, was)| {
        ((scroll.0 - was.0) >> eig, (was.1 - scroll.1) >> eig)
    });
    if held.is_none_or(|held| (held.width, held.height) != size) || shift != (0, 0) {
        crate::redraw::end_for(os, handle)?;
    }
    let fitted = surface::fit(os, held, size, shift, eig, Some(ground));
    let (made, kept) = match fitted {
        Ok(fitted) => fitted,
        Err(fail) => {
            // Nothing to draw it in: it is drawn whole once there is.
            with_window(os, handle, |window| {
                window.invalid.clear();
                window.backdrop = None;
            })?;
            return Err(fail);
        }
    };
    let damaged = if held == Some(made) && shift == (0, 0) {
        None
    } else {
        Some(BitVec::try_with_len(made.height as usize, true).map_err(|_| os.no_memory())?)
    };
    with_window(os, handle, |window| {
        window.surface = Some(made);
        window.shown = Some((visible, scroll));
        if !window.stands_for_desktop(&screen) {
            window.backdrop = None;
        } else if damaged.is_some() || window.backdrop.is_none() {
            window.backdrop = Backdrop::new(ground, (made.width, made.height));
        }
        if let Some(damaged) = damaged {
            window.damaged = damaged;
        }
        if !kept {
            let (all, extent) = (window.visible_work(), window.extent);
            window.invalid.add(all, extent);
        }
    })
}

/// The copy filter told of what window `handle`'s change from what it last
/// showed copies on the screen, as RISC OS 5.30 copies it: its whole outline
/// where it moved alone, else what of its visible area stays in view.
fn tell_copy(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let screen = os.desktop_screen();
    let copied = with_window(os, handle, |window| {
        let (was, was_scroll) = window.shown.filter(|_| window.is_open())?;
        let now = window.visible;
        let moved = (now.x0 - was.x0, now.y1 - was.y1);
        if (now.width(), now.height(), window.scroll) == (was.width(), was.height(), was_scroll) {
            let outline = window.outline(screen.furniture);
            return (moved != (0, 0)).then(|| (outline, outline.moved(-moved.0, -moved.1)));
        }
        let (dx, dy) = (
            moved.0 - (window.scroll.0 - was_scroll.0),
            moved.1 - (window.scroll.1 - was_scroll.1),
        );
        let from = was.intersection(now.moved(-dx, -dy))?;
        Some((from.moved(dx, dy), from))
    })?;
    copied.map_or(Ok(()), |(to, from)| {
        crate::filter::copy(os, handle, to, from, 1 << screen.eig)
    })
}

/// Window `handle` opened as `placing` asks, on `screen`, the windows nested
/// in it following it: none where it names no window or there is no room.
fn reopen(
    windows: &mut Windows,
    handle: u32,
    placing: Placing,
    screen: DesktopScreen,
) -> Option<()> {
    let (was_parent, previous) = {
        let window = windows.get(handle)?;
        (
            window.parent,
            window.is_open().then_some((window.visible, window.scroll)),
        )
    };
    windows.stack_mut(placing.parent)?.try_reserve(1).ok()?;
    if was_parent != placing.parent {
        windows.detach(handle);
    }
    let keep = windows.keep(placing.parent, placing.edges, &screen)?;
    let window = windows.get_mut(handle)?;
    window.parent = placing.parent;
    window.linkage = placing.linkage;
    if let Some(flags) = placing.flags {
        let state = window.flags & flag::STATE;
        window.flags = kept(flags & !flag::STATE, window.bordered()) | state;
    }
    place(window, placing.asked, placing.scroll, keep, screen);
    window.flags = (window.flags | flag::OPEN) & !flag::FORCE_ONCE;
    if window.visible.width() == window.extent.width()
        && window.visible.height() == window.extent.height()
    {
        window.flags |= flag::FULL_SIZE;
    } else {
        window.flags &= !flag::FULL_SIZE;
    }
    windows.restack(handle, placing.behind);
    if let Some(previous) = previous {
        crate::nest::follow(windows, handle, previous, screen);
    }
    Some(())
}

/// The edges of the screen a window is kept within.
#[derive(Clone, Copy)]
pub(crate) struct Edges {
    pub(crate) left_and_top: bool,
    pub(crate) right_and_bottom: bool,
}

impl Edges {
    pub(crate) const ALL: Self = Self {
        left_and_top: true,
        right_and_bottom: true,
    };
}

/// What a window's place is kept within: the screen, its outline held on it
/// by the edges given; or, nested, its parent's work area, its visible area
/// held in it.
#[derive(Clone, Copy)]
pub(crate) enum Keep {
    Screen(Rect, Edges),
    Within(Rect),
}

/// The offset that takes a work-area point to the screen for a window shown
/// at `visible`, scrolled to `scroll`.
pub(crate) const fn work_origin(visible: Rect, scroll: (i32, i32)) -> (i32, i32) {
    (
        visible.x0.saturating_sub(scroll.0),
        visible.y1.saturating_sub(scroll.1),
    )
}

/// `visible` with `sides` around it: to its left, below it, to its right and
/// above it.
const fn around(visible: Rect, [left, below, right, above]: [i32; 4]) -> Rect {
    Rect::new(
        visible.x0.saturating_sub(left),
        visible.y0.saturating_sub(below),
        visible.x1.saturating_add(right),
        visible.y1.saturating_add(above),
    )
}

/// `window` given `asked` and `scroll`: no larger than its extent but no
/// smaller than its least size, scrolled within its extent and, unless it may
/// leave it, held as `keep` says and no larger than fits there.
/// Each edge lies on a pixel's, `1 << eig` OS units, as RISC OS lays windows.
pub(crate) fn place(
    window: &mut Window,
    asked: Rect,
    scroll: (i32, i32),
    keep: Keep,
    screen: DesktopScreen,
) {
    let (asked, scroll) = (asked.held(), (held(scroll.0), held(scroll.1)));
    let unit = 1 << screen.eig;
    let snap = |units: i32| units & !(unit - 1);
    let extent = window.extent;
    let kept = window.kept(keep, screen.furniture);
    let (width, height) = window.sized(
        (asked.width(), asked.height()),
        (screen.furniture, unit),
        kept.map(|(sides, bounds, _)| (sides, bounds)),
    );
    let mut visible = Rect::new(
        snap(asked.x0),
        snap(asked.y1 - height),
        snap(asked.x0 + width),
        snap(asked.y1),
    );
    if let Some((sides, bounds, edges)) = kept {
        let held = around(visible, sides);
        let dx = if edges.right_and_bottom && held.x1 > bounds.x1 {
            bounds.x1 - held.x1
        } else {
            0
        };
        let dx = if edges.left_and_top && held.x0 + dx < bounds.x0 {
            bounds.x0 - held.x0
        } else {
            dx
        };
        let dy = if edges.right_and_bottom && held.y0 < bounds.y0 {
            bounds.y0 - held.y0
        } else {
            0
        };
        let dy = if edges.left_and_top && held.y1 + dy > bounds.y1 {
            bounds.y1 - held.y1
        } else {
            dy
        };
        visible = visible.moved(dx, dy);
    }
    window.visible = visible.held();
    let sx = scroll
        .0
        .clamp(extent.x0, (extent.x1 - width).max(extent.x0));
    let sy = scroll
        .1
        .clamp((extent.y0 + height).min(extent.y1), extent.y1);
    window.scroll = (held(snap(sx)), held(snap(sy)));
}

/// `Wimp_CloseWindow`: R1's block's window taken off the screen.
pub(crate) fn close(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let handle = handle_at(os, regs.r[1])?;
    if !crate::with(os, |wimp| wimp.windows.get(handle).is_some())? {
        return Err(bad_window(os));
    }
    close_handle(os, handle)
}

/// Window `handle` taken off the screen, the menu shown from it no longer.
pub(crate) fn close_handle(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    // The windows nested in it stay open, shown again as it is.
    retree(os, handle, None, |windows, _| {
        windows.detach(handle);
        let window = windows.get_mut(handle)?;
        window.flags &= !(flag::OPEN | flag::FULLY_VISIBLE);
        window.invalid.clear();
        Some(())
    })?;
    crate::caret::forget(os, handle)?;
    crate::input::window_gone(os, handle)?;
    crate::menu::window_gone(os, handle)
}

/// Window `handle` opened in front of every other with its top left at
/// `at`, keeping its size and scroll offsets: a dialogue box a menu shows.
pub(crate) fn open_at_front(os: &mut Os<'_>, handle: u32, at: (i32, i32)) -> Result<(), Fail> {
    let found = crate::with(os, |wimp| {
        let windows = &wimp.windows;
        let window = windows.get(handle)?;
        let room = window.is_open() || windows.open_count() < OPEN_MOST;
        Some((
            window.visible,
            window.scroll,
            window.parent,
            window.linkage,
            room,
        ))
    })?;
    let Some((visible, scroll, parent, linkage, room)) = found else {
        return Err(bad_window(os));
    };
    if !room {
        return Err(os.own_error(crate::own, NO_WINDOW_ROOM, &[]));
    }
    let placing = Placing {
        asked: Rect::new(
            at.0,
            at.1.saturating_sub(visible.height()),
            at.0.saturating_add(visible.width()),
            at.1,
        ),
        scroll,
        behind: handle::NONE,
        parent,
        linkage,
        flags: None,
        edges: Edges::ALL,
    };
    retree(os, handle, parent, |windows, screen| {
        reopen(windows, handle, placing, screen)
    })
}

/// `Wimp_DeleteWindow`: R1's block's window closed and gone, its icons with
/// it.
pub(crate) fn delete(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let handle = handle_at(os, regs.r[1])?;
    if !crate::with(os, |wimp| wimp.windows.get(handle).is_some())? {
        return Err(bad_window(os));
    }
    remove(os, handle)
}

/// Window `handle` closed and gone, its surface given back, the pointer
/// and the caret over it nowhere. It goes whatever of that fails: a task
/// that ends while drawing it has no screen left to end its drawing on.
pub(crate) fn remove(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let left: Result<(), Fail> = [
        crate::caret::forget(os, handle),
        crate::input::window_gone(os, handle),
        crate::menu::window_gone(os, handle),
        crate::redraw::end_for(os, handle),
    ]
    .into_iter()
    .collect();
    // Each window nested in it is closed and made top-level, as RISC OS
    // 5.30 leaves it, its linkage kept.
    let (held, orphans) = retree(os, handle, None, |windows, _| {
        windows.detach(handle);
        let orphans = core::mem::take(&mut windows.get_mut(handle)?.children);
        for &orphan in &orphans {
            if let Some(window) = windows.get_mut(orphan) {
                window.flags &= !(flag::OPEN | flag::FULLY_VISIBLE);
                window.invalid.clear();
            }
        }
        // A closed window nested in it goes top-level too: its handle may be
        // a later window's, which it must not open inside.
        for window in windows.all_mut() {
            if window.parent == Some(handle) {
                window.parent = None;
            }
        }
        let index = windows.handles.remove(&handle)?;
        let gone = windows.slots.get_mut(index)?.take()?;
        windows.first_free = windows.first_free.min(index);
        Some(((gone.surface, gone.workspace), orphans))
    })?;
    for orphan in orphans {
        crate::caret::forget(os, orphan)?;
        crate::input::window_gone(os, orphan)?;
        sync(os, orphan, false)?;
    }
    let (surface, workspace) = held;
    workspace.free(os);
    left.and(surface.map_or(Ok(()), |held| surface::release(os, held)))
}

/// Every window of task `owner` gone, as its closing takes them, whatever
/// any of them cannot give back.
pub(crate) fn remove_owned(os: &mut Os<'_>, owner: u32) -> Result<(), Fail> {
    let mut handles = Vec::new();
    if !crate::with(os, |wimp| wimp.windows.owned_by(owner, &mut handles))? {
        return Err(os.no_memory());
    }
    let mut gone = Ok(());
    for handle in handles {
        gone = gone.and(remove(os, handle));
    }
    gone
}

/// `Wimp_GetWindowState`: R1's block's window's state after its handle: its
/// visible area, scroll offsets, the window in front of it and its flags.
pub(crate) fn get_state(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let at = regs.r[1];
    let handle = handle_at(os, at)?;
    if names_bar(handle) {
        return crate::bar::get_state(os, regs, at, regs.r[2] == NESTED);
    }
    let state = crate::with(os, |wimp| {
        let behind = wimp.windows.in_front_of(handle);
        let flags = wimp.windows.flags_of(handle, wimp.caret);
        wimp.windows.get(handle).map(|window| {
            let [x0, y0, x1, y1] = window.visible.words();
            (
                [
                    x0,
                    y0,
                    x1,
                    y1,
                    window.scroll.0.cast_unsigned(),
                    window.scroll.1.cast_unsigned(),
                    if window.is_open() {
                        behind
                    } else {
                        handle::NONE
                    },
                    flags,
                ],
                window.parent.unwrap_or(handle::NONE),
                window.linkage,
            )
        })
    })?;
    let (state, parent, linkage) = state.ok_or_else(|| bad_window(os))?;
    if regs.r[2] == NESTED {
        regs.r[3] = parent;
        regs.r[4] = linkage;
    }
    os.write_words(at + 4, &state)
}

/// `Wimp_GetWindowInfo`: R1's block's window's definition after its handle,
/// its icons after that unless bit 0 of R1 is set.
pub(crate) fn get_info(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let at = regs.r[1] & !1;
    let with_icons = regs.r[1] & 1 == 0;
    let handle = handle_at(os, at)?;
    if names_bar(handle) {
        return crate::bar::get_info(os, at, with_icons);
    }
    let found = crate::with(os, |wimp| {
        let behind = wimp.windows.in_front_of(handle);
        let window = wimp.windows.get(handle)?;
        let behind = if window.is_open() {
            behind
        } else {
            handle::NONE
        };
        let mut bytes = Vec::new();
        let icons = if with_icons { window.icons.len() } else { 0 };
        bytes
            .try_reserve_exact(DEFINITION as usize + icons * icon::BYTES as usize)
            .ok()?;
        let flags = wimp.windows.flags_of(handle, wimp.caret);
        bytes.extend_from_slice(&window.definition(behind, flags).bytes());
        if with_icons {
            for icon in &window.icons {
                bytes.extend_from_slice(&icon::bytes(Some(icon)));
            }
        }
        Some(bytes)
    })?;
    let bytes = found.ok_or_else(|| bad_window(os))?;
    os.write_bytes(at + 4, &bytes)
}

/// `Wimp_GetWindowOutline`: R1's block's window's outline after its handle,
/// its furniture's as the look in use draws it.
pub(crate) fn get_outline(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let at = regs.r[1];
    let handle = handle_at(os, at)?;
    if names_bar(handle) {
        return crate::bar::get_outline(os, at);
    }
    let furniture = os.desktop_screen().furniture;
    let outline = with_window(os, handle, |window| window.outline(furniture))?;
    os.write_words(at + 4, &outline.words())
}

/// `Wimp_SetExtent`: window R0's work area made R1's block's. A window open
/// stays as it is until it is next opened, as RISC OS 5.30 leaves one, though
/// it shows more than there now is.
pub(crate) fn set_extent(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let handle = regs.r[0];
    let mut words = [0; 4];
    os.read_words(regs.r[1], &mut words)?;
    let extent = Rect::from_words(words);
    let set = crate::with(os, |wimp| {
        let windows = &mut wimp.windows;
        windows.get_mut(handle)?.extent = extent;
        windows.changed();
        Some(())
    })?;
    set.ok_or_else(|| bad_window(os))
}

/// Window `handle` opened again where it stands, kept to its extent and the
/// screen as they now are.
pub(crate) fn reopen_in_place(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let edges = crate::configure::screen_edges(os)?;
    retree(os, handle, None, |windows, screen| {
        let window = windows.get(handle)?;
        let placing = Placing {
            asked: window.visible,
            scroll: window.scroll,
            behind: handle,
            parent: window.parent,
            linkage: window.linkage,
            flags: None,
            edges,
        };
        reopen(windows, handle, placing, screen)
    })
}

/// `Wimp_Extend` 11: the furniture of the window R1's block's first word
/// names laid out after it, in OS units as the look in use draws it — for
/// nought, a window's that has it all, its title and scroll wells' lengths
/// none — in the Nested Window Manager's order: the borders left, bottom,
/// right and top; then along the title bar, the back, close, title,
/// iconise and toggle icons' widths and the toggle icon's height; down the
/// vertical bar, its gap, up arrow, well, down arrow and gap; the adjust
/// icon's height and width; then leftwards along the horizontal bar.
pub(crate) fn furniture_sizes(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let at = regs.r[1];
    let handle = os.read_word(at)?;
    let furniture = os.desktop_screen().furniture;
    let iconise = crate::configure::iconise_button(os)?;
    let laid_out = if handle == 0 {
        sizes(None, FURNITURE_BITS, furniture.border, furniture, iconise)
    } else {
        with_window(os, handle, |window| {
            let border = window.border(furniture);
            sizes(Some(window), window.furniture(), border, furniture, iconise)
        })?
    };
    os.write_words(at + 4, &laid_out)
}

/// [`furniture_sizes`]' 24 words for `window`, none for the generic window,
/// whose furniture `has` names, its border `border` wide.
fn sizes(
    window: Option<&Window>,
    has: u32,
    border: u32,
    furniture: Furniture,
    iconise: bool,
) -> [u32; 24] {
    let present = |bit: u32| has & bit != 0;
    let item = |bit: u32, size: u32| {
        if present(bit) {
            size.saturating_sub(furniture.border)
        } else {
            0
        }
    };
    let side = |bit: u32, bar: u32| if present(bit) { bar } else { border };
    let back = item(flag::BACK, furniture.title);
    let close = item(flag::CLOSE, furniture.title);
    let iconise = if iconise && window.is_none_or(|window| window.parent.is_none()) {
        item(flag::CLOSE, furniture.title)
    } else {
        0
    };
    let toggle = item(flag::TOGGLE, furniture.title);
    let up = item(flag::VSCROLL, furniture.vertical_bar);
    let left = item(flag::HSCROLL, furniture.horizontal_bar);
    let adjust = [
        item(flag::ADJUST, furniture.horizontal_bar),
        item(flag::ADJUST, furniture.vertical_bar),
    ];
    let (title, vertical_well, horizontal_well) = window.map_or((0, 0, 0), |window| {
        let outline = window.outline(furniture).width().cast_unsigned();
        let title = if present(flag::TITLE) {
            outline.saturating_sub(back + close + iconise + toggle)
        } else {
            0
        };
        let alongside = |span: i32, other: u32, end: u32| {
            let corner = if present(other) { 0 } else { end };
            span.cast_unsigned()
                .wrapping_add(border)
                .wrapping_sub(corner)
        };
        let vertical = alongside(window.visible.height(), flag::HSCROLL, adjust[0]);
        let horizontal = alongside(window.visible.width(), flag::VSCROLL, adjust[1]);
        (
            title,
            if present(flag::VSCROLL) {
                vertical.wrapping_sub(2 * up)
            } else {
                0
            },
            if present(flag::HSCROLL) {
                horizontal.wrapping_sub(2 * left)
            } else {
                0
            },
        )
    });
    [
        border,
        side(flag::HSCROLL, furniture.horizontal_bar),
        side(flag::VSCROLL, furniture.vertical_bar),
        side(flag::TITLE, furniture.title),
        back,
        close,
        0,
        title,
        0,
        iconise,
        toggle,
        toggle,
        0,
        up,
        vertical_well,
        up,
        0,
        adjust[0],
        adjust[1],
        0,
        left,
        horizontal_well,
        left,
        0,
    ]
}
