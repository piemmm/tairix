use super::*;

use alloc::boxed::Box;
use alloc::string::String;

use tairix_abi::LimitKind;
use tairix_kernel_sec::ResourceCharges;

use tairix_reclaim::{FreeMemorySource, PressureBand};

use crate::test_pressure::{free_for, pressured, unpressured};

const DIR: NodeId = NodeId::from_raw(10);
const SUB: NodeId = NodeId::from_raw(11);
const FILE: NodeId = NodeId::from_raw(12);

/// The table published for `volume`, if one is.
fn published(registry: &WatchRegistry, volume: [u8; 16]) -> Option<Arc<VolumeWatch>> {
    registry.volumes.lock().as_ref()?.get(&volume).cloned()
}

/// A registry of the calling test's own, so no test shares tables, charges
/// or the journal budget with another.
fn registry() -> &'static WatchRegistry {
    crate::forever(Box::new(WatchRegistry::new()))
}

fn table(volume: u8) -> VolumeWatch {
    VolumeWatch::new([volume; 16], NameMatching::Exact, unpressured(), registry())
}

/// Arm a watcher on `node`, under the mount table's first epoch.
fn arm(watch: &VolumeWatch, node: NodeId) -> u64 {
    watch.watch(node.raw(), 0).expect("arms").0
}

/// Deliver `watcher` everything up to `upto`, under the first epoch.
fn commit(watch: &VolumeWatch, watcher: u64, upto: u64) {
    watch.commit(DIR.raw(), watcher, upto, 0);
}

/// The names a drain takes, as owned strings, with its position and `more`.
fn names_of(drain: Result<Option<Drain>, Errno>) -> (Vec<String>, u64, bool) {
    match drain.expect("the names copy out") {
        Some(Drain::Names { names, upto, more }) => (
            names
                .iter()
                .map(|n| String::from_utf8(n.to_vec()).expect("utf-8"))
                .collect(),
            upto,
            more,
        ),
        Some(Drain::Rescan { .. }) => panic!("expected names, got a rescan"),
        None => panic!("expected names, got no watcher"),
    }
}

fn is_rescan(drain: &Result<Option<Drain>, Errno>) -> bool {
    matches!(drain, Ok(Some(Drain::Rescan { .. })))
}

fn drain_all(watch: &VolumeWatch, watcher: u64) -> Vec<String> {
    let (names, upto, more) = names_of(watch.take(DIR.raw(), watcher, usize::MAX, false));
    assert!(!more);
    commit(watch, watcher, upto);
    names
}

fn parked(watch: &VolumeWatch, node: NodeId) -> bool {
    watch
        .nodes
        .lock()
        .get(&node.raw())
        .is_some_and(|n| n.parked)
}

fn node_journal_bytes(watch: &VolumeWatch, node: NodeId) -> usize {
    watch
        .nodes
        .lock()
        .get(&node.raw())
        .and_then(|n| n.journal.as_ref().map(|j| j.bytes))
        .expect("journal")
}

fn journal_bytes(watch: &VolumeWatch) -> usize {
    node_journal_bytes(watch, DIR)
}

#[test]
fn a_name_changed_many_times_is_one_record() {
    let watch = table(1);
    let w = arm(&watch, DIR);
    // One more change than the journal holds as separate records, so a
    // journal that failed to coalesce them would ask for a rescan.
    let changes = JOURNAL_BYTES / name_cost(b"build.log".len()) + 1;
    for _ in 0..changes {
        watch.entry_changed(DIR, b"build.log", Some(FILE));
    }
    watch.entries_changed(DIR, b"new.o", false, None);
    assert_eq!(drain_all(&watch, w), ["build.log", "new.o"]);
    assert!(
        drain_all(&watch, w).is_empty(),
        "drained names do not repeat"
    );
}

