use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::num::NonZeroU32;

use tairix_abi::fs::Filetype;
use tairix_abi::window_ipc::{
    RiscOsChoices, RiscOsChoicesChange, RiscOsColours, RiscOsMachine, RiscOsMachineMode,
    RiscOsProfile,
};
use tairix_abi::{Errno, ProcId, FD_GRANT_PENDING_MAX, PROC_ID_LEN};
use tairix_browse::{AppAssociation, MediaType};

use super::{
    claimant_ask, riscos_handler, starts_unreached, AskAgain, BusyDesktop, Claimant, ClaimantAsk,
    MenuAsk, MenuKept, Minted, Sighting, Sightings, BUSY_GIVE_UP_NS, BUSY_RETRY_FIRST_NS,
    BUSY_RETRY_LONGEST_NS, SIGHTINGS_IN_FLIGHT_MAX, SIGHTINGS_TOLD_MAX, SIGHTINGS_WANTED_MAX,
};

/// The folder the listings below show.
const APPS: &str = "/Users/ada/Apps";

/// A desk serving a desktop.
fn serving() -> Sightings {
    let mut sightings = Sightings::default();
    sightings.serve(Some(ProcId::from_raw([7; PROC_ID_LEN])));
    sightings
}

/// The application `name` in [`APPS`], as a sighting names it.
fn at(name: &str) -> String {
    alloc::format!("{APPS}/{name}")
}

/// `count` applications' names.
fn names(count: usize) -> Vec<String> {
    (0..count).map(|n| alloc::format!("!App{n}")).collect()
}

/// What the registry answers for an application it keeps with no choice made.
const KEPT: Result<(NonZeroU32, RiscOsChoices), Errno> = Ok((
    NonZeroU32::MIN,
    RiscOsChoices {
        profile: RiscOsProfile::Declared,
        machine_mode: RiscOsMachineMode::Automatic(None),
        colours: RiscOsColours::Automatic,
    },
));

/// Machine mode on an Archimedes.
const ON: RiscOsMachineMode = RiscOsMachineMode::On(RiscOsMachine::Archimedes);

/// The change choosing machine mode `mode` alone.
const fn machine_mode(mode: RiscOsMachineMode) -> RiscOsChoicesChange {
    RiscOsChoicesChange {
        profile: None,
        machine_mode: Some(mode),
        colours: None,
    }
}

/// Take every sighting there is room to mint, each minted.
fn mint_all(sightings: &mut Sightings) -> Vec<Sighting> {
    let mut taken = Vec::new();
    while let Some((sighting, _)) = sightings.next_where(|_| true) {
        sightings.minted(sighting.clone(), Ok(1));
        taken.push(sighting);
    }
    taken
}

/// Post every sighting minted, each answer named by the token after `next`.
fn post_all(sightings: &mut Sightings, next: &mut u64) -> Vec<u64> {
    let mut tokens = Vec::new();
    for Minted { sighting, .. } in sightings.take_minted() {
        *next += 1;
        sightings.posted(*next, sighting);
        tokens.push(*next);
    }
    tokens
}

/// However many applications a listing shows, the sightings in flight hold a
/// quarter of the grants this process may have pending to the desktop,
/// counting those posted and unanswered, so what it hands over meanwhile is
/// never refused for want of one; each answer makes room for the next.
#[test]
fn sightings_in_flight_leave_the_desktop_s_grants_to_what_is_handed_over() {
    let mut sightings = serving();
    let shown = names(FD_GRANT_PENDING_MAX + 8);
    assert!(sightings.shown(APPS, shown.iter().map(String::as_str), true));
    assert_eq!(mint_all(&mut sightings).len(), SIGHTINGS_IN_FLIGHT_MAX);
    let tokens = post_all(&mut sightings, &mut 0);
    assert!(
        sightings.next_where(|_| true).is_none(),
        "posted and unanswered, each still holds its grant"
    );
    assert!(sightings.answered(tokens[0], KEPT).is_some());
    assert!(sightings.waiting());
    assert_eq!(mint_all(&mut sightings).len(), 1, "one answer, one more");
}

