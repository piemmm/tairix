//! The memory a context keeps for its passes: the sizes it is kept in, how many
//! frames lie beside each other and which wait, what of it is assured, what goes
//! and when, the blocks a binner's lists run on into, and what a pass's index
//! lists hold. That a submission is charged for it, and the engine's use of it,
//! are the engine's passes' tests.

extern crate std;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{Allocation, AllocationDesc, Context, Job};

use super::*;
use crate::backend::V3d;
use crate::engine::pass_tests::{clearing, LARGE, SMALL};
use crate::engine::tests::{rig_with, Rig, DEADLINE};
use crate::gpu_model::{Knobs, Model};

/// A need is met by at most a quarter more than it, in whole pages, one size
/// serving every need up to it.
#[test]
fn a_need_is_rounded_to_a_quarter_of_its_power_of_two() {
    for (need, kept) in [
        (1, PAGE),
        (PAGE, PAGE),
        (PAGE + 1, 2 * PAGE),
        (16 * PAGE, 16 * PAGE),
        (16 * PAGE + 1, 20 * PAGE),
        (31 * PAGE, 32 * PAGE),
        (u64::MAX, u64::MAX),
    ] {
        assert_eq!(rounded(need), kept, "{need:#x}");
    }
    for need in (1..400).map(|at| at * 1000) {
        let kept = rounded(need);
        assert!(kept >= need && kept.is_multiple_of(PAGE), "{need}");
        assert!(kept - need < (need / 4).max(PAGE), "{need}: {kept}");
        assert_eq!(rounded(kept), kept, "{need}: a size of its own");
    }
}

impl<P: Platform> Kept<P> {
    /// The frames written since the last look back, its last among them.
    fn written(&self) -> u32 {
        self.read.lock().written
    }
}

/// What the zeros leave of the first page of what the GPU only reads.
const FIRST_PAGE: u64 = PAGE - ZEROS_BYTES as u64;

pub(super) const fn needs(read: u64, tile: u64) -> Needs {
    Needs { read, tile }
}

/// A submission is charged for a need past what is assured alone, each kind
/// apart, the zeros beside what is read.
#[test]
fn meeting_a_need_grows_only_the_kind_short_of_it() {
    let kept = Kept::<Model>::default();
    assert_eq!(kept.growth(needs(0, 0)), 0, "a job of no pass");
    assert_eq!(kept.growth(needs(1, 5 * PAGE)), 6 * PAGE);
    kept.assured.set(needs(PAGE, 5 * PAGE));
    assert_eq!(kept.growth(needs(FIRST_PAGE, 5 * PAGE)), 0);
    assert_eq!(kept.growth(needs(FIRST_PAGE + 1, 1)), PAGE);
    assert_eq!(kept.growth(needs(1, 6 * PAGE)), PAGE);
    assert_eq!(kept.growth(needs(u64::MAX, u64::MAX)), u64::MAX);
}

/// A context, what it keeps for its passes and a job of its to charge.
pub(super) struct Fixture {
    pub(super) rig: Rig,
    pub(super) context: Context,
    job: Job<V3d<Model>>,
}

impl Fixture {
    pub(super) fn new() -> Self {
        Self::on(rig_with(Knobs::default()))
    }

    fn on(rig: Rig) -> Self {
        let context = rig.context();
        let job = rig.job(&context);
        Self { rig, context, job }
    }

    /// One whose context's limit leaves it `room` bytes, found in steps as its
    /// domain's table shrinks with the limit.
    pub(super) fn with_room(room: u64) -> Self {
        let mut rig = rig_with(Knobs::default());
        let mut limit = u64::from(u32::MAX);
        loop {
            let context = rig.limited(limit);
            let job = rig.job(&context);
            let used = context.memory_used().total();
            if used + room == limit {
                // What those before it held goes.
                rig.step();
                return Self { rig, context, job };
            }
            job.finish(Err(Loss::Fault));
            limit = used + room;
        }
    }

    pub(super) fn kept(&self) -> &Kept<Model> {
        &self.job.context().own().expect("held").kept
    }

