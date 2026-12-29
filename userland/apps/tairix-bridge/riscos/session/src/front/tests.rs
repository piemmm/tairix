//! The front end's model: an honest session's events believed whole, every
//! event a worker could not have sent refused with nothing changed, the
//! relays parked on and waited for in place told apart, launches and quits
//! kept within the worker's bound, the room a launch's events need held as it
//! is asked, the contexts running reported by their lines, and the menu told
//! gone before its task's end.

use alloc::vec;
use alloc::vec::Vec;

use alloc::format;

use tairix_fuzzseed::meter::refusing_after;
use tairix_riscos_kernel::memory::Shared;
use tairix_riscos_kernel::relay::Side;

use super::*;
use crate::protocol::{Ending, Error, Flash, CONTEXTS_MOST, WAITING_MOST};
use crate::ring::RING_BYTES;

const SCREEN: Screen = Screen {
    width: 640,
    height: 480,
    x_eig: 1,
    y_eig: 1,
    border: 0,
    blanked: false,
};

/// A model with `lines` launched, each made the context its order gives,
/// from 1, and each told its screen.
fn launched(lines: &[&[u8]]) -> Front {
    let mut front = Front::new().expect("room");
    for (made, line) in (1..).zip(lines) {
        let serial = front.launch(line).expect("carried");
        let events = [
            Event::Launched {
                serial,
                context: made,
            },
            Event::Screen {
                context: made,
                screen: SCREEN,
            },
        ];
        for event in events {
            assert_eq!(front.believe(&event), Ok(None));
        }
    }
    front
}

#[test]
fn an_honest_session_is_believed_whole() {
    let mut front = launched(&[b"BASIC"]);
    assert!(front.input(1) && front.input(1));
    assert_eq!(
        front.believe(&Event::Credit {
            context: 1,
            applied: 2
        }),
        Ok(None)
    );
    let damage = Event::Damage {
        context: 1,
        first: 0,
        lines: 10,
        offset: 0,
    };
    let placed = front
        .believe(&damage)
        .expect("believed")
        .expect("in the ring");
    assert_eq!(placed.bytes, 10 * 640 * 4);
    assert!(front.release(placed.released()));
    let relay = Event::Relay {
        serial: 7,
        context: 1,
        parked: true,
        side: Side::Files,
        request: b"read",
    };
    assert_eq!(front.believe(&relay), Ok(None));
    assert!(front.answer(7));
    assert!(!front.answer(7), "answered once");
    let ended = Event::Ended {
        context: 1,
        ending: Ending::Exit { code: 0 },
    };
    assert_eq!(front.believe(&ended), Ok(None));
    assert_eq!(front.running().count(), 0);
}

#[test]
fn the_contexts_running_are_reported_in_order() {
    let mut front = launched(&[b"BASIC", b"Run HostFS::Disc.$.prog"]);
    let ended = Event::Ended {
        context: 1,
        ending: Ending::Quit,
    };
    assert_eq!(front.believe(&ended), Ok(None));
    let started = Event::Started {
        context: 3,
        line: b"Run Child",
    };
    assert_eq!(front.believe(&started), Ok(None));
    let running: Vec<_> = front.running().collect();
    assert_eq!(running, [2, 3]);
    let why = Why::Unbelievable(Unbelievable("a context parked on a second relay"));
    assert_eq!(why.reason(), "a context parked on a second relay");
    assert_eq!(
        Why::Worker(WorkerEnd::OutOfMemory).reason(),
        "out of memory"
    );
}

#[test]
fn a_launch_carries_only_a_line_a_launch_carries() {
    let mut front = Front::new().expect("room");
    assert_eq!(front.launch(b"Echo\rHello"), None);
    let serial = front.launch(b"Echo Hello").expect("carried");
    let refused = Event::Refused {
        serial,
        error: Some(Error {
            number: 0x1E6,
            text: b"",
        }),
    };
    assert_eq!(front.believe(&refused), Ok(None));
    assert_eq!(front.running().count(), 0);
}

