//! Blends a fragment stage makes itself, compiled and run on the QPU model
//! over a tile holding what each test has it hold, and held to the software
//! device's own equations.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

use tairix_gpu::{Blend, BlendFactor, BlendOp};
use tairix_raster::{BlendInputs, BlendRange};
use tairix_util::mathf::{from_half, to_half};

use crate::cl::{BLEND_FACTORS, MAX_TARGETS};
use crate::compile::fragment_stage_tests::{compiled, quads, Stage};
use crate::model::{listing, run_fragments, FragmentBatch, Memory, Shaded, Supply, Tiled, N};
use crate::program::{FragmentSetting, OwnBlend, Pixel, Program, TileAccess, Uniform, SAMPLES};
use crate::qpu::{AddOp, Instruction, Signals};

/// What fragments write: inside a normalised target's range, at its ends and
/// past them both ways.
const WRITTEN: [f32; 8] = [-2.0, -0.5, 0.0, 0.25, 0.75, 1.0, 1.5, 3.0];

/// What a tile holds of a normalised target, and of one of any float, each a
/// half.
const HELD: [f32; 5] = [0.0, 0.125, 0.5, 0.75, 1.0];
const HELD_ANY: [f32; 5] = [-3.0, -0.125, 0.0, 1.0, 2.5];

/// The draw's constant, past a normalised target's range both ways.
const CONSTANT: [f32; 4] = [-0.5, 0.25, 1.75, 0.75];

/// A stage storing one flat colour in each of the first `targets` targets.
fn flat(targets: usize) -> String {
    let mut interface = String::from("%flat");
    let mut decorations = String::from("OpDecorate %flat Location 0\nOpDecorate %flat Flat\n");
    let mut decls = String::from("%flat = OpVariable %i4 Input\n");
    let mut body = String::from("%a = OpLoad %v4 %flat\n");
    for at in 0..targets {
        let _ = write!(interface, " %c{at}");
        let _ = writeln!(decorations, "OpDecorate %c{at} Location {at}");
        let _ = writeln!(decls, "%c{at} = OpVariable %o4 Output");
        let _ = writeln!(body, "OpStore %c{at} %a");
    }
    Stage {
        interface: &interface,
        decorations: &decorations,
        decls: &decls,
        body: &body,
        ..Stage::default()
    }
    .text()
}

const fn own(blend: Blend, normalised: bool, channels: u8) -> OwnBlend {
    OwnBlend {
        blend,
        normalised,
        channels,
    }
}

/// A pipeline writing each target as `targets` has it, of four samples a pixel
/// where `multisample`.
fn pipeline(targets: [Option<Pixel>; MAX_TARGETS], multisample: bool) -> FragmentSetting {
    FragmentSetting {
        targets,
        halves: true,
        multisample,
        points: false,
        alpha_to_coverage: false,
        tests_write: false,
    }
}

/// Lane `lane`'s colour: its channels from places apart of [`WRITTEN`].
fn written(lane: usize) -> [f32; 4] {
    core::array::from_fn(|channel| WRITTEN[(lane * (channel + 3) + channel) % WRITTEN.len()])
}

/// What a tile, of a `normalised` target or not, holds of a pixel's sample.
fn held(normalised: bool, (x, y): (u32, u32), sample: u32) -> [f32; 4] {
    let values = if normalised { HELD } else { HELD_ANY };
    core::array::from_fn(|channel| {
        let channel = u32::try_from(channel).expect("small");
        let at = x * 3 + y * 7 + sample * 5 + channel * (x + 2);
        values[at as usize % values.len()]
    })
}

/// Four quads whose lanes are given [`written`]'s colours.
fn coloured() -> FragmentBatch {
    FragmentBatch {
        varyings: (0..4)
            .map(|channel| {
                let constants = core::array::from_fn(|lane| written(lane)[channel].to_bits());
                ([f32::NAN; N], constants)
            })
            .collect(),
        ..quads()
    }
}

/// `program` run over `batch` on a tile holding what `tile` answers.
fn run(
    program: &Program,
    batch: &FragmentBatch,
    tile: impl Fn(u8, (u32, u32), Option<u8>) -> Option<[f32; 4]>,
) -> Shaded {
    let mut memory = Memory {
        words: vec![0; 1 << 18],
    };
    let supply = Supply {
        scratch: 0x8_0000,
        discard: 0x7_0000,
        blend_constant: CONSTANT,
        ..Supply::default()
    };
    let mut tiled = Tiled {
        memory: &mut memory,
        held: tile,
    };
    run_fragments(program, &mut tiled, &supply, batch).unwrap_or_else(|fault| {
        panic!(
            "{fault:?}:\n{}",
            listing(program, fault.at().unwrap_or(0), 40)
        )
    })
}