#[test]
fn a_change_already_pending_for_every_watcher_moves_nothing() {
    let watch = table(2);
    let w = arm(&watch, DIR);
    watch.entry_changed(DIR, b"a", None);
    let seq = watch.journal_seq(DIR.raw());
    watch.entry_changed(DIR, b"a", None);
    assert_eq!(
        watch.journal_seq(DIR.raw()),
        seq,
        "a second write to an undrained name is already covered"
    );
    drain_all(&watch, w);
    watch.entry_changed(DIR, b"a", None);
    assert!(
        watch.journal_seq(DIR.raw()) > seq,
        "once delivered, a change is recorded afresh"
    );
}

#[test]
fn a_covered_change_wakes_no_one_and_leaves_the_member_parked() {
    let watch = table(17);
    let w = arm(&watch, DIR);
    watch.entries_changed(DIR, b"lock", false, None);
    let pacing = Pacing {
        watcher: w,
        observed: watch.journal_seq(DIR.raw()),
        ..Pacing::default()
    };
    assert_eq!(watch.dir_state(DIR.raw(), &pacing, 0, 0), MemberState::Idle);
    assert!(parked(&watch, DIR));
    // The consumer is holding the report back; the name churns meanwhile.
    for _ in 0..100 {
        watch.entries_changed(DIR, b"lock", false, None);
    }
    assert!(
        parked(&watch, DIR),
        "a change already pending woke the parked member"
    );
}

#[test]
fn a_change_during_a_drain_is_recorded_again() {
    // The drain takes `a`, reads it, and has not committed yet when `a`
    // changes once more: that change must not be mistaken for covered, or
    // the drain would commit past it holding the older state.
    let watch = table(3);
    let w = arm(&watch, DIR);
    watch.entry_changed(DIR, b"a", None);
    let (taken, upto, _) = names_of(watch.take(DIR.raw(), w, usize::MAX, false));
    assert_eq!(taken, ["a"]);
    watch.entry_changed(DIR, b"a", None);
    commit(&watch, w, upto);
    assert_eq!(
        drain_all(&watch, w),
        ["a"],
        "the racing change is delivered"
    );
}

#[test]
fn a_new_watcher_starts_where_the_journal_stands() {
    let watch = table(4);
    let first = arm(&watch, DIR);
    watch.entries_changed(DIR, b"before", false, None);
    let second = arm(&watch, DIR);
    // A change to a name still pending for the first watcher is new to the
    // second, so it may not be dismissed as covered.
    watch.entries_changed(DIR, b"before", false, None);
    watch.entries_changed(DIR, b"after", false, None);
    assert_eq!(drain_all(&watch, first), ["before", "after"]);
    assert_eq!(drain_all(&watch, second), ["before", "after"]);
}

#[test]
fn a_journal_past_its_bound_asks_the_lagging_watcher_to_rescan() {
    let watch = table(5);
    let lagging = arm(&watch, DIR);
    let keeping_up = arm(&watch, DIR);
    let name_len = 200;
    let fits = JOURNAL_BYTES / name_cost(name_len);
    for i in 0..fits + 4 {
        let mut name = alloc::vec![b'x'; name_len];
        name[..8].copy_from_slice(&(i as u64).to_le_bytes());
        watch.entries_changed(DIR, &name, false, None);
        if i == fits / 2 {
            drain_all(&watch, keeping_up);
        }
    }
    assert!(is_rescan(&watch.take(
        DIR.raw(),
        lagging,
        usize::MAX,
        false
    )));
    let (names, _, _) = names_of(watch.take(DIR.raw(), keeping_up, usize::MAX, false));
    assert!(
        !names.is_empty() && names.len() <= fits,
        "the precise suffix survives"
    );
}

/// A source whose machine is small enough that the share every journal
/// together may hold is a few names.
struct TinyMachine;

impl FreeMemorySource for TinyMachine {
    fn free_bytes(&self) -> usize {
        1 << 20
    }

    fn total_bytes(&self) -> usize {
        2 << 20
    }
}

fn tiny_machine() -> &'static MemoryPressure {
    static SOURCE: TinyMachine = TinyMachine;
    crate::forever(Box::new(MemoryPressure::over(&SOURCE)))
}