/// A relay context 1 is parked on, unanswered.
const UNANSWERED: Event<'static> = Event::Relay {
    serial: 3,
    context: 1,
    parked: true,
    side: Side::Files,
    request: b"held",
};

/// One the worker waits for in place, unanswered.
const IN_PLACE: Event<'static> = Event::Relay {
    serial: 6,
    context: BOOT,
    parked: false,
    side: Side::Files,
    request: b"roots",
};

/// Events a worker could not have sent after [`launched`], [`UNANSWERED`]
/// and [`IN_PLACE`], with why each is refused.
const UNBELIEVABLE: [(Event<'static>, &str); 15] = [
    (
        Event::Credit {
            context: 9,
            applied: 0,
        },
        "a credit for a context not running",
    ),
    (
        Event::Credit {
            context: 1,
            applied: 1,
        },
        "a credit for input never sent",
    ),
    (
        Event::Launched {
            serial: 5,
            context: 3,
        },
        "a launch made that was never asked",
    ),
    (
        Event::Launched {
            serial: 0,
            context: 1,
        },
        "a context numbered as one made before",
    ),
    (
        Event::Refused {
            serial: 5,
            error: None,
        },
        "a launch refused that was never asked",
    ),
    (
        Event::Screen {
            context: 9,
            screen: SCREEN,
        },
        "a screen for a context not running",
    ),
    (
        Event::Damage {
            context: 9,
            first: 0,
            lines: 1,
            offset: 0,
        },
        "damage to a context not running",
    ),
    (
        Event::Damage {
            context: 1,
            first: 470,
            lines: 20,
            offset: 0,
        },
        "damage below its screen",
    ),
    (
        Event::Damage {
            context: 1,
            first: 0,
            lines: 1,
            offset: 4,
        },
        "damage where the worker could not have put it",
    ),
    (
        Event::Relay {
            serial: 4,
            context: 9,
            parked: true,
            side: Side::Files,
            request: b"",
        },
        "a relay for a context not running",
    ),
    (
        Event::Relay {
            serial: 4,
            context: BOOT,
            parked: true,
            side: Side::Files,
            request: b"",
        },
        "the session's own relay parked",
    ),
    (
        Event::Relay {
            serial: 3,
            context: 1,
            parked: false,
            side: Side::Fonts,
            request: b"",
        },
        "a relay as one unanswered",
    ),
    (
        Event::Relay {
            serial: 4,
            context: 1,
            parked: true,
            side: Side::Fonts,
            request: b"",
        },
        "a context parked on a second relay",
    ),
    (
        Event::Relay {
            serial: 4,
            context: 1,
            parked: false,
            side: Side::Fonts,
            request: b"",
        },
        "a second relay waited for in place",
    ),
    (
        Event::Ended {
            context: 9,
            ending: Ending::Quit,
        },
        "an end of a context not running",
    ),
];

#[test]
fn what_a_worker_could_not_have_sent_is_refused_and_changes_nothing() {
    for (event, why) in UNBELIEVABLE {
        let made = || {
            let mut front = launched(&[b"BASIC"]);
            for relay in [UNANSWERED, IN_PLACE] {
                assert_eq!(front.believe(&relay), Ok(None));
            }
            front
        };
        let (mut front, twin) = (made(), made());
        assert_eq!(front.believe(&event), Err(Unbelievable(why)), "{event:?}");
        assert_eq!(front, twin, "{event:?} changed nothing");
    }
}

#[test]
fn a_context_waits_for_one_relay_in_place_while_it_is_parked_on_another() {
    let mut front = launched(&[b"BASIC"]);
    assert_eq!(front.believe(&UNANSWERED), Ok(None));
    let in_place = Event::Relay {
        serial: 4,
        context: 1,
        parked: false,
        side: Side::Files,
        request: b"close",
    };
    assert_eq!(front.believe(&in_place), Ok(None), "its end closing a file");
    let ended = Event::Ended {
        context: 1,
        ending: Ending::Quit,
    };
    assert_eq!(front.believe(&ended), Ok(None));
    assert!(
        front.answer(4) && front.answer(3),
        "both still the front end's to answer"
    );
}

#[test]
fn launches_and_quits_waiting_are_kept_within_what_the_worker_keeps() {
    let mut front = launched(&[b"BASIC"]);
    assert!(front.quit(1));
    assert!(!front.quit(1), "asked once");
    assert!(!front.quit(9), "not running");
    let asked: Vec<_> = (0..WAITING_MOST)
        .map_while(|_| front.launch(b"BASIC"))
        .collect();
    assert_eq!(asked.len(), WAITING_MOST - 1, "the quit waiting among them");
    assert_eq!(front.launch(b"BASIC"), None);
    let ended = Event::Ended {
        context: 1,
        ending: Ending::Quit,
    };
    assert_eq!(front.believe(&ended), Ok(None));
    assert!(
        front.launch(b"BASIC").is_some(),
        "the quit answered by the end"
    );
}

#[test]
fn damage_to_a_screen_never_described_is_refused() {
    let mut front = Front::new().expect("room");
    let serial = front.launch(b"BASIC").expect("carried");
    let launched = Event::Launched { serial, context: 1 };
    assert_eq!(front.believe(&launched), Ok(None));
    let damage = Event::Damage {
        context: 1,
        first: 0,
        lines: 1,
        offset: 0,
    };
    assert_eq!(
        front.believe(&damage),
        Err(Unbelievable("damage to a screen never described"))
    );
}

#[test]
fn damage_running_past_the_last_line_a_number_holds_is_refused() {
    let mut front = launched(&[b"BASIC"]);
    let damage = Event::Damage {
        context: 1,
        first: u32::MAX,
        lines: 2,
        offset: 0,
    };
    assert_eq!(
        front.believe(&damage),
        Err(Unbelievable("damage below its screen"))
    );
}

#[test]
fn the_ring_is_believed_only_while_its_records_are_given_back() {
    let mut front = launched(&[b"BASIC"]);
    let full = 480 * 640 * 4;
    let mut offset = 0;
    while offset + full <= RING_BYTES {
        let damage = Event::Damage {
            context: 1,
            first: 0,
            lines: 480,
            offset,
        };
        assert!(front.believe(&damage).expect("room").is_some());
        offset += full;
    }
    let beyond = Event::Damage {
        context: 1,
        first: 0,
        lines: 480,
        offset: 0,
    };
    assert!(front.believe(&beyond).is_err(), "none given back yet");
    assert!(front.release(full));
    let wrapped = front
        .believe(&beyond)
        .expect("room again")
        .expect("in the ring");
    assert!(wrapped.skipped > 0, "it starts again at the start");
    assert!(!front.release(RING_BYTES + 1), "more than it holds");
    assert!(front.release(RING_BYTES), "the whole ring, as it holds");
}

#[test]
fn the_session_s_own_relay_is_believed_before_any_launch() {
    let mut front = Front::new().expect("room");
    assert_eq!(front.believe(&IN_PLACE), Ok(None));
    let again = Event::Relay {
        serial: 7,
        context: BOOT,
        parked: false,
        side: Side::Files,
        request: b"roots",
    };
    assert_eq!(
        front.believe(&again),
        Err(Unbelievable("a second relay waited for in place"))
    );
    assert!(front.answer(6));
    assert_eq!(front.believe(&again), Ok(None));
}

#[test]
fn a_context_the_guest_starts_is_followed_as_a_launched_one_within_the_session_s_bound() {
    let mut front = launched(&[b"BASIC"]);
    let started = |context| Event::Started {
        context,
        line: b"Run Child",
    };
    assert!(
        front.believe(&started(1)).is_err(),
        "numbered as one made before"
    );
    assert_eq!(front.believe(&started(2)), Ok(None));
    let screen = Event::Screen {
        context: 2,
        screen: SCREEN,
    };
    assert_eq!(front.believe(&screen), Ok(None));
    let most = Context::try_from(CONTEXTS_MOST).expect("a context");
    for context in 3..=most {
        assert_eq!(front.believe(&started(context)), Ok(None), "{context}");
    }
    assert_eq!(
        front.believe(&started(most + 1)),
        Err(Unbelievable("more contexts than a session runs"))
    );
    assert_eq!(front.running().count(), CONTEXTS_MOST);
}

/// Window `window` of context 1, with windows `children` nested in it.
fn window_with(window: u32, children: &[u32]) -> (Vec<u8>, impl Fn(&[u8]) -> Event<'_>) {
    let views: Vec<_> = children
        .iter()
        .map(|&handle| tairix_riscos_kernel::desktop::NestedView {
            handle,
            in_front: u32::MAX,
            outline: [0, 0, 80, 80],
            visible: [4, 4, 76, 60],
            scroll: [0, 0],
            extent: [0, -400, 400, 0],
            furniture: 0,
            focused: false,
            title: b"",
            ring: &[],
        })
        .collect();
    let bytes = crate::protocol::Nested::encode(&views).expect("memory");
    (bytes, move |bytes| Event::Window {
        context: 1,
        window,
        shown: crate::protocol::WindowShown {
            visible: [0, 0, 640, 480],
            scroll: [0, 0],
            extent: [0, -1000, 1000, 0],
            least: [164, 118],
            furniture: 0,
            bordered: true,
            title: b"",
            pixels: [320, 240],
            in_front: u32::MAX,
            caret: None,
            answered: 0,
            nested: crate::protocol::Nested::of(bytes).expect("encoded"),
        },
    })
}

#[test]
fn a_window_nested_in_a_shown_one_may_be_asked_of_while_it_is_shown_there() {
    let mut front = launched(&[b"BASIC"]);
    let (bytes, shown) = window_with(7, &[8, 9]);
    assert_eq!(front.believe(&shown(&bytes)), Ok(None));
    assert!(front.shows(7) && front.shows(8) && front.shows(9));
    assert!(!front.shows(10), "never shown");
    let (fewer, restated) = window_with(7, &[9]);
    assert_eq!(front.believe(&restated(&fewer)), Ok(None));
    assert!(!front.shows(8), "no longer nested there");
    assert!(front.shows(9));
    let (itself, nested_in_itself) = window_with(7, &[7]);
    assert!(front.believe(&nested_in_itself(&itself)).is_err());
    let (alone, other) = window_with(11, &[7]);
    assert!(
        front.believe(&other(&alone)).is_err(),
        "a window shown alone named nested in another"
    );
    assert!(front.shows(9), "a refusal changed nothing");
    assert_eq!(front.believe(&Event::WindowGone { window: 7 }), Ok(None));
    assert!(!front.shows(7) && !front.shows(9), "gone with its window");
}

#[test]
fn the_room_every_context_s_events_need_is_held_from_the_start() {
    assert!(
        refusing_after(0, Front::new).is_none(),
        "no room for the session's own relay"
    );
    let mut front = Front::new().expect("room");
    assert_eq!(
        refusing_after(0, || front.launch(b"BASIC")),
        None,
        "no room to keep it"
    );
    // More than one node of a map holds, so room held short of their need shows.
    let contexts = 1..=20;
    let mut events: Vec<_> = contexts
        .clone()
        .map(|context| Event::Launched {
            serial: front.launch(b"BASIC").expect("carried"),
            context,
        })
        .collect();
    let started = 21..=40;
    events.extend(started.clone().map(|context| Event::Started {
        context,
        line: b"Run Child",
    }));
    let contexts = contexts.chain(started);
    let relay = |serial, context, parked| Event::Relay {
        serial,
        context,
        parked,
        side: Side::Files,
        request: b"read",
    };
    events.extend(contexts.map(|context| relay(context, context, true)));
    events.push(relay(0, 1, false));
    let believed = refusing_after(0, || {
        events
            .iter()
            .take_while(|event| matches!(front.believe(event), Ok(None)))
            .count()
    });
    assert_eq!(believed, events.len(), "{:?}", events.get(believed));
}

/// A model whose boot was asked and made context 1.
fn booted() -> Front {
    let mut front = Front::new().expect("room");
    let serial = front.boot().expect("asked");
    assert_eq!(front.boot(), None, "a session boots once");
    let made = Event::Launched { serial, context: 1 };
    assert_eq!(front.believe(&made), Ok(None));
    front
}

fn failed(context: Context) -> Event<'static> {
    Event::BootFailed {
        context,
        line: b"Run Boot:Choices.Boot.PreDesk.Thing",
        error: Error {
            number: 0xD6,
            text: b"Not found",
        },
    }
}