/// A folder counts as told only once the desktop answers it: a reload while
/// it is in flight asks nothing more, a reload once answered asks nothing
/// either, and a listing opened afresh tells it again.
#[test]
fn a_folder_counts_as_told_only_once_the_desktop_answers() {
    let mut sightings = serving();
    assert!(sightings.shown(APPS, ["!Edit"], false));
    assert!(!sightings.shown(APPS, ["!Edit"], false), "wanted already");
    assert_eq!(
        mint_all(&mut sightings),
        [Sighting {
            path: at("!Edit"),
            menu: None
        }]
    );
    assert!(!sightings.shown(APPS, ["!Edit"], true), "in flight");
    let tokens = post_all(&mut sightings, &mut 0);
    let answered = sightings.answered(tokens[0], KEPT);
    assert_eq!(answered.map(|sighting| sighting.path), Some(at("!Edit")));
    assert!(
        !sightings.shown(APPS, ["!Edit"], false),
        "a reload tells nothing answered"
    );
    assert!(
        sightings.shown(APPS, ["!Edit"], true),
        "a fresh listing tells it again"
    );
}

/// A sighting that could not be minted, or posted, or that the desktop failed
/// to answer, leaves its folder to be told when it is next listed.
#[test]
fn a_failure_leaves_the_folder_to_be_told_again() {
    let mut sightings = serving();
    sightings.shown(APPS, ["!Edit", "!Draw", "!Paint"], false);
    let mut taken = Vec::new();
    while let Some((sighting, _)) = sightings.next_where(|_| true) {
        taken.push(sighting);
    }
    let [edit, draw, paint] = <[Sighting; 3]>::try_from(taken).expect("three");
    sightings.minted(edit, Err(Errno::LimitExceeded));
    sightings.minted(draw, Ok(2));
    sightings.minted(paint, Ok(3));
    for Minted { location, sighting } in sightings.take_minted() {
        match location {
            Err(_) => sightings.failed(&sighting),
            Ok(2) => sightings.unposted(&sighting),
            Ok(_) => sightings.posted(30, sighting),
        }
    }
    assert!(sightings.answered(30, Err(Errno::OutOfMemory)).is_some());
    assert!(sightings.shown(APPS, ["!Edit", "!Draw", "!Paint"], false));
    let again: Vec<String> = mint_all(&mut sightings)
        .into_iter()
        .map(|sighting| sighting.path)
        .collect();
    assert_eq!(again, [at("!Edit"), at("!Draw"), at("!Paint")]);
}

/// A post that failed leaves its location pending to the desktop, so it is
/// counted against the sightings' share for good.
#[test]
fn a_post_that_failed_keeps_its_grant_counted() {
    let mut sightings = serving();
    let shown = names(SIGHTINGS_IN_FLIGHT_MAX * 2);
    sightings.shown(APPS, shown.iter().map(String::as_str), false);
    let Some((sighting, _)) = sightings.next_where(|_| true) else {
        panic!("one to mint");
    };
    sightings.minted(sighting, Ok(1));
    for Minted { sighting, .. } in sightings.take_minted() {
        sightings.unposted(&sighting);
    }
    assert_eq!(mint_all(&mut sightings).len(), SIGHTINGS_IN_FLIGHT_MAX - 1);
}

/// The registry keeping nothing for a folder is an answer, so a reload does
/// not ask again; failing to answer is not.
#[test]
fn keeping_nothing_is_an_answer_and_failing_to_answer_is_not() {
    for (answer, again) in [
        (Err(Errno::NotFound), false),
        (Err(Errno::PermissionDenied), false),
        (Err(Errno::NoSpace), true),
        (Err(Errno::OutOfMemory), true),
    ] {
        let mut sightings = serving();
        sightings.shown(APPS, ["!Edit"], false);
        mint_all(&mut sightings);
        let tokens = post_all(&mut sightings, &mut 0);
        assert!(sightings.answered(tokens[0], answer).is_some());
        assert_eq!(sightings.shown(APPS, ["!Edit"], false), again, "{answer:?}");
    }
}

/// A fresh listing tells what the desktop has never answered before what it
/// tells again.
#[test]
fn a_fresh_listing_tells_what_was_never_answered_first() {
    let mut sightings = serving();
    sightings.shown(APPS, ["!Edit"], false);
    mint_all(&mut sightings);
    let tokens = post_all(&mut sightings, &mut 0);
    assert!(sightings.answered(tokens[0], KEPT).is_some());
    sightings.shown(APPS, ["!Edit", "!Draw"], true);
    let order: Vec<String> = mint_all(&mut sightings)
        .into_iter()
        .map(|sighting| sighting.path)
        .collect();
    assert_eq!(order, [at("!Draw"), at("!Edit")]);
}

