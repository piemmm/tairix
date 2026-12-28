//! The desktop's screen memory (`plans/RISCOS-EMULATOR.md` §9.3): one area
//! for the session, which every context showing the desktop holds as its
//! screen area, 2, while it runs. A context set aside holding it leaves it
//! where it is for the next; the last to let it go removes it. A context's
//! screen area changes whole or not at all: the one it had is set aside
//! until the one it takes is in place, and put back where that cannot be.
//!
//! A program that takes the screen for its own asks for the memory it wants
//! first, while it still shows the desktop, whose memory is the session's: it
//! is told that it has it, and its own screen is made with that much.
//!
//! A program that shows the desktop may use its screen at any time. The
//! Window Manager can have it held back from the program until it does, to
//! put there first what the program is to find, and be told what the program
//! then writes.

use core::any::Any;
use core::ops::Range;

use tairix_riscos_arm::mmu::PAGE_SIZE;

use crate::context::ContextId;
use crate::memory::{AreaError, Failure, ParkedArea, SCREEN};
use crate::os::{Ended, Fail, Os, Unwind};

/// The least screen memory a program is told it has left itself: mode 12's,
/// the desktop of a machine without a VGA monitor.
const LEAST_ASKED: u32 = 640 * 256 / 2;

/// What puts on the desktop's screen what a program about to use it is to
/// find there.
pub type Shows = for<'a, 'b> fn(&'a mut Os<'b>);

/// How a context's program has the desktop's screen.
#[derive(Clone, Default, Debug)]
pub(crate) enum ScreenUse {
    /// As it stands.
    #[default]
    Free,
    /// Held back at these addresses until it uses it.
    HeldBack { at: Range<u32>, shows: Shows },
    /// Used since it was held back, what is written on it marked.
    Used { shows: Shows },
}

