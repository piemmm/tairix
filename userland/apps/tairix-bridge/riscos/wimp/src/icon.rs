//! The Wimp's icons (`plans/RISCOS-EMULATOR.md` §9.4): a window's, numbered
//! from nought within it, and the icon bar's, numbered in the one list every
//! task's icon-bar icons share, as RISC OS 5 numbers them. A deleted icon
//! keeps its place and its block, its flags marked deleted, until no icon
//! after it is left, as RISC OS 5.30 keeps one; the lowest deleted icon's
//! number is the next taken. An icon is drawn again whenever what
//! shows of it changes. RISC OS 5 refuses no icon number: one that names no
//! icon changes nothing here, and reads back as a deleted icon.

use alloc::vec::Vec;

use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::rect::Rect;

/// An icon block's bytes: its box, flags and data.
pub(crate) const BYTES: u32 = 32;
/// Where an icon block holds its flags and its data, in bytes.
pub(crate) const FLAGS_AT: u32 = 16;
pub(crate) const DATA_AT: u32 = 20;
/// The window handles that name the icon bar: its right side and its left.
pub(crate) const BAR_RIGHT: u32 = u32::MAX;
pub(crate) const BAR_LEFT: u32 = u32::MAX - 1;
/// The most icons the icon bar holds: a bound on what tasks may make the
/// session keep.
const BAR_MOST: usize = 1024;

/// The flags of an icon block.
pub(crate) use tairix_riscos_kernel::desktop::wimp::icon as flag;

/// An icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Icon {
    /// Its box, in its window's work-area units.
    pub(crate) bbox: Rect,
    pub(crate) flags: u32,
    pub(crate) data: [u32; 3],
}

impl Icon {
    /// Whether it is deleted: its place kept, its block with it, until no
    /// icon after it is left, as RISC OS 5.30 keeps one.
    pub(crate) const fn deleted(&self) -> bool {
        self.flags & flag::DELETED != 0
    }

    /// Whether its text is one the Wimp edits: an indirected text icon of a
    /// writable button type.
    pub(crate) const fn writable(&self) -> bool {
        let kind = (self.flags & flag::BUTTON) >> flag::BUTTON_SHIFT;
        self.flags & flag::TEXT != 0
            && self.flags & flag::INDIRECTED != 0
            && matches!(
                kind,
                crate::input::kind::WRITABLE | crate::input::kind::WRITABLE_DRAG
            )
    }
}

/// The icon block at `at`.
pub(crate) fn read(os: &mut Os<'_>, at: u32) -> Result<Icon, Fail> {
    let mut words = [0; 8];
    os.read_words(at, &mut words)?;
    let (flags, data) = (FLAGS_AT as usize / 4, DATA_AT as usize / 4);
    Ok(Icon {
        bbox: Rect::from_words([words[0], words[1], words[2], words[3]]),
        flags: words[flags] & !flag::DELETED,
        data: [words[data], words[data + 1], words[data + 2]],
    })
}

