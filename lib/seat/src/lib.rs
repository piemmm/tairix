//! TAIRiX arch-neutral seat model (`lib/seat`, `plans/DISPLAY.md` D1).
//!
//! A **seat** is one physical display plus the keyboard and pointer attached
//! to it. This crate owns the pure, host-testable state machine behind seat
//! ownership: who holds the seat, how a hold is granted, released, and
//! forcibly revoked, and where a seat's input is routed while it is (or is
//! not) held. It is the one definition of that state machine — the in-kernel
//! seat registry and the user-space seat manager both build on it and never
//! re-derive it.
//!
//! # The model
//!
//! - A seat is either **unowned** or **held** under a [`Lease`] by exactly
//!   one task ([`SeatOwner`], the kernel-attested task identity — never a
//!   caller-supplied claim).
//! - An unowned seat is not anyone's to take. An administrator
//!   [gives](SeatState::give) it to one [`Grantee`] — a process alone, or a
//!   login session — and [`SeatState::acquire`] refuses every other claimant
//!   with [`SeatError::NotGiven`]. A new seat is given to nobody, so between
//!   two owners a program can never put a screen of its own up first.
//! - Whoever the seat is given to can be told apart before it takes it:
//!   [`SeatState::standing`] answers a claimant's lease, or that it holds none
//!   and the seat is its to take, so a program waiting for its screen can learn
//!   what screen that is and nobody else can.
//! - A free seat given to one process is [awaited](SeatState::is_awaited), and
//!   stays so once that process has ended, until whoever gave it says who has
//!   it next: what the last holder left on the screen is not anybody's to
//!   write over meanwhile.
//! - [`SeatState::acquire`] grants the lease only when no other task holds
//!   it; a second holder is refused with [`SeatError::SeatBusy`], never
//!   displaced. This is what makes "an ordinary task cannot steal focus"
//!   an enforced invariant rather than a documentation claim.
//! - [`SeatState::release`] and every owner-gated access check the caller
//!   against the recorded owner and refuse a non-owner with
//!   [`SeatError::NotOwner`] — a release is not a global "anyone may flip
//!   it back" switch.
//! - An administrator can [`SeatState::revoke`] a lease out from under a
//!   wedged or switched-away owner. Revocation is **observable**: the evicted
//!   owner's next owner-gated call is refused with the distinct
//!   [`SeatError::SeatRevoked`], so a well-behaved compositor learns it
//!   lost the seat instead of scribbling over the new foreground.
//! - Every successful acquire mints a fresh [`Lease`] carrying a
//!   monotonically increasing generation, so a lease held across a
//!   revoke/reacquire cycle can never be confused with the live one.
//! - While a seat is held, its key edges route to the owner's desktop
//!   channel; while it is unowned (including after a revoke), they route to
//!   the seat's foreground **text console** — never to a stale desktop
//!   channel. [`SeatState::route`] is that decision.
//!
//! Every transition is total: each illegal request maps to a typed
//! [`SeatError`], and no path panics — a denied caller receives an error
//! value and the seat state is unchanged (fail closed).
//!
//! # Where it sits
//!
//! `lib/seat` has no dependencies and is `no_std`: it holds policy-free
//! mechanism only. Identity arrives as the opaque [`SeatOwner`] the kernel
//! derives from its own task table; capability checks (`CAP_DISPLAY`,
//! `CAP_SEAT_ADMIN`) happen in the kernel *before* these methods are
//! reached. The kernel's seat registry (`kernel/core`) hosts one
//! [`SeatState`] per discovered display; the syscall layer maps
//! [`SeatError`] onto ABI error codes.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Identifies one seat: one physical display with its keyboard and pointer.
///
/// Seat identifiers are minted by the kernel's seat registry, one per
/// discovered display node (a text-only build has a single seat with no
/// display). They are stable for the life of the seat object.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct SeatId(pub u64);

/// The kernel-attested identity of the process a seat records as its owner.
///
/// This is the seat model's view of the kernel's process id: the caller of an
/// ownership-changing operation is identified by the kernel's per-CPU
/// current-task slot, never by a value the caller supplies, and names the
/// process that thread belongs to — a lease is per-process authority, which
/// the process teardown releases. The kernel converts its own id type into
/// this newtype at the boundary.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct SeatOwner(pub u64);