    /// Frame `number`, the oldest in hand `oldest`.
    pub(super) fn taker(&self, number: u64, oldest: u64) -> Taker<'_, Model> {
        Taker {
            shared: self.rig.shared(),
            own: self.job.context().own().expect("held"),
            job: &self.job,
            number,
            oldest,
        }
    }

    /// Where frame `number` of `needs` lies, beside those from `oldest` on: what
    /// it reads, and its tiles' lists.
    pub(super) fn place(&self, number: u64, oldest: u64, needs: Needs) -> Result<(u32, u32), Loss> {
        let placed = self.place_listing(number, oldest, (needs, 0));
        placed.map(|(read, tiles, _)| (read, tiles))
    }

    /// The same of one with an index list of `listed` bytes, where any, and where
    /// that lies.
    pub(super) fn place_listing(
        &self,
        number: u64,
        oldest: u64,
        (needs, listed): (Needs, u64),
    ) -> Result<(u32, u32, Option<u32>), Loss> {
        let to = self.taker(number, oldest);
        let placed = self.kept().place(&to, (needs, 0));
        let placed = placed.and_then(|mut fitted| {
            let tiles = fitted.tiles();
            let (read, part, lists) = fitted.read(&to).expect("read");
            assert!(part.len() as u64 == needs.read && part.end <= read.len());
            assert!(u64::from(tiles.list_bytes) >= needs.tile);
            let list = if listed > 0 {
                let block = lists.blocks.take(&to, Ask::beyond(listed, listed));
                let block = block.ok_or(Loss::OutOfMemory)?;
                lists.blocks.carve(block).map(Carve::address)
            } else {
                None
            };
            Ok((read.address(), tiles.lists, list))
        });
        if placed.is_ok() {
            self.kept().wrote(&to);
        } else {
            self.kept().leave(number);
        }
        placed
    }

    /// Have what can of what the context keeps make way for more, as the engine does
    /// once memory is refused with frames from `oldest` on in hand: every block too
    /// where none is.
    pub(super) fn make_way(&self, oldest: Option<u64>) {
        if oldest.is_none() {
            self.kept().clear();
        }
        let programs = &self.rig.shared().programs;
        self.kept().cut(&self.job, programs, oldest);
    }

    /// `bytes` of the context's own taken by its program.
    pub(super) fn allocated(&self, bytes: u64) -> Option<Allocation> {
        let desc = AllocationDesc {
            size: bytes,
            memory_type: 0,
        };
        self.context.allocate(&desc).ok()
    }

    pub(super) fn used(&self) -> u64 {
        self.context.memory_used().total()
    }

    pub(super) fn carves(&self) -> usize {
        self.rig.model.carves()
    }

    pub(super) fn finish(self) {
        self.job.finish(Err(Loss::Fault));
    }
}

const REFUSED: Result<(u32, u32), Loss> = Err(Loss::OutOfMemory);

/// As many frames lie beside each other as the context's limit has room for,
/// charged for one of them alone; the next waits for the oldest to be rendered,
/// and lies where that lay.
#[test]
fn frames_lie_beside_each_other_as_far_as_the_limit_has_room() {
    let large = needs(3 * PAGE, 6 * PAGE);
    let one = rounded(large.in_blocks().read) + rounded(large.tile);
    for frames in 1..=4 {
        let fixture = Fixture::with_room(frames * one + PAGE);
        let used = fixture.used();
        let mut placed = Vec::new();
        for number in 1..=frames {
            let lies = fixture.place(number, 1, large).expect("room");
            assert!(!placed.contains(&lies), "over none in hand");
            placed.push(lies);
            assert_eq!(fixture.used() - used, one, "charged for one");
        }
        let next = frames + 1;
        assert_eq!(fixture.place(next, 1, large), REFUSED, "{frames}");
        assert_eq!(fixture.place(next, 2, large), Ok(placed[0]), "{frames}");
        fixture.finish();
    }
}

/// Room for one frame beside another is asked for once, however many are refused
/// it, until frames enough have run, though its context's limit has it before.
#[test]
fn room_refused_a_frame_beside_others_is_not_asked_for_again_until_the_next_look_back() {
    let small = needs(PAGE, PAGE);
    let one = rounded(small.in_blocks().read) + rounded(small.tile);
    let mut fixture = Fixture::with_room(3 * one);
    fixture.place(1, 1, small).expect("alone");
    let taken = fixture.allocated(2 * one - PAGE).expect("room");
    let carves = fixture.carves();
    assert_eq!(fixture.place(2, 1, small), REFUSED);
    assert_eq!(fixture.carves(), carves, "no room for either kind");
    drop(taken);
    fixture.rig.step();
    let carves = fixture.carves();
    let mut oldest = 1;
    for _ in 0..FRAMES_LOOKED_BACK {
        assert_eq!(fixture.place(oldest + 1, oldest, small), REFUSED);
        oldest += 2;
        fixture.place(oldest, oldest, small).expect("alone");
    }
    assert_eq!(fixture.carves(), carves, "none asked for");
    fixture.place(oldest + 1, oldest, small).expect("beside it");
    assert_eq!(fixture.carves(), carves + 2);
    fixture.finish();
}

