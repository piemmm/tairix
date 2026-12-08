//! The icon bar (`plans/RISCOS-EMULATOR.md` §9.8): the Window Manager's own
//! window, every task's icon-bar icons in its one list, numbered and deleted
//! as a window's icons are. Each icon stands on a side, in the order its
//! priority or the icon it was put beside gives it, and both sides are laid
//! out again whenever either gains or loses an icon, as genuine RISC OS 5.30
//! lays them out: the left from the bar's left end, the right up to its
//! right end, each icon as wide as its box was last given. Where the two
//! would come nearer than the split, the side that changed spills away from
//! the other, which stays where it stands. The TAIRiX desktop never shows
//! the bar, so it is never scrolled: each icon is a slot of its own on the
//! desktop's bar, its picture drawn in its task's context as a window's
//! icons are, and a click on the slot given its task as a click on the icon.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::wimp::handle;
use tairix_riscos_kernel::desktop::wimp::reason::MOUSE_CLICK;
use tairix_riscos_kernel::desktop::{
    held, BarIconView, DesktopScreen, BAR_ICONS_MOST, BAR_LABEL_MOST, BAR_PICTURE_MOST, COORD_MOST,
};
use tairix_riscos_kernel::input::buttons::{ADJUST, MENU, SELECT};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::SPRITE_OP;
use tairix_riscos_kernel::swi::sprite_op::{BY_POINTER, SWITCH_TO_SPRITE};
use tairix_riscos_kernel::swi::X;

use crate::icon::{self, flag, Choosing, Chosen, Icon};
use crate::input::kind;
use crate::messages::{BAD_ICON, WINDOW_DENIED};
use crate::rect::Rect;
use crate::render::{self, Place as Drawn};
use crate::surface::{self, Surface};
use crate::window::{self, Definition};

/// The room at each end of the bar and between its icons, in OS units.
const GAP: i32 = 16;
/// The least room between the bar's two sides, in OS units.
const SPLIT: i32 = 64;
/// The bar's outline's height, and its work area's top and bottom, in OS
/// units.
const HEIGHT: i32 = 134;
const WORK_TOP: i32 = 108;
const WORK_BOTTOM: i32 = -24;
/// What genuine RISC OS 5.30 gives of the bar's window.
const FLAGS: u32 = window::flag::AUTO_REDRAW
    | window::flag::NO_BOUNDS
    | window::flag::BACKDROP
    | window::flag::OPEN
    | window::flag::FULLY_VISIBLE;
const COLOURS: [u8; 8] = [7, 2, 7, 1, 4, 2, 2, 0];
const TITLE_FLAGS: u32 = 0x3D;
const TITLE: [u8; 12] = *b"<Untitled>\r\0";
/// The Wimp's sprite area, which the bar's icons' sprites are found in.
pub(crate) const SPRITE_AREA: u32 = 1;

/// A side of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Left,
    Right,
}

/// Where `Wimp_CreateIcon` puts an icon on the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// Beside icon `of`, on its side and at its priority: to its left, or
    /// `after` it.
    Beside { of: u32, after: bool },
    /// On `side` at `priority`, the side scanned from its left end or its
    /// right for where that priority falls.
    Ranked {
        side: Side,
        priority: i32,
        from_left: bool,
    },
}

impl Place {
    /// The place window word `window` names, R0 `r0` with it: none where it
    /// names no place on the bar. -1 and -2 take no priority from R0.
    pub(crate) fn of(window: u32, r0: u32) -> Option<Self> {
        let priority = r0.cast_signed();
        let ranked = |side, priority, from_left| Self::Ranked {
            side,
            priority,
            from_left,
        };
        Some(match window.cast_signed() {
            -1 => ranked(Side::Right, 0, true),
            -2 => ranked(Side::Left, 0, false),
            -3 => Self::Beside {
                of: r0,
                after: false,
            },
            -4 => Self::Beside {
                of: r0,
                after: true,
            },
            -5 => ranked(Side::Left, priority, true),
            -6 => ranked(Side::Left, priority, false),
            -7 => ranked(Side::Right, priority, true),
            -8 => ranked(Side::Right, priority, false),
            _ => return None,
        })
    }
}

