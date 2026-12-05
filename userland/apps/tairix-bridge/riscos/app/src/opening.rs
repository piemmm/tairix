//! What an open hands over, gathered into launches
//! (`plans/RISCOS-EMULATOR.md` §14 RO32): the desktop queues each folder a
//! launch boots just before the target it is booted for, so each waits for
//! that target, and a launch one of whose folders was lost is let go whole
//! rather than run without it. A read of the queue ends drained or with a
//! target lost; either way what waits is let go, and nothing lost reaches
//! the next launch.

use alloc::string::String;
use alloc::vec::Vec;
use core::num::NonZeroU32;

use tairix_abi::window_ipc::{RiscOsChoices, RiscOsRole};
use tairix_abi::Errno;
use tairix_window::Target;

/// A RISC OS application folder granted, yet to be taken.
pub struct GrantedApp {
    /// Its delegation.
    pub handle: u64,
    /// Its name.
    pub name: String,
    /// It may be written beneath.
    pub writable: bool,
    /// What it is to its launch.
    pub role: RiscOsRole,
    /// The registry's key for it.
    pub key: Option<NonZeroU32>,
    /// What the user chose for it.
    pub choices: RiscOsChoices,
}

/// What a launch granted runs, yet to be taken.
pub enum GrantedRun {
    /// A file.
    File {
        /// Its delegation.
        handle: u64,
        /// Its name.
        name: String,
        /// It may be written.
        writable: bool,
    },
    /// An application folder.
    Application(GrantedApp),
}

impl GrantedRun {
    /// Its delegation.
    #[must_use]
    pub const fn handle(&self) -> u64 {
        match self {
            Self::File { handle, .. } | Self::Application(GrantedApp { handle, .. }) => *handle,
        }
    }
}

/// A launch granted: what it boots, then what it runs, each a delegation yet
/// to be redeemed.
pub struct Granted {
    /// The folders it boots, in order.
    pub booted: Vec<GrantedApp>,
    /// What it runs.
    pub runs: GrantedRun,
}

impl Granted {
    /// A launch of the file granted as `handle`, named `name`.
    #[must_use]
    pub const fn file(handle: u64, name: String, writable: bool) -> Self {
        Self {
            booted: Vec::new(),
            runs: GrantedRun::File {
                handle,
                name,
                writable,
            },
        }
    }

    /// Every delegation it holds handed to `release`.
    pub fn release(self, mut release: impl FnMut(u64)) {
        for app in self.booted {
            release(app.handle);
        }
        release(self.runs.handle());
    }

    /// Each delegation redeemed, whole or not at all: each folder through
    /// `app`, then what it runs through `runs`. At the first that fails,
    /// every delegation not yet redeemed goes to `release`, and what was
    /// redeemed is dropped.
    ///
    /// # Errors
    ///
    /// That failure, or what `unreserved` makes where there was no room to
    /// hold the folders.
    pub fn redeem<A, R, E>(
        self,
        mut app: impl FnMut(GrantedApp) -> Result<A, E>,
        runs: impl FnOnce(GrantedRun) -> Result<R, E>,
        mut release: impl FnMut(u64),
        unreserved: impl FnOnce() -> E,
    ) -> Result<(Vec<A>, R), E> {
        let Self {
            booted: granted,
            runs: run,
        } = self;
        let mut booted = Vec::new();
        let mut failed =
            (!tairix_util::fallible::reserve(&mut booted, granted.len())).then(unreserved);
        for granted_app in granted {
            if failed.is_some() {
                release(granted_app.handle);
                continue;
            }
            match app(granted_app) {
                Ok(redeemed) => booted.push(redeemed),
                Err(why) => failed = Some(why),
            }
        }
        if let Some(why) = failed {
            release(run.handle());
            return Err(why);
        }
        Ok((booted, runs(run)?))
    }
}

/// What one answer of an open's queue comes to.
pub enum Opened {
    /// Nothing to take yet: a folder held for the target it is booted for,
    /// or a target this application does not run.
    Nothing,
    /// A launch to take whole.
    Launch(Granted),
    /// A launch let go whole: part of what it was handed was lost.
    Lost,
    /// The folders held for a target that never came let go.
    NeverCame,
}

/// An open's queue being read.
#[derive(Default)]
pub struct Gathering {
    /// The folders held for the target to come.
    gathered: Vec<GrantedApp>,
    /// One of them was lost.
    lost: bool,
}

impl Gathering {
    /// `answer`, the queue's next, taken, each delegation it lets go handed
    /// to `release`: a target lost ends the read, as the queue drained does.
    pub fn answered(
        &mut self,
        answer: Result<Option<Target>, Errno>,
        mut release: impl FnMut(u64),
    ) -> Opened {
        let Ok(Some(target)) = answer else {
            return self.ended(release);
        };
        let runs = match target {
            Target::Application {
                name,
                grant,
                writable,
                role,
                key,
                choices,
            } => {
                let app = GrantedApp {
                    handle: grant,
                    name,
                    writable,
                    role,
                    key,
                    choices,
                };
                if role != RiscOsRole::Run {
                    if self.gathered.try_reserve(1).is_ok() {
                        self.gathered.push(app);
                    } else {
                        release(app.handle);
                        self.lost = true;
                    }
                    return Opened::Nothing;
                }
                GrantedRun::Application(app)
            }
            Target::Document {
                name,
                grant,
                writable,
            } => GrantedRun::File {
                handle: grant,
                name,
                writable,
            },
            Target::Placed { name, grant, .. } => GrantedRun::File {
                handle: grant,
                name,
                writable: false,
            },
            Target::Path(_) | Target::Image(_) | Target::Pane(_) => return Opened::Nothing,
        };
        let granted = Granted {
            booted: core::mem::take(&mut self.gathered),
            runs,
        };
        if core::mem::take(&mut self.lost) {
            granted.release(release);
            return Opened::Lost;
        }
        Opened::Launch(granted)
    }