/// A process instance as the kernel mints it, or the login session anchored
/// at one.
///
/// Unlike a [`SeatOwner`] number it is never reused, so what was given to a
/// process that has ended is nobody's rather than the next one's.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct SeatInstance(pub [u8; 16]);

/// The one party a seat is given to, which alone may acquire it.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Grantee {
    /// One process, and nothing it starts.
    Process(SeatInstance),
    /// Every process of one login session.
    Session(SeatInstance),
}

/// Who asks to acquire a seat, as the kernel attests the caller.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct Claimant {
    /// The process, as a lease records it.
    pub owner: SeatOwner,
    /// The process's own instance.
    pub instance: SeatInstance,
    /// The login session it lies within.
    pub session: SeatInstance,
}

impl Grantee {
    /// Whether a seat given to this party is `claimant`'s to acquire.
    fn admits(self, claimant: Claimant) -> bool {
        match self {
            Self::Process(instance) => claimant.instance == instance,
            Self::Session(session) => claimant.session == session,
        }
    }
}

/// Index of a text console within a seat's console set.
///
/// The seat's *foreground* console is the one an unowned seat's key edges
/// drain to.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ConsoleIndex(pub u32);

/// A granted seat hold: the recorded owner plus the generation that makes
/// this grant distinguishable from every earlier one.
///
/// The generation increases on every successful [`SeatState::acquire`], so
/// a holder that was revoked and later reacquired holds a *different*
/// lease; a stale copy of the old one can never be mistaken for the live
/// grant.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Lease {
    /// The task the seat is held by.
    pub owner: SeatOwner,
    /// Monotonic grant counter for this seat; starts at 1 and never
    /// repeats.
    pub generation: u64,
}

/// Typed refusal of an illegal seat transition or access.
///
/// Every operation on [`SeatState`] is total: an illegal request returns
/// one of these values and leaves the seat unchanged. The syscall layer
/// maps them onto ABI error codes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SeatError {
    /// The seat is not given to the claimant, held or not.
    NotGiven,
    /// Another task currently holds the seat; the acquire is refused
    /// rather than displacing the holder.
    SeatBusy,
    /// The requested acquire came from the task that already holds the
    /// seat; a double acquire is a caller bug, surfaced rather than
    /// silently succeeding.
    AlreadyOwner,
    /// The caller is not the recorded owner of the seat.
    NotOwner,
    /// The seat has no owner, so there is nothing to revoke.
    SeatUnowned,
    /// The caller's lease was forcibly revoked; this distinct refusal is
    /// how the evicted owner learns it lost the seat.
    SeatRevoked,
}

/// Where a seat's key edges are delivered right now.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Route {
    /// The seat is unowned: input drains to its foreground text console.
    Text(ConsoleIndex),
    /// The seat is held: input drains to the owner's desktop channel.
    Desktop(SeatOwner),
}

/// The lease half of a seat's state.
///
/// `Revoked` is deliberately distinct from `Unowned`: the seat is equally
/// acquirable in both, but the *evicted* task's next owner-gated call must
/// be refused with [`SeatError::SeatRevoked`] so the loss is observable.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum LeaseState {
    /// Nobody holds the seat and no revocation is pending acknowledgement.
    Unowned,
    /// Exactly one task holds the seat.
    Held(Lease),
    /// An administrator revoked the lease; the seat is unowned, and
    /// `evicted`'s next owner-gated call sees the distinct refusal.
    Revoked {
        /// The task whose lease was revoked.
        evicted: SeatOwner,
    },
}

/// The complete state of one seat: its lease, whom it is given to, and its
/// foreground text console.
///
/// This is a pure value type: it performs no capability checks (the kernel
/// gates every entry point before reaching it) and takes no locks (the
/// registry hosting it owns the synchronisation).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SeatState {
    lease: LeaseState,
    given: Option<Grantee>,
    /// Who last gave the seat to one process, and so is to say who has it once
    /// that process has ended.
    keeper: Option<SeatInstance>,
    foreground: ConsoleIndex,
    /// Generation of the most recently minted lease; the next acquire
    /// mints `generations + 1`.
    generations: u64,
}

impl SeatState {
    /// A fresh, unowned seat given to nobody, whose input drains to
    /// `foreground`.
    #[must_use]
    pub const fn new(foreground: ConsoleIndex) -> Self {
        Self {
            lease: LeaseState::Unowned,
            given: None,
            keeper: None,
            foreground,
            generations: 0,
        }
    }