#[test]
fn a_boot_tells_no_more_failures_than_a_report_keeps_and_counts_the_rest_once() {
    let mut front = booted();
    for _ in 0..BOOT_FAILURES_MOST {
        assert_eq!(front.believe(&failed(1)), Ok(None));
    }
    let before = format!("{front:?}");
    assert!(front.believe(&failed(1)).is_err());
    let omitted = Event::BootOmitted {
        context: 1,
        count: 9,
    };
    assert_eq!(front.believe(&omitted), Ok(None));
    assert!(front.believe(&omitted).is_err(), "counted once");
    assert!(front.believe(&failed(1)).is_err(), "none after the count");
    assert_ne!(format!("{front:?}"), before, "the count was noted");
}

#[test]
fn only_the_boot_s_context_tells_boot_failures() {
    let mut front = launched(&[b"BASIC"]);
    assert!(front.believe(&failed(1)).is_err());
    let omitted = Event::BootOmitted {
        context: 1,
        count: 1,
    };
    assert!(front.believe(&omitted).is_err());
    assert!(front.believe(&failed(2)).is_err(), "nor one not running");
}

#[test]
fn a_screen_out_of_sight_is_shown_again_only_by_a_screen_told_afresh() {
    let mut front = launched(&[b"BASIC"]);
    let unshown = Event::Unshown { context: 1 };
    assert_eq!(front.believe(&unshown), Ok(None));
    assert!(front.believe(&unshown).is_err(), "out of sight once");
    let cursor = Event::Cursor {
        context: 1,
        cursor: None,
    };
    assert!(
        front.believe(&cursor).is_err(),
        "nothing drawn over no screen"
    );
    let screen = Event::Screen {
        context: 1,
        screen: SCREEN,
    };
    assert_eq!(front.believe(&screen), Ok(None));
    assert_eq!(front.believe(&cursor), Ok(None));
    assert!(
        front.believe(&Event::Unshown { context: 2 }).is_err(),
        "a context not running"
    );
}