/// The halves the software device's equations leave of `source` over `held` by
/// `own`, each of a normalised target's from nought to one.
fn expected(own: OwnBlend, source: [f32; 4], mut held: [f32; 4]) -> [u16; 4] {
    let range = if own.normalised {
        BlendRange::Unsigned
    } else {
        BlendRange::Unbounded
    };
    if own.channels < 4 {
        held[3] = 1.0;
    }
    let left = own.blend.apply(
        range,
        BlendInputs {
            source,
            source1: [0.0; 4],
            destination: held,
            constant: CONSTANT,
        },
    );
    core::array::from_fn(|channel| {
        if channel < usize::from(own.channels) {
            // A nought's sign is no texel's to keep.
            to_half(stored(own.normalised, left[channel]) + 0.0)
        } else {
            0
        }
    })
}

/// `value` as a tile, of a `normalised` target or not, holds it once written.
fn stored(normalised: bool, value: f32) -> f32 {
    if normalised {
        value.clamp(0.0, 1.0)
    } else {
        value
    }
}

/// The halves lane `lane` wrote of target `target`, `normalised` or not, sample
/// by sample, as the tile holds them, a nought's sign dropped.
fn halves(shaded: &Shaded, (target, normalised): (usize, bool), lane: usize) -> Vec<[u16; 4]> {
    let written = shaded.colours[target].as_ref().expect("written");
    assert!(written.halves);
    let words: Vec<u32> = written.words.iter().map(|word| word[lane]).collect();
    words
        .chunks(2)
        .map(|pair| {
            let [r, g] = [pair[0] & 0xffff, pair[0] >> 16];
            let [b, a] = [pair[1] & 0xffff, pair[1] >> 16];
            [r, g, b, a].map(|half| {
                let value = from_half(u16::try_from(half).expect("a half"));
                to_half(stored(normalised, value) + 0.0)
            })
        })
        .collect()
}

/// `own` compiled over a target of one sample a pixel, and of four, and each
/// lane's pixel held to what the software device leaves of it.
fn blends_as_the_software_device(own: OwnBlend) {
    let text = flat(1);
    for multisample in [false, true] {
        let setting = pipeline([Some(Pixel::Blended(own)), None, None, None], multisample);
        let program = compiled(&text, &setting);
        let batch = coloured();
        let shaded = run(&program, &batch, |target, pixel, sample| {
            assert_eq!((target, sample.is_some()), (0, multisample));
            Some(held(own.normalised, pixel, sample.unwrap_or(0).into()))
        });
        for lane in 0..N {
            let left = halves(&shaded, (0, own.normalised), lane);
            assert_eq!(left.len(), if multisample { 4 } else { 1 });
            for (sample, left) in (0u32..).zip(left) {
                let under = held(own.normalised, batch.pixels[lane], sample);
                let source = written(lane);
                let expected = expected(own, source, under);
                assert_eq!(left, expected, "{own:?}: {source:?} over {under:?}");
            }
        }
    }
}

/// Every factor of either term under every operation, for the colour and the
/// alpha alike, over each range and over texels keeping no alpha.
#[test]
fn each_blend_leaves_what_the_software_device_does() {
    let fixed = [BlendFactor::One, BlendFactor::OneMinusSourceAlpha];
    for factor in BLEND_FACTORS {
        for op in BlendOp::ALL {
            for (source, destination) in [(factor, fixed[0]), (fixed[1], factor)] {
                let blend = Blend {
                    source_color: source,
                    destination_color: destination,
                    color: op,
                    source_alpha: destination,
                    destination_alpha: source,
                    alpha: op,
                };
                blends_as_the_software_device(own(blend, true, 4));
                blends_as_the_software_device(own(blend, false, 3));
                blends_as_the_software_device(own(blend, false, 4));
                blends_as_the_software_device(own(blend, false, 2));
            }
        }
    }
}