impl Os<'_> {
    /// The desktop's screen held back from the current context's program
    /// until it next reads or writes it, through a SWI or straight from its
    /// memory: `shows` is run first, and what is written from then on is
    /// marked for [`Self::take_screen_writes`]. A context whose screen is its
    /// own keeps it.
    pub fn hold_back_screen(&mut self, shows: Shows) {
        self.free_screen();
        if !self.world.desktop.screen_held {
            return;
        }
        let Ok((start, length)) = self.area_extent(SCREEN) else {
            return;
        };
        let at = start..start + length;
        self.memory.hold_back(Some(at.clone()));
        self.world.env.screen_use = ScreenUse::HeldBack { at, shows };
    }

    /// The desktop's screen the current context's program's as it stands,
    /// what is written on it marked no longer.
    pub fn free_screen(&mut self) {
        match core::mem::take(&mut self.world.env.screen_use) {
            ScreenUse::Free => {}
            ScreenUse::HeldBack { .. } => self.memory.hold_back(None),
            ScreenUse::Used { .. } => {
                let _ = self.unwatch_area_for_display(SCREEN, 0..u32::MAX);
            }
        }
    }

    /// Whether the desktop's screen is held back from the current context's
    /// program, which has not used it since.
    #[must_use]
    pub const fn screen_held_back(&self) -> bool {
        matches!(self.world.env.screen_use, ScreenUse::HeldBack { .. })
    }

    /// Whether the current context's program has used the desktop's screen
    /// since it was held back from it.
    #[must_use]
    pub const fn screen_used(&self) -> bool {
        matches!(self.world.env.screen_use, ScreenUse::Used { .. })
    }

    /// `each` given the offset into the desktop's screen of every granule the
    /// current context's program has written since it first used it, or since
    /// this last asked.
    pub fn take_screen_writes(&mut self, each: impl FnMut(u32)) {
        if self.screen_used() {
            self.take_display_damage(SCREEN, each);
        }
    }

    /// `address` about to be read or written by the current context's
    /// program, or for it: the desktop's screen shown it and given to it
    /// where it lies there and is held back. Whether it did.
    #[inline]
    pub(crate) fn reach_screen(&mut self, address: u32) -> bool {
        match &self.world.env.screen_use {
            ScreenUse::HeldBack { at, shows } if at.contains(&address) => {
                let shows = *shows;
                self.show_screen(shows);
                true
            }
            _ => false,
        }
    }

    /// The desktop's screen, held back, shown to the current context's
    /// program by `shows` and given to it.
    #[cold]
    fn show_screen(&mut self, shows: Shows) {
        self.free_screen();
        shows(self);
        // Marked from here: what was shown is not the program's to be told.
        self.take_display_damage(SCREEN, |_| {});
        if self.watch_area_for_display(SCREEN, 0..u32::MAX).is_ok() {
            self.world.env.screen_use = ScreenUse::Used { shows };
        }
    }

    /// The current context set aside: others draw on the desktop's screen
    /// before it runs again, so what it used is held back again then.
    pub(crate) fn set_aside_screen_use(&mut self) {
        let shows = match &self.world.env.screen_use {
            ScreenUse::Free => return,
            ScreenUse::HeldBack { shows, .. } | ScreenUse::Used { shows } => *shows,
        };
        self.free_screen();
        self.world.env.screen_use = ScreenUse::HeldBack { at: 0..0, shows };
    }

    /// The current context resumed.
    pub(crate) fn resume_screen_use(&mut self) {
        if let ScreenUse::HeldBack { shows, .. } = self.world.env.screen_use {
            self.hold_back_screen(shows);
        }
    }

    /// Whether the current context's screen area is the desktop's.
    #[must_use]
    pub const fn holds_desktop_screen(&self) -> bool {
        self.world.desktop.screen_held
    }

    /// Whether context `id` shows the desktop, its screen area the desktop's.
    #[must_use]
    pub fn shows_desktop(&self, id: ContextId) -> bool {
        if id == self.context() {
            self.world.desktop.screen_held
        } else {
            self.world.contexts.holds_desktop_screen(id)
        }
    }

    /// The bytes of screen memory the current context's program asked for
    /// while its screen area is the desktop's, which its own is to have.
    #[must_use]
    pub fn asked_screen(&self) -> Option<u32> {
        self.world
            .env
            .screen_asked
            .filter(|_| self.world.desktop.screen_held)
    }

    /// The desktop's screen area, the current context's, changed by `change`
    /// bytes as its drivers fit it to the screens shown on it.
    ///
    /// # Errors
    ///
    /// The refusal, or an unwind the area's handler asks for.
    pub fn change_desktop_screen(&mut self, change: i32) -> Result<(), Fail> {
        self.free_screen();
        let changed = self
            .memory
            .change_area(SCREEN.cast_signed(), change, self.world);
        self.unwinding()?;
        changed
            .map(drop)
            .map_err(|failure| self.fail_area(failure.error))
    }

    /// Nothing asked for, as a program becomes a task, whose screen is the
    /// desktop's.
    pub fn forget_asked_screen(&mut self) {
        self.world.env.screen_asked = None;
    }

    /// The desktop's screen area asked to change by `change` bytes by a
    /// program showing it: kept as the size its own is to have, from what it
    /// was last told it is, and what it is told moved.
    pub(crate) fn ask_for_screen(&mut self, change: i32) -> Result<u32, Failure> {
        let size = self.memory.area_info(SCREEN).map_or(0, |info| info.size);
        let had = self.asked_screen().unwrap_or(size);
        let by = change
            .unsigned_abs()
            .checked_next_multiple_of(PAGE_SIZE)
            .unwrap_or(u32::MAX);
        let least = LEAST_ASKED.min(had);
        let most = self.memory.layout().screen.most().max(had);
        let asked = if change < 0 {
            had.saturating_sub(by).max(least)
        } else {
            had.saturating_add(by).min(most)
        };
        self.world.env.screen_asked = Some(asked);
        let moved = asked.abs_diff(had);
        if moved < by {
            return Err(Failure {
                error: AreaError::NotAllMoved,
                moved,
            });
        }
        Ok(moved)
    }

    /// The current context's screen area made the desktop's, holding at
    /// least `bytes`: taken from the contexts holding it where it holds that
    /// much, else made by `make`, every context holding the one it replaces
    /// moving onto it. Its own is let go once the desktop's is in place.
    ///
    /// # Errors
    ///
    /// What taking the desktop's or `make` gives; nothing is changed.
    pub fn hold_desktop_screen(
        &mut self,
        bytes: u32,
        make: impl FnOnce(&mut Self) -> Result<(), Fail>,
    ) -> Result<(), Fail> {
        self.free_screen();
        if self.world.desktop.screen_held {
            if self
                .memory
                .area_info(SCREEN)
                .is_ok_and(|info| info.size >= bytes)
            {
                return Ok(());
            }
            let smaller = self.replace_screen(make)?;
            self.let_go_set_aside(smaller);
            return Ok(());
        }
        let parked = self
            .world
            .desktop
            .parked_screen
            .take_if(|parked| self.memory.parked_area_size(parked) >= bytes);
        // Area 2 is the desktop's while it is made, so its handler watches
        // none of it for the display.
        self.world.desktop.screen_held = true;
        let taken = self.replace_screen(|os| match &parked {
            Some(parked) => os
                .memory
                .unpark_area(parked)
                .map_err(|error| os.fail_area(error)),
            None => make(os),
        });
        let own = match taken {
            Ok(own) => own,
            Err(fail) => {
                self.world.desktop.screen_held = false;
                if parked.is_some() {
                    self.world.desktop.parked_screen = parked;
                }
                return Err(fail);
            }
        };
        if parked.is_none() {
            let smaller = self.world.desktop.parked_screen.take();
            self.let_go_set_aside(smaller);
        }
        self.let_go_set_aside(own);
        Ok(())
    }

    /// The current context's screen area its own again, made by `make`:
    /// the desktop's set aside for the other contexts holding it, or let go
    /// where none does.
    ///
    /// # Errors
    ///
    /// What `make` gives; the desktop's is still the context's.
    pub fn leave_desktop_screen(
        &mut self,
        make: impl FnOnce(&mut Self) -> Result<(), Fail>,
    ) -> Result<(), Fail> {
        if !self.world.desktop.screen_held {
            return Ok(());
        }
        self.free_screen();
        self.world.desktop.screen_held = false;
        match self.replace_screen(make) {
            Ok(desktop) => {
                self.world.env.screen_asked = None;
                if self.world.contexts.desktop_screen_held_parked() {
                    self.world.desktop.parked_screen = desktop;
                } else {
                    self.let_go_set_aside(desktop);
                }
                Ok(())
            }
            Err(fail) => {
                self.world.desktop.screen_held = true;
                Err(fail)
            }
        }
    }

    /// The current context's screen area no longer the desktop's, as the
    /// context ends: set aside for the other contexts holding it, or gone
    /// where none does.
    pub(crate) fn let_go_desktop_screen(&mut self) {
        if !self.world.desktop.screen_held {
            return;
        }
        self.free_screen();
        self.world.desktop.screen_held = false;
        let parked = self.memory.park_area(SCREEN).ok();
        if self.world.contexts.desktop_screen_held_parked() {
            self.world.desktop.parked_screen = parked;
        } else {
            self.let_go_set_aside(parked);
        }
    }

    /// `each` given the `T` of every context set aside holding the desktop's
    /// screen area, which a change to the area is a change to as well.
    pub fn each_desktop_holder<T: Any>(&mut self, mut each: impl FnMut(&mut T)) {
        for values in self.world.contexts.desktop_holders() {
            if let Some(value) = values.get_mut::<T>() {
                each(value);
            }
        }
    }

    /// The current context's screen area exchanged for the one `take` makes
    /// it: the one it had set aside first, and put back where `take` fails.
    /// What was set aside is the caller's to keep or let go.
    ///
    /// # Errors
    ///
    /// What `take` gives, the screen area as it was; a fault where it cannot
    /// be put back.
    fn replace_screen(
        &mut self,
        take: impl FnOnce(&mut Self) -> Result<(), Fail>,
    ) -> Result<Option<ParkedArea>, Fail> {
        // Room for what `take` enters and for putting back what it replaces.
        self.memory
            .make_room_for_areas(2)
            .map_err(|error| self.fail_area(error))?;
        let had = self.memory.park_area(SCREEN).ok();
        let Err(fail) = take(self) else {
            return Ok(had);
        };
        if let Ok(part_made) = self.memory.park_area(SCREEN) {
            self.memory.discard_parked_area(part_made);
        }
        if let Some(had) = &had {
            if self.memory.unpark_area(had).is_err() {
                return Err(Fail::Unwind(Unwind::Ended(Ended::Fault)));
            }
        }
        Err(fail)
    }

    pub(crate) fn let_go_set_aside(&mut self, set_aside: Option<ParkedArea>) {
        if let Some(parked) = set_aside {
            self.memory.discard_parked_area(parked);
        }
    }
}