/// An icon on the bar.
#[derive(Debug)]
pub(crate) struct BarIcon {
    pub(crate) icon: Icon,
    /// The task it is the icon of.
    pub(crate) owner: u32,
    side: Side,
    priority: i32,
    /// What the desktop shows of it, as last drawn.
    shown: Option<Shown>,
    /// It is to be drawn again at its task's next poll.
    stale: bool,
}

impl Chosen for BarIcon {
    fn held(&mut self) -> &mut Icon {
        &mut self.icon
    }
}

/// An icon as drawn for the desktop.
#[derive(Debug)]
struct Shown {
    /// Its picture's pixels across and down, and the pixels, `&AARRGGBB`
    /// premultiplied, the top row first.
    size: [u32; 2],
    pixels: Vec<u32>,
    label: Vec<u8>,
    /// The bar's generation as it was drawn.
    version: u64,
}

impl Shown {
    /// No picture and no text.
    const NONE: Self = Self {
        size: [0, 0],
        pixels: Vec::new(),
        label: Vec::new(),
        version: 0,
    };
}

/// Where the higher priority stands, so one key orders either side left to
/// right: further left on the left side, further right on the right.
fn rank(side: Side, priority: i32) -> i64 {
    match side {
        Side::Left => -i64::from(priority),
        Side::Right => i64::from(priority),
    }
}

/// A coordinate of a layout held within [`COORD_MOST`] of the origin.
fn placed(value: i64) -> i32 {
    let most = i64::from(COORD_MOST);
    i32::try_from(value.clamp(-most, most)).unwrap_or_default()
}

/// The width of the bar's work area on `screen`: the screen's, less the
/// bar's border each side.
fn width_on(screen: &DesktopScreen) -> i32 {
    visible_on(screen).width()
}

/// Where the bar shows on `screen`: along its foot, inside its border.
fn visible_on(screen: &DesktopScreen) -> Rect {
    let border = held(screen.furniture.border.cast_signed());
    let across = held((screen.width << screen.eig).cast_signed());
    Rect::new(border, border, across - border, HEIGHT - border)
}

/// Why the bar took no icon.
pub(crate) enum Refused {
    /// The icon it was to go beside is none.
    NoIcon,
    /// It holds as many as it may.
    Full,
}

/// The bar's icons.
pub(crate) struct IconBar {
    /// By number, a deleted one's place and block kept until no icon after
    /// it is left.
    icons: Vec<BarIcon>,
    /// Each side's icons, left to right.
    left: Vec<u32>,
    right: Vec<u32>,
    /// Where the left side's first icon starts and the right side's last
    /// ends.
    left_from: i32,
    right_to: i32,
    width: i32,
    /// What changes whenever an icon comes, goes, moves along the bar or is
    /// drawn again.
    generation: u64,
}

impl IconBar {
    /// An empty bar on `screen`.
    pub(crate) fn new(screen: &DesktopScreen) -> Self {
        let width = width_on(screen);
        Self {
            icons: Vec::new(),
            left: Vec::new(),
            right: Vec::new(),
            left_from: GAP,
            right_to: width - GAP,
            width,
            generation: 0,
        }
    }