/// A menu's sighting goes ahead of every listing's, though one is wanted for
/// the same folder, since the menu shows what its own answer says.
#[test]
fn a_menu_s_sighting_goes_ahead_of_a_listing_s() {
    let mut sightings = serving();
    sightings.shown(APPS, ["!Edit", "!Draw"], false);
    let menu = MenuAsk {
        window_id: 3,
        open_id: 8,
    };
    assert!(sightings.ask(at("!Draw"), menu));
    let first = sightings.next_where(|_| true).map(|(sighting, _)| sighting);
    assert_eq!(
        first,
        Some(Sighting {
            path: at("!Draw"),
            menu: Some(menu)
        })
    );
}

/// A sighting waits for its folder's lane, while one whose lane is free goes.
#[test]
fn a_sighting_waits_for_its_folder_s_lane() {
    let mut sightings = serving();
    sightings.shown(APPS, ["!Edit"], false);
    sightings.shown("/Storage/Stick", ["!Draw"], false);
    let taken = sightings.next_where(|path| path.starts_with("/Storage"));
    assert_eq!(
        taken.map(|(sighting, _)| sighting.path),
        Some(String::from("/Storage/Stick/!Draw"))
    );
}

/// With no desktop to mint locations to, nothing is asked.
#[test]
fn nothing_is_asked_with_no_desktop_to_tell() {
    let mut sightings = Sightings::default();
    assert!(!sightings.shown(APPS, ["!Edit"], true));
    let menu = MenuAsk {
        window_id: 1,
        open_id: 1,
    };
    assert!(!sightings.ask(at("!Edit"), menu));
    assert!(sightings.next_where(|_| true).is_none());
}

/// A listing queues no more than its bound, the folder left out told when it
/// is next listed.
#[test]
fn a_listing_queues_no_more_than_its_bound() {
    let mut sightings = serving();
    let shown = names(SIGHTINGS_WANTED_MAX + 1);
    sightings.shown(APPS, shown.iter().map(String::as_str), false);
    let (mut told, mut next) = (0, 0);
    loop {
        let taken = mint_all(&mut sightings);
        if taken.is_empty() {
            break;
        }
        told += taken.len();
        for token in post_all(&mut sightings, &mut next) {
            assert!(sightings.answered(token, KEPT).is_some());
        }
    }
    assert_eq!(told, SIGHTINGS_WANTED_MAX);
    assert!(sightings.shown(APPS, shown.iter().map(String::as_str), false));
}

/// Past its bound the file manager forgets every folder told, so a reload
/// tells each again, which the registry takes as a sighting it has.
#[test]
fn past_its_bound_every_folder_told_is_told_again() {
    let mut sightings = serving();
    let shown = names(SIGHTINGS_TOLD_MAX + 1);
    let mut next = 0;
    for chunk in shown.chunks(SIGHTINGS_IN_FLIGHT_MAX) {
        sightings.shown(APPS, chunk.iter().map(String::as_str), false);
        mint_all(&mut sightings);
        for token in post_all(&mut sightings, &mut next) {
            assert!(sightings.answered(token, KEPT).is_some());
        }
    }
    assert!(
        !sightings.shown(APPS, ["!App1024"], false),
        "the last told is kept"
    );
    assert!(
        sightings.shown(APPS, ["!App0"], false),
        "the rest forgotten"
    );
}

/// A menu shows no choices until the registry answers its own sighting, then
/// what it answered; an answer the menu did not ask for changes nothing.
#[test]
fn a_menu_shows_what_the_registry_answered_it_and_nothing_before() {
    let mut menu = MenuKept::Asking;
    assert_eq!(menu.shown(), None);
    let held = RiscOsChoices {
        profile: RiscOsProfile::Bits26,
        machine_mode: RiscOsMachineMode::On(RiscOsMachine::Archimedes),
        colours: RiscOsColours::Automatic,
    };
    assert!(menu.seen(Ok((NonZeroU32::MIN, held))));
    assert_eq!(menu.shown(), Some(held));
    assert!(!menu.seen(Err(Errno::NotFound)), "answered once");
    assert_eq!(menu.shown(), Some(held));

    let mut unkept = MenuKept::Asking;
    assert!(unkept.seen(Err(Errno::NotFound)));
    assert_eq!(unkept.shown(), None, "nothing kept, nothing shown");
    assert_eq!(unkept.change(machine_mode(ON)), None, "nor to change");
    let mut unasked = MenuKept::Unasked;
    assert!(!unasked.seen(KEPT));
}