#[test]
fn a_journal_holds_no_more_than_its_share_of_a_small_machine() {
    let watch = VolumeWatch::new([18; 16], NameMatching::Exact, tiny_machine(), registry());
    let w = arm(&watch, DIR);
    let (_, share) = watch.journal_limits();
    for i in 0..1_000u32 {
        watch.entries_changed(DIR, alloc::format!("{i:08}").as_bytes(), false, None);
    }
    assert!(journal_bytes(&watch) <= share);
    assert!(
        is_rescan(&watch.take(DIR.raw(), w, usize::MAX, false)),
        "the watcher still owed the names it gave up rescans"
    );
}

/// A machine whose journals together may hold 8 KiB.
struct SmallMachine;

impl FreeMemorySource for SmallMachine {
    fn free_bytes(&self) -> usize {
        2 << 20
    }

    fn total_bytes(&self) -> usize {
        4 << 20
    }
}

/// One user's watches on directories it never drains — enough of them, busy
/// enough, to fill every journal's budget first come first served — hold only
/// their equal shares, so another's journal still names its changes.
#[test]
fn a_watcher_that_never_drains_crowds_out_no_other_journal() {
    static SOURCE: SmallMachine = SmallMachine;
    const NAMES: usize = 64;
    let gauge: &'static MemoryPressure = crate::forever(Box::new(MemoryPressure::over(&SOURCE)));
    let registry = registry();
    let volume = [0xE8; 16];
    let claim = registry
        .claim(volume, NameMatching::Exact, gauge)
        .expect("claims");
    let table = claim.table();
    let (budget, _) = table.journal_limits();
    // Directories enough to want the whole budget four times over, first come
    // first served.
    let directories = 4 * budget / (NAMES * name_cost(8)) + 1;
    let mut hogs = Vec::new();
    // Names across ever more directories, stopping the moment every
    // journal's budget is full, if equal shares ever let it be.
    'fill: for node in (100..).take(directories) {
        hogs.push((
            node,
            ArmedWatch::arm(
                Arc::clone(table),
                node,
                0,
                &Arc::new(ResourceCharges::new()),
                64,
                Resolved::default(),
            )
            .expect("arms"),
        ));
        for i in 0..NAMES {
            if registry.journal_bytes.load(Ordering::Relaxed) >= budget {
                break 'fill;
            }
            table.entries_changed(
                NodeId::from_raw(node),
                alloc::format!("{i:08}").as_bytes(),
                false,
                None,
            );
        }
    }
    let other = ArmedWatch::arm(
        Arc::clone(table),
        SUB.raw(),
        0,
        &Arc::new(ResourceCharges::new()),
        4,
        Resolved::default(),
    )
    .expect("arms");
    let (_, share) = table.journal_limits();
    for (node, _) in &hogs {
        assert!(node_journal_bytes(table, NodeId::from_raw(*node)) <= share);
    }
    table.entries_changed(SUB, b"mine", false, None);
    let Ok(Some(Drain::Names { names, .. })) = other.take(usize::MAX, false) else {
        panic!("the other journal still names its change");
    };
    assert_eq!(names.iter().collect::<Vec<_>>(), [b"mine".as_slice()]);
}

#[test]
fn a_journal_drained_empty_returns_its_memory() {
    let registry = registry();
    let watch = VolumeWatch::new([19; 16], NameMatching::Exact, unpressured(), registry);
    let w = arm(&watch, DIR);
    let armed = registry.journal_bytes.load(Ordering::Relaxed);
    assert_eq!(registry.journal_count.load(Ordering::Relaxed), 1);
    for i in 0..200u32 {
        watch.entries_changed(DIR, alloc::format!("burst-{i}").as_bytes(), false, None);
    }
    assert!(registry.journal_bytes.load(Ordering::Relaxed) > armed);
    drain_all(&watch, w);
    assert_eq!(registry.journal_bytes.load(Ordering::Relaxed), armed);
    watch.unwatch(DIR.raw(), w);
    assert_eq!(
        registry.journal_bytes.load(Ordering::Relaxed),
        0,
        "a released journal leaves nothing counted"
    );
    assert_eq!(registry.journal_count.load(Ordering::Relaxed), 0);
}

