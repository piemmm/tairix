//! The caret and keys (`plans/RISCOS-EMULATOR.md` §9.4), as genuine RISC OS
//! 5.30 was probed giving them. A key goes to the window holding the caret:
//! into its writable icon, which the Wimp edits as [`crate::edit`] has it,
//! or to its task as `Key_Pressed`. The caret's task is told as it gains and
//! loses it. The input focus follows the TAIRiX window with the keyboard, a
//! window it comes back to given back the caret it last held there. A key
//! no window takes goes to the windows that take hot keys, each in turn as
//! the last passes it on with `Wimp_ProcessKey`.
//!
//! A writable icon's text is in its task's memory, so the Wimp edits it,
//! and places the caret and the selection a click makes, in that task's own
//! poll.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::coord;
use tairix_riscos_kernel::desktop::wimp::reason::{GAIN_CARET, KEY_PRESSED, LOSE_CARET};
use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::colour::{drawn, Colours, WHITE};
use crate::edit::{self, Selection, Then};
use crate::icon::{flag, Icon};
use crate::input::tell;
use crate::window::Windows;

/// The caret's height's flags: the caret is not drawn; it is drawn in the
/// Wimp colour bits 16 to 23 give, or in that number as a pixel's value.
const INVISIBLE: u32 = 1 << 25;
const COLOURED: u32 = 1 << 26;
const UNTRANSLATED: u32 = 1 << 27;
const COLOUR_SHIFT: u32 = 16;
/// The Wimp colour the caret is drawn in where its height names none.
const RED: usize = 11;
/// A height or a place naming none, for the Wimp to work out.
const WORK_OUT: u32 = u32::MAX;
/// A window's flag asking for the keys no window takes.
const HOT_KEYS: u32 = 1 << 12;
/// The terminator the Wimp writes after a writable icon's text.
pub(crate) const TERMINATOR: u8 = 13;

/// Where the caret is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Caret {
    pub(crate) window: u32,
    /// The icon it is in, -1 for none.
    pub(crate) icon: u32,
    /// Its bottom left in work-area units, its height and flags, and the
    /// place in its icon's text it stands at.
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) height: u32,
    pub(crate) index: i32,
    /// What is selected in its icon's text.
    pub(crate) selection: Option<Selection>,
}

impl Caret {
    /// The window holding the input focus, with no caret drawn.
    const fn unseen(window: u32) -> Self {
        Self {
            window,
            icon: u32::MAX,
            x: 0,
            y: 0,
            height: INVISIBLE,
            index: -1,
            selection: None,
        }
    }

    const fn words(self) -> [u32; 6] {
        [
            self.window,
            self.icon,
            self.x.cast_unsigned(),
            self.y.cast_unsigned(),
            self.height,
            self.index.cast_unsigned(),
        ]
    }

    /// Whether it is drawn, and where in its work area: its x, bottom and
    /// height. A selection is shown in its place.
    pub(crate) const fn drawn(&self) -> Option<[i32; 3]> {
        if self.height & INVISIBLE != 0 || self.selection.is_some() {
            return None;
        }
        Some([self.x, self.y, (self.height & 0xFFFF).cast_signed()])
    }

    /// What it is exclusive-ored onto the screen with, `&BBGGRR00`, as
    /// genuine RISC OS 5.30 draws it: the inverse of its colour, red among
    /// the Wimp's `colours` unless its height names another.
    pub(crate) fn ink(&self, colours: &Colours) -> u32 {
        let named = (self.height >> COLOUR_SHIFT) & 0xFF;
        match (self.height & COLOURED != 0, self.height & UNTRANSLATED != 0) {
            (false, _) => drawn(colours.palette[RED]) ^ WHITE,
            (true, false) => drawn(colours.palette[(named & 15) as usize]) ^ WHITE,
            (true, true) => named << 8,
        }
    }