/// Machine mode chosen again before the registry answers the first choice is
/// what the menu then asks for, and an answer to the first changes nothing.
#[test]
fn a_second_choice_before_the_first_is_answered_is_the_one_kept() {
    let key = NonZeroU32::MIN;
    let mut menu = MenuKept::Asking;
    menu.seen(Ok((key, RiscOsChoices::default())));
    let (_, first) = menu.change(machine_mode(ON)).expect("kept");
    assert_eq!(first, machine_mode(ON));
    menu.asked(1, first);
    let off = machine_mode(RiscOsMachineMode::Off);
    assert_eq!(menu.change(off), Some((key, off)));
    menu.asked(2, off);
    let answer = |machine_mode| {
        Ok((
            key,
            RiscOsChoices {
                machine_mode,
                ..RiscOsChoices::default()
            },
        ))
    };
    assert!(
        !menu.answered(1, answer(ON)),
        "an answer to a change superseded"
    );
    assert!(menu.answered(2, answer(RiscOsMachineMode::Off)));
    assert_eq!(
        menu.shown().map(|choices| choices.machine_mode),
        Some(RiscOsMachineMode::Off)
    );
}

/// A choice asks the registry for that choice alone, so one made elsewhere
/// since the menu opened stands; a second made before the first is answered
/// carries the first, so neither is lost to the other's answer.
#[test]
fn a_change_names_only_the_choices_the_menu_made() {
    let key = NonZeroU32::MIN;
    let mut menu = MenuKept::Asking;
    menu.seen(Ok((
        key,
        RiscOsChoices {
            profile: RiscOsProfile::Bits32,
            machine_mode: RiscOsMachineMode::Automatic(None),
            colours: RiscOsColours::Automatic,
        },
    )));
    let (_, on) = menu.change(machine_mode(ON)).expect("kept");
    assert_eq!(on, machine_mode(ON), "the profile is not asked");
    menu.asked(3, on);
    let declared = RiscOsChoicesChange {
        profile: Some(RiscOsProfile::Declared),
        machine_mode: None,
        colours: None,
    };
    let both = RiscOsChoicesChange {
        machine_mode: Some(ON),
        ..declared
    };
    assert_eq!(
        menu.change(declared),
        Some((key, both)),
        "the choice asked before carried"
    );
    menu.asked(4, both);
    assert_eq!(
        menu.awaiting(3),
        None,
        "a busy answer to the first asks nothing again"
    );
}

/// A change the registry refuses — the application displaced since the menu
/// opened — leaves the menu showing nothing, for the refusal to be stated.
#[test]
fn a_change_the_registry_refuses_leaves_no_choice_shown() {
    let mut menu = MenuKept::Asking;
    menu.seen(KEPT);
    let (_, change) = menu.change(machine_mode(ON)).expect("kept");
    menu.asked(5, change);
    assert!(menu.answered(5, Err(Errno::NotFound)));
    assert_eq!(menu, MenuKept::Unkept);
}

/// Only a system bundle claiming RISC OS applications runs them, so with none
/// installed an application is the folder it is.
#[test]
fn only_a_system_bundle_claiming_them_runs_risc_os_applications() {
    let claiming = |path: &str| {
        AppAssociation::new(
            "Bridge",
            path,
            alloc::vec![MediaType::RiscOsApplication.as_str().to_string()],
        )
    };
    assert_eq!(
        riscos_handler(&[]),
        None,
        "with nothing installed it is browsed"
    );
    let user = claiming("/Users/ada/Applications/Bridge.app");
    assert_eq!(riscos_handler(core::slice::from_ref(&user)), None);
    let system = claiming("/System/Applications/TAIRiXBridge.app");
    let installed = [user, system.clone()];
    assert_eq!(riscos_handler(&installed), Some(&system));
}

/// A RISC OS document asks the registry which application runs it only where
/// it opens in the bundle that runs RISC OS applications and has a filetype,
/// and is refused, never run without asking, once as many wait as may.
#[test]
fn a_risc_os_document_asks_for_its_claimant_or_is_refused() {
    let draw = Filetype::new(0xAFF).expect("a filetype");
    assert_eq!(claimant_ask(true, Some(draw), true), ClaimantAsk::Ask(draw));
    assert_eq!(claimant_ask(true, Some(draw), false), ClaimantAsk::Refused);
    assert_eq!(claimant_ask(false, Some(draw), true), ClaimantAsk::Nothing);
    assert_eq!(claimant_ask(true, None, true), ClaimantAsk::Nothing);
}

