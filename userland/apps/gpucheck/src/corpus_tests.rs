//! The corpus held to the validator's admitted set, run on the software
//! device, and its comparison.

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::time::MonotonicClock;
use tairix_gpu::{Limits, DEFAULT_SUBGROUP_SIZE};
use tairix_shaderir::{lower, Lanes};
use tairix_spirv::assemble::{admitted_body_ops, admitted_glsl};
use tairix_spirv::{Op, Value};

use super::structure::{chosen_by, CELLS, CELL_WORDS, CHOSEN, MOVED, RUNS};
use super::{compare, families, run, Family, Held, Output, Ran, CROWD, FOLD};
use crate::{Difference, REFERENCE_MEMORY};

/// A clock that never moves, so no deadline passes while the corpus runs.
struct Still;

impl MonotonicClock for Still {
    fn now_ns(&self) -> u64 {
        0
    }
}

/// The software device, its subgroups `width` invocations wide.
pub(super) fn grouping(width: u32) -> tairix_gpu::Device {
    crate::reference(width, Arc::new(Still)).expect("a software device")
}

fn reference() -> tairix_gpu::Device {
    grouping(DEFAULT_SUBGROUP_SIZE)
}

/// The words family `name` leaves for `case` on the software device, in order.
pub(super) fn left(name: &str, case: &str) -> Vec<u32> {
    left_by(&reference(), name, case)
}

/// The same on `device`.
pub(super) fn left_by(device: &tairix_gpu::Device, name: &str, case: &str) -> Vec<u32> {
    let family = families().find(|family| family.name == name);
    let family = family.unwrap_or_else(|| panic!("no family {name}"));
    let ran = family.ran(device).expect("it runs");
    let words = ran.left.expect("held");
    let of = ran.outputs.iter().filter(|(_, output)| output.case == case);
    let of: Vec<u32> = of.map(|&(at, _)| words[at as usize]).collect();
    assert!(!of.is_empty(), "{name} runs no {case}");
    of
}

#[test]
fn the_corpus_runs_every_instruction_the_validator_admits() {
    let (mut ops, mut numbers) = (BTreeSet::new(), BTreeSet::new());
    for family in families() {
        let entry = family.build().expect("built");
        let module = entry.run.module().module();
        for instruction in module.instructions() {
            ops.insert(instruction.op().code());
            if instruction.op() == Op::EXT_INST {
                let number = module
                    .operands(instruction)
                    .get(3)
                    .map(|operand| module.value(operand));
                match number {
                    Some(Value::Word(number)) => numbers.insert(u64::from(number)),
                    Some(Value::Number(number)) => numbers.insert(number),
                    _ => false,
                };
            }
        }
    }
    let missing: Vec<&str> = admitted_body_ops()
        .filter(|op| !ops.contains(&op.code()))
        .filter_map(Op::name)
        .collect();
    assert_eq!(
        missing,
        Vec::<&str>::new(),
        "admitted instructions the corpus runs none of"
    );
    let missing_glsl: Vec<u32> = admitted_glsl()
        .filter(|&number| !numbers.contains(&u64::from(number)))
        .collect();
    assert_eq!(
        missing_glsl,
        Vec::<u32>::new(),
        "GLSL.std.450 instructions the corpus runs none of"
    );
}

/// Every difference of `answered` from `expected`.
pub(super) fn differences(answered: &[Ran], expected: &[Ran]) -> Vec<Difference> {
    let mut found = Vec::new();
    compare(answered, expected, &mut found);
    found
}

#[test]
fn every_family_runs_on_the_software_device_and_agrees_with_itself() {
    let device = reference();
    let answered = run(&device).expect("the corpus runs");
    assert_eq!(answered.len(), families().count());
    for ran in &answered {
        assert!(ran.left.is_some(), "{} ran", ran.family);
        assert!(!ran.outputs.is_empty(), "{} writes", ran.family);
    }
    let again = run(&device).expect("the corpus runs again");
    assert_eq!(differences(&again, &answered), []);
    assert_eq!(
        again, answered,
        "the software device answers alike each time"
    );
}

/// What `case`'s first word left on the software device.
fn first_of(answered: &[Ran], case: &str) -> (usize, usize, u32) {
    answered
        .iter()
        .enumerate()
        .find_map(|(family, ran)| {
            let &(at, _) = ran.outputs.iter().find(|(_, output)| output.case == case)?;
            let at = usize::try_from(at).ok()?;
            Some((family, at, *ran.left.as_ref()?.get(at)?))
        })
        .expect("a case the corpus runs")
}