/// Told the machine is short of memory, a context makes none that it can do
/// without, and what it has of that goes once none is in hand: a frame lies beside
/// another only in what is assured, until the machine no longer is.
#[test]
fn nothing_spare_is_made_or_kept_while_the_machine_is_short_of_memory() {
    let small = needs(PAGE, 2 * PAGE);
    let fixture = Fixture::new();
    let bare = fixture.carves();
    fixture.place(1, 1, small).expect("alone");
    fixture.place(2, 1, small).expect("beside it");
    fixture.rig.model.set(Knobs {
        scarce: true,
        ..Knobs::default()
    });
    assert_eq!(fixture.place(3, 2, small), REFUSED, "one is in hand");
    assert_eq!(fixture.carves(), bare + 2 * 2);
    fixture.place(4, 4, small).expect("in what is assured");
    assert_eq!(fixture.carves(), bare + 2);
    assert_eq!(fixture.place(5, 4, small), REFUSED, "none is made");
    fixture.rig.model.set(Knobs::default());
    fixture.place(5, 4, small).expect("beside it again");
    assert_eq!(fixture.carves(), bare + 2 * 2);
    fixture.finish();
}

/// Refused memory by the kernel, for a frame or for its program, a context gives
/// back what it can do without once none is in hand and makes none of it again
/// until the next look back: what its program asks for next is there.
#[test]
fn what_is_spare_goes_and_is_not_made_again_once_the_kernel_refuses_memory() {
    let small = needs(PAGE, 2 * PAGE);
    let looked_back = u64::from(FRAMES_LOOKED_BACK);
    for for_a_frame in [false, true] {
        let fixture = Fixture::new();
        let model = &fixture.rig.model;
        let bare = fixture.carves();
        fixture.place(1, 1, small).expect("alone");
        fixture.place(2, 1, small).expect("beside it");
        let most_carved = Some(model.carved_bytes());
        model.set(Knobs {
            most_carved,
            ..Knobs::default()
        });
        if for_a_frame {
            assert_eq!(fixture.place(3, 1, small), REFUSED);
        } else {
            assert!(fixture.allocated(PAGE).is_none());
        }
        let what = format!("for a frame: {for_a_frame}");
        assert_eq!(fixture.place(4, 2, small), REFUSED, "{what}: in hand");
        assert_eq!(fixture.carves(), bare + 2 * 2, "{what}");
        // As many as are looked back at, those first two among them, and the one
        // looked back from.
        let last = 5 + looked_back - 2;
        for number in 5..=last {
            fixture.place(number, number, small).expect("assured");
            assert_eq!(fixture.carves(), bare + 2, "{what}: {number}");
            if number < last {
                let beside = fixture.place(1000, number, small);
                assert_eq!(beside, REFUSED, "{what}: {number}");
            }
        }
        let taken = fixture.allocated(PAGE);
        assert!(taken.is_some(), "{what}: of what went");
        model.set(Knobs::default());
        for number in [last + 1, last + 3, last + 5] {
            fixture.place(number, number, small).expect("assured");
            fixture.place(number + 1, number, small).expect("beside it");
            let held = fixture.carves();
            assert_eq!(held, bare + 1 + 2 * 2, "{what}: kept again");
        }
        drop(taken);
        fixture.finish();
    }
}