    /// The window and icon its selection shows in, and what it covers.
    fn shown_selection(&self) -> Option<(u32, u32, core::ops::Range<usize>)> {
        self.selection
            .map(|selection| (self.window, self.icon, selection.range()))
    }

    fn place(&self) -> usize {
        usize::try_from(self.index).unwrap_or(0)
    }
}

/// The caret now `caret`, or nowhere: its task told it lost it, and the new
/// one that it gained it, where they differ; the window it left keeps it; an
/// icon whose selection shows otherwise now drawn again.
fn set(os: &mut Os<'_>, caret: Option<Caret>) -> Result<(), Fail> {
    let (was, owners) = crate::with(os, |wimp| {
        let was = core::mem::replace(&mut wimp.caret, caret);
        if let Some(left) = was.filter(|left| caret.is_none_or(|now| now.window != left.window)) {
            if let Some(window) = wimp.windows.get_mut(left.window) {
                window.kept_caret = Some(left);
            }
        }
        let (before, after) = (
            was.and_then(|was| was.shown_selection()),
            caret.and_then(|now| now.shown_selection()),
        );
        if before != after {
            for (window, icon, _) in [before, after].into_iter().flatten() {
                if let Some(shown) = wimp.windows.get_mut(window) {
                    if let Some(held) = shown.icon(icon) {
                        shown.invalid.add(held.bbox, shown.extent);
                    }
                }
            }
        }
        let owner = |caret: Option<Caret>| {
            caret
                .and_then(|caret| wimp.windows.get(caret.window))
                .map(|window| window.owner)
        };
        let owners = (owner(was), owner(caret));
        wimp.windows.changed();
        (was, owners)
    })?;
    if owners.0 != owners.1 {
        if let Some(lost) = was {
            tell(os, lost.window, LOSE_CARET, &lost.words())?;
        }
        if let Some(gained) = caret {
            tell(os, gained.window, GAIN_CARET, &gained.words())?;
        }
    }
    Ok(())
}

/// `Wimp_SetCaretPosition`: the caret put in window R0 and icon R1, at R2
/// and R3 with R4's height and flags, at R5 in the icon's text. In a text
/// icon, as genuine RISC OS 5.30 was probed placing it: R5 -1 has the place
/// nearest R2 found, and the caret is set where that or R5 puts it unless
/// both R4 and R5 are given. No caret for window -1. A selection in the
/// same icon stays.
pub(crate) fn set_position(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let window = regs.r[0];
    if window == u32::MAX {
        return set(os, None);
    }
    let icon = regs.r[1];
    let (found, current) = (
        icon_of_window(os, window, icon)?,
        crate::with(os, |wimp| wimp.caret)?,
    );
    let kept = current
        .filter(|caret| (caret.window, caret.icon) == (window, icon))
        .and_then(|caret| caret.selection);
    let mut caret = Caret {
        window,
        icon,
        x: coord(regs.r[2]),
        y: coord(regs.r[3]),
        height: regs.r[4],
        index: regs.r[5].cast_signed(),
        selection: None,
    };
    let worked_out = regs.r[4] == WORK_OUT || regs.r[5] == WORK_OUT;
    if let Some((held, area)) = found.filter(|(held, _)| worked_out && held.flags & flag::TEXT != 0)
    {
        let length = text_of(os, &held)?.map_or(0, |text| text.len());
        let index = if regs.r[5] == WORK_OUT {
            crate::render::index_at(os, &held, area, caret.x)?
        } else {
            (regs.r[5] as usize).min(length)
        };
        if let Some([x, y, height]) = crate::render::caret_in(os, &held, area, index)? {
            caret = Caret {
                x,
                y,
                height: height.cast_unsigned(),
                index: i32::try_from(index).unwrap_or(i32::MAX),
                ..caret
            };
        }
    }
    caret.selection = kept.map(|selection| Selection::facing(selection.range(), caret.place()));
    set(os, Some(caret))
}