    /// What the desktop is shown of the bar changed.
    const fn touched(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// Every live icon `meets` takes drawn again at its task's next poll.
    fn redraw_where(&mut self, meets: impl Fn(Rect) -> bool) {
        for icon in &mut self.icons {
            if !icon.icon.deleted() && meets(icon.icon.bbox) {
                icon.stale = true;
            }
        }
    }

    /// Every icon drawn again, as a change of the palette or the mode draws
    /// every window again.
    pub(crate) fn redraw_all(&mut self) {
        self.redraw_where(|_| true);
    }

    /// Icon `handle`, unless it is deleted.
    pub(crate) fn get(&self, handle: u32) -> Option<&BarIcon> {
        self.icons
            .get(handle as usize)
            .filter(|icon| !icon.icon.deleted())
    }

    /// Icon `handle`'s block, a deleted one's among them.
    pub(crate) fn block(&self, handle: u32) -> Option<Icon> {
        self.icons.get(handle as usize).map(|icon| icon.icon)
    }

    /// Icon `handle`'s flags made `change` of them, a deleted one's among
    /// them.
    pub(crate) fn set_flags(&mut self, handle: u32, change: impl FnOnce(u32) -> u32) {
        if let Some(icon) = self.icons.get_mut(handle as usize) {
            icon.icon.flags = change(icon.icon.flags);
            icon.stale = !icon.icon.deleted();
        }
    }

    /// Icon `handle` given `bbox` as it stands, laid out again only as the
    /// bar next is, at its new width.
    pub(crate) fn resize(&mut self, handle: u32, bbox: Rect) {
        if let Some(icon) = self.icons.get_mut(handle as usize) {
            if !icon.icon.deleted() {
                icon.icon.bbox = bbox;
                icon.stale = true;
            }
        }
    }

    /// The icons of task `owner`, by number.
    pub(crate) fn owned_by(&self, owner: u32) -> impl Iterator<Item = u32> + '_ {
        (0..)
            .zip(&self.icons)
            .filter(move |(_, icon)| icon.owner == owner && !icon.icon.deleted())
            .map(|(n, _)| n)
    }