    /// Give the seat, as `giver`, to `grantee` in place of whomever it was given
    /// to, or to nobody (administrator path).
    ///
    /// Decides who may acquire it from here on. A lease already held stands
    /// until it ends: taking that away is [`Self::revoke`]'s.
    pub fn give(&mut self, giver: SeatInstance, grantee: Option<Grantee>) {
        self.given = grantee;
        self.keeper = matches!(grantee, Some(Grantee::Process(_))).then_some(giver);
    }

    /// The process `instance` has ended: a seat given to it alone is nobody's to
    /// take, and one it gave has nobody left to say who is next.
    pub fn process_ended(&mut self, instance: SeatInstance) {
        if self.given == Some(Grantee::Process(instance)) {
            self.given = None;
        }
        if self.keeper == Some(instance) {
            self.keeper = None;
        }
    }

    /// Whether nobody holds the seat and somebody is on their way to it: the one
    /// process it is given to, or whoever gave it, once that process has ended.
    ///
    /// Never so of a seat given to a login session, whose programs may as well be
    /// a shell's, or given to nobody.
    #[must_use]
    pub fn is_awaited(&self) -> bool {
        let coming = matches!(self.given, Some(Grantee::Process(_))) || self.keeper.is_some();
        coming && self.owner().is_none()
    }

    /// Grant the seat to `claimant`, minting a fresh [`Lease`].
    ///
    /// Succeeds only when the seat is given to the claimant and no other task
    /// holds it. A pending revocation does not block a new acquire — an
    /// acquire is an explicit, capability-checked new claim, so it clears the
    /// revocation marker even when the claimant is the evicted task
    /// itself (reacquiring *is* acknowledging the loss).
    ///
    /// # Errors
    ///
    /// - [`SeatError::AlreadyOwner`] — the claimant already holds the seat.
    /// - [`SeatError::NotGiven`] — the seat is not given to the claimant,
    ///   whoever holds it.
    /// - [`SeatError::SeatBusy`] — another task holds the seat.
    pub fn acquire(&mut self, claimant: Claimant) -> Result<Lease, SeatError> {
        if self.owner() == Some(claimant.owner) {
            return Err(SeatError::AlreadyOwner);
        }
        if !self.is_given_to(claimant) {
            return Err(SeatError::NotGiven);
        }
        match self.lease {
            LeaseState::Held(_) => Err(SeatError::SeatBusy),
            LeaseState::Unowned | LeaseState::Revoked { .. } => {
                self.generations += 1;
                let lease = Lease {
                    owner: claimant.owner,
                    generation: self.generations,
                };
                self.lease = LeaseState::Held(lease);
                Ok(lease)
            }
        }
    }

    /// Release the seat held by `task`, returning it to the text
    /// foreground.
    ///
    /// # Errors
    ///
    /// - [`SeatError::NotOwner`] — `task` does not hold the seat (it is
    ///   unowned, or held by another task).
    /// - [`SeatError::SeatRevoked`] — `task`'s lease was revoked; the
    ///   refusal acknowledges the pending revocation, so later calls by
    ///   `task` see plain [`SeatError::NotOwner`].
    pub fn release(&mut self, task: SeatOwner) -> Result<(), SeatError> {
        match self.lease {
            LeaseState::Held(lease) if lease.owner == task => {
                self.lease = LeaseState::Unowned;
                Ok(())
            }
            LeaseState::Revoked { evicted } if evicted == task => {
                self.lease = LeaseState::Unowned;
                Err(SeatError::SeatRevoked)
            }
            LeaseState::Held(_) | LeaseState::Unowned | LeaseState::Revoked { .. } => {
                Err(SeatError::NotOwner)
            }
        }
    }

    /// Forcibly revoke the current lease (administrator path).
    ///
    /// Returns the evicted owner so the caller can audit-log the
    /// decision. The seat becomes acquirable immediately; the evicted
    /// task's next owner-gated call is refused with
    /// [`SeatError::SeatRevoked`].
    ///
    /// # Errors
    ///
    /// - [`SeatError::SeatUnowned`] — no lease is held, so there is
    ///   nothing to revoke.
    pub fn revoke(&mut self) -> Result<SeatOwner, SeatError> {
        match self.lease {
            LeaseState::Held(lease) => {
                self.lease = LeaseState::Revoked {
                    evicted: lease.owner,
                };
                Ok(lease.owner)
            }
            LeaseState::Unowned | LeaseState::Revoked { .. } => Err(SeatError::SeatUnowned),
        }
    }