/// `Wimp_GetCaretPosition`: R1's block where the caret is, window -1 for
/// none.
pub(crate) fn get_position(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let caret = crate::with(os, |wimp| wimp.caret)?;
    let words = caret.map_or([u32::MAX, u32::MAX, 0, 0, 0, u32::MAX], Caret::words);
    os.write_words(regs.r[1], &words)
}

/// Icon `icon` of window `window`, and the sprite area its sprites are
/// looked for in: none where the icon is gone, the window's refusal where it
/// is.
fn icon_of_window(os: &mut Os<'_>, window: u32, icon: u32) -> Result<Option<(Icon, u32)>, Fail> {
    crate::window::with_window(os, window, |window| {
        Some((window.icon(icon)?, window.sprite_area))
    })
}

/// Icon `icon` of window `window`, and the sprite area its sprites are
/// looked for in: none where either is gone.
fn icon_of(os: &mut Os<'_>, window: u32, icon: u32) -> Result<Option<(Icon, u32)>, Fail> {
    crate::with(os, |wimp| {
        let window = wimp.windows.get(window)?;
        Some((window.icon(icon)?, window.sprite_area))
    })
}

/// `held`'s text, as the Wimp draws it: none for an icon that is not text.
fn text_of(os: &mut Os<'_>, held: &Icon) -> Result<Option<Vec<u8>>, Fail> {
    if held.flags & flag::TEXT == 0 {
        return Ok(None);
    }
    if held.flags & flag::INDIRECTED == 0 {
        return Ok(Some(crate::render::inline_text(held.data)));
    }
    crate::render::indirected_text(os, held).map(Some)
}

/// The most text writable icon `held` takes: its buffer's size less its
/// terminator, no more than the Wimp edits; none for one whose text is not
/// in a buffer of its own.
pub(crate) fn room_of(held: &Icon) -> Option<usize> {
    (held.flags & flag::INDIRECTED != 0).then(|| {
        (held.data[2] as usize)
            .saturating_sub(1)
            .min(crate::render::TEXT_MOST)
    })
}

/// The window a key typed now goes to: the caret's, or else the first that
/// takes hot keys.
pub(crate) fn keys_window(windows: &Windows, caret: Option<Caret>) -> Option<u32> {
    caret.map_or_else(|| hot_key_window(windows, None), |caret| Some(caret.window))
}

/// The first window that takes hot keys after `after` in the stack, from
/// the front for none, each top-level window's nested windows before it.
fn hot_key_window(windows: &Windows, after: Option<u32>) -> Option<u32> {
    let mut order = Vec::new();
    for &top in windows.stack() {
        windows.tree_order(top, &mut order)?;
    }
    let from = after
        .and_then(|after| order.iter().position(|&open| open == after))
        .map_or(0, |at| at + 1);
    order.iter().skip(from).copied().find(|&open| {
        windows
            .get(open)
            .is_some_and(|window| window.flags & HOT_KEYS != 0)
    })
}

/// A key typed, in the poll of the task of the window the keys go to: into
/// the caret's writable icon, given the caret's task, or offered to the
/// windows that take hot keys where there is no caret.
pub(crate) fn typed(os: &mut Os<'_>, code: u32) -> Result<(), Fail> {
    let caret = crate::with(os, |wimp| wimp.caret)?;
    let Some(caret) = caret else {
        return offer(os, code, None);
    };
    match icon_of(os, caret.window, caret.icon)? {
        Some((held, area)) if held.writable() => edited(os, caret, (&held, area), code),
        _ => key_pressed(os, caret, code),
    }
}