/// A document the user chose a RISC OS application for is not started
/// without it when the desktop refuses it; one the registry named, or one
/// with none, still is.
#[test]
fn only_a_chosen_claimant_keeps_its_document_from_starting_unreached() {
    let key = NonZeroU32::MIN;
    assert!(!starts_unreached(Some(Claimant { key, chosen: true })));
    assert!(starts_unreached(Some(Claimant { key, chosen: false })));
    assert!(starts_unreached(None));
}

/// A sighting the desktop answered `Busy` frees its share of the grants, is
/// neither told nor let go meanwhile, so a reload asks nothing more, and is
/// wanted again when asked to be.
#[test]
fn a_sighting_answered_busy_is_held_to_be_asked_again() {
    let mut sightings = serving();
    let shown = names(SIGHTINGS_IN_FLIGHT_MAX);
    sightings.shown(APPS, shown.iter().map(String::as_str), false);
    mint_all(&mut sightings);
    let tokens = post_all(&mut sightings, &mut 0);
    let busy = sightings.answered(tokens[0], Err(Errno::Busy));
    let Some(busy) = busy else {
        panic!("the sighting answered busy");
    };
    assert!(!sightings.shown(APPS, ["!App0"], false), "still held");
    assert!(sightings.again(busy, |_| true));
    assert_eq!(
        mint_all(&mut sightings),
        [Sighting {
            path: at("!App0"),
            menu: None
        }],
        "wanted again, in the room its answer freed"
    );
}

/// A menu's sighting the desktop answered `Busy` is wanted again ahead of
/// every listing's, as when the menu first asked it.
#[test]
fn a_menu_s_busy_sighting_goes_ahead_of_a_listing_s_again() {
    let mut sightings = serving();
    let menu = MenuAsk {
        window_id: 3,
        open_id: 8,
    };
    assert!(sightings.ask(at("!Draw"), menu));
    assert_eq!(mint_all(&mut sightings).len(), 1);
    let tokens = post_all(&mut sightings, &mut 0);
    let busy = sightings
        .answered(tokens[0], Err(Errno::Busy))
        .expect("the menu's sighting");
    sightings.shown(APPS, ["!Edit", "!Paint"], false);
    assert!(sightings.again(busy, |_| true));
    let first = sightings.next_where(|_| true).map(|(sighting, _)| sighting);
    assert_eq!(
        first,
        Some(Sighting {
            path: at("!Draw"),
            menu: Some(menu)
        })
    );
}

/// A menu's sighting answered `Busy` is asked again only while its menu is
/// up: one whose menu has closed is let go, with no menu left to tell.
#[test]
fn a_menu_s_busy_sighting_is_let_go_once_its_menu_has_closed() {
    let mut sightings = serving();
    let menu = MenuAsk {
        window_id: 3,
        open_id: 8,
    };
    let sighting = Sighting {
        path: at("!Draw"),
        menu: Some(menu),
    };
    assert!(!sightings.again(sighting, |_| false));
    assert!(sightings.next_where(|_| true).is_none(), "not wanted");
    assert!(sightings.take_unanswered().is_empty(), "nobody to tell");
}

/// A menu's sighting that could not be minted, posted or held again is told
/// to its menu once, so the menu stops waiting on it; a listing's never is.
#[test]
fn a_menu_s_sighting_that_fails_is_told_to_its_menu() {
    let mut sightings = serving();
    let menu = |open_id| MenuAsk {
        window_id: 3,
        open_id,
    };
    for open_id in 1..=2 {
        assert!(sightings.ask(at("!Edit"), menu(open_id)));
    }
    sightings.shown(APPS, ["!Draw"], false);
    let mut taken = Vec::new();
    while let Some((sighting, _)) = sightings.next_where(|_| true) {
        taken.push(sighting);
    }
    let [second, first, draw] = <[Sighting; 3]>::try_from(taken).expect("three");
    sightings.minted(second, Err(Errno::LimitExceeded));
    sightings.minted(first, Ok(2));
    sightings.minted(draw, Err(Errno::LimitExceeded));
    for Minted { location, sighting } in sightings.take_minted() {
        match location {
            Err(_) => sightings.failed(&sighting),
            Ok(_) => sightings.unposted(&sighting),
        }
    }
    assert_eq!(sightings.take_unanswered(), [menu(2), menu(1)]);
    assert!(sightings.take_unanswered().is_empty(), "told once");

    let shown = names(SIGHTINGS_WANTED_MAX);
    sightings.shown(APPS, shown.iter().map(String::as_str), false);
    let again = Sighting {
        path: at("!Zap"),
        menu: Some(menu(9)),
    };
    assert!(!sightings.again(again, |_| true), "no room for it");
    assert_eq!(sightings.take_unanswered(), [menu(9)]);
}