/// The bytes of `icon`'s block; for none, past a window's last icon, a
/// deleted icon's of nothing.
pub(crate) fn bytes(icon: Option<&Icon>) -> [u8; BYTES as usize] {
    let mut out = [0; BYTES as usize];
    let words = icon.map_or([0, 0, 0, 0, flag::DELETED, 0, 0, 0], |icon| {
        let [x0, y0, x1, y1] = icon.bbox.words();
        [
            x0,
            y0,
            x1,
            y1,
            icon.flags,
            icon.data[0],
            icon.data[1],
            icon.data[2],
        ]
    });
    for (n, word) in words.into_iter().enumerate() {
        out[4 * n..4 * n + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// An icon on the icon bar.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BarIcon {
    pub(crate) icon: Icon,
    /// The task it is the icon of.
    pub(crate) owner: u32,
}

/// The icon bar's icons, by their numbers.
pub(crate) struct IconBar(Vec<Option<BarIcon>>);

impl IconBar {
    pub(crate) const fn new() -> Self {
        Self(Vec::new())
    }

    pub(crate) fn get(&self, handle: u32) -> Option<&BarIcon> {
        self.0.get(handle as usize)?.as_ref()
    }

    pub(crate) fn get_mut(&mut self, handle: u32) -> Option<&mut BarIcon> {
        self.0.get_mut(handle as usize)?.as_mut()
    }

    fn add(&mut self, icon: BarIcon) -> Option<u32> {
        let at = match self.0.iter().position(Option::is_none) {
            Some(at) => at,
            None if self.0.len() < BAR_MOST => {
                self.0.try_reserve(1).ok()?;
                self.0.push(None);
                self.0.len() - 1
            }
            None => return None,
        };
        self.0[at] = Some(icon);
        Some(crate::len32(at))
    }

    fn remove(&mut self, handle: u32) {
        if let Some(icon) = self.0.get_mut(handle as usize) {
            *icon = None;
        }
    }

    /// Every icon of task `owner` gone, as its closing takes them.
    pub(crate) fn remove_owned(&mut self, owner: u32) {
        for icon in &mut self.0 {
            icon.take_if(|icon| icon.owner == owner);
        }
    }
}

/// Whether `window` names the icon bar.
pub(crate) const fn is_bar(window: u32) -> bool {
    window == BAR_RIGHT || window == BAR_LEFT
}

/// `Wimp_CreateIcon`: R1's block, a window and an icon, the icon made in it:
/// R0 its number.
pub(crate) fn create(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let Some(owner) = crate::caller_task(os)? else {
        return Err(crate::not_here(os));
    };
    let window = os.read_word(regs.r[1])?;
    let icon = read(os, regs.r[1] + 4)?;
    if is_bar(window) {
        let bar = BarIcon { icon, owner };
        let made = crate::with(os, |wimp| wimp.icon_bar.add(bar))?;
        regs.r[0] = made.ok_or_else(|| os.no_memory())?;
        return Ok(());
    }
    grow_workspace(os, window)?;
    let made = crate::window::with_window(os, window, |window| {
        let at = match window.icons.iter().position(Icon::deleted) {
            Some(at) => {
                window.icons[at] = icon;
                at
            }
            None if window.icons.len() < window.workspace.icons => {
                window.icons.try_reserve(1).ok()?;
                window.icons.push(icon);
                window.icons.len() - 1
            }
            None => return None,
        };
        let extent = window.extent;
        window.invalid.add(icon.bbox, extent);
        Some(crate::len32(at))
    })?;
    regs.r[0] = made.ok_or_else(|| os.no_memory())?;
    Ok(())
}

/// Room for one more icon in `window`'s block of the RMA where it has none
/// left, as a RISC OS Wimp extends a window's block for a new icon: the RMA's
/// "full" error where it cannot.
fn grow_workspace(os: &mut Os<'_>, window: u32) -> Result<(), Fail> {
    let full = crate::window::with_window(os, window, |window| {
        let free =
            window.icons.iter().any(Icon::deleted) || window.icons.len() < window.workspace.icons;
        (!free && window.icons.len() < crate::window::ICONS_MOST).then_some(window.workspace)
    })?;
    let Some(workspace) = full else {
        return Ok(());
    };
    let mut extend = Regs::default();
    extend.r[0] = tairix_riscos_kernel::swi::os::module::EXTEND;
    extend.r[2] = workspace.block;
    extend.r[3] = BYTES;
    os.perform(
        tairix_riscos_kernel::swi::X | tairix_riscos_kernel::swi::os::MODULE,
        &mut extend,
    )?;
    crate::window::with_window(os, window, |window| {
        window.workspace = crate::window::Workspace {
            block: extend.r[2],
            icons: workspace.icons + 1,
        };
    })
}

/// `Wimp_DeleteIcon`: R1's block's window and icon, the icon gone.
pub(crate) fn delete(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let mut block = [0; 2];
    os.read_words(regs.r[1], &mut block)?;
    let [window, handle] = block;
    if is_bar(window) {
        return crate::with(os, |wimp| wimp.icon_bar.remove(handle));
    }
    crate::window::with_window(os, window, |window| {
        let extent = window.extent;
        if let Some(icon) = window.icons.get_mut(handle as usize) {
            if !icon.deleted() {
                icon.flags |= flag::DELETED;
                window.invalid.add(icon.bbox, extent);
            }
        }
        // Trailing deleted icons' places go, as RISC OS 5's do.
        while window.icons.last().is_some_and(Icon::deleted) {
            window.icons.pop();
        }
    })
}

/// `Wimp_SetIconState`: R1's block's window and icon, its flags cleared of
/// the third word's bits then those of the second word toggled, and drawn
/// again whether or not they changed, as RISC OS 5.30 draws an indirected
/// icon's new text.
pub(crate) fn set_state(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let mut block = [0; 4];
    os.read_words(regs.r[1], &mut block)?;
    let [window, handle, eor, clear] = block;
    // A deleted icon's flags change as genuine RISC OS 5.30 changes them,
    // and it stays deleted.
    let changed = |flags: u32| ((flags & !clear) ^ eor) & !flag::DELETED | flags & flag::DELETED;
    if is_bar(window) {
        return crate::with(os, |wimp| {
            if let Some(icon) = wimp.icon_bar.get_mut(handle) {
                icon.icon.flags = changed(icon.icon.flags);
            }
        });
    }
    let caller = crate::caller_task(os)?;
    let redrawn = crate::window::with_window(os, window, |window| {
        let (extent, owner) = (window.extent, window.owner);
        let icon = window.icons.get_mut(handle as usize)?;
        icon.flags = changed(icon.flags);
        let bbox = icon.bbox;
        if icon.deleted() {
            return None;
        }
        // Its data is in its task's memory, which only that task's call reaches.
        if draws_at_once(icon.flags) && caller == Some(owner) {
            return Some(bbox);
        }
        window.invalid.add(bbox, extent);
        None
    })?;
    redrawn.map_or(Ok(()), |bbox| crate::redraw::draw_box(os, window, bbox))
}

/// Whether an icon of `flags` is drawn again at once, as RISC OS 5.30 draws
/// it: one filled that needs no help. Another's box is left to its task to
/// draw, whose background shows through it.
const fn draws_at_once(flags: u32) -> bool {
    flags & flag::FILLED != 0 && flags & flag::NEEDS_HELP == 0
}

/// `Wimp_GetIconState`: R1's block's window and icon, its block after them.
pub(crate) fn get_state(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let at = regs.r[1];
    let mut block = [0; 2];
    os.read_words(at, &mut block)?;
    let [window, handle] = block;
    let icon = if is_bar(window) {
        crate::with(os, |wimp| wimp.icon_bar.get(handle).map(|bar| bar.icon))?
    } else {
        crate::window::with_window(os, window, |window| {
            window.icons.get(handle as usize).copied()
        })?
    };
    os.write_bytes(at + 8, &bytes(icon.as_ref()))
}

/// `Wimp_WhichIcon`: the icons of window R0 whose flags R2 masks to R3's,
/// listed at R1 by number, -1 after them.
pub(crate) fn which(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (window, at, mask, settings) = (regs.r[0], regs.r[1], regs.r[2], regs.r[3]);
    let found = crate::window::with_window(os, window, |window| {
        let mut found = Vec::new();
        found.try_reserve_exact(window.icons.len() + 1).ok()?;
        found.extend(
            (0..)
                .zip(&window.icons)
                .filter(|(_, icon)| icon.flags & mask == settings & mask)
                .map(|(n, _)| n),
        );
        found.push(u32::MAX);
        Some(found)
    })?;
    let found = found.ok_or_else(|| os.no_memory())?;
    os.write_words(at, &found)
}

/// `Wimp_ResizeIcon`: icon R1 of window R0 given R2 to R5's box.
pub(crate) fn resize(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (window, handle) = (regs.r[0], regs.r[1]);
    let bbox = Rect::from_words([regs.r[2], regs.r[3], regs.r[4], regs.r[5]]);
    if is_bar(window) {
        return crate::with(os, |wimp| {
            if let Some(icon) = wimp.icon_bar.get_mut(handle) {
                icon.icon.bbox = bbox;
            }
        });
    }
    crate::window::with_window(os, window, |window| {
        let extent = window.extent;
        let Some(icon) = window.icons.get_mut(handle as usize) else {
            return;
        };
        let was = icon.bbox;
        icon.bbox = bbox;
        window.invalid.add(was, extent);
        window.invalid.add(bbox, extent);
    })
}

/// How a click or the pointer changes an icon's selection, as genuine RISC
/// OS 5.30 was probed changing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choosing {
    /// Select on a radio icon: it selected, the rest of its exclusive
    /// selection group deselected; in no group, it toggled.
    Select,
    /// Adjust on a radio icon: it toggled, the rest of its group deselected
    /// as it comes on unless its flags keep them.
    Adjust,
    /// The pointer over a menu icon, or gone from it: it selected while the
    /// pointer is there, the rest of its group deselected as it comes on.
    Lit(bool),
}

/// Icon `icon` of window `window` chosen as `choosing` has it, each icon
/// whose selection changed drawn again.
pub(crate) fn choose(
    os: &mut Os<'_>,
    window: u32,
    icon: u32,
    choosing: Choosing,
) -> Result<(), Fail> {
    crate::window::with_window(os, window, |shown| {
        let Some(held) = shown.icon(icon) else {
            return;
        };
        let group = held.flags & flag::ESG;
        let was = held.flags & flag::SELECTED != 0;
        let (now, alone) = match choosing {
            Choosing::Select if group == 0 => (!was, true),
            Choosing::Select => (true, false),
            Choosing::Adjust => (!was, held.flags & flag::KEEP_ESG != 0),
            Choosing::Lit(lit) => (lit, false),
        };
        let extent = shown.extent;
        for (n, other) in shown.icons.iter_mut().enumerate() {
            if other.deleted() {
                continue;
            }
            let selected = if crate::len32(n) == icon {
                now
            } else if now && !alone && group != 0 && other.flags & flag::ESG == group {
                false
            } else {
                continue;
            };
            let flags = if selected {
                other.flags | flag::SELECTED
            } else {
                other.flags & !flag::SELECTED
            };
            if flags != other.flags {
                other.flags = flags;
                shown.invalid.add(other.bbox, extent);
            }
        }
    })
}