/// A frame lies in a block far larger than it needs only where there is no memory
/// for one nearer, so the larger is there for the next that needs it.
#[test]
fn a_frame_lies_in_a_far_larger_block_only_for_want_of_another() {
    let (small, large) = (needs(PAGE, 2 * PAGE), needs(PAGE, 32 * PAGE));
    let whole = rounded(large.in_blocks().read) + rounded(large.tile);
    for (room, own) in [(whole + PAGE, false), (2 * whole, true)] {
        let fixture = Fixture::with_room(room);
        let first = fixture.place(1, 1, large).expect("room");
        let (_, lists) = fixture.place(2, 2, small).expect("alone");
        assert_eq!(lists != first.1, own, "{room}");
        let again = fixture.place(3, 3, large);
        assert_eq!(again, Ok(first), "{room}");
        fixture.finish();
    }
    // Four times what is asked is not far larger.
    let fixture = Fixture::new();
    let near = fixture.place(1, 1, needs(PAGE, 8 * PAGE)).expect("room");
    assert_eq!(fixture.place(2, 2, small), Ok(near));
    let short = Knobs {
        scarce: true,
        ..Knobs::default()
    };
    fixture.rig.model.set(short);
    let less = needs(PAGE, PAGE);
    assert_eq!(fixture.place(3, 3, less), Ok(near), "none is spared");
    fixture.finish();
}

/// A frame needing more memory than its context's limit leaves is refused, what
/// is assured left as it was.
#[test]
fn a_frame_past_its_context_s_limit_is_refused_what_is_assured_left_alone() {
    let (small, large) = (needs(PAGE, PAGE), needs(PAGE, 64 * PAGE));
    let fixture = Fixture::with_room(16 * PAGE);
    let first = fixture.place(1, 1, small);
    let assured = fixture.kept().assured.get();
    assert_eq!(fixture.place(2, 2, large), REFUSED);
    assert_eq!(fixture.kept().assured.get(), assured);
    assert_eq!(fixture.place(3, 3, small), first);
    fixture.finish();
}

/// What a context can do without goes as its program comes to need the room, not
/// before those in hand are rendered: the frame after them waits for that, and
/// lies in what is assured.
#[test]
fn what_is_spare_goes_once_the_program_needs_its_room_and_none_is_in_hand() {
    let small = needs(PAGE, 2 * PAGE);
    let one = rounded(small.in_blocks().read) + rounded(small.tile);
    // A page for what the program's memory is noted in.
    let fixture = Fixture::with_room(3 * one + PAGE);
    let bare = fixture.carves();
    fixture.place(1, 1, small).expect("alone");
    fixture.place(2, 1, small).expect("beside it");
    let taken = fixture.allocated(2 * one).expect("spare is no bar to it");
    assert_eq!(fixture.place(3, 2, small), REFUSED, "one is in hand");
    let held = bare + 4 + 1;
    assert_eq!(fixture.carves(), held, "nothing given back");
    fixture.place(4, 4, small).expect("in what is assured");
    assert_eq!(fixture.carves(), held - 2);
    assert_eq!(fixture.place(5, 4, small), REFUSED, "no room for another");
    drop(taken);
    fixture.finish();
}

/// Resting, a context keeps what is assured alone, every block of it: those one
/// frame lay in and its binner was given.
#[test]
fn a_context_at_rest_keeps_what_one_frame_needs() {
    let small = needs(PAGE, 2 * PAGE);
    let fixture = Fixture::new();
    let more = |number| {
        let to = fixture.taker(number, number);
        fixture.kept().more(&to, 3 * CHUNK_BYTES).expect("memory");
    };
    let (bare, used) = (fixture.carves(), fixture.used());
    fixture.place(1, 1, small).expect("alone");
    more(1);
    let charged = fixture.used();
    for number in 2..=4 {
        fixture.place(number, 1, small).expect("room");
    }
    fixture.kept().ease(true);
    assert_eq!((fixture.carves(), fixture.used()), (bare + 3, charged));
    fixture.place(5, 5, small).expect("in what was left");
    more(5);
    assert_eq!(fixture.carves(), bare + 3);
    fixture.kept().clear();
    assert_eq!((fixture.carves(), fixture.used()), (bare, charged));
    assert!(charged > used, "what is assured stays charged");
    fixture.finish();
}

/// What frames lay beside each other in goes once frames enough have lain alone,
/// though the GPU never rests.
#[test]
fn what_frames_enough_have_not_needed_is_given_back() {
    let small = needs(PAGE, 2 * PAGE);
    let fixture = Fixture::new();
    let bare = fixture.carves();
    for number in 1..=4 {
        fixture.place(number, 1, small).expect("room");
    }
    assert_eq!(fixture.carves(), bare + 2 * 4);
    let looked_back = u64::from(FRAMES_LOOKED_BACK);
    let last = 1 + 2 * looked_back;
    for number in 5..=last {
        assert_eq!(fixture.carves(), bare + 2 * 4, "{number}");
        fixture.place(number, number, small).expect("alone");
    }
    assert_eq!(fixture.carves(), bare + 2);
    fixture.finish();
}