    fn side(&self, side: Side) -> &[u32] {
        match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        }
    }

    fn side_mut(&mut self, side: Side) -> &mut Vec<u32> {
        match side {
            Side::Left => &mut self.left,
            Side::Right => &mut self.right,
        }
    }

    /// `icon` of task `owner` put at `place`: its number.
    pub(crate) fn create(&mut self, icon: Icon, owner: u32, place: Place) -> Result<u32, Refused> {
        let (side, priority, at) = match place {
            Place::Beside { of, after } => {
                let of_icon = self.get(of).ok_or(Refused::NoIcon)?;
                let (side, priority) = (of_icon.side, of_icon.priority);
                let at = self
                    .side(side)
                    .iter()
                    .position(|&n| n == of)
                    .ok_or(Refused::NoIcon)?;
                (side, priority, at + usize::from(after))
            }
            Place::Ranked {
                side,
                priority,
                from_left,
            } => (side, priority, self.ranked_at(side, priority, from_left)),
        };
        let handle = self.free_number()?;
        let order = self.side_mut(side);
        order.try_reserve(1).map_err(|_| Refused::Full)?;
        order.insert(at, handle);
        let made = BarIcon {
            icon,
            owner,
            side,
            priority,
            shown: None,
            stale: true,
        };
        match self.icons.get_mut(handle as usize) {
            Some(slot) => *slot = made,
            None => self.icons.push(made),
        }
        self.reflow(Some(side));
        Ok(handle)
    }

    /// Where on `side` an icon of `priority` goes: before the first icon
    /// from the left that ranks with it or after it, or after the first
    /// from the right that ranks with it or before it.
    fn ranked_at(&self, side: Side, priority: i32, from_left: bool) -> usize {
        let order = self.side(side);
        let new = rank(side, priority);
        let ranked = |n: &u32| {
            self.icons
                .get(*n as usize)
                .map_or(new, |icon| rank(side, icon.priority))
        };
        if from_left {
            order
                .iter()
                .position(|n| ranked(n) >= new)
                .unwrap_or(order.len())
        } else {
            order
                .iter()
                .rposition(|n| ranked(n) <= new)
                .map_or(0, |at| at + 1)
        }
    }

    /// The lowest number no icon has, a place made for it where there is
    /// none.
    fn free_number(&mut self) -> Result<u32, Refused> {
        if let Some(at) = self.icons.iter().position(|icon| icon.icon.deleted()) {
            return Ok(crate::len32(at));
        }
        if self.icons.len() >= BAR_ICONS_MOST || self.icons.try_reserve(1).is_err() {
            return Err(Refused::Full);
        }
        Ok(crate::len32(self.icons.len()))
    }

    /// Icon `handle` deleted, its side closed up.
    pub(crate) fn delete(&mut self, handle: u32) {
        let Some(icon) = self.icons.get_mut(handle as usize) else {
            return;
        };
        if icon.icon.deleted() {
            return;
        }
        icon.icon.flags |= flag::DELETED;
        icon.shown = None;
        let side = icon.side;
        self.side_mut(side).retain(|&n| n != handle);
        self.trim();
        self.reflow(Some(side));
    }

    /// Every icon of task `owner` deleted, as its closing takes them.
    pub(crate) fn remove_owned(&mut self, owner: u32) {
        let mut gone = false;
        for icon in &mut self.icons {
            if icon.owner == owner && !icon.icon.deleted() {
                icon.icon.flags |= flag::DELETED;
                icon.shown = None;
                gone = true;
            }
        }
        if !gone {
            return;
        }
        let icons = &self.icons;
        let live = |n: &u32| {
            icons
                .get(*n as usize)
                .is_some_and(|icon| !icon.icon.deleted())
        };
        self.left.retain(live);
        self.right.retain(live);
        self.trim();
        self.reflow(None);
    }

    /// Trailing deleted icons' places gone, as a window's are.
    fn trim(&mut self) {
        while self.icons.last().is_some_and(|icon| icon.icon.deleted()) {
            self.icons.pop();
        }
    }

    /// The bar kept to `screen`, laid out afresh where its width changed.
    pub(crate) fn follow(&mut self, screen: &DesktopScreen) {
        let width = width_on(screen);
        if width != self.width {
            self.width = width;
            self.reflow(None);
        }
        self.redraw_all();
    }

    /// How far `side`'s icons reach, gaps and all; none for none.
    fn span(&self, side: Side) -> Option<i64> {
        let order = self.side(side);
        let widths: i64 = order.iter().map(|&n| self.width_of(n)).sum();
        let gaps = i64::try_from(order.len().checked_sub(1)?).ok()? * i64::from(GAP);
        Some(widths + gaps)
    }

    fn width_of(&self, handle: u32) -> i64 {
        self.icons.get(handle as usize).map_or(0, |icon| {
            (i64::from(icon.icon.bbox.x1) - i64::from(icon.icon.bbox.x0)).max(0)
        })
    }

    /// Both sides laid out again, `changed` the side that gained or lost an
    /// icon, none for both: it stands at its end of the bar, unless it would
    /// come within the split of the other, when it spills away from it.
    fn reflow(&mut self, changed: Option<Side>) {
        let (natural_from, natural_to) = (i64::from(GAP), i64::from(self.width - GAP));
        let (mut from, mut to) = match changed {
            Some(Side::Left) => (natural_from, i64::from(self.right_to)),
            Some(Side::Right) => (i64::from(self.left_from), natural_to),
            None => (natural_from, natural_to),
        };
        if let (Some(left), Some(right)) = (self.span(Side::Left), self.span(Side::Right)) {
            let short = i64::from(SPLIT) - ((to - right) - (from + left));
            if short > 0 {
                if changed == Some(Side::Left) {
                    from -= short;
                } else {
                    to += short;
                }
            }
        }
        self.left_from = placed(from);
        self.right_to = placed(to);
        self.touched();
        let mut x = from;
        for at in 0..self.left.len() {
            let width = self.width_of(self.left[at]);
            self.place(self.left[at], x, x + width);
            x += width + i64::from(GAP);
        }
        let mut x = to;
        for at in (0..self.right.len()).rev() {
            let width = self.width_of(self.right[at]);
            self.place(self.right[at], x - width, x);
            x -= width + i64::from(GAP);
        }
    }

    /// The icons of task `owner` to be drawn again, by number: none where
    /// there is no room to list them.
    fn stale_of(&self, owner: u32) -> Option<Vec<(u32, Icon)>> {
        let mut stale = Vec::new();
        let due = (0..)
            .zip(&self.icons)
            .filter(|(_, icon)| icon.owner == owner && icon.stale && !icon.icon.deleted());
        for (n, icon) in due {
            if !tairix_util::fallible::push(&mut stale, (n, icon.icon)) {
                return None;
            }
        }
        Some(stale)
    }

    /// Icon `handle` as drawn from `drawn`, its block as it was drawn:
    /// kept only where that is its block still.
    fn show(&mut self, handle: u32, drawn: Icon, shown: Shown) {
        let Some(icon) = self.icons.get_mut(handle as usize) else {
            return;
        };
        if icon.icon.deleted() || icon.icon != drawn {
            return;
        }
        let version = self.generation.wrapping_add(1);
        icon.stale = false;
        icon.shown = Some(Shown { version, ..shown });
        self.generation = version;
    }

    /// Icon `handle` chosen as `choosing` has it among the bar's, each
    /// whose selection changed drawn again.
    fn choose(&mut self, handle: u32, choosing: Choosing) {
        icon::chosen(&mut self.icons, handle, choosing, |icon| icon.stale = true);
    }

    fn place(&mut self, handle: u32, x0: i64, x1: i64) {
        if let Some(icon) = self.icons.get_mut(handle as usize) {
            icon.icon.bbox.x0 = placed(x0);
            icon.icon.bbox.x1 = placed(x1);
        }
    }

    /// Its work area: across its icons and its own width, as genuine RISC
    /// OS 5.30 gives it.
    fn extent(&self) -> Rect {
        let live = self.icons.iter().filter(|icon| !icon.icon.deleted());
        let (left, right) = live.fold((0, self.width), |(left, right), icon| {
            (
                left.min(icon.icon.bbox.x0.saturating_sub(GAP)),
                right.max(icon.icon.bbox.x1.saturating_add(GAP)),
            )
        });
        Rect::new(held(left), WORK_BOTTOM, held(right), WORK_TOP)
    }

    /// Its definition on `screen`, behind window `behind`, as
    /// `Wimp_GetWindowInfo` gives it.
    fn definition(&self, screen: &DesktopScreen, behind: u32) -> Definition {
        Definition {
            visible: visible_on(screen),
            scroll: (0, WORK_TOP),
            behind,
            flags: FLAGS,
            colours: COLOURS,
            extent: self.extent(),
            title_flags: TITLE_FLAGS,
            work_flags: 0,
            sprite_area: SPRITE_AREA,
            min_size: [0, 0],
            title: core::array::from_fn(|n| {
                u32::from_le_bytes([
                    TITLE[4 * n],
                    TITLE[4 * n + 1],
                    TITLE[4 * n + 2],
                    TITLE[4 * n + 3],
                ])
            }),
            icons: crate::len32(self.icons.len()),
        }
    }
}

