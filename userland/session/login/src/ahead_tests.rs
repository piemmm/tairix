use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use super::{Ahead, Call};

/// What became of each desktop started, in order.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Told {
    Come(i64),
    Leave(i64),
}

#[derive(Clone, Default)]
struct Desktops {
    told: Rc<RefCell<Vec<Told>>>,
}

/// The authority's end of one desktop's standard input.
struct Gate {
    pid: i64,
    called: bool,
    desktops: Desktops,
}

impl Call for Gate {
    fn call(mut self) {
        self.called = true;
        self.desktops.told.borrow_mut().push(Told::Come(self.pid));
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        if !self.called {
            self.desktops.told.borrow_mut().push(Told::Leave(self.pid));
        }
    }
}

impl Desktops {
    fn start(&self, pid: i64) -> (i64, Gate) {
        let gate = Gate {
            pid,
            called: false,
            desktops: self.clone(),
        };
        (pid, gate)
    }

    fn told(&self) -> Vec<Told> {
        self.told.borrow().clone()
    }
}

#[test]
fn an_accepted_accounts_desktop_waits_and_is_called_once() {
    let desktops = Desktops::default();
    let mut ahead = Ahead::default();
    assert_eq!(
        ahead.accepted("ann", false, || Some(desktops.start(7))),
        None
    );
    assert_eq!(desktops.told(), [], "it waits while the login screen fades");

    assert_eq!(ahead.call("ann"), Some(7));
    assert_eq!(desktops.told(), [Told::Come(7)]);
    assert_eq!(ahead.call("ann"), None, "and is called once");
    drop(ahead);
    assert_eq!(desktops.told(), [Told::Come(7)], "nor told to leave after");
}

/// Every request the login screen makes after its verdict asks again, and none of them
/// starts a second desktop.
#[test]
fn an_account_named_again_keeps_the_desktop_it_has() {
    let desktops = Desktops::default();
    let mut ahead = Ahead::default();
    ahead.accepted("ann", false, || Some(desktops.start(7)));
    for _ in 0..3 {
        let again = ahead.accepted("ann", false, || panic!("a second desktop for ann"));
        assert_eq!(again, None);
    }
    assert_eq!(ahead.call("ann"), Some(7));
}

/// Only the account the login screen named last is shown: a desktop started for an
/// earlier one leaves without the screen, and never reaches it.
#[test]
fn another_account_named_since_lets_the_first_desktop_go() {
    let desktops = Desktops::default();
    let mut ahead = Ahead::default();
    ahead.accepted("ann", false, || Some(desktops.start(7)));
    let let_go = ahead.accepted("bo", false, || Some(desktops.start(8)));
    assert_eq!(let_go, Some(7), "to be collected");
    assert_eq!(desktops.told(), [Told::Leave(7)]);
    assert_eq!(ahead.call("ann"), None);
    assert_eq!(ahead.call("bo"), Some(8));
    assert_eq!(desktops.told(), [Told::Leave(7), Told::Come(8)]);
}

/// An account with a session of its own resumes that one, so none is started for it —
/// and one waiting for somebody else goes.
#[test]
fn an_account_that_resumes_is_given_no_second_desktop() {
    let desktops = Desktops::default();
    let mut ahead = Ahead::default();
    let mut started = false;
    ahead.accepted("ann", true, || {
        started = true;
        Some(desktops.start(7))
    });
    assert!(!started);
    assert_eq!(ahead.call("ann"), None);

    ahead.accepted("bo", false, || Some(desktops.start(8)));
    assert_eq!(
        ahead.accepted("ann", true, || panic!("ann resumes")),
        Some(8)
    );
    assert_eq!(desktops.told(), [Told::Leave(8)]);
    assert_eq!(ahead.call("ann"), None);
}

#[test]
fn a_desktop_that_would_not_start_leaves_none_waiting() {
    let mut ahead: Ahead<Gate> = Ahead::default();
    assert_eq!(ahead.accepted("ann", false, || None), None);
    assert_eq!(ahead.call("ann"), None, "so it is started in the open");
}

/// A round that ends with nobody called leaves no desktop behind it.
#[test]
fn a_round_that_ends_uncalled_lets_its_desktop_go() {
    let desktops = Desktops::default();
    let mut ahead = Ahead::default();
    ahead.accepted("ann", false, || Some(desktops.start(7)));
    drop(ahead);
    assert_eq!(desktops.told(), [Told::Leave(7)]);
}