/// So does it though a frame is always in hand: the one that would be looked back
/// from waits for that, once for each time there is any to go.
#[test]
fn what_frames_enough_have_not_needed_is_given_back_under_an_unbroken_stream() {
    let small = needs(PAGE, 2 * PAGE);
    let fixture = Fixture::new();
    let bare = fixture.carves();
    for number in 1..=4 {
        fixture.place(number, 1, small).expect("room");
    }
    let mut waited = 0;
    for number in 5..5 + 4 * u64::from(FRAMES_LOOKED_BACK) {
        if fixture.place(number, number - 1, small).is_err() {
            fixture.place(number, number, small).expect("alone");
            waited += 1;
        }
    }
    assert_eq!(fixture.carves(), bare + 2 * 2, "what two lie in");
    assert!((1..=2).contains(&waited), "{waited}");
    fixture.finish();
}

/// What is assured is cut once frames enough have needed far less, its charge with
/// it, but never while other work of the context's waits, which was charged
/// against it.
#[test]
fn what_is_assured_is_cut_only_where_no_other_work_was_charged_against_it() {
    let (small, large) = (needs(PAGE, 2 * PAGE), needs(PAGE, 64 * PAGE));
    let fixture = Fixture::new();
    let waiting = fixture.rig.job(&fixture.context);
    fixture.place(1, 1, large).expect("alone");
    let assured = || fixture.kept().assured.get().tile;
    assert_eq!(assured(), 64 * PAGE);
    let looked_back = u64::from(FRAMES_LOOKED_BACK);
    let run = |from: u64| {
        for number in from..from + looked_back {
            fixture.place(number, number, small).expect("alone");
        }
        from + looked_back
    };
    let next = run(run(2));
    assert_eq!(assured(), 64 * PAGE, "another job waits");
    waiting.finish(Err(Loss::Fault));
    let charged = fixture.used();
    run(next);
    assert_eq!(assured(), 2 * PAGE);
    assert_eq!(charged - fixture.used(), 62 * PAGE, "its charge with it");
    fixture.finish();
}

/// Nor is it cut to less than the frames still to come of the job that runs, whose
/// submission was charged against it.
#[test]
fn what_is_assured_is_not_cut_below_what_its_own_job_needs() {
    let drawn = |sizes: &[[u32; 2]]| {
        let rig = rig_with(Knobs::default());
        let context = rig.context();
        let passes = sizes.iter().map(|&extent| {
            let scene = clearing(extent, 1).draw(&context, DEADLINE);
            (scene.expect("submitted"), rig.queued())
        });
        let mut jobs: Vec<_> = passes.collect();
        let (_, job) = jobs.pop().expect("the last");
        for (_, job) in jobs {
            job.finish(Ok(()));
        }
        let large = {
            let (_scene, job) = (clearing(LARGE, 1).draw(&context, DEADLINE), rig.queued());
            let needs = needs_of(job.commands(), &rig.shared().programs);
            job.finish(Ok(()));
            needs
        };
        let fixture = Fixture { rig, context, job };
        fixture.place(1, 1, large).expect("alone");
        for number in 2..2 + 2 * u64::from(FRAMES_LOOKED_BACK) {
            let small = needs(PAGE, PAGE);
            fixture.place(number, number, small).expect("alone");
        }
        let assured = fixture.kept().assured.get();
        fixture.finish();
        (assured, large.in_blocks().rounded())
    };
    let (assured, large) = drawn(&[SMALL]);
    assert!(assured.tile < large.tile / 4, "{assured:?} of {large:?}");
    let (assured, large) = drawn(&[LARGE]);
    assert!(
        assured.tile >= large.tile && assured.read >= large.read,
        "{assured:?} of {large:?}"
    );
}

