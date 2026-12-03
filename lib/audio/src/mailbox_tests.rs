use super::*;

/// What the fake kernel was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Bind(u64),
    Admit(u64),
    Unbind(u64),
    Watch(u64, WaitSetOp, u64, u64),
}

/// A kernel that records its calls, holds the ports bound and refuses a
/// second bind of one as the real one does, and refuses admission or a
/// watch while told to.
#[derive(Default)]
struct Kernel {
    calls: Vec<Call>,
    bound: Vec<u64>,
    refuse_admit: bool,
    refuse_watch: bool,
}

impl Mailboxes for Kernel {
    fn bind(&mut self, port: u64) -> Result<(), Errno> {
        self.calls.push(Call::Bind(port));
        if self.bound.contains(&port) {
            return Err(Errno::AlreadyExists);
        }
        self.bound.push(port);
        Ok(())
    }

    fn admit(&mut self, port: u64) -> Result<(), Errno> {
        self.calls.push(Call::Admit(port));
        if self.refuse_admit {
            Err(Errno::NotFound)
        } else {
            Ok(())
        }
    }

    fn unbind(&mut self, port: u64) -> Result<(), Errno> {
        self.calls.push(Call::Unbind(port));
        self.bound.retain(|&held| held != port);
        Ok(())
    }

    fn watch(&mut self, set: u64, op: WaitSetOp, port: u64, token: u64) -> Result<(), Errno> {
        self.calls.push(Call::Watch(set, op, port, token));
        if self.refuse_watch {
            Err(Errno::OutOfMemory)
        } else {
            Ok(())
        }
    }
}

const PORT: u64 = 0x40;

#[test]
fn a_mailbox_is_bound_and_admitted_once() {
    let (mut bound, mut kernel) = (Bound::new(), Kernel::default());
    assert_eq!(bound.adopt(PORT, &mut kernel), Ok(()));
    assert_eq!(bound.adopt(PORT, &mut kernel), Ok(()));
    assert_eq!(kernel.calls, [Call::Bind(PORT), Call::Admit(PORT)]);
    assert!(bound.holds(PORT));
}

#[test]
fn a_mailbox_refused_admission_is_let_go_so_the_next_stream_may_bind_it() {
    let (mut bound, mut kernel) = (Bound::new(), Kernel::default());
    kernel.refuse_admit = true;
    assert_eq!(bound.adopt(PORT, &mut kernel), Err(Errno::NotFound));
    assert!(!bound.holds(PORT));
    assert_eq!(kernel.calls.last(), Some(&Call::Unbind(PORT)));
    kernel.refuse_admit = false;
    assert_eq!(
        bound.adopt(PORT, &mut kernel),
        Ok(()),
        "the service gives the next stream the same mailbox"
    );
}

#[test]
fn only_a_mailbox_this_transport_bound_is_let_go() {
    let (mut bound, mut kernel) = (Bound::new(), Kernel::default());
    assert_eq!(bound.release(PORT, &mut kernel), Ok(false));
    assert!(kernel.calls.is_empty());
    bound.adopt(PORT, &mut kernel).expect("bound");
    assert_eq!(bound.release(PORT, &mut kernel), Ok(true));
    assert_eq!(kernel.calls.last(), Some(&Call::Unbind(PORT)));
    assert!(!bound.holds(PORT));
}

const WAKES: Wakes = Wakes { set: 7, token: 3 };

#[test]
fn a_mailbox_wakes_only_while_it_listens_and_once() {
    let mut watched = Watched::new(PORT, WAKES, Pace::Notices);
    let mut kernel = Kernel::default();
    assert!(!watched.listening(), "resting from the first");
    assert_eq!(
        watched.set_listening(&mut kernel, false),
        Watch::Done(false)
    );
    assert!(kernel.calls.is_empty(), "resting already");
    assert_eq!(watched.set_listening(&mut kernel, true), Watch::Done(true));
    assert_eq!(
        watched.set_listening(&mut kernel, true),
        Watch::Done(false),
        "listening already"
    );
    assert_eq!(
        watched.set_listening(&mut kernel, false),
        Watch::Done(false)
    );
    assert_eq!(
        watched.set_listening(&mut kernel, false),
        Watch::Done(false)
    );
    assert!(!watched.listening());
    assert_eq!(
        kernel.calls,
        [
            Call::Watch(7, WaitSetOp::Add, PORT, 3),
            Call::Watch(7, WaitSetOp::Del, PORT, 3)
        ]
    );
}