/// What changes whenever what the desktop is shown of the bar changes.
pub(crate) fn generation(os: &mut Os<'_>) -> u64 {
    crate::with(os, |wimp| wimp.icon_bar.generation).unwrap_or(0)
}

/// Each icon drawn, left to right along the bar, handed to `each`.
pub(crate) fn each(os: &mut Os<'_>, each: &mut dyn FnMut(&BarIconView<'_>)) {
    let _ = crate::with(os, |wimp| {
        let bar = &wimp.icon_bar;
        for &n in bar.left.iter().chain(&bar.right) {
            let Some(icon) = bar.get(n) else {
                continue;
            };
            let (Some(shown), Some(task)) = (&icon.shown, wimp.tasks.task(icon.owner)) else {
                continue;
            };
            each(&BarIconView {
                icon: n,
                task: task.context,
                label: &shown.label,
                size: shown.size,
                pixels: &shown.pixels,
                version: shown.version,
            });
        }
    });
}

/// The icons of task `owner` that changed drawn again, in its context,
/// where their indirected text and sprite names are.
pub(crate) fn draw_changed(os: &mut Os<'_>, owner: u32) -> Result<(), Fail> {
    // With no room to list them they are drawn at a later poll.
    let Some(stale) = crate::with(os, |wimp| wimp.icon_bar.stale_of(owner))? else {
        return Ok(());
    };
    for (handle, icon) in stale {
        // An icon that cannot be drawn shows as none, so it is not drawn
        // again at each of its task's polls: an abort reading its task's
        // memory is taken once, as the Wimp drawing it on RISC OS takes it.
        let (shown, failed) = match draw(os, &icon) {
            Ok(shown) => (shown, None),
            Err(fail) => (Shown::NONE, Some(fail)),
        };
        crate::with(os, |wimp| wimp.icon_bar.show(handle, icon, shown))?;
        if let Some(unwind @ Fail::Unwind(_)) = failed {
            return Err(unwind);
        }
    }
    Ok(())
}

