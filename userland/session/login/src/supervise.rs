//! Console login supervision: reload the user database before each round,
//! and wait — without prompting — while the root is still being mounted.
//!
//! A console's `login` process runs an unbounded sequence of login *rounds*
//! ([`Login::run`](crate::login::Login::run)); between rounds it loops back
//! to a fresh prompt. The user database it authenticates
//! against is **not** owned by `login` — it lives on the root volume and is
//! read through the capability-gated `users_db_read` syscall once that root
//! is mounted.
//!
//! Under design B (`plans/PI.md` P11), `init` spawns `login` *before* the
//! in-kernel root-unlock kthread has mounted the root, and for an encrypted
//! root the unlock prompts for its passphrase on the **same** console `login`
//! would prompt on. Two problems follow, both fixed here:
//!
//! 1. **Prompt contention.** If `login` printed `Username:` straight away it
//!    would draw over the kthread's `ARXFS passphrase:` prompt and the two
//!    would fight over the one keyboard. So while the unlock is still
//!    running, `users_db_read` reports [`DbLoad::Pending`] (the kernel's
//!    `Errno::WouldBlock`); `login` then **waits** ([`supervise`] calls the
//!    injected `wait`, e.g. `tairix_rt::users_db_wait`, which parks the task
//!    off the run queue until the unlock resolves) and does not prompt,
//!    leaving the console to the unlock until it resolves.
//! 2. **Stale "no database".** A `login` that read the database **once** at
//!    startup would cache the pre-unlock answer and refuse every credential
//!    for the life of the process — even after the unlock installs the
//!    database. So [`supervise`] reloads it **before each round**.
//!
//! Once the unlock resolves, the read returns either [`DbLoad::Present`]
//! (wire a [`LiveAuthenticator`], which reads it again at every attempt) or
//! [`DbLoad::Absent`] (an installer image, or an unlock that gave up — wire
//! the fail-closed [`DenyAll`]).

use core::time::Duration;

use crate::auth::{DenyAll, HashOffer, LiveAuthenticator};
use crate::session::Authenticator;
use crate::view::InputWait;

use tairix_users::UsersDb;

/// The state of the user database as seen by a single `load_db` call.
///
/// Distinguishes "the unlock has not finished yet" ([`Pending`](Self::Pending))
/// from "the unlock finished and there is no database"
/// ([`Absent`](Self::Absent)), because [`supervise`] must wait on the
/// former and prompt fail-closed on the latter (`plans/PI.md` P11).
pub enum DbLoad {
    /// A validated database is held; authenticate against it this round.
    Present(UsersDb),
    /// The root is still being mounted (`Errno::WouldBlock`):
    /// wait without prompting, then re-check, so the unlock keeps the
    /// console.
    Pending,
    /// No database will arrive — an installer image, or an unlock that gave
    /// up. Run the fail-closed deny-all prompt.
    Absent,
}

/// How long a boot's first round waits for a display before it shows a text
/// prompt: many times what a display's driver takes to come up.
const DISPLAY_GRACE: Duration = Duration::from_millis(500);

/// Give a display that is on its way the time to arrive, unless somebody types
/// at `input`: `awaited` where one is all a graphical login is short of.
///
/// The boot lets go of the screen and of login at once, and a driver that was
/// waiting for the screen first has to take it over: a prompt drawn meanwhile
/// would be on it for a blink.
pub fn await_display(awaited: bool, input: &dyn InputWait) {
    if awaited {
        let _ = input.wait(DISPLAY_GRACE, true);
    }
}