/// Key `code` typed into the writable icon the caret, `before`, is in: the
/// text written back and drawn again where it changed, the caret put where
/// the key leaves it, and the task given what it is given, with the caret
/// as it stood before.
fn edited(
    os: &mut Os<'_>,
    before: Caret,
    (held, area): (&Icon, u32),
    code: u32,
) -> Result<(), Fail> {
    let Some(room) = room_of(held) else {
        return key_pressed(os, before, code);
    };
    let Some(mut text) = crate::render::whole_text(os, held)? else {
        return key_pressed(os, before, code);
    };
    // A buffer its text fills holds no terminator: the last byte goes to it.
    text.truncate(room);
    let validation = crate::validation::of_icon(os, held)?;
    let rules = edit::Rules {
        room,
        allowed: validation.allowed,
        keys: validation.keys,
    };
    let mut field = edit::Field {
        text: &mut text,
        index: before.place(),
        selection: before.selection,
    };
    let keyed = edit::key(&mut field, code, rules).map_err(|_| os.no_memory())?;
    let (index, selection) = (field.index, field.selection);
    let target = match keyed.then {
        Then::Stays => None,
        Then::Next { wrap } => neighbour(os, before.window, before.icon, true, wrap)?,
        Then::Previous => neighbour(os, before.window, before.icon, false, true)?,
    };
    if keyed.told || (keyed.then != Then::Stays && target.is_none()) {
        key_pressed(os, before, code)?;
    }
    if keyed.changed {
        text.try_reserve(1).map_err(|_| os.no_memory())?;
        text.push(TERMINATOR);
        os.write_bytes(held.data[0], &text)?;
        crate::window::with_window(os, before.window, |shown| {
            shown.invalid.add(held.bbox, shown.extent);
        })?;
    }
    if let Some((icon, next)) = target {
        let end = text_of(os, &next)?.map_or(0, |text| text.len());
        return place(os, before.window, icon, (&next, area), end, None);
    }
    place(
        os,
        before.window,
        before.icon,
        (held, area),
        index,
        selection,
    )
}

/// The writable icon after icon `from` of window `window`, or before it
/// where not `forward`, round from the end where `wrap`: none where there is
/// none. Shaded icons take no caret.
fn neighbour(
    os: &mut Os<'_>,
    window: u32,
    from: u32,
    forward: bool,
    wrap: bool,
) -> Result<Option<(u32, Icon)>, Fail> {
    crate::with(os, |wimp| {
        let shown = wimp.windows.get(window)?;
        let count = shown.icons.len();
        let from = (from as usize).min(count);
        let takes = |n: usize| {
            let held = shown.icon(crate::len32(n))?;
            (held.writable() && held.flags & flag::SHADED == 0).then(|| (crate::len32(n), held))
        };
        if forward {
            let round = if wrap { 0..from + 1 } else { 0..0 };
            (from + 1..count).chain(round).find_map(takes)
        } else {
            let round = if wrap { from..count } else { 0..0 };
            (0..from).rev().chain(round.rev()).find_map(takes)
        }
    })
}

fn key_pressed(os: &mut Os<'_>, caret: Caret, code: u32) -> Result<(), Fail> {
    let mut words = [0; 7];
    words[..6].copy_from_slice(&caret.words());
    words[6] = code;
    crate::with(os, |wimp| wimp.input.not_menu_click())?;
    tell(os, caret.window, KEY_PRESSED, &words)
}

/// Key `code` offered to the next window after `after` in the stack that
/// takes hot keys, the first for none; given to none where there is none.
fn offer(os: &mut Os<'_>, code: u32, after: Option<u32>) -> Result<(), Fail> {
    let next = crate::with(os, |wimp| hot_key_window(&wimp.windows, after))?;
    let Some(window) = next else {
        return crate::with(os, |wimp| wimp.offering = None);
    };
    crate::with(os, |wimp| wimp.offering = Some((code, window)))?;
    key_pressed(os, Caret::unseen(window), code)
}

/// `Wimp_ProcessKey`: key R0, which the caller's task does not take, offered
/// to the next window that takes hot keys.
pub(crate) fn process_key(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let after = crate::with(os, |wimp| {
        wimp.offering.filter(|&(code, _)| code == regs.r[0])
    })?;
    offer(os, regs.r[0], after.map(|(_, window)| window))
}