/// `rect` of the screen, in OS units, drawn again where the bar's icons
/// show in it: `Wimp_ForceRedraw` of the whole screen.
pub(crate) fn force_screen(os: &mut Os<'_>, rect: Rect) -> Result<(), Fail> {
    let (dx, dy) = work_to_screen(&os.desktop_screen());
    force(os, rect.moved(-dx, -dy))
}

/// `rect` of the bar's work area drawn again: `Wimp_ForceRedraw` of the
/// bar.
pub(crate) fn force(os: &mut Os<'_>, rect: Rect) -> Result<(), Fail> {
    crate::with(os, |wimp| {
        wimp.icon_bar
            .redraw_where(|bbox| bbox.intersection(rect).is_some());
    })
}

/// The offset that takes a point of the bar's work area to the screen.
fn work_to_screen(screen: &DesktopScreen) -> (i32, i32) {
    let visible = visible_on(screen);
    (visible.x0, visible.y1 - WORK_TOP)
}

/// A click of `button` on icon `handle` from its slot on the desktop's
/// bar: what its button type makes of it given its task as `Mouse_Click`
/// on the bar at the icon's middle. Menu is reported whatever the type, as
/// over a window.
pub(crate) fn clicked(os: &mut Os<'_>, handle: u32, button: u32) -> Result<(), Fail> {
    if !matches!(button, SELECT | MENU | ADJUST) {
        return Ok(());
    }
    let found = crate::with(os, |wimp| {
        let bar = &mut wimp.icon_bar;
        let held = bar.get(handle)?;
        let (owner, icon) = (held.owner, held.icon);
        let kind = if icon.flags & flag::SHADED == 0 {
            (icon.flags & flag::BUTTON) >> flag::BUTTON_SHIFT
        } else {
            kind::NEVER
        };
        if button == MENU {
            wimp.input.menu_clicked(owner, icon::BAR_LEFT, handle);
            return Some((owner, icon.bbox, Some(MENU)));
        }
        wimp.input.not_menu_click();
        if kind == kind::RADIO {
            bar.choose(handle, crate::input::choosing_by(button));
        }
        Some((owner, icon.bbox, crate::input::click_reports(kind, button)))
    })?;
    let Some((owner, bbox, Some(buttons))) = found else {
        return Ok(());
    };
    let (dx, dy) = work_to_screen(&os.desktop_screen());
    let x = dx + bbox.x0 / 2 + bbox.x1 / 2;
    let y = dy + bbox.y0 / 2 + bbox.y1 / 2;
    crate::input::tell_task(
        os,
        owner,
        MOUSE_CLICK,
        &[
            x.cast_unsigned(),
            y.cast_unsigned(),
            buttons,
            icon::BAR_LEFT,
            handle,
        ],
    )
}

/// What a pixel drawn over black and over white is: `&AARRGGBB`, its colour
/// premultiplied by the coverage the two grounds tell apart.
fn covered(black: u32, white: u32) -> u32 {
    let [br, bg, bb, _] = black.to_le_bytes();
    let [wr, wg, wb, _] = white.to_le_bytes();
    let through = wr
        .saturating_sub(br)
        .max(wg.saturating_sub(bg))
        .max(wb.saturating_sub(bb));
    let alpha = u8::MAX - through;
    u32::from_be_bytes([alpha, br.min(alpha), bg.min(alpha), bb.min(alpha)])
}