/// Run console login rounds, reloading the user database before each round
/// and waiting while it is still pending.
///
/// `load_db` is invoked before each round to obtain the current state of
/// the `/System/Security/Users` database ([`DbLoad`]). `wait` is called
/// when the database is [`DbLoad::Pending`] (the root is still being
/// mounted); it should **block** until the database becomes
/// available (e.g. `tairix_rt::users_db_wait`, which parks the task off the
/// run queue rather than busy-yielding) so the in-kernel
/// unlock kthread runs — `login` neither prompts nor reads the console
/// while pending, so it cannot steal the passphrase bytes.
/// `settle` is called once, before the first round and after the root has
/// resolved, for what a boot is still short of then ([`await_display`]).
/// `run_round` runs one prompt → authenticate → launch round against the
/// supplied authenticator and returns `true` to open another round or
/// `false` when the console is dead and the supervisor should return
/// (PID 1 relaunches `login`). It also receives the round's database, so a
/// graphical round can list the machine's login-able accounts for the
/// login screen without a second read; [`None`] on a round with no
/// database, whose deny-all authenticator refuses every credential anyway.
///
/// A [`DbLoad::Present`] round wires a [`LiveAuthenticator`] over `load_db`,
/// so each attempt in it is verified against the database as it then stands
/// and each verified password's NT hash is offered to `offer`;
/// a [`DbLoad::Absent`] round wires the fail-closed [`DenyAll`]. Reloading per
/// round — rather than once at process start — is what lets a `login` spawned
/// before the root is mounted pick up the database the instant it becomes
/// available, instead of caching a stale answer for its whole lifetime
/// (`plans/PI.md` P11).
pub fn supervise<L, W, S, R>(
    offer: &dyn HashOffer,
    load_db: L,
    mut wait: W,
    settle: S,
    mut run_round: R,
) where
    L: Fn() -> DbLoad,
    W: FnMut(),
    S: FnOnce(),
    R: FnMut(&dyn Authenticator, Option<&UsersDb>) -> bool,
{
    let deny = DenyAll;
    let mut settle = Some(settle);
    loop {
        let db = match load_db() {
            // The unlock has not finished: do not prompt (it would race the
            // `ARXFS passphrase:` prompt for the console). Block until it
            // resolves, then re-check — never a busy spin, `wait` parks the
            // task off the run queue.
            DbLoad::Pending => {
                wait();
                continue;
            }
            DbLoad::Present(db) => Some(db),
            DbLoad::Absent => None,
        };
        if let Some(settle) = settle.take() {
            settle();
        }
        let again = match &db {
            Some(db) => run_round(&LiveAuthenticator::new(&load_db, offer), Some(db)),
            None => run_round(&deny, None),
        };
        if !again {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{await_display, supervise, DbLoad};
    use crate::auth::HashOffer;
    use crate::session::Credentials;
    use crate::view::{InputWait, InputWake};

    use alloc::vec;
    use core::cell::{Cell, RefCell};
    use tairix_abi::secret::Secret;
    use tairix_caps::CapabilitySet;
    use tairix_users::{AccountState, Gid, Identity, Uid, UserRecord, UsersDb, MIN_ITERATIONS};

    /// One NT hash offered: the uid, the record's digest and the hash.
    type Offered = (u32, [u8; 32], [u8; 16]);

    /// Every NT hash offered.
    #[derive(Default)]
    struct Offers(RefCell<vec::Vec<Offered>>);

    impl HashOffer for Offers {
        fn offer(&self, uid: Uid, digest: &[u8; 32], hash: &tairix_crypto::ntlm::NtHash) {
            self.0.borrow_mut().push((uid.0, *digest, *hash.as_bytes()));
        }
    }

    /// A one-record database whose `root`/`root` account authenticates — the
    /// debug-image seed shape (`tools/mkimage`).
    fn db() -> UsersDb {
        db_with(b"root")
    }

    /// The same account, its password `password`.
    fn db_with(password: &[u8]) -> UsersDb {
        let record = UserRecord::with_password(
            Identity {
                username: "root",
                uid: Uid(0),
                primary_gid: Gid(0),
                supplementary_gids: &[],
                display_name: "System Administrator",
                home: Some("/Users/root"),
                shell: Some("/System/Commands/elsh.app/Run"),
                capabilities: CapabilitySet::empty(),
                state: AccountState::Active,
            },
            password,
            [0x11; 16],
            MIN_ITERATIONS,
        )
        .expect("valid record");
        UsersDb::new(vec![record]).expect("valid db")
    }

    /// The metal regression: under design B `login` is spawned before the
    /// root is mounted, so the early reads are `Pending` (the
    /// unlock owns the console). `login` must **wait** — not prompt — on
    /// those, then pick up the database the moment the unlock installs it
    /// and authenticate `root`/`root` against it (`plans/PI.md` P11). The
    /// pending rounds run no prompt; only the resolved round does.
    #[test]
    fn login_waits_while_pending_then_authenticates_once_installed() {
        let loads = Cell::new(0u32);
        let waits = Cell::new(0u32);
        let outcomes = RefCell::new(vec![]);
        let offers = Offers::default();
        supervise(
            &offers,
            || {
                let n = loads.get();
                loads.set(n + 1);
                // Pending for the first two reads (unlock still running),
                // then the database is installed.
                if n >= 2 {
                    DbLoad::Present(db())
                } else {
                    DbLoad::Pending
                }
            },
            || waits.set(waits.get() + 1),
            || {},
            |authenticator, _db| {
                let accepted = authenticator
                    .authenticate(&Credentials {
                        username: "root",
                        password: Secret::new("root"),
                    })
                    .is_ok();
                outcomes.borrow_mut().push(accepted);
                // Stop after the first (and only) prompted round.
                false
            },
        );
        // Two pending reads each waited and ran no round; the third read
        // was `Present` and ran exactly one round, which authenticated.
        assert_eq!(waits.get(), 2);
        assert_eq!(outcomes.into_inner(), vec![true]);
    }

    /// What a wait was asked for: its bound in milliseconds, and whether it may end
    /// for a graphical login.
    #[derive(Default)]
    struct Waits(RefCell<vec::Vec<(u128, bool)>>);

    impl InputWait for Waits {
        fn wait(&self, bound: core::time::Duration, may_yield: bool) -> InputWake {
            self.0.borrow_mut().push((bound.as_millis(), may_yield));
            InputWake::Elapsed
        }
    }

    /// A display's driver that waited for the boot's screen comes up a moment after
    /// login does, so the first round, and no later one, gives it that moment, once
    /// the root has resolved. The wait ends for the display, or for somebody typing.
    #[test]
    fn a_boot_s_first_round_alone_waits_for_a_display_on_its_way() {
        for (awaited, asked) in [(true, vec![(500, true)]), (false, vec![])] {
            let waits = Waits::default();
            let loads = Cell::new(0u32);
            let rounds = Cell::new(0u32);
            supervise(
                &Offers::default(),
                || {
                    loads.set(loads.get() + 1);
                    if loads.get() == 1 {
                        DbLoad::Pending
                    } else {
                        DbLoad::Present(db())
                    }
                },
                || assert!(waits.0.borrow().is_empty(), "the root comes first"),
                || await_display(awaited, &waits),
                |_, _| {
                    assert_eq!(*waits.0.borrow(), asked);
                    rounds.set(rounds.get() + 1);
                    rounds.get() < 3
                },
            );
            assert_eq!(rounds.get(), 3);
        }
    }

    /// An installer image (or an unlock that gave up) reports `Absent`:
    /// `login` runs its fail-closed deny-all prompt straight away and never
    /// waits.
    #[test]
    fn an_absent_database_prompts_deny_all_without_waiting() {
        let waits = Cell::new(0u32);
        let denied = Cell::new(false);
        let offers = Offers::default();
        supervise(
            &offers,
            || DbLoad::Absent,
            || waits.set(waits.get() + 1),
            || {},
            |authenticator, _db| {
                denied.set(
                    authenticator
                        .authenticate(&Credentials {
                            username: "root",
                            password: Secret::new("root"),
                        })
                        .is_err(),
                );
                false
            },
        );
        assert_eq!(waits.get(), 0);
        assert!(
            denied.get(),
            "the deny-all authenticator refuses every credential"
        );
    }

    /// A database installed after `login` started is picked up by a later
    /// round rather than a stale early answer being cached for the
    /// process's lifetime: the `Absent` round refuses `root`/`root`, the
    /// later `Present` round accepts it (`plans/PI.md` P11).
    #[test]
    fn the_users_database_is_reloaded_before_each_round() {
        let calls = Cell::new(0u32);
        let outcomes = RefCell::new(vec![]);
        let offers = Offers::default();
        supervise(
            &offers,
            || {
                if calls.get() >= 1 {
                    DbLoad::Present(db())
                } else {
                    DbLoad::Absent
                }
            },
            || {},
            || {},
            |authenticator, _db| {
                let round = calls.get();
                calls.set(round + 1);
                let accepted = authenticator
                    .authenticate(&Credentials {
                        username: "root",
                        password: Secret::new("root"),
                    })
                    .is_ok();
                outcomes.borrow_mut().push(accepted);
                round < 1
            },
        );
        assert_eq!(outcomes.into_inner(), vec![false, true]);
    }

    /// The round is handed the database read to start it, so a graphical
    /// round lists the machine's accounts without a second read.
    #[test]
    fn the_round_receives_the_database_read_for_it() {
        let seen = RefCell::new(vec![]);
        let offers = Offers::default();
        supervise(
            &offers,
            || DbLoad::Present(db()),
            || {},
            || {},
            |_authenticator, database| {
                seen.borrow_mut()
                    .push(database.map(|db| db.records().len()));
                false
            },
        );
        assert_eq!(seen.into_inner(), vec![Some(1)]);
    }

    /// A round lasts as long as its session, and verifies the lock screen and
    /// every elevation too: a password reset, or an account locked, while it
    /// runs takes effect at the very next attempt.
    #[test]
    fn a_password_reset_during_a_round_refuses_the_old_password_at_once() {
        let reset = Cell::new(false);
        let outcomes = RefCell::new(vec![]);
        let offers = Offers::default();
        supervise(
            &offers,
            || {
                let password: &[u8] = if reset.get() { b"fresh" } else { b"root" };
                DbLoad::Present(db_with(password))
            },
            || {},
            || {},
            |authenticator, _db| {
                let attempt = |password| {
                    authenticator
                        .authenticate(&Credentials {
                            username: "root",
                            password: Secret::new(password),
                        })
                        .is_ok()
                };
                outcomes.borrow_mut().push(attempt("root"));
                reset.set(true);
                outcomes.borrow_mut().push(attempt("root"));
                outcomes.borrow_mut().push(attempt("fresh"));
                false
            },
        );
        assert_eq!(outcomes.into_inner(), vec![true, false, true]);
    }

    /// A verified password's NT hash is offered with the digest of the record
    /// it verified against; a refused one offers nothing.
    #[test]
    fn a_verified_password_offers_its_nt_hash_for_the_record_it_matched() {
        let offers = Offers::default();
        supervise(
            &offers,
            || DbLoad::Present(db()),
            || {},
            || {},
            |authenticator, _db| {
                let attempt = |password| {
                    authenticator
                        .authenticate(&Credentials {
                            username: "root",
                            password: Secret::new(password),
                        })
                        .is_ok()
                };
                assert!(!attempt("wrong"));
                assert!(attempt("root"));
                assert!(authenticator
                    .authenticate_uid(0, Secret::new("root"))
                    .is_ok());
                false
            },
        );
        let tairix_users::StoredPassword::Password(record) = db().records()[0].password().clone()
        else {
            panic!("the fixture holds a password");
        };
        let expected = (
            0,
            record.digest(),
            *tairix_crypto::ntlm::NtHash::of_password("root").as_bytes(),
        );
        assert_eq!(offers.0.into_inner(), vec![expected, expected]);
    }

    /// A round with no database is told so, rather than being handed an
    /// invented empty one it could not tell apart from a real machine with
    /// no accounts.
    #[test]
    fn a_round_with_no_database_is_handed_none() {
        let seen = RefCell::new(vec![]);
        let offers = Offers::default();
        supervise(
            &offers,
            || DbLoad::Absent,
            || {},
            || {},
            |_authenticator, database| {
                seen.borrow_mut().push(database.is_some());
                false
            },
        );
        assert_eq!(seen.into_inner(), vec![false]);
    }

    /// A console that dies on its first round returns immediately without
    /// reloading again — `init` is the relaunch path, not a spin here.
    #[test]
    fn a_dead_console_returns_after_one_round() {
        let loads = Cell::new(0u32);
        let rounds = Cell::new(0u32);
        let offers = Offers::default();
        supervise(
            &offers,
            || {
                loads.set(loads.get() + 1);
                DbLoad::Absent
            },
            || {},
            || {},
            |_authenticator, _db| {
                rounds.set(rounds.get() + 1);
                false
            },
        );
        assert_eq!(loads.get(), 1);
        assert_eq!(rounds.get(), 1);
    }
}