#[test]
fn a_name_folding_volume_always_rescans() {
    let watch = VolumeWatch::new(
        [6; 16],
        NameMatching::AsciiCaseInsensitive,
        unpressured(),
        registry(),
    );
    let w = arm(&watch, DIR);
    watch.entries_changed(DIR, b"README", false, None);
    assert!(is_rescan(&watch.take(DIR.raw(), w, usize::MAX, false)));
}

#[test]
fn memory_pressure_shrinks_a_journal_as_it_does_filesystem_metadata() {
    let (source, gauge) = pressured(free_for(PressureBand::Normal));
    let watch = VolumeWatch::new([7; 16], NameMatching::Exact, gauge, registry());
    let w = arm(&watch, DIR);
    source.set_free(free_for(PressureBand::Mild));
    gauge.sample();
    watch.entries_changed(DIR, b"kept", false, None);
    assert_eq!(
        drain_all(&watch, w),
        ["kept"],
        "a rescan is the dearer read, so tightening memory keeps names"
    );
    source.set_free(free_for(PressureBand::Severe));
    gauge.sample();
    watch.entries_changed(DIR, b"dropped", false, None);
    assert!(is_rescan(&watch.take(DIR.raw(), w, usize::MAX, false)));
    assert_eq!(
        journal_bytes(&watch),
        0,
        "under severe pressure a journal holds no names"
    );
}

#[test]
fn names_every_watcher_took_are_released() {
    let watch = table(8);
    let a = arm(&watch, DIR);
    let b = arm(&watch, DIR);
    watch.entries_changed(DIR, b"one", false, None);
    watch.entries_changed(DIR, b"two", false, None);
    drain_all(&watch, a);
    assert!(journal_bytes(&watch) > 0, "b has not taken them");
    drain_all(&watch, b);
    assert_eq!(journal_bytes(&watch), 0);
}

#[test]
fn a_drain_fills_its_budget_and_continues() {
    let watch = table(9);
    let w = arm(&watch, DIR);
    for name in [b"aa".as_slice(), b"bb", b"cc"] {
        watch.entries_changed(DIR, name, false, None);
    }
    let one = DirChange::len_for(true, 2);
    let (first, upto, more) = names_of(watch.take(DIR.raw(), w, one * 2, false));
    assert_eq!(first, ["aa", "bb"]);
    assert!(more);
    commit(&watch, w, upto);
    assert_eq!(drain_all(&watch, w), ["cc"]);
}

#[test]
fn a_drain_asked_to_rescan_takes_everything_recorded() {
    let watch = table(20);
    let w = arm(&watch, DIR);
    watch.entries_changed(DIR, b"secret-plan.txt", false, None);
    let Ok(Some(drain)) = watch.take(DIR.raw(), w, usize::MAX, true) else {
        panic!("the watcher is armed");
    };
    assert!(
        matches!(drain, Drain::Rescan { .. }),
        "no name is handed out"
    );
    commit(&watch, w, drain.upto());
    assert!(drain_all(&watch, w).is_empty(), "the recorded name is gone");
}

#[test]
fn a_removed_directory_makes_its_watchers_rescan() {
    let watch = table(10);
    let w = arm(&watch, DIR);
    watch.entries_changed(DIR, b"a", false, None);
    watch.node_removed(DIR);
    assert!(is_rescan(&watch.take(DIR.raw(), w, usize::MAX, false)));
}

/// A move changes where a directory is named, not what it lists, so its
/// watchers keep every name recorded.
#[test]
fn a_moved_directory_keeps_its_watchers_names() {
    let watch = table(17);
    let w = arm(&watch, DIR);
    let base = watch.file_member_add(DIR.raw()).expect("adds");
    watch.entries_changed(DIR, b"a", false, None);
    watch.node_changed(DIR);
    assert!(watch.file_ready(DIR.raw(), base), "its File members see it");
    assert_eq!(drain_all(&watch, w), ["a"]);
    watch.file_member_remove(DIR.raw());
}

#[test]
fn an_entry_inside_a_subfolder_updates_the_subfolders_own_entry() {
    let watch = table(11);
    let w = arm(&watch, DIR);
    watch.entries_changed(SUB, b"inner.txt", false, Some((DIR, b"sub")));
    assert_eq!(drain_all(&watch, w), ["sub"]);
}

