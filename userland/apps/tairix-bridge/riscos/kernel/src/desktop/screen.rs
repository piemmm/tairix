//! The desktop's screen memory (`plans/RISCOS-EMULATOR.md` §9.3): one area
//! for the session, which every context showing the desktop holds as its
//! screen area, 2, while it runs. A context set aside holding it leaves it
//! where it is for the next; the last to let it go removes it. A context's
//! screen area changes whole or not at all: the one it had is set aside
//! until the one it takes is in place, and put back where that cannot be.

use core::any::Any;

use crate::memory::{ParkedArea, SCREEN};
use crate::os::{Ended, Fail, Os, Unwind};

impl Os<'_> {
    /// Whether the current context's screen area is the desktop's.
    #[must_use]
    pub const fn holds_desktop_screen(&self) -> bool {
        self.world.desktop.screen_held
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
        self.world.desktop.screen_held = false;
        match self.replace_screen(make) {
            Ok(desktop) if self.world.contexts.desktop_screen_held_parked() => {
                self.world.desktop.parked_screen = desktop;
                Ok(())
            }
            Ok(desktop) => {
                self.let_go_set_aside(desktop);
                Ok(())
            }
            Err(fail) => {
                self.world.desktop.screen_held = true;
                Err(fail)
            }
        }
    }

    /// The current context's screen area no longer the desktop's, as the
    /// context ends: set aside for the other contexts holding it, or removed
    /// where none does.
    ///
    /// # Errors
    ///
    /// What removing it gives.
    pub fn let_go_desktop_screen(&mut self) -> Result<(), Fail> {
        if !self.world.desktop.screen_held {
            return Ok(());
        }
        if self.world.contexts.desktop_screen_held_parked() {
            let parked = self
                .memory
                .park_area(SCREEN)
                .map_err(|error| self.fail_area(error))?;
            self.world.desktop.parked_screen = Some(parked);
        } else {
            self.remove_kernel_area(SCREEN)?;
        }
        self.world.desktop.screen_held = false;
        Ok(())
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

    fn let_go_set_aside(&mut self, set_aside: Option<ParkedArea>) {
        if let Some(parked) = set_aside {
            self.memory.discard_parked_area(parked);
        }
    }
}