#[test]
fn a_command_window_title_is_believed_of_a_running_context_alone() {
    let mut front = launched(&[b"BASIC"]);
    let titled = |context| Event::Titled {
        context,
        title: b"Catalogue",
    };
    assert_eq!(front.believe(&titled(1)), Ok(None));
    assert!(front.believe(&titled(2)).is_err());
}

#[test]
fn a_cursor_is_believed_only_within_a_screen_told() {
    let mut front = launched(&[b"BASIC"]);
    let within = Cursor {
        x: 632,
        y: 464,
        width: 8,
        top: 0,
        bottom: 15,
        flash: Flash::Steady,
    };
    let told = |cursor| Event::Cursor { context: 1, cursor };
    assert_eq!(front.believe(&told(Some(within))), Ok(None));
    assert_eq!(front.believe(&told(None)), Ok(None));
    for beyond in [
        Cursor { width: 9, ..within },
        Cursor {
            bottom: 16,
            ..within
        },
    ] {
        assert!(front.believe(&told(Some(beyond))).is_err(), "{beyond:?}");
    }
    let mut unscreened = Front::new().expect("room");
    let serial = unscreened.launch(b"BASIC").expect("carried");
    let made = Event::Launched { serial, context: 1 };
    assert_eq!(unscreened.believe(&made), Ok(None));
    assert!(unscreened.believe(&told(Some(within))).is_err());
    let pointer = Event::PointerAt {
        context: 1,
        x: 0,
        y: 0,
    };
    assert!(
        unscreened.believe(&pointer).is_err(),
        "a pointer needs one too"
    );
    assert_eq!(front.believe(&pointer), Ok(None));
    let hourglass = Event::Hourglass {
        context: 1,
        shown: true,
    };
    assert_eq!(
        unscreened.believe(&hourglass),
        Ok(None),
        "an hourglass is its program's, its screen shown or not"
    );
    assert_eq!(front.believe(&hourglass), Ok(None));
    let elsewhere = Event::Hourglass {
        context: 2,
        shown: false,
    };
    assert!(front.believe(&elsewhere).is_err(), "a context not running");
}