#[test]
fn a_member_is_idle_then_ready_then_held_by_its_latency() {
    let watch = table(12);
    let w = arm(&watch, DIR);
    let observed = watch.journal_seq(DIR.raw());
    let latency = 100;
    let state = |observed, reported_at, now| {
        let pacing = Pacing {
            watcher: w,
            observed,
            mounts: 0,
            latency_ns: latency,
            reported_at,
        };
        watch.dir_state(DIR.raw(), &pacing, 0, now)
    };
    assert_eq!(state(observed, None, 1_000), MemberState::Idle);
    assert!(parked(&watch, DIR), "an idle scan leaves the node parked");
    watch.entries_changed(DIR, b"x", false, None);
    assert!(!parked(&watch, DIR), "the change consumed the park");
    // A member that never reported reports its first change at once ...
    assert_eq!(state(observed, None, 0), MemberState::Ready);
    // ... and holds the next until its latency has run.
    let reported = watch.journal_seq(DIR.raw());
    watch.entries_changed(DIR, b"y", false, None);
    assert_eq!(state(reported, Some(1_000), 1_050), MemberState::Due(1_100));
    assert_eq!(state(reported, Some(1_000), 1_100), MemberState::Ready);
    // ... as does one whose previous report is older than its latency.
    assert_eq!(state(reported, Some(500), 1_050), MemberState::Ready);
}

#[test]
fn a_moved_mount_table_readies_its_members_paced() {
    let watch = table(21);
    let w = arm(&watch, DIR);
    let baseline = Pacing {
        watcher: w,
        observed: watch.journal_seq(DIR.raw()),
        mounts: 0,
        latency_ns: 100,
        reported_at: Some(1_000),
    };
    assert_eq!(
        watch.dir_state(DIR.raw(), &baseline, 0, 2_000),
        MemberState::Idle
    );
    assert_eq!(
        watch.dir_state(DIR.raw(), &baseline, 1, 1_050),
        MemberState::Due(1_100),
        "a moved mount table is a change, paced like any other"
    );
    assert_eq!(
        watch.dir_state(DIR.raw(), &baseline, 1, 2_000),
        MemberState::Ready
    );
}

/// A reported mount move is held until the watcher drains under the new
/// epoch, so it is not followed by a report of every later change.
#[test]
fn a_reported_mount_move_holds_its_member_until_the_watcher_drains() {
    let watch = table(22);
    let w = arm(&watch, DIR);
    let reported = Pacing {
        watcher: w,
        observed: watch.journal_seq(DIR.raw()),
        mounts: 1,
        latency_ns: 0,
        reported_at: Some(1_000),
    };
    watch.entries_changed(DIR, b"later", false, None);
    assert_eq!(
        watch.dir_state(DIR.raw(), &reported, 1, 2_000),
        MemberState::Idle
    );
    assert!(!parked(&watch, DIR), "a held member waits on no change");
    watch.commit(DIR.raw(), w, 0, 1);
    assert_eq!(
        watch.dir_state(DIR.raw(), &reported, 1, 2_000),
        MemberState::Ready,
        "drained under the epoch now, the change it held reports"
    );
    let caught_up = Pacing {
        observed: watch.journal_seq(DIR.raw()),
        ..reported
    };
    assert_eq!(
        watch.dir_state(DIR.raw(), &caught_up, 1, 2_000),
        MemberState::Idle,
        "a member that reported the new epoch is idle again"
    );
}