    /// Check an owner-gated access (present a frame, drain the desktop
    /// keyboard channel) by `task` against the live lease.
    ///
    /// # Errors
    ///
    /// - [`SeatError::SeatRevoked`] — `task`'s lease was revoked.
    /// - [`SeatError::NotOwner`] — `task` does not hold the seat.
    pub fn access(&self, task: SeatOwner) -> Result<Lease, SeatError> {
        match self.lease {
            LeaseState::Held(lease) if lease.owner == task => Ok(lease),
            LeaseState::Revoked { evicted } if evicted == task => Err(SeatError::SeatRevoked),
            LeaseState::Held(_) | LeaseState::Unowned | LeaseState::Revoked { .. } => {
                Err(SeatError::NotOwner)
            }
        }
    }

    /// What `claimant` is to this seat: its live lease, or `None` where it holds
    /// none and the seat is given to it, so is its to take.
    ///
    /// # Errors
    ///
    /// - [`SeatError::SeatRevoked`] — `claimant`'s lease was revoked and it has
    ///   yet to acknowledge that, whether or not the seat is given to it.
    /// - [`SeatError::NotOwner`] — `claimant` neither holds the seat nor is
    ///   given it.
    pub fn standing(&self, claimant: Claimant) -> Result<Option<Lease>, SeatError> {
        match self.access(claimant.owner) {
            Ok(lease) => Ok(Some(lease)),
            Err(SeatError::NotOwner) if self.is_given_to(claimant) => Ok(None),
            Err(refused) => Err(refused),
        }
    }

    fn is_given_to(&self, claimant: Claimant) -> bool {
        self.given.is_some_and(|grantee| grantee.admits(claimant))
    }

    /// Check that `lease` is this seat's **live** grant — the exact
    /// owner *and* generation minted by the most recent successful
    /// [`SeatState::acquire`]. This is the present-path check: a display
    /// driver scans out on behalf of the lease holder only while that
    /// precise lease is live, so a stale pre-revoke handle can never be
    /// mistaken for the live one even when its owner later reacquired
    /// the seat.
    ///
    /// # Errors
    ///
    /// - [`SeatError::SeatRevoked`] — `lease.owner`'s hold was forcibly
    ///   revoked and the eviction is still unacknowledged; the distinct
    ///   refusal is how the evicted holder learns it lost the seat.
    /// - [`SeatError::NotOwner`] — `lease` is not the live grant for any
    ///   other reason: the seat is unowned, held by another task, or held
    ///   by the same owner under a *newer* generation (the presented
    ///   handle is stale).
    pub fn verify(&self, lease: Lease) -> Result<(), SeatError> {
        match self.lease {
            LeaseState::Held(live) if live == lease => Ok(()),
            LeaseState::Revoked { evicted } if evicted == lease.owner => {
                Err(SeatError::SeatRevoked)
            }
            LeaseState::Held(_) | LeaseState::Unowned | LeaseState::Revoked { .. } => {
                Err(SeatError::NotOwner)
            }
        }
    }

    /// The task currently holding the seat, if any.
    #[must_use]
    pub fn owner(&self) -> Option<SeatOwner> {
        match self.lease {
            LeaseState::Held(lease) => Some(lease.owner),
            LeaseState::Unowned | LeaseState::Revoked { .. } => None,
        }
    }

    /// Where this seat's key edges are delivered right now.
    ///
    /// A held seat routes to the owner's desktop channel; an unowned seat
    /// — including one whose lease was just revoked — routes to the
    /// foreground text console, never to a stale desktop channel.
    #[must_use]
    pub fn route(&self) -> Route {
        match self.lease {
            LeaseState::Held(lease) => Route::Desktop(lease.owner),
            LeaseState::Unowned | LeaseState::Revoked { .. } => Route::Text(self.foreground),
        }
    }

    /// The text console an unowned seat's input drains to.
    #[must_use]
    pub const fn foreground_console(&self) -> ConsoleIndex {
        self.foreground
    }