#[test]
fn a_running_context_alone_may_be_paused_or_have_its_memory_told() {
    let mut front = launched(&[b"BASIC"]);
    assert!(front.runs(1));
    assert!(!front.runs(2));
    let own = |context| Event::Own {
        context,
        slot: 0x8_0000,
        screen: 0x4_B000,
    };
    assert_eq!(front.believe(&own(1)), Ok(None));
    assert!(front.believe(&own(2)).is_err());
    assert_eq!(
        front.believe(&Event::Shared(Shared::default())),
        Ok(None),
        "the shared areas whatever runs"
    );
}

#[test]
fn a_break_already_in_hand_is_neither_sent_nor_refused() {
    let mut front = booted();
    assert_eq!(front.debug(Request::Break), Asked::Refused, "no probe on");
    assert_eq!(front.debug(Request::Attach), Asked::Sent);
    assert_eq!(front.debug(Request::Break), Asked::Sent);
    assert_eq!(front.debug(Request::Break), Asked::InHand, "one out");
    assert_eq!(front.debug(Request::Attach), Asked::Refused, "on already");
}

/// Icon-bar icon `icon` of `context`'s task, drawn.
fn bar_icon(context: Context, icon: u32) -> Event<'static> {
    Event::BarIcon {
        context,
        icon,
        shown: crate::protocol::BarIconShown {
            label: b"",
            size: [0, 0],
            pixels: &[],
        },
    }
}