/// A retired table revalidates every journal, which its members report once;
/// the retirement itself is never reported again.
#[test]
fn a_retired_tables_members_report_once() {
    let registry = registry();
    let volume = [0xE9; 16];
    let old = registry
        .claim(volume, NameMatching::Exact, unpressured())
        .expect("claims");
    let table = Arc::clone(old.table());
    let armed = ArmedWatch::arm(
        Arc::clone(&table),
        DIR.raw(),
        0,
        &Arc::new(ResourceCharges::new()),
        4,
        Resolved::default(),
    )
    .expect("arms");
    let at = armed.position().expect("armed");
    let pacing = Pacing {
        watcher: armed.watcher(),
        observed: at.at,
        mounts: at.mounts,
        latency_ns: 0,
        reported_at: None,
    };
    drop(old);
    assert!(table.retired(), "its registration ended");
    let _new = registry
        .claim(volume, NameMatching::Exact, unpressured())
        .expect("claims afresh");
    assert_eq!(
        table.dir_state(DIR.raw(), &pacing, 0, 0),
        MemberState::Ready
    );
    let reported = Pacing {
        observed: table.journal_seq(DIR.raw()),
        reported_at: Some(0),
        ..pacing
    };
    assert_eq!(
        table.dir_state(DIR.raw(), &reported, 0, 0),
        MemberState::Idle,
        "retirement is an edge, not a level"
    );
}

#[test]
fn a_member_of_a_closed_watch_never_reports() {
    let watch = table(13);
    let keep = arm(&watch, DIR);
    let closed = arm(&watch, DIR);
    watch.unwatch(DIR.raw(), closed);
    watch.entries_changed(DIR, b"x", false, None);
    let member = |watcher| Pacing {
        watcher,
        ..Pacing::default()
    };
    assert_eq!(
        watch.dir_state(DIR.raw(), &member(closed), 0, 0),
        MemberState::Idle
    );
    assert_eq!(
        watch.dir_state(DIR.raw(), &member(keep), 0, 0),
        MemberState::Ready
    );
}

#[test]
fn file_members_follow_their_nodes_generation() {
    let watch = table(14);
    let dir_base = watch.file_member_add(DIR.raw()).expect("adds");
    let file_base = watch.file_member_add(FILE.raw()).expect("adds");
    watch.entry_changed(DIR, b"f", Some(FILE));
    assert_eq!(
        watch.generation(DIR.raw()),
        dir_base,
        "a write is not a rotation"
    );
    assert!(watch.file_ready(FILE.raw(), file_base));
    watch.entries_changed(DIR, b"f", false, None);
    assert!(watch.file_ready(DIR.raw(), dir_base), "a create is");
    watch.node_changed(FILE);
    assert_eq!(watch.generation(FILE.raw()), file_base.wrapping_add(2));
    watch.file_member_remove(DIR.raw());
    watch.file_member_remove(FILE.raw());
    assert!(!watch.active(), "an unwatched volume is idle again");
}

#[test]
fn an_unwatched_volume_records_nothing() {
    let watch = table(15);
    watch.entries_changed(DIR, b"x", false, None);
    assert!(!watch.active());
    assert!(watch.nodes.lock().is_empty());
}

#[test]
fn the_last_watcher_releases_the_journal_and_node() {
    let watch = table(16);
    let w = arm(&watch, DIR);
    assert!(watch.active());
    watch.unwatch(DIR.raw(), w);
    assert!(!watch.active());
    assert!(watch.nodes.lock().get(&DIR.raw()).is_none());
}

/// Arm a watch on `DIR` through `table`.
fn arm_on(
    table: &Arc<VolumeWatch>,
    charges: &Arc<ResourceCharges>,
    limit: u64,
) -> Result<ArmedWatch, Errno> {
    ArmedWatch::arm(
        Arc::clone(table),
        DIR.raw(),
        0,
        charges,
        limit,
        Resolved::default(),
    )
}

#[test]
fn arming_counts_against_the_limit() {
    let registry = registry();
    let charges = Arc::new(ResourceCharges::new());
    let claim = registry
        .claim([0xE1; 16], NameMatching::Exact, unpressured())
        .expect("claims");
    let first = arm_on(claim.table(), &charges, 2).expect("first");
    let second = arm_on(claim.table(), &charges, 2).expect("second");
    assert_eq!(charges.held(LimitKind::DirWatches), 2);
    assert_eq!(
        arm_on(claim.table(), &charges, 2).map(|_| ()),
        Err(Errno::LimitExceeded)
    );
    drop(first);
    assert_eq!(charges.held(LimitKind::DirWatches), 1);
    drop(second);
    assert_eq!(charges.held(LimitKind::DirWatches), 0);
    assert!(
        !claim.table().active(),
        "dropping the watches released the journal"
    );
}