    /// The read ended: the folders held for a target that never came let go
    /// through `release`, and nothing lost carried on.
    fn ended(&mut self, mut release: impl FnMut(u64)) -> Opened {
        self.lost = false;
        if self.gathered.is_empty() {
            return Opened::Nothing;
        }
        for app in core::mem::take(&mut self.gathered) {
            release(app.handle);
        }
        Opened::NeverCame
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    fn app(handle: u64, role: RiscOsRole) -> GrantedApp {
        GrantedApp {
            handle,
            name: String::from("!App"),
            writable: false,
            role,
            key: None,
            choices: RiscOsChoices::default(),
        }
    }

    fn application(handle: u64, role: RiscOsRole) -> Target {
        Target::Application {
            name: String::from("!App"),
            grant: handle,
            writable: false,
            role,
            key: None,
            choices: RiscOsChoices::default(),
        }
    }

    fn document(handle: u64) -> Target {
        Target::Document {
            name: String::from("Letter"),
            grant: handle,
            writable: false,
        }
    }

    /// What `answer` comes to, and the delegations it let go.
    fn answered(
        gathering: &mut Gathering,
        answer: Result<Option<Target>, Errno>,
    ) -> (Opened, Vec<u64>) {
        let mut released = Vec::new();
        let opened = gathering.answered(answer, |handle| released.push(handle));
        (opened, released)
    }

    /// The handles of a launch taken: those it boots, and what it runs.
    fn launch(opened: Opened) -> Option<(Vec<u64>, u64)> {
        let Opened::Launch(granted) = opened else {
            return None;
        };
        let booted = granted.booted.iter().map(|app| app.handle).collect();
        Some((booted, granted.runs.handle()))
    }

    #[test]
    fn each_folder_booted_waits_for_the_target_it_is_booted_for() {
        let mut gathering = Gathering::default();
        let (opened, released) = answered(
            &mut gathering,
            Ok(Some(application(1, RiscOsRole::Resource))),
        );
        assert!(matches!(opened, Opened::Nothing) && released.is_empty());
        answered(
            &mut gathering,
            Ok(Some(application(2, RiscOsRole::Claimant))),
        );
        let (opened, _) = answered(&mut gathering, Ok(Some(document(3))));
        assert_eq!(launch(opened), Some((vec![1, 2], 3)));
        let (opened, _) = answered(&mut gathering, Ok(Some(application(4, RiscOsRole::Run))));
        assert_eq!(launch(opened), Some((vec![], 4)), "the next boots its own");
        let path = Ok(Some(Target::Path(String::from("/Disc/File"))));
        let (opened, released) = answered(&mut gathering, path);
        assert!(matches!(opened, Opened::Nothing) && released.is_empty());
    }

    /// A read that ends, drained or with a target lost, lets go what waited
    /// for a target that never came, and nothing of it reaches the next
    /// launch.
    #[test]
    fn a_read_that_ends_lets_what_waits_go_and_no_loss_reaches_the_next_launch() {
        let mut gathering = Gathering::default();
        answered(
            &mut gathering,
            Ok(Some(application(1, RiscOsRole::Resource))),
        );
        let (opened, released) = answered(&mut gathering, Err(Errno::NotSupported));
        assert!(matches!(opened, Opened::NeverCame));
        assert_eq!(released, [1]);
        answered(
            &mut gathering,
            Ok(Some(application(2, RiscOsRole::Resource))),
        );
        let (opened, released) = answered(&mut gathering, Ok(Some(document(3))));
        assert_eq!(launch(opened), Some((vec![2], 3)), "the next launch runs");
        assert!(released.is_empty());
        let (opened, released) = answered(&mut gathering, Ok(None));
        assert!(matches!(opened, Opened::Nothing) && released.is_empty());
    }

    #[test]
    fn a_launch_is_redeemed_whole_or_every_delegation_not_yet_redeemed_let_go() {
        let granted = || Granted {
            booted: vec![
                app(1, RiscOsRole::Resource),
                app(2, RiscOsRole::Resource),
                app(3, RiscOsRole::Claimant),
            ],
            runs: GrantedRun::File {
                handle: 4,
                name: String::from("Letter"),
                writable: false,
            },
        };
        let mut released = Vec::new();
        let taken = granted().redeem(
            |app| Ok::<_, &str>(app.handle),
            |runs| Ok(runs.handle()),
            |handle| released.push(handle),
            || "no room",
        );
        assert_eq!(taken, Ok((vec![1, 2, 3], 4)));
        assert!(released.is_empty());
        let failed = granted().redeem(
            |app| {
                if app.handle == 2 {
                    Err("lost")
                } else {
                    Ok(app.handle)
                }
            },
            |runs| Ok(runs.handle()),
            |handle| released.push(handle),
            || "no room",
        );
        assert_eq!(failed, Err("lost"));
        assert_eq!(
            released,
            [3, 4],
            "those not yet redeemed, what it runs among them"
        );
    }
}
