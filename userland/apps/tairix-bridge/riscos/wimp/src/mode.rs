//! The desktop's screen mode (`plans/RISCOS-EMULATOR.md` decision 13): the
//! TAIRiX desktop's work area, which TAIRiX sets and no task changes, at
//! any depth the desktop is shown at. `Wimp_SetMode` takes only that
//! mode, the depth it names being the one its caller sees the desktop at
//! from then on, and then tells every task as genuine RISC OS 5.30 was
//! probed telling them of a mode change: the palette, the desktop font, then
//! the mode.

use alloc::vec::Vec;

use tairix_riscos_arm::psr;
use tairix_riscos_kernel::desktop::{Depth, DesktopScreen};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::READ_MODE_VARIABLE;
use tairix_riscos_kernel::swi::X;
use tairix_vdu::code::Control;
use tairix_vdu::mode::var::{LOG2_BPP, X_EIG, X_WIND_LIMIT, Y_EIG, Y_WIND_LIMIT};

use crate::message::{FONT_CHANGED, MODE_CHANGE, PALETTE_CHANGE};

/// Text put at the graphics cursor, as RISC OS 5.30's Wimp was probed leaving
/// a task's drivers once it first polls, sets the desktop's mode or closes its
/// command window, and in each rectangle it draws and after the last.
pub(crate) const TEXT_AT_GRAPHICS: &[u8] = &[Control::TextAtGraphics as u8];
/// That, with both windows the whole screen.
pub(crate) const WHOLE_SCREEN: &[u8] =
    &[Control::DefaultWindows as u8, Control::TextAtGraphics as u8];

/// The mode variables that make a mode the desktop's: its eigen factors,
/// its depth, and its last column and row.
const SHAPE: [u32; 5] = [X_EIG, Y_EIG, LOG2_BPP, X_WIND_LIMIT, Y_WIND_LIMIT];

/// `Wimp_SetMode`: mode R0, a number or a selector, taken where it is the
/// desktop's and refused as unsuitable for the desktop otherwise. A task
/// that took a mode of its own puts the desktop back by it, naming the
/// desktop's as it last saw it where that has changed since; its context
/// shows the desktop as it is now.
pub(crate) fn set_mode(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let context = os.context();
    let seen = crate::with_tasks(os, |tasks| {
        let task = tasks.handle_of(context)?;
        tasks.task(task)?.screen
    })?;
    let named = shape(os, regs.r[0])?;
    let now = os.desktop_screen();
    let depth = depth_where(|depth| named == Some(desktop_shape(&now, depth)));
    let depth = match (depth, seen) {
        (None, Some(screen)) => selected(os, regs.r[0], &screen)?,
        (depth, _) => depth,
    };
    let Some(depth) = depth else {
        return Err(os.own_error(crate::own, crate::messages::UNSUITABLE_MODE, &[]));
    };
    set_depth(os, depth)
}

/// The caller shown the desktop at `depth`, and every task told as of a mode
/// change.
fn set_depth(os: &mut Os<'_>, depth: Depth) -> Result<(), Fail> {
    os.set_desktop_depth(depth)?;
    show(os)?;
    os.write_text(TEXT_AT_GRAPHICS)?;
    changed(os)
}

/// The caller, a task beginning to poll, shown the desktop in as many colours
/// as it has had to show since it last did, as its user would have changed
/// the mode for it: software given sixteen by its age may be made to paint in
/// 256. It goes on in what it sees where there is no memory for more.
pub(crate) fn deepen(os: &mut Os<'_>) -> Result<(), Fail> {
    let Some(depth) = os.take_wanted_depth() else {
        return Ok(());
    };
    match set_depth(os, depth) {
        Err(Fail::Error(_)) => Ok(()),
        set => set,
    }
}

/// The depth of the desktop's that `suits`, if any does.
fn depth_where(suits: impl Fn(Depth) -> bool) -> Option<Depth> {
    Depth::ALL.into_iter().find(|&depth| suits(depth))
}