#[test]
fn a_spent_watch_stops_reporting_but_stays_charged() {
    let registry = registry();
    let charges = Arc::new(ResourceCharges::new());
    let claim = registry
        .claim([0xE2; 16], NameMatching::Exact, unpressured())
        .expect("claims");
    let armed = arm_on(claim.table(), &charges, 4).expect("arms");
    assert!(armed.position().is_some());
    armed.spend();
    assert!(matches!(armed.take(usize::MAX, false), Ok(None)));
    assert!(armed.position().is_none(), "a spent watch takes no member");
    assert_eq!(charges.held(LimitKind::DirWatches), 1);
    drop(armed);
    assert_eq!(charges.held(LimitKind::DirWatches), 0);
}

/// A pinned id names nothing in the volume's next registration, so a volume
/// that returns is watched through a fresh table and the old one's watchers
/// hear nothing of it.
#[test]
fn a_returning_volume_is_watched_through_a_fresh_table() {
    let registry = registry();
    let charges = Arc::new(ResourceCharges::new());
    let claim = registry
        .claim([0xE3; 16], NameMatching::Exact, unpressured())
        .expect("claims");
    let table = Arc::clone(claim.table());
    let armed = arm_on(&table, &charges, 4).expect("arms");
    let file = FILE.raw();
    let baseline = table.file_member_add(file).expect("adds");
    // The registration ends: everything watching it hears so.
    claim.reference().release();
    assert!(table.retired(), "its table can never report again");
    let Ok(Some(drain)) = armed.take(usize::MAX, false) else {
        panic!("the watch is armed");
    };
    assert!(matches!(drain, Drain::Rescan { .. }));
    armed.commit(drain.upto(), Resolved::default());
    assert!(
        table.file_ready(file, baseline),
        "a File member sees the departure"
    );
    drop(claim);
    let back = registry
        .claim([0xE3; 16], NameMatching::Exact, unpressured())
        .expect("reclaims");
    assert!(!Arc::ptr_eq(back.table(), &table));
    back.table().entries_changed(DIR, b"after", false, None);
    let (names, _, _) = names_of(armed.take(usize::MAX, false));
    assert!(
        names.is_empty(),
        "the old watch hears nothing of the new one"
    );
    table.file_member_remove(file);
}

/// A table the heap cannot hold is refused for memory, not mistaken for one
/// another volume feeds, and leaves nothing claimed.
#[test]
fn a_claim_the_heap_cannot_hold_is_refused_for_memory() {
    let registry = registry();
    let pressure = unpressured();
    crate::test_alloc::refuse_allocations_on_current_thread(true);
    let refused = registry.claim([0xE5; 16], NameMatching::Exact, pressure);
    crate::test_alloc::refuse_allocations_on_current_thread(false);
    assert_eq!(refused.err(), Some(ClaimRefused::OutOfMemory));
    assert!(registry
        .claim([0xE5; 16], NameMatching::Exact, unpressured())
        .is_ok());
}

#[test]
fn a_second_volume_with_the_same_id_gets_no_table() {
    let registry = registry();
    let first = registry
        .claim([0xE4; 16], NameMatching::Exact, unpressured())
        .expect("claims");
    assert_eq!(
        registry
            .claim([0xE4; 16], NameMatching::Exact, unpressured())
            .err(),
        Some(ClaimRefused::Fed),
        "a duplicate must not report into the first volume's watchers"
    );
    assert!(published(registry, [0xE4; 16]).is_some_and(|t| Arc::ptr_eq(&t, first.table())));
    drop(first);
    assert!(registry
        .claim([0xE4; 16], NameMatching::Exact, unpressured())
        .is_ok());
}