/// A menu whose sighting will not be answered stops asking, its rows as they
/// were; only a menu still asking does, and a late answer changes nothing.
#[test]
fn a_menu_whose_sighting_is_unanswered_stops_asking() {
    let mut menu = MenuKept::Asking;
    assert!(menu.unanswered());
    assert_eq!(menu, MenuKept::Unasked);
    assert!(!menu.seen(KEPT), "a late answer changes nothing");
    let mut kept = MenuKept::Asking;
    assert!(kept.seen(KEPT));
    assert!(!kept.unanswered(), "one answered keeps what it was told");
    assert_eq!(kept.shown(), KEPT.ok().map(|(_, choices)| choices));
}

/// What a busy desktop refused is counted while it is held, so a bound on
/// what waits on the desktop counts it, and no longer once it is given back.
#[test]
fn what_a_busy_desktop_refused_is_counted_while_held() {
    let mut again = AskAgain::default();
    for (due, what) in [(10, 'a'), (20, 'b'), (30, 'a')] {
        assert_eq!(again.hold(due, what), Ok(()));
    }
    assert_eq!(again.holding(|what| *what == 'a'), 2);
    assert_eq!(again.take_due(10), ['a']);
    assert_eq!(again.holding(|what| *what == 'a'), 1);
}

/// A busy desktop is asked again after a wait that grows with how long it has
/// been busy, up to the longest; past the give-up wait what was asked is given
/// up; and an answer of any other kind starts the waits afresh.
#[test]
fn a_busy_desktop_is_asked_again_ever_more_slowly_then_given_up() {
    let start = 5 * BUSY_GIVE_UP_NS;
    let mut busy = BusyDesktop::default();
    assert_eq!(busy.again(start), Some(start + BUSY_RETRY_FIRST_NS));
    let later = start + 4 * BUSY_RETRY_FIRST_NS;
    assert_eq!(
        busy.again(later),
        Some(later + 4 * BUSY_RETRY_FIRST_NS),
        "the wait grows with the time busy"
    );
    let long = start + BUSY_GIVE_UP_NS - 1;
    assert_eq!(busy.again(long), Some(long + BUSY_RETRY_LONGEST_NS));
    assert_eq!(busy.again(start + BUSY_GIVE_UP_NS), None, "given up");
    busy.answered();
    let ready = start + 2 * BUSY_GIVE_UP_NS;
    assert_eq!(busy.again(ready), Some(ready + BUSY_RETRY_FIRST_NS));
}

/// What a busy desktop refused is held until due, then given back once, in
/// the order held, the rest still held.
#[test]
fn what_a_busy_desktop_refused_is_given_back_once_due() {
    let mut again = AskAgain::default();
    assert_eq!(again.due_at(), None);
    for (due, what) in [(30, 'c'), (10, 'a'), (20, 'b')] {
        assert_eq!(again.hold(due, what), Ok(()));
    }
    assert_eq!(again.due_at(), Some(10));
    assert!(again.take_due(9).is_empty());
    assert_eq!(again.take_due(20), ['a', 'b']);
    assert_eq!(again.due_at(), Some(30));
    assert!(again.take_due(25).is_empty(), "each given back once");
    assert_eq!(again.take_due(30), ['c']);
}

/// The change a choice asked is what its menu awaits, and nothing else is.
#[test]
fn a_menu_awaits_only_the_last_change_it_asked() {
    let key = NonZeroU32::MIN;
    let mut menu = MenuKept::Asking;
    assert_eq!(menu.awaiting(1), None);
    menu.seen(Ok((key, RiscOsChoices::default())));
    let (_, change) = menu.change(machine_mode(ON)).expect("kept");
    menu.asked(7, change);
    assert_eq!(menu.awaiting(7), Some((key, change)));
    assert_eq!(menu.awaiting(6), None);
}
