//! Screen memory (`plans/RISCOS-EMULATOR.md` §3, §8, §12): dynamic area 2,
//! each context's own at the layout's screen place, mapped twice so a screen
//! turned by a hardware scroll reads on unbroken past its end; its banks,
//! the one the drivers write and the one shown; and the area's handler,
//! which keeps the current screen's banks from being taken away. In machine
//! mode the area lies below the layout's screen end on the frames from zero,
//! as video DMA finds it, and physically mapped RAM, which follows it, is
//! what a turned screen reads on into.
//!
//! A screen showing the desktop's mode holds the desktop's own screen
//! memory instead, one area every Wimp task's context shares: the virtual
//! screen its windows are drawn on (decision 13).

use tairix_riscos_arm::mmu::PAGE_SIZE;
use tairix_riscos_kernel::desktop::DesktopScreen;
use tairix_riscos_kernel::memory::handler_reason as reason;
use tairix_riscos_kernel::memory::layout::ScreenPlace;
use tairix_riscos_kernel::memory::{AreaFlags, Bits, Create};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::CHANGE_DYNAMIC_AREA;
use tairix_riscos_kernel::swi::X;
use tairix_vdu::mode::Flags;

use crate::canvas::Canvas;
use crate::mode::Format;
use crate::select::Spec;
use crate::state::{read, Vdu};

pub(crate) use tairix_riscos_kernel::memory::SCREEN as AREA;
/// Its flags: the kernel maps it twice or, a machine's, once.
const AREA_FLAGS: u32 = AreaFlags::NOT_CACHEABLE | AreaFlags::NEEDS_SPECIFIC_PAGES;
/// The desktop's: mapped once, since the drivers never turn it.
const DESKTOP_FLAGS: u32 = AreaFlags::NOT_CACHEABLE;
/// Its title.
const TITLE: &[u8] = b"Screen memory";

/// How the current mode was named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Named {
    /// By number, shadow bit apart.
    Number(u32),
    /// By the selector the drivers copied, at this address.
    Selector(u32),
}

/// The screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Screen {
    pub(crate) format: Format,
    pub(crate) named: Named,
    /// Frames a second.
    pub(crate) frame_rate: u32,
    /// The area's first byte and its size.
    pub(crate) base: u32,
    pub(crate) size: u32,
    /// Where the screen written and the screen shown start, from the area's
    /// first byte, a hardware scroll's turn included.
    pub(crate) vdu_start: u32,
    pub(crate) display_start: u32,
    /// The bank a mode change chose, which bank nought names.
    pub(crate) own_bank: u32,
    /// `OS_Byte` 144's vertical shift and interlace, kept for the next mode.
    pub(crate) tv: [u32; 2],
    /// Where `OS_ScreenMode` 1 and `OS_CheckModeValid` hand selectors out.
    pub(crate) selector_copy: u32,
    pub(crate) check_copy: u32,
    /// `OS_ClaimScreenMemory` has lent the screen's spare memory.
    pub(crate) lent: bool,
    /// How many times the drivers have told the video hardware where the
    /// screen shown starts, as a bank chosen, a hardware scroll, a mode
    /// change or the area moved does.
    pub(crate) programmed: u32,
    /// And where the screen's memory lies, as a mode change or the area
    /// moved does.
    pub(crate) laid_out: u32,
    /// Set while it shows the desktop's mode, as a Wimp task's context
    /// sees it, its memory the desktop's.
    pub(crate) desktop: Option<Detached>,
    /// Out of sight until it is next written to, as a command window waits
    /// for its first output.
    pub(crate) hidden: bool,
}

/// A screen showing the desktop's mode, on the desktop's screen memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Detached {
    /// The desktop whose mode it shows.
    pub(crate) screen: DesktopScreen,
    /// The mode it had before, which it takes again once its task is gone
    /// and it is written to.
    pub(crate) own: Spec,
    /// Its task is gone.
    pub(crate) lapsed: bool,
}

impl Screen {
    /// The bytes a bank takes.
    pub(crate) const fn bank_bytes(&self) -> u32 {
        self.format.screen_bytes()
    }

    /// The banks the area holds.
    pub(crate) const fn banks(&self) -> u32 {
        match self.size.checked_div(self.bank_bytes()) {
            Some(banks) => banks,
            None => 0,
        }
    }

    /// The offset bank `n` starts at.
    pub(crate) const fn bank_offset(&self, n: u32) -> u32 {
        (n - 1) * self.bank_bytes()
    }

    /// The screen the drivers write, as they write it.
    pub(crate) const fn canvas(&self) -> Canvas {
        Canvas {
            start: self.base + self.vdu_start,
            line: self.format.line_length(),
            width: self.format.width(),
            height: self.format.height(),
            log2_bpc: self.format.log2_bpc(),
        }
    }