    /// The generation of the most recently minted lease — the seat's
    /// monotonic grant counter — or `0` if the seat has never been
    /// acquired. Observability for the seat inventory; the routing and
    /// ownership checks always consult the live lease, never this counter.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generations
    }

    /// Retarget the seat's foreground text console (the console-switch
    /// half of a foreground handoff). Takes effect immediately for an
    /// unowned seat; a held seat keeps routing to its owner until the
    /// lease ends.
    pub fn set_foreground_console(&mut self, console: ConsoleIndex) {
        self.foreground = console;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WM: SeatOwner = SeatOwner(7);
    const INTRUDER: SeatOwner = SeatOwner(9);
    const CONSOLE: ConsoleIndex = ConsoleIndex(0);
    /// The login session every claimant lies within unless a test says
    /// otherwise.
    const LOGIN: SeatInstance = SeatInstance([0x5E; 16]);
    /// Who gives the seat in these tests.
    const GIVER: SeatInstance = SeatInstance([0x61; 16]);

    /// The one process numbered `owner` in these tests.
    fn instance(owner: SeatOwner) -> SeatInstance {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&owner.0.to_be_bytes());
        SeatInstance(bytes)
    }

    fn claimant(owner: SeatOwner) -> Claimant {
        Claimant {
            owner,
            instance: instance(owner),
            session: LOGIN,
        }
    }

    /// Give the seat to `owner`'s process and have it acquire.
    fn take(seat: &mut SeatState, owner: SeatOwner) -> Result<Lease, SeatError> {
        seat.give(GIVER, Some(Grantee::Process(instance(owner))));
        seat.acquire(claimant(owner))
    }

    fn held_seat() -> (SeatState, Lease) {
        let mut seat = SeatState::new(CONSOLE);
        let lease = take(&mut seat, WM).expect("a given, unowned seat is acquirable");
        (seat, lease)
    }

    #[test]
    fn a_fresh_seat_is_nobodys_to_take() {
        let mut seat = SeatState::new(CONSOLE);
        assert_eq!(seat.acquire(claimant(WM)), Err(SeatError::NotGiven));
        assert_eq!(seat.owner(), None);
        assert_eq!(seat.generation(), 0);
        assert_eq!(seat.route(), Route::Text(CONSOLE));
    }

    #[test]
    fn a_seat_given_to_a_process_is_no_other_process_of_its_sessions() {
        let mut seat = SeatState::new(CONSOLE);
        seat.give(GIVER, Some(Grantee::Process(instance(WM))));
        assert_eq!(claimant(INTRUDER).session, claimant(WM).session);
        assert_eq!(seat.acquire(claimant(INTRUDER)), Err(SeatError::NotGiven));
        assert!(seat.acquire(claimant(WM)).is_ok());
    }

    #[test]
    fn a_seat_given_to_a_session_is_every_process_of_it() {
        let elsewhere = Claimant {
            session: instance(INTRUDER),
            ..claimant(INTRUDER)
        };
        for owner in [WM, INTRUDER] {
            let mut seat = SeatState::new(CONSOLE);
            seat.give(GIVER, Some(Grantee::Session(LOGIN)));
            assert_eq!(seat.acquire(elsewhere), Err(SeatError::NotGiven));
            assert!(seat.acquire(claimant(owner)).is_ok());
        }
    }

    #[test]
    fn the_session_a_process_anchors_and_the_process_are_given_apart() {
        // A desktop's login session is named by the desktop's own instance, so
        // only the grantee's kind keeps the applications in it from the seat.
        let anchor = instance(WM);
        let desktop = Claimant {
            session: anchor,
            ..claimant(WM)
        };
        let application = Claimant {
            session: anchor,
            ..claimant(INTRUDER)
        };
        let mut seat = SeatState::new(CONSOLE);
        seat.give(GIVER, Some(Grantee::Process(anchor)));
        assert_eq!(seat.acquire(application), Err(SeatError::NotGiven));
        assert!(seat.acquire(desktop).is_ok());

        let mut seat = SeatState::new(CONSOLE);
        seat.give(GIVER, Some(Grantee::Session(anchor)));
        assert!(seat.acquire(application).is_ok());
    }

    #[test]
    fn a_process_that_reuses_a_number_inherits_nothing_given_to_the_last() {
        let mut seat = SeatState::new(CONSOLE);
        seat.give(GIVER, Some(Grantee::Process(instance(WM))));
        let successor = Claimant {
            instance: instance(INTRUDER),
            ..claimant(WM)
        };
        assert_eq!(seat.acquire(successor), Err(SeatError::NotGiven));
    }

    #[test]
    fn a_seat_given_on_is_no_longer_the_last_partys() {
        for next in [None, Some(Grantee::Process(instance(INTRUDER)))] {
            let mut seat = SeatState::new(CONSOLE);
            seat.give(GIVER, Some(Grantee::Process(instance(WM))));
            seat.give(GIVER, next);
            assert_eq!(seat.acquire(claimant(WM)), Err(SeatError::NotGiven));
            assert_eq!(seat.acquire(claimant(INTRUDER)).is_ok(), next.is_some());
        }
    }

    #[test]
    fn giving_a_held_seat_on_leaves_its_holder_until_it_lets_go() {
        let (mut seat, lease) = held_seat();
        seat.give(GIVER, Some(Grantee::Process(instance(INTRUDER))));
        assert_eq!(seat.access(WM), Ok(lease));
        assert_eq!(
            seat.acquire(claimant(INTRUDER)),
            Err(SeatError::SeatBusy),
            "the next party waits for the seat like any other"
        );
        seat.release(WM).expect("the holder lets go");
        assert_eq!(seat.acquire(claimant(WM)), Err(SeatError::NotGiven));
        assert!(seat.acquire(claimant(INTRUDER)).is_ok());
    }

    #[test]
    fn a_free_seat_given_to_one_process_is_awaited_until_its_giver_says_who_is_next() {
        let mut seat = SeatState::new(CONSOLE);
        assert!(!seat.is_awaited(), "a seat given to nobody");
        seat.give(GIVER, Some(Grantee::Process(instance(WM))));
        assert!(seat.is_awaited());
        seat.acquire(claimant(WM)).expect("given and free");
        assert!(!seat.is_awaited(), "a seat already taken");

        seat.give(GIVER, Some(Grantee::Process(instance(INTRUDER))));
        assert!(
            !seat.is_awaited(),
            "a seat its last holder has yet to leave"
        );
        seat.release(WM).expect("the holder lets go");
        assert!(seat.is_awaited());

        seat.process_ended(instance(INTRUDER));
        assert_eq!(
            seat.acquire(claimant(INTRUDER)),
            Err(SeatError::NotGiven),
            "it is nobody's to take"
        );
        assert!(
            seat.is_awaited(),
            "and its giver has yet to say whose it is"
        );
        seat.give(GIVER, None);
        assert!(!seat.is_awaited());
    }

    #[test]
    fn a_seat_whose_giver_has_ended_is_awaited_only_while_its_grantee_lives() {
        for giver_first in [true, false] {
            let mut seat = SeatState::new(CONSOLE);
            seat.give(GIVER, Some(Grantee::Process(instance(WM))));
            seat.process_ended(instance(INTRUDER));
            let ends = if giver_first {
                [GIVER, instance(WM)]
            } else {
                [instance(WM), GIVER]
            };
            seat.process_ended(ends[0]);
            assert!(seat.is_awaited());
            assert_eq!(seat.acquire(claimant(WM)).is_ok(), giver_first);
            let _ = seat.release(WM);
            seat.process_ended(ends[1]);
            assert!(!seat.is_awaited(), "nobody is left to come");
        }
    }

    #[test]
    fn a_seat_given_to_a_session_is_awaited_by_nobody_and_outlives_its_first_process() {
        let mut seat = SeatState::new(CONSOLE);
        seat.give(GIVER, Some(Grantee::Process(instance(INTRUDER))));
        seat.give(GIVER, Some(Grantee::Session(LOGIN)));
        assert!(!seat.is_awaited());
        seat.process_ended(LOGIN);
        assert!(seat.acquire(claimant(WM)).is_ok());
    }

    #[test]
    fn a_fresh_seat_is_unowned_and_routes_to_the_text_foreground() {
        let seat = SeatState::new(CONSOLE);
        assert_eq!(seat.owner(), None);
        assert_eq!(seat.route(), Route::Text(CONSOLE));
    }

    #[test]
    fn acquire_records_the_owner_and_routes_to_the_desktop() {
        let (seat, lease) = held_seat();
        assert_eq!(lease.owner, WM);
        assert_eq!(seat.owner(), Some(WM));
        assert_eq!(seat.route(), Route::Desktop(WM));
    }

    #[test]
    fn a_second_task_cannot_steal_a_held_seat() {
        let (mut seat, _) = held_seat();
        assert_eq!(seat.acquire(claimant(INTRUDER)), Err(SeatError::NotGiven));
        assert_eq!(take(&mut seat, INTRUDER), Err(SeatError::SeatBusy));
        assert_eq!(seat.owner(), Some(WM));
    }

    #[test]
    fn a_double_acquire_by_the_owner_is_refused() {
        let (mut seat, _) = held_seat();
        assert_eq!(seat.acquire(claimant(WM)), Err(SeatError::AlreadyOwner));
        seat.give(GIVER, None);
        assert_eq!(seat.acquire(claimant(WM)), Err(SeatError::AlreadyOwner));
        assert_eq!(seat.owner(), Some(WM));
    }

    #[test]
    fn release_returns_the_seat_to_the_text_foreground() {
        let (mut seat, _) = held_seat();
        assert_eq!(seat.release(WM), Ok(()));
        assert_eq!(seat.owner(), None);
        assert_eq!(seat.route(), Route::Text(CONSOLE));
    }

    #[test]
    fn a_non_owner_cannot_release_a_held_seat() {
        let (mut seat, _) = held_seat();
        assert_eq!(seat.release(INTRUDER), Err(SeatError::NotOwner));
        assert_eq!(seat.owner(), Some(WM));
        assert_eq!(seat.route(), Route::Desktop(WM));
    }

    #[test]
    fn releasing_an_unowned_seat_is_refused() {
        let mut seat = SeatState::new(CONSOLE);
        assert_eq!(seat.release(WM), Err(SeatError::NotOwner));
    }

    #[test]
    fn revoke_evicts_the_owner_and_returns_input_to_text() {
        let (mut seat, _) = held_seat();
        assert_eq!(seat.revoke(), Ok(WM));
        assert_eq!(seat.owner(), None);
        assert_eq!(seat.route(), Route::Text(CONSOLE));
    }

    #[test]
    fn revoking_an_unowned_seat_is_refused() {
        let mut seat = SeatState::new(CONSOLE);
        assert_eq!(seat.revoke(), Err(SeatError::SeatUnowned));
        let (mut seat, _) = held_seat();
        seat.revoke().expect("held seat revokes");
        assert_eq!(seat.revoke(), Err(SeatError::SeatUnowned));
    }

    #[test]
    fn the_evicted_owner_observes_the_revocation_on_access() {
        let (mut seat, _) = held_seat();
        seat.revoke().expect("held seat revokes");
        assert_eq!(seat.access(WM), Err(SeatError::SeatRevoked));
        assert_eq!(seat.access(INTRUDER), Err(SeatError::NotOwner));
    }

    #[test]
    fn the_evicted_owner_observes_the_revocation_once_on_release() {
        let (mut seat, _) = held_seat();
        seat.revoke().expect("held seat revokes");
        assert_eq!(seat.release(WM), Err(SeatError::SeatRevoked));
        assert_eq!(seat.release(WM), Err(SeatError::NotOwner));
        assert_eq!(seat.access(WM), Err(SeatError::NotOwner));
    }

    #[test]
    fn a_revoked_seat_is_acquirable_and_the_marker_clears() {
        let (mut seat, _) = held_seat();
        seat.revoke().expect("held seat revokes");
        let lease = take(&mut seat, INTRUDER).expect("revoked seat is acquirable");
        assert_eq!(lease.owner, INTRUDER);
        assert_eq!(seat.route(), Route::Desktop(INTRUDER));
        assert_eq!(seat.access(WM), Err(SeatError::NotOwner));
    }

    #[test]
    fn the_evicted_owner_may_reacquire_a_seat_still_given_to_it() {
        let (mut seat, first) = held_seat();
        seat.revoke().expect("held seat revokes");
        let second = seat
            .acquire(claimant(WM))
            .expect("an acquire is a new claim");
        assert_eq!(second.owner, WM);
        assert!(second.generation > first.generation);
        assert_eq!(seat.access(WM), Ok(second));
    }

    #[test]
    fn generations_increase_across_every_grant() {
        let mut seat = SeatState::new(CONSOLE);
        assert_eq!(seat.generation(), 0);
        let a = take(&mut seat, WM).expect("acquire");
        seat.release(WM).expect("release");
        let b = take(&mut seat, INTRUDER).expect("acquire");
        seat.revoke().expect("revoke");
        let c = take(&mut seat, WM).expect("acquire");
        assert_eq!((a.generation, b.generation, c.generation), (1, 2, 3));
        assert_eq!(seat.generation(), 3);
    }

    #[test]
    fn access_by_the_owner_returns_the_live_lease() {
        let (seat, lease) = held_seat();
        assert_eq!(seat.access(WM), Ok(lease));
        assert_eq!(seat.access(INTRUDER), Err(SeatError::NotOwner));
    }

    #[test]
    fn access_to_an_unowned_seat_is_refused() {
        let seat = SeatState::new(CONSOLE);
        assert_eq!(seat.access(WM), Err(SeatError::NotOwner));
    }

    #[test]
    fn a_seat_answers_its_holder_and_whoever_it_is_given_to_and_nobody_else() {
        let mut seat = SeatState::new(CONSOLE);
        assert_eq!(seat.standing(claimant(WM)), Err(SeatError::NotOwner));

        seat.give(GIVER, Some(Grantee::Process(instance(WM))));
        assert_eq!(seat.standing(claimant(WM)), Ok(None));
        assert_eq!(seat.standing(claimant(INTRUDER)), Err(SeatError::NotOwner));
        let successor = Claimant {
            instance: instance(INTRUDER),
            ..claimant(WM)
        };
        assert_eq!(seat.standing(successor), Err(SeatError::NotOwner));

        // Given on while it is held: its holder has its lease until it lets go,
        // and the next party is told the seat is coming to it.
        let lease = seat.acquire(claimant(WM)).expect("given and unowned");
        seat.give(GIVER, Some(Grantee::Session(LOGIN)));
        assert_eq!(seat.standing(claimant(WM)), Ok(Some(lease)));
        assert_eq!(seat.standing(claimant(INTRUDER)), Ok(None));
        let elsewhere = Claimant {
            session: instance(INTRUDER),
            ..claimant(INTRUDER)
        };
        assert_eq!(seat.standing(elsewhere), Err(SeatError::NotOwner));
    }

    #[test]
    fn an_evicted_party_the_seat_is_still_given_to_learns_of_the_loss_first() {
        let (mut seat, _) = held_seat();
        seat.revoke().expect("held seat revokes");
        assert_eq!(seat.standing(claimant(WM)), Err(SeatError::SeatRevoked));
        assert_eq!(seat.release(WM), Err(SeatError::SeatRevoked));
        assert_eq!(seat.standing(claimant(WM)), Ok(None));
    }

    #[test]
    fn verify_accepts_exactly_the_live_lease() {
        let (seat, lease) = held_seat();
        assert_eq!(seat.verify(lease), Ok(()));
        // A forged or mistaken handle naming another owner is refused.
        let forged = Lease {
            owner: INTRUDER,
            generation: lease.generation,
        };
        assert_eq!(seat.verify(forged), Err(SeatError::NotOwner));
    }

    #[test]
    fn verify_refuses_a_revoked_lease_distinctly() {
        let (mut seat, lease) = held_seat();
        seat.revoke().expect("held seat revokes");
        // The evicted holder's handle observes the distinct refusal.
        assert_eq!(seat.verify(lease), Err(SeatError::SeatRevoked));
        // A third party's handle stays a plain non-owner refusal.
        let other = Lease {
            owner: INTRUDER,
            generation: lease.generation,
        };
        assert_eq!(seat.verify(other), Err(SeatError::NotOwner));
    }

    #[test]
    fn verify_refuses_a_stale_generation_after_reacquire() {
        let (mut seat, stale) = held_seat();
        seat.revoke().expect("held seat revokes");
        let live = seat
            .acquire(claimant(WM))
            .expect("an acquire is a new claim");
        // The owner reacquired: the pre-revoke handle is dead even though
        // its owner once again holds the seat.
        assert_eq!(seat.verify(stale), Err(SeatError::NotOwner));
        assert_eq!(seat.verify(live), Ok(()));
    }

    #[test]
    fn verify_refuses_any_lease_on_an_unowned_seat() {
        let (mut seat, lease) = held_seat();
        seat.release(WM).expect("owner releases");
        assert_eq!(seat.verify(lease), Err(SeatError::NotOwner));
    }

    #[test]
    fn the_foreground_console_is_retargetable() {
        let mut seat = SeatState::new(CONSOLE);
        let other = ConsoleIndex(2);
        seat.set_foreground_console(other);
        assert_eq!(seat.foreground_console(), other);
        assert_eq!(seat.route(), Route::Text(other));
        take(&mut seat, WM).expect("acquire");
        assert_eq!(seat.route(), Route::Desktop(WM));
        seat.release(WM).expect("release");
        assert_eq!(seat.route(), Route::Text(other));
    }
}