/// Targets blended by the stage beside ones it only writes, and a depth tested
/// as it is written: every pixel is read before anything is written, and each
/// target's own colour lands in it.
#[test]
fn blended_targets_are_read_before_any_is_written() {
    let added = own(Blend::OVER, true, 4);
    let up = own(Blend::OVER, false, 3);
    let targets = [
        Some(Pixel::Blended(added)),
        Some(Pixel::Words(4)),
        None,
        Some(Pixel::Blended(up)),
    ];
    let setting = pipeline(targets, true);
    let accesses: Vec<TileAccess> = setting
        .tile_accesses(crate::program::Tests::Late { own: false })
        .collect();
    let by_sample = true;
    assert_eq!(
        accesses,
        [
            TileAccess::Read {
                target: 0,
                by_sample
            },
            TileAccess::Read {
                target: 3,
                by_sample
            },
            TileAccess::Depth { own: false },
            TileAccess::Colour {
                target: 0,
                pixel: Pixel::Blended(added),
                by_sample,
            },
            TileAccess::Colour {
                target: 1,
                pixel: Pixel::Words(4),
                by_sample: false,
            },
            TileAccess::Colour {
                target: 3,
                pixel: Pixel::Blended(up),
                by_sample,
            },
        ]
    );
    let program = compiled(&flat(4), &setting);
    let batch = coloured();
    let normalised = |target| match target {
        0 => true,
        3 => false,
        _ => panic!("target {target} read"),
    };
    let shaded = run(&program, &batch, |target, pixel, sample| {
        let sample = sample.expect("a sample's");
        Some(held(normalised(target), pixel, sample.into()))
    });
    for lane in 0..N {
        for (target, own) in [(0, added), (3, up)] {
            let left = halves(&shaded, (target, own.normalised), lane);
            for (sample, left) in (0u32..).zip(left) {
                let under = held(own.normalised, batch.pixels[lane], sample);
                assert_eq!(left, expected(own, written(lane), under));
            }
        }
        let plain = shaded.colours[1].as_ref().expect("written");
        assert!(!plain.by_sample);
        let singles: Vec<u32> = plain.words.iter().map(|word| word[lane]).collect();
        assert_eq!(singles, written(lane).map(f32::to_bits));
    }
    assert!(shaded.colours[2].is_none());
}

/// The most a stage reads and blends: every sample of every target, by factors
/// each reading what the tile holds.
#[test]
fn every_sample_of_every_target_is_blended_at_once() {
    let blend = Blend {
        source_color: BlendFactor::OneMinusDestinationColor,
        destination_color: BlendFactor::OneMinusSourceColor,
        color: BlendOp::Add,
        source_alpha: BlendFactor::DestinationAlpha,
        destination_alpha: BlendFactor::OneMinusConstantAlpha,
        alpha: BlendOp::ReverseSubtract,
    };
    let own = own(blend, true, 4);
    let setting = pipeline([Some(Pixel::Blended(own)); MAX_TARGETS], true);
    let program = compiled(&flat(MAX_TARGETS), &setting);
    let batch = coloured();
    let tile = |target: u8, (x, y), sample: Option<u8>| {
        let sample = sample.expect("a sample's");
        Some(held(
            own.normalised,
            (x + u32::from(target), y),
            sample.into(),
        ))
    };
    let shaded = run(&program, &batch, tile);
    for lane in 0..N {
        let (x, y) = batch.pixels[lane];
        for target in 0..MAX_TARGETS {
            let across = x + u32::try_from(target).expect("small");
            let left = halves(&shaded, (target, own.normalised), lane);
            assert_eq!(left.len(), usize::from(SAMPLES));
            for (sample, left) in (0u32..).zip(left) {
                let under = held(own.normalised, (across, y), sample);
                assert_eq!(left, expected(own, written(lane), under));
            }
        }
    }
}

/// A colour a stage writes the same everywhere is held to its target's range
/// though no instruction may name a bound twice.
#[test]
fn a_colour_at_a_bound_is_still_held_to_it() {
    let constant = Stage {
        interface: "%colour",
        decorations: "OpDecorate %colour Location 0",
        decls: "%colour = OpVariable %o4 Output
%two = OpConstant %float 2.0
%all = OpConstantComposite %v4 %f0 %f1 %two %f0",
        body: "OpStore %colour %all",
        ..Stage::default()
    };
    let source = [0.0, 1.0, 2.0, 0.0];
    for (normalised, channels) in [(true, 4), (false, 3)] {
        for op in BlendOp::ALL {
            let blend = Blend {
                color: op,
                alpha: op,
                ..Blend::OVER
            };
            let own = own(blend, normalised, channels);
            let setting = pipeline([Some(Pixel::Blended(own)), None, None, None], false);
            let program = compiled(&constant.text(), &setting);
            let batch = quads();
            let shaded = run(&program, &batch, |_, pixel, _| {
                Some(held(normalised, pixel, 0))
            });
            for lane in 0..N {
                let under = held(normalised, batch.pixels[lane], 0);
                let left = halves(&shaded, (0, normalised), lane);
                assert_eq!(left, [expected(own, source, under)], "{own:?}");
            }
        }
    }
}