    /// The screen shown, as the display reads it.
    pub(crate) const fn shown(&self) -> Canvas {
        Canvas {
            start: self.base + self.display_start,
            ..self.canvas()
        }
    }

    /// `DisplayStart`.
    pub(crate) const fn display_start_address(&self) -> u32 {
        self.base + self.display_start
    }

    /// The bank the drivers write is the second.
    pub(crate) const fn writing_second(&self) -> bool {
        let bytes = self.bank_bytes();
        bytes != 0 && self.vdu_start / bytes == 1
    }

    /// Whether whole-screen text scrolls by moving the screen: not in
    /// Teletext, whose page the drivers redraw.
    pub(crate) const fn hardware_scrolls(&self) -> bool {
        self.desktop.is_none() && !self.format.has(Flags::TELETEXT)
    }

    /// Moves both screens' starts a text row of `lines` pixel lines, up or
    /// down, round the area.
    pub(crate) fn hardware_scroll(&mut self, up: bool, lines: u32) {
        if self.size == 0 {
            return;
        }
        let step = (lines * self.format.line_length()) % self.size;
        let turn = |start: u32| {
            if up {
                (start + step) % self.size
            } else {
                (start + self.size - step) % self.size
            }
        };
        self.vdu_start = turn(self.vdu_start);
        self.display_start = turn(self.display_start);
        self.reprogrammed();
    }

    /// Selects bank `n` to be written, or shown.
    pub(crate) fn set_bank(&mut self, written: bool, n: u32) {
        let offset = self.bank_offset(n);
        if written {
            self.vdu_start = offset;
        } else {
            self.display_start = offset;
            self.reprogrammed();
        }
    }

    /// The video hardware told again where the screen shown starts.
    pub(crate) const fn reprogrammed(&mut self) {
        self.programmed = self.programmed.wrapping_add(1);
    }

    /// The video hardware told again where the screen's memory lies, and
    /// where the screen shown starts in it.
    pub(crate) const fn bounded(&mut self) {
        self.laid_out = self.laid_out.wrapping_add(1);
        self.reprogrammed();
    }

    /// Its area now `size` bytes from `base`: both screens started at the
    /// area's start where it no longer holds a bank either starts in.
    pub(crate) const fn lie(&mut self, base: u32, size: u32) {
        self.base = base;
        self.size = size;
        if self.needed() > size {
            self.vdu_start = 0;
            self.display_start = 0;
        }
        self.bounded();
    }

    /// `OS_Word` 22: the screen written, the screen shown or both started
    /// `offset` into the area.
    pub(crate) fn set_base(&mut self, written: bool, shown: bool, offset: u32) {
        let offset = if self.size == 0 {
            0
        } else {
            offset % self.size
        };
        if written {
            self.vdu_start = offset;
        }
        if shown {
            self.display_start = offset;
            self.reprogrammed();
        }
    }

    /// The bytes the current screen needs of the area: every bank either
    /// screen starts in, whole pages.
    pub(crate) const fn needed(&self) -> u32 {
        let bytes = self.bank_bytes();
        if bytes == 0 {
            return 0;
        }
        let furthest = if self.vdu_start > self.display_start {
            self.vdu_start
        } else {
            self.display_start
        };
        ((furthest / bytes + 1) * bytes).next_multiple_of(PAGE_SIZE)
    }
}

/// The drivers' routine every screen area they make is handled by.
fn handler_routine(os: &mut Os<'_>) -> Result<u32, Fail> {
    os.vdu_routine(crate::routine::SCREEN_AREA)
        .ok_or_else(|| os.no_memory())
}

/// Makes the screen's area at the layout's screen place, `size` bytes to
/// begin with, whole pages, every page watched for the display; its base
/// and size. More than the place holds is refused.
pub(crate) fn make_area(os: &mut Os<'_>, size: u32) -> Result<(u32, u32), Fail> {
    let handler = handler_routine(os)?;
    let most = os.layout().screen.most();
    let size = size
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or_else(|| os.no_memory())?;
    os.create_screen_area(&Create {
        number: Some(AREA),
        size,
        base: None,
        flags: AREA_FLAGS,
        max: Some(most),
        handler: Some(handler),
        workspace: None,
        title: Some(TITLE),
        pool: 0,
        caller: os.layout().kernel_bits(),
    })?;
    os.watch_area_for_display(AREA)?;
    os.area_extent(AREA)
}