/// Nothing wakes a program paced by its notices to write once they cannot be
/// watched, so its stream is to be let go.
#[test]
fn a_refused_watch_deafens_a_stream_its_notices_pace() {
    let mut kernel = Kernel {
        refuse_watch: true,
        ..Kernel::default()
    };
    let mut watched = Watched::new(PORT, WAKES, Pace::Notices);
    assert_eq!(
        watched.set_listening(&mut kernel, true),
        Watch::Deaf(Errno::OutOfMemory)
    );
    assert!(!watched.listening());
}

/// A refusal leaving a stream playing is said once until the kernel makes a
/// change, and asked again only once the change is wanted afresh, however
/// many turns of its program want it meanwhile.
#[test]
fn a_refused_watch_of_a_clock_paced_stream_is_said_once_and_asked_once_a_flip() {
    let mut kernel = Kernel {
        refuse_watch: true,
        ..Kernel::default()
    };
    let mut watched = Watched::new(PORT, WAKES, Pace::Clock);
    assert_eq!(
        watched.set_listening(&mut kernel, true),
        Watch::Unchanged(Errno::OutOfMemory)
    );
    assert!(!watched.listening(), "still resting");
    let asked = kernel.calls.len();
    assert_eq!(
        watched.set_listening(&mut kernel, true),
        Watch::StillUnchanged
    );
    assert_eq!(
        kernel.calls.len(),
        asked,
        "not asked again while still wanted"
    );
    for _ in 0..3 {
        assert_eq!(
            watched.set_listening(&mut kernel, false),
            Watch::Done(false)
        );
        assert_eq!(
            watched.set_listening(&mut kernel, true),
            Watch::StillUnchanged,
            "asked again, and said already"
        );
    }
    assert_eq!(
        kernel.calls.len(),
        asked + 3,
        "once each time wanted afresh"
    );
    kernel.refuse_watch = false;
    assert_eq!(
        watched.set_listening(&mut kernel, false),
        Watch::Done(false)
    );
    assert_eq!(watched.set_listening(&mut kernel, true), Watch::Done(true));
    kernel.refuse_watch = true;
    assert_eq!(
        watched.set_listening(&mut kernel, false),
        Watch::Unchanged(Errno::OutOfMemory),
        "a change made since: news again"
    );
    assert!(watched.listening(), "still watched");
}

/// Resting only saves wakes, so a refusal to rest leaves even a stream its
/// notices pace playing, said once.
#[test]
fn a_refusal_to_rest_leaves_the_stream_playing() {
    let mut kernel = Kernel::default();
    let mut watched = Watched::new(PORT, WAKES, Pace::Notices);
    assert_eq!(watched.set_listening(&mut kernel, true), Watch::Done(true));
    kernel.refuse_watch = true;
    assert_eq!(
        watched.set_listening(&mut kernel, false),
        Watch::Unchanged(Errno::OutOfMemory)
    );
    assert_eq!(watched.set_listening(&mut kernel, true), Watch::Done(false));
    assert_eq!(
        watched.set_listening(&mut kernel, false),
        Watch::StillUnchanged
    );
    assert!(watched.listening(), "still watched");
    assert_eq!(
        watched.stop(&mut kernel),
        Err(Errno::OutOfMemory),
        "letting it go says the refusal whatever was said"
    );
    kernel.refuse_watch = false;
    assert_eq!(watched.stop(&mut kernel), Ok(()));
    assert!(!watched.listening());
    assert_eq!(watched.stop(&mut kernel), Ok(()), "resting: nothing to ask");
}