/// The part of `bbox` its picture shows at `eig`: whole pixels, at most
/// [`BAR_PICTURE_MOST`] each way, about its middle.
fn framed(bbox: Rect, eig: u32) -> (Rect, [u32; 2]) {
    let unit = 1_i64 << eig;
    let most = i64::from(BAR_PICTURE_MOST);
    let span = |from: i32, to: i32| {
        let pixels = ((i64::from(to) - i64::from(from)).max(0) + unit - 1) / unit;
        let shown = pixels.min(most);
        let start = i64::from(from) + (pixels - shown) / 2 * unit;
        (
            placed(start),
            placed(start + shown * unit),
            u32::try_from(shown).unwrap_or(0),
        )
    };
    let (x0, x1, across) = span(bbox.x0, bbox.x1);
    let (y0, y1, down) = span(bbox.y0, bbox.y1);
    (Rect::new(x0, y0, x1, y1), [across, down])
}

/// `icon` drawn for the desktop: its picture, and its text.
fn draw(os: &mut Os<'_>, icon: &Icon) -> Result<Shown, Fail> {
    let label = render::icon_text(os, icon, BAR_LABEL_MOST)?;
    let eig = os.desktop_screen().eig;
    let (frame, size) = framed(icon.bbox, eig);
    if size.contains(&0) {
        return Ok(Shown {
            label,
            ..Shown::NONE
        });
    }
    let (surface, _) = surface::fit(os, None, (size[0], size[1]), (0, 0), eig)?;
    let drawn = over_both(os, icon, frame, surface);
    let released = surface::release(os, surface);
    let pixels = drawn?;
    released?;
    Ok(Shown {
        size,
        pixels,
        label,
        version: 0,
    })
}

/// `icon`'s picture in `surface`, `frame` of the screen: drawn over black
/// and over white, so its coverage is the difference between them.
fn over_both(
    os: &mut Os<'_>,
    icon: &Icon,
    frame: Rect,
    surface: Surface,
) -> Result<Vec<u32>, Fail> {
    let count = (surface.width * surface.height) as usize;
    let mut black = Vec::new();
    let mut white = Vec::new();
    if black.try_reserve_exact(count).is_err() || white.try_reserve_exact(count).is_err() {
        return Err(os.no_memory());
    }
    // A pixel of the surface is `&00BBGGRR`; the ground an icon is drawn on
    // is told it as `&BBGGRR00`.
    for (pixels, ground) in [(&mut black, 0), (&mut white, 0x00FF_FFFF)] {
        pixels.resize(count, ground);
        os.write_words(surface.pixels(), pixels)?;
        drawn_into(os, icon, frame, surface, ground << 8)?;
        os.read_words(surface.pixels(), pixels)?;
    }
    for (pixel, white) in black.iter_mut().zip(&white) {
        *pixel = covered(*pixel, *white);
    }
    Ok(black)
}

/// `icon` drawn into `surface`, which shows `frame` of the screen, on a
/// ground of `ground`, output put back where it was after.
fn drawn_into(
    os: &mut Os<'_>,
    icon: &Icon,
    frame: Rect,
    surface: Surface,
    ground: u32,
) -> Result<(), Fail> {
    let mut switch = Regs::default();
    switch.r[..4].copy_from_slice(&[
        BY_POINTER | SWITCH_TO_SPRITE,
        surface.base,
        surface.sprite(),
        0,
    ]);
    os.perform(X | SPRITE_OP, &mut switch)?;
    let restore = [switch.r[0], switch.r[1], switch.r[2], switch.r[3]];
    let place = Drawn {
        area: SPRITE_AREA,
        offset: (0, 0),
        work_area: Some(ground),
    };
    let drawn = os
        .place_output((frame.x0, frame.y0))
        .and_then(|()| render::plot(os, icon, &place, None, frame));
    let mut back = Regs::default();
    back.r[..4].copy_from_slice(&restore);
    let restored = os.perform(X | SPRITE_OP, &mut back);
    drawn?;
    restored
}