#[test]
fn known_answers_are_what_the_specification_gives() {
    let answered = run(&reference()).expect("the corpus runs");
    let memory_words = families()
        .find(|family| family.name == "the corpus's memory")
        .map(|family| family.build().expect("built").start.len() / 4)
        .and_then(|words| u32::try_from(words).ok())
        .expect("the memory family");
    for (case, expected) in [
        ("IAdd", 0x9e37_79b9_u32.wrapping_add(7)),
        ("UMod", 0x9e37_79b9 % 7),
        ("BitReverse", 0x9e37_79b9_u32.reverse_bits()),
        ("FMul", (1.75f32 * -0.375).to_bits()),
        ("FunctionCall", 22),
        ("Switch", 27),
        ("LoopMerge", 55),
        // The word the atomic left, written before what it answered.
        ("AtomicIAdd", 42),
        ("ArrayLength", memory_words),
        ("ImageQuerySamples", 4),
        ("DPdx", 3.0f32.to_bits()),
        ("Fwidth", 8.0f32.to_bits()),
    ] {
        let (_, _, word) = first_of(&answered, case);
        assert_eq!(word, expected, "{case}");
    }
}

/// Each run of words lands in its own cell whole and no other, whichever place in a
/// block it starts at.
#[test]
fn each_run_of_words_is_moved_whole_to_its_place() {
    let name = "the corpus's words moved together";
    let left = left(name, "Store");
    let mut expected = CELLS.to_vec();
    let place =
        |cell: u32, offset: u32, word: u32| (cell * CELL_WORDS + offset / 4 + word) as usize;
    let mut starts = BTreeSet::new();
    for (count, offset) in RUNS {
        starts.insert(offset % 16);
        for lane in 0..MOVED {
            for word in 0..count {
                let told = if word == 0 { lane } else { 0 };
                let held = CELLS[place(lane, offset, word)].wrapping_add(told);
                expected[place(MOVED + lane, offset, word)] = held;
            }
        }
    }
    assert_eq!(left, expected);
    assert_eq!(
        Vec::from_iter(starts),
        [0, 4, 8, 12],
        "every place in a block"
    );
    // The last cell's words, read by every invocation.
    let read = self::left(name, "Load");
    let runs = RUNS
        .iter()
        .flat_map(|&(count, offset)| (0..count).map(move |word| (offset, word)));
    for (words, (offset, word)) in read.chunks(MOVED as usize).zip(runs) {
        let held = CELLS[place(MOVED - 1, offset, word)];
        assert!(words.iter().all(|&read| read == held), "{offset}: {word}");
    }
}

/// Both stages of the draw that hold more than the registers do come to what each
/// value of theirs, read in turn, comes to.
#[test]
fn stages_holding_many_values_read_every_one_back() {
    let comes_to = |seed: u32| {
        (0..CROWD).rev().fold(0_u32, |all, at| {
            let word = seed.wrapping_mul(2 * at + 3).wrapping_add(at);
            all.wrapping_mul(FOLD).wrapping_add(word)
        })
    };
    let name = "the corpus's stages holding many values";
    let pixels = crate::images::SIDE.pow(2);
    let own: Vec<u32> = (0..pixels).map(comes_to).collect();
    assert_eq!(left(name, "IMul"), own, "each fragment's");
    let given = left(name, "Load");
    assert_eq!(
        given,
        vec![comes_to(5); pixels as usize],
        "the first vertex's"
    );
}

/// A device's limits made one short.
type Shorten = fn(&mut Limits);

/// The families running the barrier kernel, as many workgroups at once.
fn barrier_families() -> impl Iterator<Item = &'static Family> {
    families().filter(|family| family.name.starts_with("the corpus's barriers"))
}

#[test]
fn every_invocation_of_every_workgroup_reads_its_neighbour_s_word_across_the_barrier() {
    let expected = run(&reference()).expect("the corpus runs");
    let mut shapes = Vec::new();
    for family in barrier_families() {
        let (lanes, groups) = (family.invocations, family.groups);
        shapes.push((lanes, groups));
        let place = expected
            .iter()
            .position(|ran| ran.family == family.name)
            .expect("run");
        let ran = &expected[place];
        assert_eq!(
            ran.outputs.len(),
            (lanes * groups) as usize,
            "{}",
            ran.family
        );
        let left = ran.left.as_ref().expect("the software device holds it");
        let first = ran.outputs[0].0;
        for group in 0..groups {
            for lane in 0..lanes {
                let at = (first + group * lanes + lane) as usize;
                let neighbour = group * lanes + (lane + 1) % lanes;
                assert_eq!(
                    left[at],
                    3 * neighbour + 1,
                    "{}: lane {lane} of workgroup {group}",
                    ran.family
                );
            }
        }
        if groups > 1 {
            // Lane 0's neighbour in the next workgroup, as a device whose
            // workgroups shared their memory would leave it.
            let mut answered = expected.clone();
            let theirs = 3 * (lanes + (1 % lanes)) + 1;
            answered[place].left.as_mut().expect("ran")[first as usize] = theirs;
            assert_eq!(
                differences(&answered, &expected),
                [Difference::Corpus {
                    family: ran.family,
                    case: "ControlBarrier",
                    device: theirs,
                    reference: left[first as usize],
                    words: [1, expected[place].outputs.len()],
                    others: Vec::new(),
                }],
                "{}",
                ran.family
            );
        }
    }
    assert_eq!(
        shapes,
        [(1, 1024), (5, 204), (16, 64), (24, 42), (64, 16), (256, 4)]
    );
}