#[test]
fn a_reclaimed_volume_retires_its_old_table() {
    let registry = registry();
    let old = registry
        .claim([0xE5; 16], NameMatching::Exact, unpressured())
        .expect("claims");
    let old_table = Arc::clone(old.table());
    drop(old);
    let new = registry
        .claim([0xE5; 16], NameMatching::Exact, unpressured())
        .expect("claims afresh");
    assert!(!Arc::ptr_eq(new.table(), &old_table));
    assert!(old_table.retired());
    assert!(!new.table().retired());
}

#[test]
fn a_table_nothing_holds_is_dropped_from_the_registry() {
    let registry = registry();
    drop(
        registry
            .claim([0xE6; 16], NameMatching::Exact, unpressured())
            .expect("claims"),
    );
    assert!(published(registry, [0xE6; 16]).is_some());
    let _other = registry
        .claim([0xE7; 16], NameMatching::Exact, unpressured())
        .expect("claims");
    assert!(
        published(registry, [0xE6; 16]).is_none(),
        "an unclaimed, unwatched table is swept"
    );
}

#[test]
fn changed_names_iterate_in_recorded_order() {
    let all: [&[u8]; 3] = [b"b", b"a", b"long-name"];
    let bytes = all.iter().map(|n| n.len()).sum();
    let names =
        ChangedNames::with_exact(all.into_iter().zip([true, false, true]), 3, bytes).expect("fits");
    let got: Vec<&[u8]> = names.iter().collect();
    assert_eq!(got, all);
    assert_eq!(names.len(), 3);
    assert!(names.arrivals().eq([true, false, true]));
}

/// What a drain reports of each name: whether it arrived since the watcher
/// last drained.
fn arrivals_of(drain: Result<Option<Drain>, Errno>) -> Vec<(String, bool)> {
    match drain.expect("the names copy out") {
        Some(Drain::Names { names, .. }) => names
            .iter()
            .zip(names.arrivals())
            .map(|(name, arrived)| (String::from_utf8(name.to_vec()).expect("utf-8"), arrived))
            .collect(),
        other => panic!("{:?}", other.map(|drain| drain.upto())),
    }
}

#[test]
fn a_name_arrived_is_news_to_each_watcher_that_drained_before_it() {
    let watch = table(9);
    let early = arm(&watch, DIR);
    watch.entries_changed(DIR, b"kept", false, None);
    let Ok(Some(Drain::Names { upto, .. })) = watch.take(DIR.raw(), early, usize::MAX, false)
    else {
        panic!("names");
    };
    commit(&watch, early, upto);
    let late = arm(&watch, DIR);
    watch.entries_changed(DIR, b"made", true, None);
    watch.entries_changed(DIR, b"kept", false, None);
    assert_eq!(
        arrivals_of(watch.take(DIR.raw(), early, usize::MAX, false)),
        [(String::from("made"), true), (String::from("kept"), false)]
    );
    assert_eq!(
        arrivals_of(watch.take(DIR.raw(), late, usize::MAX, false)),
        [(String::from("made"), true), (String::from("kept"), false)],
        "both stood below the arrival"
    );
    let Ok(Some(Drain::Names { upto, .. })) = watch.take(DIR.raw(), early, usize::MAX, false)
    else {
        panic!("names");
    };
    commit(&watch, early, upto);
    watch.entries_changed(DIR, b"made", false, None);
    assert_eq!(
        arrivals_of(watch.take(DIR.raw(), early, usize::MAX, false)),
        [(String::from("made"), false)],
        "seen arriving once, then only changing"
    );
    assert_eq!(
        arrivals_of(watch.take(DIR.raw(), late, usize::MAX, false)),
        [(String::from("kept"), false), (String::from("made"), true)],
        "a watcher that has not drained still owes the arrival"
    );
    for watcher in [early, late] {
        let Ok(Some(Drain::Names { upto, .. })) = watch.take(DIR.raw(), watcher, usize::MAX, false)
        else {
            panic!("names");
        };
        commit(&watch, watcher, upto);
    }
    watch.entry_changed(DIR, b"kept", None);
    watch.entries_changed(DIR, b"kept", true, None);
    assert_eq!(
        arrivals_of(watch.take(DIR.raw(), early, usize::MAX, false)),
        [(String::from("kept"), true)],
        "made anew while its change was already pending for everyone"
    );
}
