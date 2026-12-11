//! Unit tests for announcing the file server, over a fake discovery service.

use super::*;
use alloc::rc::Rc;
use core::cell::RefCell;
use tairix_abi::net_ipc::IF_NAME_LEN;

/// What the fake service was asked, and how it answers.
#[derive(Default)]
struct Fake {
    /// Every label published, in order.
    published: Vec<Vec<u8>>,
    /// Sessions ended.
    ended: usize,
    /// Whether a session is open.
    open: bool,
    /// The next publication's refusal, if any.
    refuse: Option<DiscoveryError>,
    /// The next collect's refusal, if any.
    collect_refused: Option<DiscoveryError>,
}

impl Discovery for Fake {
    fn publish(&mut self, label: &[u8]) -> Result<u32, DiscoveryError> {
        assert!(!self.open, "one session at a time");
        if let Some(refused) = self.refuse.take() {
            return Err(refused);
        }
        self.published.push(label.to_vec());
        self.open = true;
        Ok(u32::try_from(self.published.len()).unwrap())
    }

    fn collect(&mut self, _each: &mut dyn FnMut(&Entry<'_>)) -> Result<bool, DiscoveryError> {
        if let Some(refused) = self.collect_refused.take() {
            return Err(refused);
        }
        if self.open {
            Ok(false)
        } else {
            Err(DiscoveryError::Unavailable)
        }
    }

    fn end(&mut self) {
        assert!(self.open, "a session ended that was not open");
        self.open = false;
        self.ended += 1;
    }
}

#[derive(Clone, Default)]
struct Recorded(Rc<RefCell<Vec<EventId>>>);

impl Sink for Recorded {
    fn write_event(&self, event: &Event<'_>) {
        self.0.borrow_mut().push(event.id);
    }
}

impl Recorded {
    fn count(&self, id: EventId) -> usize {
        self.0.borrow().iter().filter(|seen| **seen == id).count()
    }
}

fn iface(name: &[u8]) -> [u8; IF_NAME_LEN] {
    let mut out = [0u8; IF_NAME_LEN];
    out[..name.len()].copy_from_slice(name);
    out
}

fn entry(request: u32, kind: EntryKind) -> OwnedEntry {
    on(request, b"eth0", kind)
}

fn on(request: u32, interface: &[u8], kind: EntryKind) -> OwnedEntry {
    OwnedEntry {
        request,
        interface: iface(interface),
        kind,
    }
}

fn live(label: &[u8], host: &[u8]) -> EntryKind {
    EntryKind::Live {
        label: Label::try_from(label).unwrap(),
        host: Label::try_from(host).unwrap(),
    }
}

fn claimed(announcer: &Announcer) -> Vec<Vec<u8>> {
    announcer.claimed_hosts().map(<[u8]>::to_vec).collect()
}

#[test]
fn the_server_is_announced_under_its_host_label() {
    let (mut fake, sink) = (Fake::default(), Recorded::default());
    let mut announcer = Announcer::default();
    announcer.host_named(&mut fake, &sink, 0, "desk.example.org");
    assert_eq!(fake.published, [b"desk".to_vec()]);
    announcer.host_named(&mut fake, &sink, 1, "desk");
    assert_eq!(fake.published.len(), 1, "the same label stands");

    announcer.on_rung(&mut fake, &sink, 0, &[entry(1, live(b"desk", b"desk"))]);
    assert_eq!(sink.count(events::ANNOUNCED), 1);
    announcer.on_rung(&mut fake, &sink, 0, &[entry(9, EntryKind::Conflicted)]);
    assert_eq!(
        sink.count(events::ANNOUNCE_CONFLICTED),
        0,
        "another request's entry"
    );
    announcer.on_rung(&mut fake, &sink, 0, &[entry(1, EntryKind::Conflicted)]);
    assert_eq!(sink.count(events::ANNOUNCE_CONFLICTED), 1);
}

#[test]
fn a_new_host_name_moves_the_publication_and_none_withdraws_it() {
    let (mut fake, sink) = (Fake::default(), Recorded::default());
    let mut announcer = Announcer::default();
    announcer.host_named(&mut fake, &sink, 0, "desk");
    announcer.host_named(&mut fake, &sink, 1, "study");
    assert_eq!(fake.published, [b"desk".to_vec(), b"study".to_vec()]);
    assert_eq!(fake.ended, 1, "the old one withdrawn first");
    announcer.host_named(&mut fake, &sink, 2, "");
    assert_eq!(fake.ended, 2);
    assert!(!fake.open, "no label, no announcement");
    let long = "a".repeat(LABEL_MAX + 1);
    announcer.host_named(&mut fake, &sink, 3, &long);
    assert_eq!(fake.published.len(), 2, "nor one past a label's bound");
}

#[test]
fn a_service_not_running_is_asked_again_when_services_move() {
    let (mut fake, sink) = (Fake::default(), Recorded::default());
    let mut announcer = Announcer::default();
    fake.refuse = Some(DiscoveryError::Unavailable);
    announcer.host_named(&mut fake, &sink, 0, "desk");
    assert!(fake.published.is_empty());
    assert_eq!(
        announcer.wake_at(),
        None,
        "its start is the news, not a timer"
    );
    announcer.on_services(&mut fake, &sink, 1);
    assert_eq!(fake.published, [b"desk".to_vec()]);
    announcer.on_services(&mut fake, &sink, 2);
    assert_eq!(fake.published.len(), 1, "a live session is left standing");
}

#[test]
fn a_restarted_service_is_asked_again() {
    let (mut fake, sink) = (Fake::default(), Recorded::default());
    let mut announcer = Announcer::default();
    announcer.host_named(&mut fake, &sink, 0, "desk");
    fake.collect_refused = Some(DiscoveryError::Refused(Errno::NotFound));
    announcer.on_services(&mut fake, &sink, 1);
    assert_eq!(fake.ended, 1, "the session it lost is let go");
    assert_eq!(fake.published, [b"desk".to_vec(), b"desk".to_vec()]);
    assert_eq!(
        sink.count(events::ANNOUNCE_FAILED),
        0,
        "a restart is no failure"
    );

    announcer.session_failed(
        &mut fake,
        &sink,
        2,
        DiscoveryError::Transport(Errno::OutOfMemory),
    );
    assert_eq!(fake.published.len(), 3);
    assert_eq!(sink.count(events::ANNOUNCE_FAILED), 1);
}

#[test]
fn a_publication_past_the_rate_is_asked_again_once_it_allows() {
    let (mut fake, sink) = (Fake::default(), Recorded::default());
    let mut announcer = Announcer::default();
    fake.refuse = Some(DiscoveryError::Refused(Errno::Busy));
    announcer.host_named(&mut fake, &sink, 10, "desk");
    assert_eq!(RATE_RETRY_NS, NANOS_PER_SEC_U64);
    assert_eq!(announcer.wake_at(), Some(10 + RATE_RETRY_NS));
    announcer.on_services(&mut fake, &sink, 11);
    assert!(fake.published.is_empty(), "not before its time");
    announcer.on_wake(&mut fake, &sink, 10 + RATE_RETRY_NS);
    assert_eq!(fake.published, [b"desk".to_vec()]);
    assert_eq!(announcer.wake_at(), None);
}

#[test]
fn a_refusal_outright_is_logged_once_and_never_asked_again() {
    for refused in [Errno::PermissionDenied, Errno::OutOfRange] {
        let (mut fake, sink) = (Fake::default(), Recorded::default());
        let mut announcer = Announcer::default();
        fake.refuse = Some(DiscoveryError::Refused(refused));
        announcer.host_named(&mut fake, &sink, 0, "desk");
        announcer.on_services(&mut fake, &sink, 1);
        announcer.host_named(&mut fake, &sink, 2, "study");
        assert!(fake.published.is_empty());
        assert!(announcer.is_done());
        assert_eq!(sink.count(events::ANNOUNCE_REFUSED), 1);
    }
}

#[test]
fn a_released_publication_ends_the_session_and_is_not_made_again() {
    let (mut fake, sink) = (Fake::default(), Recorded::default());
    let mut announcer = Announcer::default();
    announcer.host_named(&mut fake, &sink, 0, "desk");
    announcer.on_rung(&mut fake, &sink, 0, &[entry(1, EntryKind::Released)]);
    assert!(announcer.is_done());
    assert_eq!(fake.ended, 1);
    announcer.on_services(&mut fake, &sink, 1);
    assert_eq!(fake.published.len(), 1, "the listener it named is gone");
}

#[test]
fn an_entry_is_owned_from_the_wire() {
    let published = Entry::Publication {
        request: 3,
        interface: iface(b"wlan0"),
        standing: Standing::Live {
            label: b"desk",
            host: b"desk-2",
        },
    };
    assert_eq!(
        OwnedEntry::of(&published),
        OwnedEntry {
            request: 3,
            interface: iface(b"wlan0"),
            kind: live(b"desk", b"desk-2"),
        }
    );
    assert_eq!(
        OwnedEntry::of(&Entry::Released { request: 3 }).kind,
        EntryKind::Released
    );
    let lapsed = Entry::Publication {
        request: 3,
        interface: iface(b"wlan0"),
        standing: Standing::Lapsed,
    };
    assert_eq!(OwnedEntry::of(&lapsed).kind, EntryKind::Lapsed);
    assert_eq!(
        OwnedEntry::of(&Entry::Lost { request: 3 }),
        OwnedEntry {
            request: 3,
            interface: [0; IF_NAME_LEN],
            kind: EntryKind::Lost,
        }
    );
    assert_eq!(
        OwnedEntry::of(&Entry::Flush {
            request: 3,
            interface: iface(b"wlan0"),
        })
        .kind,
        EntryKind::Other
    );
}

/// News lost reaches the request no more: the session is ended and the
/// publication made again.
#[test]
fn a_session_whose_news_was_lost_is_ended_and_made_again() {
    let (mut fake, sink) = (Fake::default(), Recorded::default());
    let mut announcer = Announcer::default();
    announcer.host_named(&mut fake, &sink, 0, "desk");
    announcer.on_rung(&mut fake, &sink, 1, &[entry(1, live(b"desk", b"desk"))]);
    announcer.on_rung(&mut fake, &sink, 2, &[entry(9, EntryKind::Lost)]);
    assert_eq!(fake.ended, 0, "another request's loss");
    announcer.on_rung(&mut fake, &sink, 3, &[on(1, &[0; 0], EntryKind::Lost)]);
    assert_eq!(fake.ended, 1, "the dead session let go");
    assert_eq!(fake.published, [b"desk".to_vec(), b"desk".to_vec()]);
    assert!(
        claimed(&announcer).is_empty(),
        "what it said is gone with it"
    );
    assert!(!announcer.is_done());
}

/// A publication that failed for want of something is asked again after a
/// wait that doubles while it keeps failing, and the wait starts over once
/// one is made.
#[test]
fn a_publication_that_failed_is_asked_again_after_a_doubling_wait() {
    let (mut fake, sink) = (Fake::default(), Recorded::default());
    let mut announcer = Announcer::default();
    fake.refuse = Some(DiscoveryError::Refused(Errno::LimitExceeded));
    announcer.host_named(&mut fake, &sink, 0, "desk");
    assert_eq!(announcer.wake_at(), Some(FAILED_RETRY_NS));
    assert!(!announcer.is_done(), "no refusal of the server itself");
    fake.refuse = Some(DiscoveryError::Transport(Errno::OutOfMemory));
    announcer.on_wake(&mut fake, &sink, FAILED_RETRY_NS);
    assert_eq!(announcer.wake_at(), Some(3 * FAILED_RETRY_NS));
    announcer.on_wake(&mut fake, &sink, 3 * FAILED_RETRY_NS);
    assert_eq!(fake.published, [b"desk".to_vec()]);
    assert_eq!(announcer.wake_at(), None);
    assert_eq!(sink.count(events::ANNOUNCE_FAILED), 2);

    fake.collect_refused = Some(DiscoveryError::Refused(Errno::NotFound));
    fake.refuse = Some(DiscoveryError::Refused(Errno::LimitExceeded));
    announcer.on_services(&mut fake, &sink, 10 * FAILED_RETRY_NS);
    assert_eq!(
        announcer.wake_at(),
        Some(11 * FAILED_RETRY_NS),
        "a fresh run of failures waits afresh"
    );
    let mut waits = FAILED_RETRY_NS;
    for _ in 0..16 {
        waits = (waits * 2).min(FAILED_RETRY_MAX_NS);
    }
    assert_eq!(waits, FAILED_RETRY_MAX_NS, "the wait is bounded");
}

/// The server answers to the host label each interface reaches it at, while
/// it is live there.
#[test]
fn the_host_labels_peers_reach_the_server_at_follow_its_standing() {
    let (mut fake, sink) = (Fake::default(), Recorded::default());
    let mut announcer = Announcer::default();
    announcer.host_named(&mut fake, &sink, 0, "desk");
    announcer.on_rung(
        &mut fake,
        &sink,
        1,
        &[
            on(1, b"eth0", live(b"desk", b"desk-2")),
            on(1, b"wlan0", live(b"desk", b"desk")),
            on(1, b"usb0", live(b"desk", b"desk-2")),
        ],
    );
    assert_eq!(claimed(&announcer), [b"desk-2".to_vec(), b"desk".to_vec()]);
    announcer.on_rung(
        &mut fake,
        &sink,
        2,
        &[
            on(1, b"eth0", EntryKind::Lapsed),
            on(1, b"wlan0", EntryKind::Conflicted),
        ],
    );
    assert_eq!(claimed(&announcer), [b"desk-2".to_vec()], "usb0's stands");
    announcer.on_rung(
        &mut fake,
        &sink,
        3,
        &[on(1, b"usb0", live(b"desk", b"desk-3"))],
    );
    assert_eq!(claimed(&announcer), [b"desk-3".to_vec()]);
    announcer.host_named(&mut fake, &sink, 4, "study");
    assert!(
        claimed(&announcer).is_empty(),
        "a publication moved stands nowhere yet"
    );
}