#[test]
fn a_family_fits_limits_holding_each_of_its_bounds_exactly() {
    let largest = barrier_families()
        .find(|family| family.invocations == 256)
        .expect("a workgroup of 256");
    let bytes = largest.build().expect("built").workgroup_bytes;
    assert_eq!(bytes, 256 * 4);
    let exact = Limits {
        max_workgroup_size: [256, 1, 1],
        max_workgroup_invocations: 256,
        max_workgroup_count: [4, 1, 1],
        max_workgroup_memory: bytes,
        ..reference().info().limits
    };
    assert!(largest.fits(&exact, bytes));
    let short: [Shorten; 4] = [
        |limits| limits.max_workgroup_size[0] = 255,
        |limits| limits.max_workgroup_invocations = 255,
        |limits| limits.max_workgroup_count[0] = 3,
        |limits| limits.max_workgroup_memory -= 1,
    ];
    for (bound, shorten) in short.iter().enumerate() {
        let mut limits = exact;
        shorten(&mut limits);
        assert!(!largest.fits(&limits, bytes), "bound {bound}");
    }
    let fragment = families()
        .find(|family| family.name == "the corpus's fragment stage")
        .expect("the draw");
    let none = Limits {
        max_workgroup_size: [0; 3],
        max_workgroup_invocations: 0,
        max_workgroup_count: [0; 3],
        max_workgroup_memory: 0,
        ..exact
    };
    assert!(fragment.fits(&none, 0), "a draw's pixels are no workgroup");
}

/// A device holds a kernel to the workgroup memory lowering measures, so a
/// family counting other than that misjudges which devices hold it.
#[test]
fn each_family_counts_the_workgroup_memory_lowering_measures() {
    for family in families() {
        let entry = family.build().expect("built");
        let module = entry.run.module();
        let [main] = module.entry_points() else {
            panic!("{}: one entry point", family.name);
        };
        let specialized = module.specialize(&[]).expect("no constants to set");
        let size = specialized.workgroup_size(0).unwrap_or([1, 1, 1]);
        let shader =
            lower(module, main, &specialized, size, Lanes::ManyWorkgroups).expect("lowered");
        assert_eq!(
            entry.workgroup_bytes,
            shader.workgroup_words * 4,
            "{}",
            family.name
        );
    }
}

#[test]
fn image_work_or_a_draw_as_many_workgroups_is_the_corpus_s_own_defect() {
    for family in [
        super::images::FAMILY.over(2),
        super::fragment::FAMILY.over(2),
        super::fragment::CROWDED.over(2),
    ] {
        assert!(
            matches!(family.build(), Err(tairix_gpu::Error::Malformed)),
            "{}",
            family.name
        );
    }
}

#[test]
fn a_device_whose_limits_cannot_hold_a_family_is_not_held_to_it() {
    let own = reference().info().limits;
    let short: [(Shorten, u32); 3] = [
        (|limits| limits.max_workgroup_invocations = 255, 256),
        (|limits| limits.max_workgroup_memory = 256 * 4 - 1, 256),
        (|limits| limits.max_workgroup_count[0] = 1023, 1),
    ];
    for (shorten, unheld) in short {
        let device = tairix_gpu::testing::software_stating(
            REFERENCE_MEMORY,
            Arc::new(tairix_parallel::Serial),
            |info| {
                info.limits = own;
                shorten(&mut info.limits);
            },
        )
        .expect("a software device");
        let answered = run(&device).expect("a family the device cannot hold is no refusal");
        for (family, ran) in families().zip(&answered) {
            let held =
                !family.name.starts_with("the corpus's barriers") || family.invocations != unheld;
            assert_eq!(ran.left.is_some(), held, "{}", ran.family);
        }
    }
}