/// What index lists take is charged as needed only while a frame in hand holds it,
/// as no submission counts on it: from then on it can be done without, though other
/// work waits, where what is assured of the rest stays.
#[test]
fn what_index_lists_take_is_needed_only_by_the_frames_in_hand() {
    const LIST: u64 = 20 * PAGE;
    let small = needs(PAGE, 2 * PAGE);
    let fixture = Fixture::with_room(150 * PAGE);
    let waiting = fixture.rig.job(&fixture.context);
    fixture.place(1, 1, needs(PAGE, 64 * PAGE)).expect("alone");
    let before = fixture.used();
    let bare = fixture.carves();
    let listing = |number, oldest| {
        let placed = fixture.place_listing(number, oldest, (small, LIST));
        let (_, _, list) = placed.expect("room");
        list
    };
    let first = listing(2, 2);
    assert_eq!(fixture.used() - before, LIST);
    let second = listing(3, 2);
    assert_ne!(first, second, "both are in hand");
    assert_eq!(fixture.used() - before, LIST, "one's beside the other");
    fixture.place(4, 3, small).expect("room");
    assert_eq!(fixture.used() - before, LIST, "the second is in hand");
    fixture.place(5, 4, small).expect("room");
    assert_eq!(fixture.used(), before, "none is");
    let carves = fixture.carves();
    assert_eq!(listing(6, 6), first, "still there");
    assert_eq!(fixture.carves(), carves);
    fixture.kept().ease(false);
    assert_eq!((fixture.used(), fixture.carves()), (before, carves));
    fixture.kept().ease(true);
    assert_eq!(fixture.carves(), bare, "none at rest");
    assert_eq!(
        fixture.kept().assured.get().tile,
        64 * PAGE,
        "charged against"
    );
    waiting.finish(Err(Loss::Fault));
    fixture.finish();
}

/// Small frames lie in a far larger block while the machine is short of memory only
/// until enough have: what they need is then all that is assured, so the larger goes.
#[test]
fn a_far_larger_block_goes_once_frames_enough_have_needed_less_though_memory_is_short() {
    let (small, large) = (needs(PAGE, 2 * PAGE), needs(PAGE, 64 * PAGE));
    let fixture = Fixture::new();
    fixture.place(1, 1, large).expect("alone");
    let model = &fixture.rig.model;
    model.set(Knobs {
        scarce: true,
        ..Knobs::default()
    });
    let carved = model.carved_bytes();
    // The first look back is over the large one too.
    let last = 1 + 2 * u64::from(FRAMES_LOOKED_BACK);
    for number in 2..=last {
        fixture.place(number, number, small).expect("alone");
        assert_eq!(model.carved_bytes(), carved, "{number}: in the larger");
    }
    fixture
        .place(last + 1, last + 1, small)
        .expect("in one of its own");
    assert_eq!(carved - model.carved_bytes(), 62 * PAGE_SIZE);
    fixture.finish();
}

/// What a binner in hand has been given stays assured it as memory makes way for
/// what it asks next, however little its job needs: its program cannot take that
/// room, and the binner be refused beside what it has. What its frame reads past what
/// the job needs makes way, and all of it once that frame is rendered.
#[test]
fn what_a_binner_has_been_given_stays_assured_it_as_memory_makes_way() {
    let small = needs(9 * PAGE, 2 * PAGE);
    let fixture = Fixture::with_room(64 * PAGE);
    let bare = fixture.used();
    fixture.place(1, 1, small).expect("alone");
    let more = fixture.kept().more(&fixture.taker(1, 1), 8 * CHUNK_BYTES);
    assert!(more.is_some());
    let given = (2 + 9) * PAGE;
    assert_eq!(fixture.used() - bare, 10 * PAGE + given);
    fixture.make_way(Some(1));
    assert_eq!(fixture.used() - bare, given, "in hand");
    fixture.make_way(Some(2));
    assert_eq!(fixture.used(), bare, "rendered");
    fixture.finish();
}

/// Nor is a binner refused for an index list of a frame rendered before its own,
/// though its context's limit has room for nothing more.
#[test]
fn a_binner_is_not_refused_for_a_list_no_frame_in_hand_has() {
    let small = needs(PAGE, 2 * PAGE);
    let fixture = Fixture::with_room(64 * PAGE);
    let limit = fixture.used() + 64 * PAGE;
    let placed = fixture.place_listing(1, 1, (small, 20 * PAGE));
    placed.expect("alone");
    fixture.place(2, 1, small).expect("beside it");
    let rest = fixture.job.keep(limit - fixture.used());
    let rest = rest.expect("all there is").pay();
    let more = || fixture.kept().more(&fixture.taker(2, 2), CHUNK_BYTES);
    assert!(more().is_some(), "what the first's tiles lay in");
    assert_eq!(more(), None, "its limit is full");
    fixture.make_way(Some(2));
    assert!(more().is_some(), "but for the first's list");
    drop(rest);
    fixture.finish();
}