/// The keyboard now with window `window`, -1 for none of the session's: the
/// caret it last held there given it, or the input focus with none drawn.
pub(crate) fn focused(os: &mut Os<'_>, window: u32) -> Result<(), Fail> {
    let (current, kept) = crate::with(os, |wimp| {
        (
            wimp.caret,
            wimp.windows.get(window).map(|held| held.kept_caret),
        )
    })?;
    let Some(kept) = kept else {
        return Ok(());
    };
    if current.is_some_and(|caret| caret.window == window) {
        return Ok(());
    }
    set(os, Some(kept.unwrap_or(Caret::unseen(window))))
}

/// A press at `(x, y)` of window `window`'s work area, whose button type takes
/// the input focus: the caret there, unseen.
pub(crate) fn taken(os: &mut Os<'_>, window: u32, (x, y): (i32, i32)) -> Result<(), Fail> {
    set(
        os,
        Some(Caret {
            x,
            y,
            ..Caret::unseen(window)
        }),
    )
}

/// A Select press `x` across the work area of writable icon `icon` of
/// window `window`: the caret put nearest it, nothing selected.
pub(crate) fn place_nearest(os: &mut Os<'_>, window: u32, icon: u32, x: i32) -> Result<(), Fail> {
    let Some((held, area)) = icon_of(os, window, icon)? else {
        return Ok(());
    };
    let index = crate::render::index_at(os, &held, area, x)?;
    place(os, window, icon, (&held, area), index, None)
}

/// A drag to `x` across the work area of writable icon `icon` of window
/// `window`, or an Adjust click there: the text selected from the caret to
/// the place nearest it. Where the caret is not in the icon, it is put there.
pub(crate) fn extend_to(os: &mut Os<'_>, window: u32, icon: u32, x: i32) -> Result<(), Fail> {
    let caret = crate::with(os, |wimp| wimp.caret)?
        .filter(|caret| (caret.window, caret.icon) == (window, icon));
    let (Some(caret), Some((held, area))) = (caret, icon_of(os, window, icon)?) else {
        return place_nearest(os, window, icon, x);
    };
    let moving = crate::render::index_at(os, &held, area, x)?;
    let anchor = caret.place();
    let selection = (anchor != moving).then_some(Selection { anchor, moving });
    set(os, Some(Caret { selection, ..caret }))
}

/// A double click `x` across the work area of writable icon `icon` of
/// window `window`: the word there selected, the caret where it fell.
pub(crate) fn select_word(os: &mut Os<'_>, window: u32, icon: u32, x: i32) -> Result<(), Fail> {
    let Some((held, area)) = icon_of(os, window, icon)? else {
        return Ok(());
    };
    let index = crate::render::index_at(os, &held, area, x)?;
    let text = text_of(os, &held)?.unwrap_or_default();
    let word = edit::word_at(&text, index);
    let selection = (!word.is_empty()).then(|| Selection::facing(word, index));
    place(os, window, icon, (&held, area), index, selection)
}

/// The caret put at `index` in icon `icon`'s text, `selection` with it.
fn place(
    os: &mut Os<'_>,
    window: u32,
    icon: u32,
    (held, area): (&Icon, u32),
    index: usize,
    selection: Option<Selection>,
) -> Result<(), Fail> {
    let Some([x, y, height]) = crate::render::caret_in(os, held, area, index)? else {
        return Ok(());
    };
    set(
        os,
        Some(Caret {
            window,
            icon,
            x,
            y,
            height: height.cast_unsigned(),
            index: i32::try_from(index).unwrap_or(i32::MAX),
            selection,
        }),
    )
}

/// The window a caret or the input focus was in gone.
pub(crate) fn forget(os: &mut Os<'_>, window: u32) -> Result<(), Fail> {
    let held = crate::with(os, |wimp| {
        wimp.caret.is_some_and(|caret| caret.window == window)
    })?;
    if held {
        set(os, None)?;
    }
    Ok(())
}