/// The desktop's screen memory made the current context's screen area,
/// holding `bytes`, whole pages: taken from the contexts already holding
/// it, or made where none does or it holds less, wherever a 32-bit caller's
/// area goes, since a desktop may be larger than the layout's screen place.
/// Where the desktop shrank it is left as it is, since the drivers' state
/// still needs it, and shrunk by [`fit_desktop`] after. Nothing changes
/// where the desktop's cannot be had.
pub(crate) fn hold_desktop(os: &mut Os<'_>, bytes: u32) -> Result<(), Fail> {
    let bytes = bytes.next_multiple_of(PAGE_SIZE);
    let held = os.hold_desktop_screen(bytes, |os| make_desktop_area(os, bytes));
    let laid_out = lay_out(os);
    held.and(laid_out)
}

/// The desktop's screen memory, held by the current context, shrunk to
/// what its screen and every other context's sharing it need.
pub(crate) fn fit_desktop(os: &mut Os<'_>) -> Result<(), Fail> {
    let needed = needed(os).unwrap_or(0);
    let (_, size) = os.area_extent(AREA)?;
    if size > needed {
        resize(os, needed.wrapping_sub(size))?;
    }
    Ok(())
}

/// The current context's screen its own again where it holds the
/// desktop's, `bytes` of it made at once; nothing changes where its own
/// cannot be made.
pub(crate) fn leave_desktop(os: &mut Os<'_>, bytes: u32) -> Result<(), Fail> {
    if !os.holds_desktop_screen() {
        return Ok(());
    }
    let left = os.leave_desktop_screen(|os| make_area(os, bytes).map(drop));
    let laid_out = lay_out(os);
    left.and(laid_out)
}

/// The desktop's screen area, holding `bytes`, which the display never
/// watches: its handler's caller holds it as the desktop's while it is
/// made.
fn make_desktop_area(os: &mut Os<'_>, bytes: u32) -> Result<(), Fail> {
    let handler = handler_routine(os)?;
    os.create_kernel_area(&Create {
        number: Some(AREA),
        size: bytes,
        base: None,
        flags: DESKTOP_FLAGS,
        max: Some(bytes),
        handler: Some(handler),
        workspace: None,
        title: Some(TITLE),
        pool: 0,
        caller: Bits::Bit32,
    })
    .map(|_| ())
}

/// The screen area grown, or shrunk for a negative `bytes`.
fn resize(os: &mut Os<'_>, bytes: u32) -> Result<(), Fail> {
    let mut regs = Regs::default();
    regs.r[..2].copy_from_slice(&[AREA, bytes]);
    os.perform(X | CHANGE_DYNAMIC_AREA, &mut regs)
}

/// The drivers told where the current context's screen area now lies, and,
/// where it is the desktop's, every other context sharing it.
fn lay_out(os: &mut Os<'_>) -> Result<(), Fail> {
    let (base, size) = os.area_extent(AREA)?;
    let _ = read(os, |vdu, _| vdu.screen.lie(base, size));
    if os.holds_desktop_screen() {
        os.each_desktop_holder::<Vdu>(|vdu| vdu.screen.lie(base, size));
    }
    Ok(())
}

/// The bytes of the current context's screen area its screen needs and,
/// where it is the desktop's, every other context's sharing it; none before
/// the drivers are there.
fn needed(os: &mut Os<'_>) -> Option<u32> {
    let mut most = read(os, |vdu, _| vdu.screen.needed())?;
    if os.holds_desktop_screen() {
        os.each_desktop_holder::<Vdu>(|vdu| most = most.max(vdu.screen.needed()));
    }
    Some(most)
}

/// The area's handler: a machine's screen grows onto the frames next above
/// those it has, as its video DMA reads them; a shrink is held to what no
/// screen on the area needs — the current context's, and every other's
/// sharing the desktop's — and after any change their drivers learn where
/// the area now is. While the area is first grown the drivers are not yet
/// there, and nothing is held.
pub(crate) fn area_handler(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    match regs.r[0] {
        reason::PRE_GROW if matches!(os.layout().screen, ScreenPlace::Machine(_)) => {
            let (block, entries, size) = (regs.r[1], regs.r[2], regs.r[4]);
            for index in 0..entries {
                let page = size / PAGE_SIZE + index;
                let at = block.wrapping_add(index * tairix_riscos_kernel::memory::PAGE_ENTRY_BYTES);
                os.write_word(at, page)?;
            }
        }
        reason::PRE_SHRINK => {
            let size = regs.r[4];
            if let Some(needed) = needed(os) {
                let spare = size.saturating_sub(needed) & !(PAGE_SIZE - 1);
                regs.r[3] = regs.r[3].min(spare);
            }
        }
        reason::POST_GROW | reason::POST_SHRINK => {
            lay_out(os)?;
            if read(os, |_, _| ()).is_some() && !os.holds_desktop_screen() {
                os.watch_area_for_display(AREA)?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests;