/// One less an alpha scales every channel alike, so it is made once: the
/// fragment's alone, and what is held of each sample.
#[test]
fn one_less_an_alpha_is_made_once() {
    let made = |factor, multisample| {
        let blend = Blend {
            source_color: factor,
            destination_color: factor,
            source_alpha: factor,
            destination_alpha: factor,
            ..Blend::OVER
        };
        let own = own(blend, true, 4);
        let setting = pipeline([Some(Pixel::Blended(own)), None, None, None], multisample);
        let less = |word: &&u64| {
            matches!(
                Instruction::decode(**word),
                Ok(Instruction::Alu(alu)) if alu.add.op == AddOp::FSub
            )
        };
        compiled(&flat(1), &setting)
            .code
            .iter()
            .filter(less)
            .count()
    };
    for (factor, by_sample) in [
        (BlendFactor::OneMinusSourceAlpha, false),
        (BlendFactor::OneMinusConstantAlpha, false),
        (BlendFactor::OneMinusDestinationAlpha, true),
        (BlendFactor::SourceAlphaSaturate, true),
    ] {
        assert_eq!(made(factor, false), 1, "{factor:?}");
        let samples = if by_sample { SAMPLES as usize } else { 1 };
        assert_eq!(made(factor, true), samples, "{factor:?}");
    }
}

/// A stage giving its channels, in `order`, the rate of its place along a row, along a
/// column, nought and three quarters.
fn sloped(order: [usize; 4]) -> String {
    let [r, g, b, a] = order.map(|at| ["%across", "%down", "%f0", "%shown"][at]);
    Stage {
        interface: "%place %colour",
        decorations: "OpDecorate %place Location 0
OpDecorate %colour Location 0",
        decls: "%place = OpVariable %i2 Input
%colour = OpVariable %o4 Output
%shown = OpConstant %float 0.75",
        body: &alloc::format!(
            "%at = OpLoad %v2 %place
%x = OpCompositeExtract %float %at 0
%y = OpCompositeExtract %float %at 1
%across = OpDPdx %float %x
%down = OpDPdy %float %y
%all = OpCompositeConstruct %v4 {r} {g} {b} {a}
OpStore %colour %all"
        ),
        ..Stage::default()
    }
    .text()
}

/// Of a pixel no fragment of its covers, a read of the tile answers what another context
/// left there, so all that crosses the lanes is done by then, whichever channel takes it.
#[test]
fn what_crosses_the_lanes_is_done_before_a_pixel_is_read() {
    let batch = FragmentBatch {
        varyings: [0.25, 0.5]
            .into_iter()
            .enumerate()
            .map(|(axis, rate)| {
                let along = |lane: usize| {
                    let (x, y) = quads().pixels[lane];
                    f32::from(u8::try_from([x, y][axis]).expect("small")) * rate
                };
                (core::array::from_fn(along), [0; N])
            })
            .collect(),
        ..quads()
    };
    let orders = (0..256usize).map(|at| [at & 3, at >> 2 & 3, at >> 4 & 3, at >> 6]);
    for order in orders.filter(|order| (0..4).all(|at| order.contains(&at))) {
        let text = sloped(order);
        let source = order.map(|at| [0.25, 0.5, 0.0, 0.75][at]);
        for (normalised, channels) in [(false, 3), (false, 4), (true, 4)] {
            let own = own(Blend::OVER, normalised, channels);
            for multisample in [false, true] {
                let setting = pipeline([Some(Pixel::Blended(own)), None, None, None], multisample);
                let program = compiled(&text, &setting);
                let shaded = run(&program, &batch, |_, pixel, sample| {
                    Some(held(normalised, pixel, sample.unwrap_or(0).into()))
                });
                for lane in 0..N {
                    let left = halves(&shaded, (0, normalised), lane);
                    for (sample, left) in (0u32..).zip(left) {
                        let under = held(normalised, batch.pixels[lane], sample);
                        assert_eq!(left, expected(own, source, under), "{order:?} {own:?}");
                    }
                }
            }
        }
    }
}

/// Threads sharing a pixel wait on one another from the first read of it, so
/// what needs no colour held lies before that: a premultiplied blend holds its
/// pixel for its unpacking, products, sums and packing alone.
#[test]
fn a_blend_holds_its_pixels_for_no_more_than_it_must() {
    let own = own(Blend::OVER, true, 4);
    let setting = pipeline([Some(Pixel::Blended(own)), None, None, None], false);
    let program = compiled(&flat(1), &setting);
    let reads = |word: &u64| match Instruction::decode(*word).expect("an instruction") {
        Instruction::Alu(alu) => {
            alu.signals.contains(Signals::LDTLB) || alu.signals.contains(Signals::LDTLBU)
        }
        Instruction::Branch(_) => false,
    };
    let first = program.code.iter().position(reads).expect("a read");
    let held = program.code.len() - first;
    assert!(held <= 9, "{}", listing(&program, program.code.len(), held));
    assert!(!program
        .uniforms
        .iter()
        .any(|uniform| matches!(uniform, Uniform::BlendConstant { .. })));
}