/// The window the bar lies behind: the backmost of the desktop's, as it
/// stays at the back.
fn behind(wimp: &crate::WindowManager) -> u32 {
    wimp.windows.stack().last().copied().unwrap_or(handle::NONE)
}

/// `Wimp_CreateIcon` of `icon` for task `owner` at `place` on the bar: its
/// number.
pub(crate) fn create(os: &mut Os<'_>, owner: u32, icon: Icon, place: Place) -> Result<u32, Fail> {
    match crate::with(os, |wimp| wimp.icon_bar.create(icon, owner, place))? {
        Ok(handle) => Ok(handle),
        Err(Refused::NoIcon) => Err(os.own_error(crate::own, BAD_ICON, &[])),
        Err(Refused::Full) => Err(os.no_memory()),
    }
}

/// The refusal of an icon made in the bar named by its own handle: it is
/// the Window Manager's, which takes icons onto it only by their places.
pub(crate) fn denied(os: &mut Os<'_>) -> Fail {
    os.own_error(crate::own, WINDOW_DENIED, &[])
}

/// `Wimp_GetWindowState` of the bar into the block at `at`: R3 and R4 its
/// parent and linkage where R2 asks, which it has none of.
pub(crate) fn get_state(
    os: &mut Os<'_>,
    regs: &mut Regs,
    at: u32,
    nested: bool,
) -> Result<(), Fail> {
    let screen = os.desktop_screen();
    let state = crate::with(os, |wimp| {
        let definition = wimp.icon_bar.definition(&screen, behind(wimp));
        let [x0, y0, x1, y1] = definition.visible.words();
        let (sx, sy) = definition.scroll;
        [
            x0,
            y0,
            x1,
            y1,
            sx.cast_unsigned(),
            sy.cast_unsigned(),
            definition.behind,
            definition.flags,
        ]
    })?;
    if nested {
        regs.r[3] = handle::NONE;
        regs.r[4] = 0;
    }
    os.write_words(at, &[window::BAR])?;
    os.write_words(at + 4, &state)
}

/// `Wimp_GetWindowInfo` of the bar into the block at `at`, its icons after
/// it where `with_icons`.
pub(crate) fn get_info(os: &mut Os<'_>, at: u32, with_icons: bool) -> Result<(), Fail> {
    let screen = os.desktop_screen();
    let bytes = crate::with(os, |wimp| {
        let bar = &wimp.icon_bar;
        let icons = if with_icons { bar.icons.len() } else { 0 };
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(window::DEFINITION as usize + icons * icon::BYTES as usize)
            .ok()?;
        bytes.extend_from_slice(&bar.definition(&screen, behind(wimp)).bytes());
        for icon in bar.icons.iter().take(icons) {
            bytes.extend_from_slice(&icon::bytes(Some(&icon.icon)));
        }
        Some(bytes)
    })?;
    let bytes = bytes.ok_or_else(|| os.no_memory())?;
    os.write_words(at, &[window::BAR])?;
    os.write_bytes(at + 4, &bytes)
}

/// `Wimp_GetWindowOutline` of the bar into the block at `at`.
pub(crate) fn get_outline(os: &mut Os<'_>, at: u32) -> Result<(), Fail> {
    let screen = os.desktop_screen();
    let visible = visible_on(&screen);
    let border = screen.furniture.border.cast_signed();
    let outline = Rect::new(
        visible.x0 - border,
        visible.y0 - border,
        visible.x1 + border,
        visible.y1 + border,
    );
    os.write_words(at, &[window::BAR])?;
    os.write_words(at + 4, &outline.words())
}

#[cfg(test)]
#[path = "bar_tests.rs"]
mod tests;