/// What is assured a frame is what the most one has taken, not what one was
/// refused, nor is anything charged for that.
#[test]
fn what_a_frame_is_refused_is_neither_assured_nor_charged() {
    // Asked for in twenty pages, where the machine has eighteen.
    let odd = needs(FIRST_PAGE, 17 * PAGE);
    let fixture = Fixture::new();
    let used = fixture.used();
    let most_carved = Some(fixture.rig.model.carved_bytes() + 18 * PAGE_SIZE);
    fixture.rig.model.set(Knobs {
        most_carved,
        ..Knobs::default()
    });
    fixture.place(1, 1, odd).expect("in what there is");
    let assured = needs(PAGE, 17 * PAGE);
    assert_eq!(fixture.kept().assured.get(), assured);
    assert_eq!(fixture.used() - used, assured.total());
    fixture.finish();
}

/// A frame as large as one long before it lies where that did, however many small
/// ones came between and though the memory is looked back at for it: what it takes
/// is not among what goes.
#[test]
fn a_large_frame_lies_where_one_long_before_it_did() {
    let (small, large) = (needs(PAGE, 2 * PAGE), needs(9 * PAGE, 64 * PAGE));
    let looked_back = u64::from(FRAMES_LOOKED_BACK);
    let fixture = Fixture::new();
    let first = fixture.place(1, 1, large).expect("alone");
    // The look back over the first, and all but the last of the next.
    let last = 2 * looked_back;
    for number in 2..=last {
        fixture.place(number, number, small).expect("alone");
    }
    fixture.rig.model.set(Knobs {
        refuse_carves: u8::MAX,
        ..Knobs::default()
    });
    let carves = fixture.carves();
    assert_eq!(fixture.place(last + 1, last + 1, large), Ok(first));
    assert!(fixture.carves() <= carves);
    assert_eq!(fixture.kept().written(), 1, "looked back at");
    fixture.finish();
}

/// What a binner asks for past its frame's own block is a block free again once
/// that frame is rendered, the nearest to as much again as it has been given,
/// whichever frame's own it was.
#[test]
fn what_a_binner_asked_for_is_given_again_once_its_frame_is_rendered() {
    let fixture = Fixture::new();
    let more = |number, oldest, given| {
        let to = fixture.taker(number, oldest);
        fixture.kept().more(&to, given).expect("memory")
    };
    let (first, bytes) = more(5, 5, 0);
    let past = "a chunk, what is fetched past it beside";
    assert_eq!(bytes, CHUNK_BYTES, "{past}");
    let (second, bytes) = more(5, 5, 3 * CHUNK_BYTES);
    assert_eq!(bytes, 3 * CHUNK_BYTES, "as much as it has been given");
    let (third, _) = more(6, 5, 0);
    assert!(third != first && third != second, "frame 5 is in hand");
    let carves = fixture.carves();
    assert_eq!(more(7, 6, 4 * CHUNK_BYTES), (second, 3 * CHUNK_BYTES));
    assert_eq!(more(7, 6, 0).0, first);
    assert_eq!(more(8, 7, 0).0, third);
    let (_, lists) = fixture
        .place(9, 9, needs(1, 4 * PAGE))
        .expect("where a binner asked");
    assert_eq!(lists, second);
    assert_eq!(fixture.carves(), carves + 1, "but for what is read");
    fixture.finish();
}

/// A binner short of memory is given less than it is given where there is more,
/// halved until there is room, and told where there is none at all.
#[test]
fn a_binner_is_given_as_near_what_it_asks_as_there_is_room_for() {
    let given = 64 * CHUNK_BYTES;
    for (room, bytes) in [
        (65 * PAGE, Some(64)),
        (64 * PAGE, Some(32)),
        (10 * PAGE, Some(8)),
        (2 * PAGE, Some(1)),
        (PAGE, None),
    ] {
        let fixture = Fixture::with_room(room);
        let more = fixture.kept().more(&fixture.taker(1, 1), given);
        let chunks = more.map(|(_, bytes)| bytes / CHUNK_BYTES);
        assert_eq!(chunks, bytes, "{room}");
        fixture.finish();
    }
}