#[test]
fn icon_bar_icons_are_believed_of_contexts_running_and_ordered_as_shown() {
    let mut front = launched(&[b"BASIC", b"BASIC"]);
    for icon in [0, 4] {
        assert_eq!(front.believe(&bar_icon(1, icon)), Ok(None));
    }
    assert_eq!(front.believe(&bar_icon(2, 2)), Ok(None));
    assert_eq!(front.believe(&bar_icon(1, 4)), Ok(None), "drawn again");
    assert!(front.believe(&bar_icon(9, 1)).is_err(), "no such context");
    let past = u32::try_from(BAR_ICONS_MOST).expect("small");
    assert!(front.believe(&bar_icon(1, past)).is_err(), "unnumbered");
    let ordered = |icons: &[u32]| BarOrder::encode(icons).expect("room");
    let honest = ordered(&[4, 0, 2]);
    assert_eq!(
        front.believe(&Event::BarOrder(BarOrder::encoded(&honest))),
        Ok(None)
    );
    for dishonest in [&[4, 0][..], &[4, 0, 2, 9], &[4, 4, 2], &[4, 0, 3]] {
        let bytes = ordered(dishonest);
        assert!(
            front
                .believe(&Event::BarOrder(BarOrder::encoded(&bytes)))
                .is_err(),
            "{dishonest:?}"
        );
    }
    assert!(front.believe(&Event::BarIconGone { icon: 3 }).is_err());
    let end = Event::Ended {
        context: 2,
        ending: Ending::Quit,
    };
    assert!(front.believe(&end).is_err(), "its icon not yet gone");
    assert_eq!(front.believe(&Event::BarIconGone { icon: 2 }), Ok(None));
    assert_eq!(front.believe(&end), Ok(None));
}