#[test]
fn a_word_past_what_it_is_held_to_is_the_difference_named() {
    let expected = run(&reference()).expect("the corpus runs");
    let (family, at, word) = first_of(&expected, "FDiv");
    let with = |changed: u32| {
        let mut answered = expected.clone();
        answered[family].left.as_mut().expect("ran")[at] = changed;
        answered
    };
    assert_eq!(
        differences(&with(word + 3), &expected),
        [],
        "within its three units"
    );
    assert_eq!(
        differences(&with(word + 4), &expected),
        [Difference::Corpus {
            family: expected[family].family,
            case: "FDiv",
            device: word + 4,
            reference: word,
            words: [1, expected[family].outputs.len()],
            others: Vec::new(),
        }]
    );
    let mut answered = expected.clone();
    answered[family].left = None;
    assert_eq!(
        differences(&answered, &expected),
        [],
        "a device not running a family is not held to it"
    );
}

/// Every word past what it is held to is counted, and each instruction any
/// answers named once, so one run on a board says how much of a family is wrong.
#[test]
fn a_family_s_difference_counts_its_words_and_names_every_instruction() {
    let expected = run(&reference()).expect("the corpus runs");
    let (family, _, _) = first_of(&expected, "FDiv");
    let mut answered = expected.clone();
    let mut cases: Vec<&str> = Vec::new();
    for &(at, output) in &expected[family].outputs {
        let left = answered[family].left.as_mut().expect("ran");
        left[at as usize] ^= 0x5555_5555;
        if !cases.contains(&output.case) {
            cases.push(output.case);
        }
    }
    let found = differences(&answered, &expected);
    let [Difference::Corpus {
        case,
        words,
        others,
        ..
    }] = &found[..]
    else {
        panic!("one difference: {found:?}");
    };
    assert_eq!([&[*case], &others[..]].concat(), cases);
    assert_eq!(words, &[expected[family].outputs.len(); 2]);
    let said = found[0].to_string();
    let counted = format!(
        "; {} of its {} words differ, also from ",
        words[0], words[1]
    );
    assert!(said.contains(&counted), "{said}");
    assert!(said.ends_with(&others.join(", ")), "{said}");
}

#[test]
fn no_input_rounds_in_a_direction_a_device_chooses() {
    use super::numbers::{CONVERTED, HALVES, SNORM_2X16, SNORM_4X8, UNORM_2X16, UNORM_4X8};
    for (values, scale) in [
        (&SNORM_4X8[..], 127.0),
        (&UNORM_4X8[..], 255.0),
        (&SNORM_2X16[..], 32_767.0),
        (&UNORM_2X16[..], 65_535.0),
    ] {
        for &value in values {
            let scaled = f64::from(value) * scale;
            let from_tie = (scaled.fract().abs() - 0.5).abs();
            assert!(from_tie > 1e-6, "{value} scales to a tie");
        }
    }
    for half in [HALVES & 0xffff, HALVES >> 16] {
        let exponent = half >> 10 & 0x1f;
        assert!(
            exponent != 0 && exponent != 0x1f,
            "{half:#06x} is a normal half"
        );
    }
    assert!(
        CONVERTED >> CONVERTED.trailing_zeros() < 1 << 24,
        "within a single's precision"
    );
}

/// Words held at once are each the one its own comparison chose, some either way.
#[test]
fn a_choice_held_is_the_one_made() {
    let [one, other] = CHOSEN;
    let more = |at: u32| one < chosen_by(at);
    assert!((0..CROWD).any(more) && !(0..CROWD).all(more));
    let all = (0..CROWD).rev().fold(0u32, |all, at| {
        let by = chosen_by(at);
        let chosen = if more(at) {
            one.wrapping_add(by)
        } else {
            other ^ by
        };
        all.wrapping_mul(FOLD).wrapping_add(chosen)
    });
    let family = "the corpus's choices held at once";
    assert_eq!(left(family, "Select"), [all]);
}

#[test]
fn each_hold_is_kept_to_its_bound() {
    assert!(Held::Exact.holds(7, 7));
    assert!(!Held::Exact.holds(7, 8));
    assert!(Held::Ulps(0).holds(1 << 31, 0), "minus zero is zero");
    assert!(!Held::Ulps(0).holds(1, 0));
    let one = 1.0f32.to_bits();
    assert!(Held::Ulps(2).holds(one + 2, one));
    assert!(!Held::Ulps(2).holds(one + 3, one));
    // Neighbouring singles across zero are neighbours.
    let (least, negative_least) = (1, 1 | 1 << 31);
    assert!(Held::Ulps(2).holds(least, negative_least));
    assert!(!Held::Ulps(1).holds(least, negative_least));
    let within = |a: f32, b: f32| Held::Within(10).holds(a.to_bits(), b.to_bits());
    assert!(within(0.5, 0.5 + 1.0 / 1024.0));
    assert!(!within(0.5, 0.5 + 1.0 / 512.0));
    assert!(!within(f32::NAN, 0.5), "a NaN is held to nothing");
    let output = Output {
        case: "Sin",
        held: Held::Within(11),
    };
    assert_eq!(output.held, Held::Within(11));
}