/// An index list is the indices it is given and then noughts, starting on a
/// word however the one before it ended, in the last block where that has room
/// and else in one as large as all those before it. What is attended to is as
/// each piece of it is copied, one that refuses ending it, and none holds bytes
/// past its memory.
#[test]
fn an_index_list_is_its_indices_and_then_noughts() {
    let fixture = Fixture::new();
    let model = &fixture.rig.model;
    let to = fixture.taker(1, 1);
    let memory = to.own.carve(model, 2 * PAGE_SIZE, DmaAccess::Read);
    let memory = memory.expect("memory");
    let bytes: Vec<u8> = (1..=251).cycle().take(memory.len()).collect();
    memory.write(0, &bytes).expect("written");
    let list = |held: Range<u64>, size| IndexList {
        memory: &memory,
        held,
        size,
    };
    // What each holds, its bytes, and its block and place in that.
    let cases: [(Range<u64>, u32, usize, u32); 6] = [
        (2..8, 10, 0, 0),
        (4..12, 12, 0, 12),
        (9..9, 6, 0, 24),
        (6..4998, 5010, 1, 0),
        (0..3000, 3000, 1, 5012),
        (0..8192, 8192, 2, 0),
    ];
    let mut made = Vec::new();
    // The second frame's lie over what the first's left, in no more blocks.
    for number in [1, 2] {
        let to = fixture.taker(number, number);
        let mut fitted = fixture.kept().place(&to, (needs(1, 1), 0)).expect("alone");
        let (_, _, mut lists) = fitted.read(&to).expect("read");
        let mut blocks = Vec::new();
        for (held, size, block, at) in cases.clone() {
            let what = format!("{number}: {held:?}");
            let mut attended = 0;
            let mut attend = |records| {
                attended += u64::from(records);
                Ok(())
            };
            let start = lists.make(&list(held.clone(), size), &mut attend);
            let start = start.expect("made");
            if block == blocks.len() {
                blocks.push(start);
            }
            assert_eq!(start, blocks[block] + at, "{what}");
            let copied = held.end - held.start;
            let noughts = u64::from(size.next_multiple_of(4)) - copied;
            let pieces =
                copied.div_ceil(WRITER_BYTES as u64) + noughts.div_ceil(NOUGHTS_BYTES as u64);
            assert_eq!(attended, u64::from(RECORDS_A_PIECE) * pieces, "{what}");
            let (open, _) = lists.open.expect("one is made");
            let block = lists.blocks.carve(open).expect("its block");
            let mut left = vec![0xff; size as usize];
            let at = (start - block.address()) as usize;
            block.read(at, &mut left).expect("within");
            let held = usize::try_from(held.start).expect("small")
                ..usize::try_from(held.end).expect("small");
            let (indices, noughts) = left.split_at(held.len());
            assert!(indices == &bytes[held], "{what}");
            assert!(noughts.iter().all(|&byte| byte == 0), "{what}");
        }
        made.push((blocks, fixture.carves()));
    }
    assert_eq!(made[0], made[1], "taken again");

    let to = fixture.taker(3, 3);
    let mut fitted = fixture.kept().place(&to, (needs(1, 1), 0)).expect("alone");
    let (_, _, mut lists) = fitted.read(&to).expect("read");
    let past = lists.make(&list(8000..8200, 200), &mut |_| Ok(()));
    assert_eq!(past, Err(Loss::Fault));
    let mut pieces = 0;
    let ended = lists.make(&list(0..8192, 8192), &mut |_| {
        pieces += 1;
        if pieces < 3 {
            Ok(())
        } else {
            Err(Loss::Overran)
        }
    });
    assert_eq!((ended, pieces), (Err(Loss::Overran), 3));
    // Noughts are written a piece at a time too.
    let mut pieces = 0;
    let noughts = u32::try_from(3 * NOUGHTS_BYTES + 4).expect("small");
    let made = lists.make(&list(0..0, noughts), &mut |_| {
        pieces += 1;
        Ok(())
    });
    assert_eq!((made.is_ok(), pieces), (true, 4));
    drop(fitted);
    drop(memory);
    fixture.finish();
}