/// A one-plate tree, or one showing dialogue box `window` as its child.
fn menu_bytes(window: Option<u32>) -> Vec<u8> {
    use tairix_riscos_kernel::desktop::menu::{MenuPlateView, MenuRowMarks, MenuRowView, MenuTree};
    let rows = [MenuRowView {
        text: b"Info",
        marks: MenuRowMarks::CHILD,
        writable: None,
    }];
    let mut plates = vec![MenuPlateView::Rows {
        title: b"App",
        rows: &rows,
        reached: window.map(|_| 0),
    }];
    plates.extend(window.map(MenuPlateView::Window));
    let tree = MenuTree {
        serial: 1,
        at: [0, 0],
        from: None,
        closing: false,
        plates: &plates,
    };
    let mut bytes = Vec::new();
    crate::protocol::MenuShown::encode(&tree, &mut bytes).expect("carried");
    bytes
}

#[test]
fn a_menu_is_believed_of_a_context_running_showing_windows_shown_and_goes_before_its_end() {
    let mut front = launched(&[b"BASIC"]);
    let menu = |context, bytes| Event::Menu {
        context,
        shown: crate::protocol::MenuShown::of(bytes).expect("a tree"),
    };
    let plain = menu_bytes(None);
    let boxed = menu_bytes(Some(7));
    assert!(!front.menu_told());
    assert!(front.believe(&Event::MenuGone).is_err(), "none told");
    assert!(front.believe(&menu(2, &plain)).is_err(), "no such context");
    assert!(
        front.believe(&menu(1, &boxed)).is_err(),
        "a dialogue box never shown"
    );
    assert!(!front.menu_told(), "a refusal changed nothing");
    let (nested, window) = window_with(7, &[]);
    assert_eq!(front.believe(&window(&nested)), Ok(None));
    assert_eq!(front.believe(&menu(1, &boxed)), Ok(None));
    assert_eq!(front.believe(&menu(1, &plain)), Ok(None), "told again");
    assert!(front.menu_told());
    assert_eq!(front.believe(&Event::WindowGone { window: 7 }), Ok(None));
    let end = Event::Ended {
        context: 1,
        ending: Ending::Quit,
    };
    assert!(front.believe(&end).is_err(), "its menu not yet gone");
    assert_eq!(front.believe(&Event::MenuGone), Ok(None));
    assert!(!front.menu_told());
    assert!(front.believe(&Event::MenuGone).is_err(), "gone twice");
    assert_eq!(front.believe(&end), Ok(None));
}

#[test]
fn a_drag_is_believed_from_a_window_shown_and_goes_before_it() {
    use tairix_riscos_kernel::desktop::drag::{DragLook, DragView};
    let mut front = launched(&[b"BASIC"]);
    let drag = |window| {
        Event::Drag(DragView {
            window,
            from: [0, 0],
            corners: [[0, 0], [9, 9]],
            pulled: false,
            bounds: [0, 0, 99, 99],
            look: DragLook::Band { within: None },
        })
    };
    assert!(front.believe(&Event::DragGone).is_err(), "none told");
    assert!(front.believe(&drag(7)).is_err(), "from no window shown");
    assert!(
        front.believe(&Event::DragGone).is_err(),
        "a refusal changed nothing"
    );
    for window in [7, 8] {
        let (nested, shown) = window_with(window, &[]);
        assert_eq!(front.believe(&shown(&nested)), Ok(None));
    }
    assert_eq!(front.believe(&drag(7)), Ok(None));
    assert_eq!(front.believe(&drag(8)), Ok(None), "another in its place");
    let gone = |window| Event::WindowGone { window };
    assert_eq!(front.believe(&gone(7)), Ok(None), "nothing of the drag's");
    assert!(front.believe(&gone(8)).is_err(), "its drag not yet gone");
    assert_eq!(front.believe(&Event::DragGone), Ok(None));
    assert!(front.believe(&Event::DragGone).is_err(), "gone twice");
    assert_eq!(front.believe(&gone(8)), Ok(None));
}