/// The depth `mode` shows the desktop `screen` at, where it is a selector of
/// its pixels: read from its words, the drivers having no mode for a desktop
/// since changed.
fn selected(os: &mut Os<'_>, mode: u32, screen: &DesktopScreen) -> Result<Option<Depth>, Fail> {
    /// A selector's first word, its flags' format bits those of the one
    /// format there is.
    const SELECTOR: u32 = 1;
    if mode < 0x100 || !mode.is_multiple_of(4) {
        return Ok(None);
    }
    let mut words = [0; 4];
    os.read_words(mode, &mut words)?;
    let selector = |depth: Depth| [SELECTOR, screen.width, screen.height, depth.log2_bpp()];
    Ok(depth_where(|depth| words == selector(depth)))
}

/// [`SHAPE`] of the desktop's mode at `depth`.
const fn desktop_shape(screen: &DesktopScreen, depth: Depth) -> [u32; 5] {
    [
        screen.eig,
        screen.eig,
        depth.log2_bpp(),
        screen.width.saturating_sub(1),
        screen.height.saturating_sub(1),
    ]
}

/// The current context's screen made the desktop's, the pointer on it.
pub(crate) fn show(os: &mut Os<'_>) -> Result<(), Fail> {
    os.show_desktop()?;
    crate::pointer::on_desktop(os)
}

/// What of mode `mode` the desktop's must match; a mode with no such
/// variables matching none.
fn shape(os: &mut Os<'_>, mode: u32) -> Result<Option<[u32; 5]>, Fail> {
    let mut values = [0; 5];
    for (value, variable) in values.iter_mut().zip(SHAPE) {
        let mut read = Regs::default();
        read.r[..2].copy_from_slice(&[mode, variable]);
        os.perform(X | READ_MODE_VARIABLE, &mut read)?;
        if read.flag(psr::C) {
            return Ok(None);
        }
        *value = read.r[2];
    }
    Ok(Some(values))
}

/// The desktop's screen followed at task `task`'s poll: where it changed
/// since a poll last looked, every open window drawn again and every task
/// told as of a mode change, then asked to open its windows; and, where
/// `task`'s context does not show it yet, made its screen, as a mode change
/// makes it.
pub(crate) fn follow_desktop_screen(os: &mut Os<'_>, task: u32) -> Result<(), Fail> {
    let now = os.desktop_screen();
    if crate::with(os, |wimp| core::mem::replace(&mut wimp.screen_seen, now))? != now {
        crate::with(os, |wimp| wimp.icon_bar.follow(&now))?;
        let mut open = Vec::new();
        let listed = crate::with(os, |wimp| {
            wimp.windows
                .all()
                .filter(|window| window.is_open())
                .all(|window| tairix_util::fallible::push(&mut open, window.handle))
        })?;
        if !listed {
            return Err(os.no_memory());
        }
        for handle in open {
            crate::window::reopen_in_place(os, handle)?;
        }
        changed(os)?;
        crate::shown::ask_all_again(os)?;
    }
    let shown = crate::with_tasks(os, |tasks| {
        let task = tasks.task_mut(task)?;
        let was = task.screen?;
        task.screen = Some(now);
        Some(was)
    })?;
    if shown.is_some_and(|was| was != now) {
        show(os)?;
        os.write_text(TEXT_AT_GRAPHICS)?;
    }
    Ok(())
}

/// Every task told the mode changed, in genuine RISC OS 5.30's order, and
/// every window drawn again.
pub(crate) fn changed(os: &mut Os<'_>) -> Result<(), Fail> {
    let font = crate::render::desktop_font_handle(os)?.to_le_bytes();
    let notices = [
        (PALETTE_CHANGE, &[][..]),
        (FONT_CHANGED, &font[..]),
        (MODE_CHANGE, &[][..]),
    ];
    let told = crate::with_tasks(os, |tasks| {
        let told = tasks.notify(&notices, 0);
        if told {
            tasks.poll_afresh();
        }
        told
    })?;
    if !told {
        return Err(os.no_memory());
    }
    crate::redraw::all(os)
}
