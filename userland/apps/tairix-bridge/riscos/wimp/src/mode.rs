//! The desktop's screen mode (`plans/RISCOS-EMULATOR.md` decision 13): the
//! TAIRiX desktop's work area at 32 bits a pixel, which TAIRiX sets and no
//! task changes. `Wimp_SetMode` takes only that mode, and then tells every
//! task as genuine RISC OS 5.30 was probed telling them of a mode change:
//! the palette, the desktop font, then the mode.

use alloc::vec::Vec;

use tairix_riscos_arm::psr;
use tairix_riscos_kernel::desktop::DesktopScreen;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::READ_MODE_VARIABLE;
use tairix_riscos_kernel::swi::X;
use tairix_vdu::mode::var::{LOG2_BPP, X_EIG, X_WIND_LIMIT, Y_EIG, Y_WIND_LIMIT};

use crate::message::{FONT_CHANGED, MODE_CHANGE, PALETTE_CHANGE};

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
    let suits = shape(os, regs.r[0])? == Some(desktop_shape(&os.desktop_screen()))
        || match seen {
            Some(screen) => selects(os, regs.r[0], &screen)?,
            None => false,
        };
    if !suits {
        return Err(os.own_error(crate::own, crate::messages::UNSUITABLE_MODE, &[]));
    }
    os.show_desktop()?;
    changed(os)
}

/// Whether `mode` is a selector of the desktop `screen`'s pixels: read from
/// its words, the drivers having no mode for a desktop since changed.
fn selects(os: &mut Os<'_>, mode: u32, screen: &DesktopScreen) -> Result<bool, Fail> {
    /// A selector's first word, its flags' format bits those of the one
    /// format there is.
    const SELECTOR: u32 = 1;
    if mode < 0x100 || !mode.is_multiple_of(4) {
        return Ok(false);
    }
    let mut words = [0; 4];
    os.read_words(mode, &mut words)?;
    Ok(words
        == [
            SELECTOR,
            screen.width,
            screen.height,
            DesktopScreen::LOG2_BPP,
        ])
}

/// [`SHAPE`] of the desktop's mode.
const fn desktop_shape(screen: &DesktopScreen) -> [u32; 5] {
    [
        screen.eig,
        screen.eig,
        DesktopScreen::LOG2_BPP,
        screen.width.saturating_sub(1),
        screen.height.saturating_sub(1),
    ]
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
/// since a poll last looked, every open window kept to it and drawn again
/// and every task told as of a mode change; and, where `task`'s context
/// does not show it yet, made its screen, as a mode change makes it.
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
    }
    let shown = crate::with_tasks(os, |tasks| {
        let task = tasks.task_mut(task)?;
        let was = task.screen?;
        task.screen = Some(now);
        Some(was)
    })?;
    if shown.is_some_and(|was| was != now) {
        os.show_desktop()?;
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
    if !crate::with_tasks(os, |tasks| tasks.notify(&notices, 0))? {
        return Err(os.no_memory());
    }
    crate::redraw::all(os)
}
