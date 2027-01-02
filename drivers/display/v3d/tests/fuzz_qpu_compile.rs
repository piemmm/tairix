//! Deterministic fuzz harness for the QPU compiler, the compile sandbox's
//! reader of a client's module.
//!
//! Each round generates a random module of a stage (`tairix_fuzzseed::shader`,
//! the V3D's part of it: barriers only where every invocation reaches them),
//! compiles it, admits it, and runs it on the QPU model over random inputs,
//! whatever a lane given none holds — a dispatch, a square of vertices, or the
//! quads of a triangle over a square of pixels, some of each covered; then
//! mutates its words and does the same with whichever mutants the validator
//! admits. The invariants are:
//!
//! 1. Compiling is total: a module compiles or is refused, a generated one
//!    only for a bound passed.
//! 2. Every program the compiler answers is admitted.
//! 3. A generated module's program runs to its end on the model; a mutant's
//!    ends, or runs away and the context's reset contains it. Either writes
//!    nothing but its buffers — a generated module its output alone, a vertex
//!    stage none — its workgroup memory and its scratch.
//! 4. A generated module of neither floats nor shared writes, whose output
//!    every device computes alike, leaves its output as the software device
//!    does, and gives of each vertex or writes of each pixel what the software
//!    device draws, to the bit.
//! 5. All of that holds whichever of its ways the compiler tries a program
//!    in, and not of the one it answers alone.
//! 6. The first three hold of a fragment stage giving its colour as floats for
//!    whatever pipeline it is part of: its target's pixels of any kind, blended by
//!    the program over what the tile holds or not, of one sample or four.
//!
//! Runs a fixed sweep under plain `cargo test`; keeps drawing from the logged
//! seed until `TAIRIX_FUZZ_BUDGET_SECS` elapses under `cargo xtask fuzz`.

use std::fmt::Write;

use tairix_drv_display_v3d::admit::{admit, Layout, Refusal as AdmitRefusal};
use tairix_drv_display_v3d::compile::{compile, compile_as, lanes, Refusal, WAYS};
use tairix_drv_display_v3d::model::{
    listing, run, run_fragments, run_vertices, Fault, FragmentBatch, Memory, Supply, Tiled,
    VertexBatch, QPUS,
};
use tairix_drv_display_v3d::program::{
    Attribute, Form, FragmentSetting, Gives, OwnBlend, Pixel, Program, Setting, Uniform,
    VertexSetting, DISCARD_BYTES, LANES, SHADED_ROWS, THREAD_SLOTS,
};
use tairix_fuzzseed::shader::{generate, in_floats, mutant, Profile, Stage, OWN_WORDS, SIDE};
use tairix_fuzzseed::Prng;
use tairix_gpu::testing::compute::{Given, Held, SoftwareGpu};
use tairix_gpu::testing::draw::{Pictures, Scene, SceneCount, SceneDraw, ScenePass};
use tairix_gpu::{
    ClearValue, ColourMask, ColourTarget, CullMode, Format, FrontFace, Load, Multisample,
    Rasterization, Rect, Topology, VertexAttribute, VertexBuffer, VertexStep, Viewport,
};
use tairix_spirv::{Admitted, Component, EntryPoint, Module, Varying};

mod common;

use common::blend;

/// Rounds per sweep.
const ROUNDS_PER_SWEEP: u32 = 24;

/// Mutants of each round's module.
const MUTANTS_PER_ROUND: u32 = 12;

/// What the V3D runs of the generator's modules.
const V3D: Profile = Profile {
    subgroups: true,
    nested_barriers: false,
    floats: true,
    shared_writes: true,
    stores: true,
    narrow: true,
};

/// The part of it whose output is one on every device.
const EXACT: Profile = Profile {
    floats: false,
    shared_writes: false,
    ..V3D
};

/// Where each part of the model's memory lies, in bytes: the two buffers,
/// the push constants' copy, the line of zeros, the region workgroup memory is
/// placed in, the discard region, and scratch, last, as much as a program
/// declares.
const OUTPUT_AT: u32 = 0x1000;
const OUTPUT_WORDS: u32 = 4096;
const INPUT_AT: u32 = 0x6000;
const INPUT_WORDS: u32 = 256;
const PUSH_AT: u32 = 0x7000;
const ZEROS_AT: u32 = 0x7100;
const WORKGROUP_AT: u32 = 0x8000;
const REGION_BYTES: u32 = 0x1_0000;
const DISCARD_AT: u32 = 0x1_8000;
const SCRATCH_AT: u32 = 0x2_0000;
const MEMORY_WORDS: usize = (SCRATCH_AT / 4) as usize;

/// The most scratch a slot is given here: far past what a generated module's
/// spills take, so only a mutant's private arrays reach it.
const SCRATCH_BOUND: u32 = 0x1_0000;

/// The most workgroups a round dispatches, one job holding them all.
const MOST_GROUPS: u32 = 3;

/// The slots the workgroup region is cut into, each a workgroup's memory at
/// most: each workgroup of a round's one job takes the slot of its place.
const WORKGROUP_SLOTS: u32 = 16;
const _: () = assert!(MOST_GROUPS <= WORKGROUP_SLOTS);

/// The threads scratch holds one each of: every thread index the model's
/// QPUs run under.
const SCRATCH_SLOTS: u32 = THREAD_SLOTS * QPUS;

/// What every word no input sets holds.
const SENTINEL: u32 = 0xa5a5_a5a5;

/// A thread's instructions before it is held to have run away.
const STEPS: u64 = 1 << 22;

/// The model's memory and the dispatch or draw a round runs its programs over,
/// and what a lane given nothing holds.
struct Inputs {
    memory: Vec<u32>,
    push: [u32; 4],
    groups: u32,
    /// The words of the input buffer a draw's vertex buffers are bound past.
    bound: u32,
    leftover: u32,
}

impl Inputs {
    fn draw(rng: &mut Prng) -> Self {
        let mut memory = vec![SENTINEL; MEMORY_WORDS];
        let input = (INPUT_AT / 4) as usize..((INPUT_AT / 4) + INPUT_WORDS) as usize;
        for word in &mut memory[input] {
            *word = rng.next_u32();
        }
        let push = [
            rng.next_u32(),
            rng.next_u32(),
            rng.next_u32(),
            rng.next_u32(),
        ];
        let at = (PUSH_AT / 4) as usize;
        memory[at..at + push.len()].copy_from_slice(&push);
        memory[(ZEROS_AT / 4) as usize..][..4].fill(0);
        Self {
            memory,
            push,
            groups: 1 + rng.next_u32() % MOST_GROUPS,
            bound: *rng.pick(&[0, 0, 0, 1, 2, 3]),
            leftover: rng.next_u32(),
        }
    }
}

/// The words of `at` on, as many as `words`, in the model's memory.
fn span(at: u32, words: u32) -> std::ops::Range<usize> {
    (at / 4) as usize..(at / 4 + words) as usize
}

/// The attributes a draw's vertices are read from, both the input buffer's
/// bytes: four words of each vertex, and four halves of each instance.
const ATTRIBUTES: [Attribute; 2] = [
    Attribute {
        location: 0,
        format: Format::Rgba32Uint,
        stride: 16,
        instanced: false,
        aligned: true,
        phase: 0,
    },
    Attribute {
        location: 1,
        format: Format::Rgba16Sint,
        stride: 10,
        instanced: true,
        aligned: false,
        phase: 0,
    },
];

/// What a pipeline of each of the generator's stages fixes of it, a fragment
/// stage's target taking the first `taken` words of its colour.
fn setting(admitted: &Admitted, stage: Stage, taken: u8) -> Option<Setting> {
    Some(match stage {
        Stage::Compute(_) => {
            let (at, _) = entry(admitted, tairix_spirv::Stage::Compute)?;
            Setting::Compute(admitted.specialize(&[]).ok()?.workgroup_size(at)?)
        }
        Stage::Vertex => Setting::Vertex(VertexSetting {
            attributes: ATTRIBUTES.to_vec(),
            points: true,
            gives: Gives::Shaded((0..6).map(|word| (u32::from(word) / 4, word % 4)).collect()),
        }),
        Stage::Fragment => Setting::Fragment(FragmentSetting {
            targets: [Some(Pixel::Words(taken)), None, None, None],
            halves: false,
            multisample: false,
            points: false,
            alpha_to_coverage: false,
            tests_write: true,
        }),
    })
}

/// A pipeline a fragment stage giving a colour of floats may be part of: its target's pixels
/// of any kind, blended by the program or not, of one sample or four.
fn any_pipeline(rng: &mut Prng) -> Setting {
    let pixel = match rng.below(3) {
        0 => Pixel::Words(*rng.pick(&[1, 2, 3, 4])),
        1 => Pixel::Halves {
            four: rng.below(2) == 0,
        },
        _ => Pixel::Blended(OwnBlend {
            blend: blend(rng),
            normalised: rng.below(2) == 0,
            channels: *rng.pick(&[3, 4]),
        }),
    };
    Setting::Fragment(FragmentSetting {
        targets: [Some(pixel), None, None, None],
        halves: !matches!(pixel, Pixel::Words(_)),
        multisample: rng.below(2) == 0,
        points: false,
        alpha_to_coverage: rng.below(4) == 0,
        tests_write: rng.below(2) == 0,
    })
}

/// What a tile holds of a pixel's sample: each channel a part of one, and past it both ways.
fn held((x, y): (u32, u32), sample: Option<u8>) -> [f32; 4] {
    let at = x * 5 + y * 3 + u32::from(sample.unwrap_or(0));
    std::array::from_fn(|channel| {
        let step = u8::try_from((at + 7 * u32::try_from(channel).expect("small")) % 13);
        f32::from(step.expect("small")) / 4.0 - 1.0
    })
}

/// `admitted`'s entry point of `stage` and its place, if it has one.
fn entry(admitted: &Admitted, stage: tairix_spirv::Stage) -> Option<(usize, &EntryPoint)> {
    admitted
        .entry_points()
        .iter()
        .enumerate()
        .find(|(_, point)| point.stage() == stage)
}

/// Whether a pipeline fixing `setting` takes `point`: a draw's stages are fed
/// what they read, and give what is taken, of the types they are of.
fn agrees(point: &EntryPoint, setting: &Setting) -> bool {
    let of = |varying: &Varying, taken: &[(u32, Component)]| {
        varying.width <= 32
            && varying.index == 0
            && taken.contains(&(varying.location, varying.scalar))
    };
    let (read, given): (&[_], &[_]) = match setting {
        Setting::Compute(_) => return true,
        Setting::Vertex(_) => (
            &[(0, Component::Uint), (1, Component::Sint)],
            &[(0, Component::Uint), (1, Component::Uint)],
        ),
        Setting::Fragment(_) => (
            &[(0, Component::Uint), (1, Component::Float)],
            &[(0, Component::Uint), (0, Component::Float)],
        ),
    };
    point.inputs().iter().all(|varying| of(varying, read))
        && point.outputs().iter().all(|varying| of(varying, given))
}

/// `admitted`'s entry point of `setting`'s stage lowered and compiled, in the
/// `way`th of the compiler's ways where one is given, or `None` where it has none
/// a pipeline fixing it takes, or that way has not the registers for it.
fn compiled(
    admitted: &Admitted,
    setting: &Setting,
    way: Option<usize>,
) -> Option<Result<Program, Refusal>> {
    let (_, point) = entry(admitted, setting.stage())?;
    if !agrees(point, setting) {
        return None;
    }
    let specialized = admitted.specialize(&[]).ok()?;
    let size = match setting {
        Setting::Compute(size) => *size,
        _ => [1; 3],
    };
    let shader = tairix_shaderir::lower(admitted, point, &specialized, size, lanes(setting));
    let shader = match shader {
        Ok(shader) => shader,
        Err(fault) => return Some(Err(fault.into())),
    };
    match way {
        Some(way) => compile_as(way, shader, point, setting).transpose(),
        None => Some(compile(shader, point, setting)),
    }
}

/// Whether a write to `byte` is one `program` may make: a generated module
/// writes its output alone of the buffers — a vertex stage neither — a mutant
/// either.
fn writable(program: &Program, byte: u32, generated: bool) -> bool {
    let workgroup_bytes = program.compute().map_or(0, |form| form.workgroup_bytes);
    let within = |at: u32, bytes: u32| (at..at + bytes).contains(&byte);
    let stores = !generated || !matches!(program.form, Form::Vertex(_));
    (stores && within(OUTPUT_AT, OUTPUT_WORDS * 4))
        || (!generated && within(INPUT_AT, INPUT_WORDS * 4))
        || within(WORKGROUP_AT, WORKGROUP_SLOTS * workgroup_bytes)
        || within(SCRATCH_AT, SCRATCH_SLOTS * program.scratch_bytes)
        || within(DISCARD_AT, DISCARD_BYTES)
}

/// What a run left: the output buffer's words, and of each vertex or covered
/// pixel of a draw's square, row by row, the words it gave.
struct Left {
    output: Vec<u32>,
    drawn: Vec<Option<[u32; OWN_WORDS as usize]>>,
}

/// The words each of a draw's square of vertices or pixels gave, `of` it.
type Drawn = Vec<Option<[u32; OWN_WORDS as usize]>>;

/// The pixels covered are those whose column and row together are at most
/// this: a triangle across the square, so some quads are covered in part.
const HYPOTENUSE: u32 = SIDE + SIDE / 2 - 2;

fn is_covered((x, y): (u32, u32)) -> bool {
    x + y <= HYPOTENUSE
}

/// The pixels along each side of the blocks the software device shades a
/// triangle's quads by.
const BLOCK: u32 = 8;

/// The quads of the square it covers any of, by the pixel at each one's corner,
/// in the order the software device shades them: so four in a row are a
/// subgroup of its as they are a batch.
fn covered_quads() -> Vec<(u32, u32)> {
    let corners = |from: u32, side: u32, step: usize| {
        let along = move || (from..from + side).step_by(step);
        along().flat_map(move |y| along().map(move |x| (x, y)))
    };
    corners(0, SIDE, BLOCK as usize)
        .flat_map(|(x, y)| corners(0, BLOCK, 2).map(move |(across, down)| (x + across, y + down)))
        .filter(|&corner| is_covered(corner))
        .collect()
}

/// The unsigned integer every fragment is given flat, and what the float it
/// is given beside it is.
const TINT: u32 = 0x00c0_ffee;
const RISE: f32 = 0.75;

/// `program` run as `setting`'s stage over the model's `memory`: what each
/// vertex or covered pixel gave of a draw's.
fn ran(
    program: &Program,
    setting: &Setting,
    memory: &mut Memory,
    supply: &Supply,
) -> Result<Drawn, Fault> {
    let lanes = LANES as usize;
    let mut drawn = Vec::new();
    match (setting, &program.form) {
        (Setting::Vertex(setting), Form::Vertex(form)) => {
            for instance in 0..SIDE {
                let batch = VertexBatch {
                    vertices: (0..SIDE).collect(),
                    instance,
                    form: *form,
                    rows: form.sectors(setting.rows()) * 8,
                };
                let rows = run_vertices(program, memory, supply, &batch)?;
                let given = &rows[..setting.rows() as usize];
                assert!(given.iter().all(Option::is_some), "a row left unwritten");
                // Its place, then a point's size, then what it gives.
                let first = SHADED_ROWS as usize + 1;
                for lane in 0..lanes {
                    let word = |k: usize| given[first + k].map_or(0, |row| row[lane]);
                    drawn.push(Some(std::array::from_fn(word)));
                }
            }
        }
        (Setting::Fragment(setting), Form::Fragment(form)) => {
            let samples = |(x, y): (u32, u32)| match setting.multisample {
                _ if !is_covered((x, y)) => 0,
                true => u8::try_from(1 + (x * 7 + y * 3) % 15).expect("four samples"),
                false => 1,
            };
            let memory = &mut Tiled {
                memory,
                held: |_, pixel, sample| Some(held(pixel, sample)),
            };
            drawn.resize((SIDE * SIDE) as usize, None);
            for batch in covered_quads().chunks(lanes / 4) {
                // A batch of fewer quads has none past them.
                let pixels: [(u32, u32); LANES as usize] = std::array::from_fn(|lane| {
                    let (x, y) = batch.get(lane / 4).copied().unwrap_or((SIDE, SIDE));
                    let lane = u32::try_from(lane).expect("small");
                    (x + lane % 2, y + lane / 2 % 2)
                });
                let shaded = run_fragments(
                    program,
                    memory,
                    supply,
                    &FragmentBatch {
                        pixels,
                        coverage: pixels.map(samples),
                        centre_w: [1.0; LANES as usize],
                        centroid_w: [1.0; LANES as usize],
                        depth: [0.25; LANES as usize],
                        back: [false; LANES as usize],
                        varyings: form
                            .varyings
                            .iter()
                            .map(|varying| match varying.location {
                                0 => ([0.0; LANES as usize], [TINT; LANES as usize]),
                                _ => ([0.0; LANES as usize], [RISE.to_bits(); LANES as usize]),
                            })
                            .collect(),
                    },
                )?;
                let written = shaded.colours[0].as_ref().expect("its target written");
                for (lane, (x, y)) in pixels.into_iter().enumerate() {
                    if shaded.coverage[lane] != 0 {
                        let mut words = [0; OWN_WORDS as usize];
                        for (word, row) in words.iter_mut().zip(&written.words) {
                            *word = row[lane];
                        }
                        drawn[(y * SIDE + x) as usize] = Some(words);
                    }
                }
            }
        }
        _ => run(program, memory, supply)?,
    }
    Ok(drawn)
}

/// `program` admitted for `setting` and run over `inputs`, held to the third
/// invariant; `generated` for a module the generator wrote. What it left,
/// where admitted.
fn check(program: &Program, setting: &Setting, inputs: &Inputs, generated: bool) -> Option<Left> {
    let bindings = program.bindings.clone();
    let layout = Layout {
        bindings: &bindings,
        stores: &[],
        max_workgroup_bytes: REGION_BYTES / WORKGROUP_SLOTS,
        max_scratch_bytes: SCRATCH_BOUND,
        push_bytes: 16,
    };
    if let Err(refusal) = admit(program, setting, &layout) {
        // A mutant may ask for more memory than the regions hold, or read
        // push constants past the layout's.
        let overreach = match refusal {
            AdmitRefusal::Layout => true,
            AdmitRefusal::Entry(at) => matches!(
                program.uniforms.get(at),
                Some(&Uniform::Push(byte)) if byte + 4 > layout.push_bytes
            ),
            _ => false,
        };
        assert!(
            !generated && overreach,
            "compiled, then refused admission: {refusal:?}\n{}",
            listing(program, refusal.at().unwrap_or(0), 40)
        );
        return None;
    }
    let descriptors = program
        .bindings
        .iter()
        .map(|binding| {
            let place = match (binding.set, binding.number) {
                (0, 0) => (OUTPUT_AT, OUTPUT_WORDS * 4),
                (0, 1) => (INPUT_AT, INPUT_WORDS * 4),
                _ => (0, 0),
            };
            vec![place; binding.count as usize]
        })
        .collect();
    let first = INPUT_AT + 4 * inputs.bound;
    let attributes = ATTRIBUTES
        .iter()
        .map(|attribute| {
            let last = attribute.last(u64::from(INPUT_WORDS - inputs.bound) * 4);
            (first, last.expect("an element"))
        })
        .collect();
    let supply = Supply {
        push: inputs.push.to_vec(),
        push_address: PUSH_AT,
        descriptors,
        workgroups: [inputs.groups, 1, 1],
        workgroup_memory: WORKGROUP_AT,
        scratch: SCRATCH_AT,
        discard: DISCARD_AT,
        attributes,
        zeros: ZEROS_AT,
        on_blocks: ATTRIBUTES.iter().all(|a| a.on_blocks_at(first)),
        steps: STEPS,
        leftover: inputs.leftover,
        ..Supply::default()
    };
    let mut memory = Memory {
        words: inputs.memory.clone(),
    };
    let scratch =
        usize::try_from(SCRATCH_SLOTS * program.scratch_bytes / 4).expect("admitted scratch");
    memory.words.resize(MEMORY_WORDS + scratch, SENTINEL);
    let drawn = match ran(program, setting, &mut memory, &supply) {
        Ok(drawn) => drawn,
        Err(Fault::Runaway) if !generated => Vec::new(),
        Err(fault) => {
            let whole = (program.code.len() - 1, usize::MAX);
            let (at, before) = fault.at().map_or(whole, |at| (at, 40));
            panic!(
                "admitted, then {fault:?} on the model:\n{}",
                listing(program, at, before)
            )
        }
    };
    for (at, (&now, &before)) in memory.words.iter().zip(&inputs.memory).enumerate() {
        let byte = u32::try_from(at * 4).expect("a small address");
        assert!(
            now == before || writable(program, byte, generated),
            "byte {byte:#x}, outside what it may write, was written (generated: {generated})"
        );
    }
    Some(Left {
        output: memory.words[span(OUTPUT_AT, OUTPUT_WORDS)].to_vec(),
        drawn,
    })
}

fn refused(error: tairix_gpu::Error) -> ! {
    panic!("the software device refused: {error:?}")
}

/// What the software device leaves running `admitted`'s stage over `inputs`.
fn on_software(gpu: &SoftwareGpu, admitted: Admitted, stage: Stage, inputs: &Inputs) -> Left {
    let output = &inputs.memory[span(OUTPUT_AT, OUTPUT_WORDS)];
    let input = &inputs.memory[span(INPUT_AT, INPUT_WORDS)];
    if matches!(stage, Stage::Compute(_)) {
        let mut buffers = gpu
            .run(
                admitted,
                &inputs.push,
                &[output, input],
                [inputs.groups, 1, 1],
            )
            .unwrap_or_else(|error| refused(error));
        return Left {
            output: buffers.swap_remove(0),
            drawn: Vec::new(),
        };
    }
    let given = [
        vec![Given::Buffer(output.to_vec())],
        vec![Given::Buffer(input.to_vec())],
    ];
    let bound = &input[inputs.bound as usize..];
    let mut pictures =
        draw(gpu, admitted, stage, &given, &inputs.push, bound).unwrap_or_else(|e| refused(e));
    let Held::Words(output) = pictures.held[0].swap_remove(0).swap_remove(0) else {
        panic!("a buffer's words");
    };
    let texels: Vec<Vec<u32>> = pictures
        .colour
        .iter()
        .map(|texels| {
            let (words, _) = texels.as_chunks::<4>();
            words.iter().map(|word| u32::from_le_bytes(*word)).collect()
        })
        .collect();
    let drawn = (0..(SIDE * SIDE) as usize)
        .map(|at| {
            let word = |k: usize| texels.get(k / 4).map_or(0, |texels| texels[4 * at + k % 4]);
            Some(std::array::from_fn(word))
        })
        .collect();
    Left { output, drawn }
}

/// `admitted`'s stage of a draw on the software device beside a plain one of
/// the other: vertices as points, each its own pixel, or fragments of the
/// triangle across the square.
fn draw(
    gpu: &SoftwareGpu,
    admitted: Admitted,
    stage: Stage,
    given: &[Vec<Given>],
    push: &[u32],
    input: &[u32],
) -> Result<Pictures, tairix_gpu::Error> {
    let bytes: Vec<u8> = input.iter().flat_map(|word| word.to_le_bytes()).collect();
    let attributes = ATTRIBUTES.map(|attribute| {
        [VertexAttribute {
            location: attribute.location,
            format: attribute.format,
            offset: 0,
        }]
    });
    let form = |k: usize, step| VertexBuffer {
        stride: ATTRIBUTES[k].stride,
        step,
        attributes: &attributes[k],
    };
    let buffers = [
        (form(0, VertexStep::Vertex), &bytes[..]),
        (form(1, VertexStep::Instance), &bytes[..]),
    ];
    let vertices = stage == Stage::Vertex;
    let plain = |text: &str| tairix_spirv::assemble::admit(text).expect("a plain stage");
    let (vertex, fragment) = if vertices {
        let (_, point) = entry(&admitted, tairix_spirv::Stage::Vertex).expect("a vertex stage");
        let passed = passed(point);
        (admitted, plain(&passed))
    } else {
        (plain(ACROSS), admitted)
    };
    let target = ColourTarget {
        format: Format::Rgba32Uint,
        blend: None,
        write_mask: ColourMask::ALL,
    };
    let count = if vertices { 2 } else { 1 };
    let whole = Rect {
        x: 0,
        y: 0,
        width: SIDE,
        height: SIDE,
    };
    let side = 16.0;
    gpu.draw(Scene {
        extent: [SIDE; 2],
        samples: 1,
        colour: &vec![(Format::Rgba32Uint, false); count],
        depth_stencil: None,
        passes: vec![ScenePass {
            loads: &vec![Load::Clear(ClearValue::Uint([0; 4])); count],
            depth_load: Load::Keep,
            stencil_load: Load::Keep,
            area: whole,
            resolves: true,
            draws: vec![SceneDraw {
                vertex,
                fragment: Some(fragment),
                push,
                given,
                shares: &[],
                buffers: if vertices { &buffers } else { &[] },
                bound: 0,
                indices: None,
                count: SceneCount::Direct {
                    positions: 0..if vertices { SIDE } else { 3 },
                    base_vertex: 0,
                    instances: 0..if vertices { SIDE } else { 1 },
                },
                topology: if vertices {
                    Topology::Points
                } else {
                    Topology::Triangles
                },
                restart: false,
                rasterization: Rasterization {
                    cull: CullMode::None,
                    front_face: FrontFace::CounterClockwise,
                    depth_bias: None,
                    depth_clamp: false,
                    line_width: 1.0,
                },
                depth_stencil: None,
                multisample: Multisample {
                    samples: 1,
                    mask: 1,
                    alpha_to_coverage: false,
                },
                targets: &vec![target; count],
                viewport: Viewport {
                    x: 0.0,
                    y: 0.0,
                    width: side,
                    height: side,
                    min_depth: 0.0,
                    max_depth: 1.0,
                },
                scissor: whole,
                stencil_reference: 0,
                blend_constant: [0.0; 4],
            }],
            copied: &[],
        }],
    })
}

/// A fragment stage writing what a generated vertex stage gives to a target
/// of each location.
const PASSED: &str = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main" %in0 %in1 %out0 %out1
OpExecutionMode %main OriginUpperLeft
OpDecorate %in0 Location 0
OpDecorate %in0 Flat
OpDecorate %in1 Location 1
OpDecorate %in1 Flat
OpDecorate %out0 Location 0
OpDecorate %out1 Location 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v2uint = OpTypeVector %uint 2
%v4uint = OpTypeVector %uint 4
%i2 = OpTypePointer Input %v2uint
%i4 = OpTypePointer Input %v4uint
%o4 = OpTypePointer Output %v4uint
%in0 = OpVariable %i4 Input
%in1 = OpVariable %i2 Input
%out0 = OpVariable %o4 Output
%out1 = OpVariable %o4 Output
%main = OpFunction %void None %fn
%entry = OpLabel
%four = OpLoad %v4uint %in0
OpStore %out0 %four
%two = OpLoad %v2uint %in1
%wide = OpVectorShuffle %v4uint %two %two 0 1 0 1
OpStore %out1 %wide
OpReturn
OpFunctionEnd
"#;

/// [`PASSED`], reading what `point` gives in 16 bits as that.
fn passed(point: &EntryPoint) -> String {
    if point.outputs().iter().all(|varying| varying.width == 32) {
        return PASSED.into();
    }
    [
        (
            "OpCapability Shader\n",
            "OpCapability Shader\nOpCapability StorageInputOutput16\n",
        ),
        (
            "%i2 = OpTypePointer Input %v2uint\n",
            "%ushort = OpTypeInt 16 0\n%v2ushort = OpTypeVector %ushort 2\n%i2 = OpTypePointer Input %v2ushort\n",
        ),
        (
            "%two = OpLoad %v2uint %in1\n",
            "%shorts = OpLoad %v2ushort %in1\n%two = OpUConvert %v2uint %shorts\n",
        ),
    ]
    .iter()
    .fold(PASSED.into(), |text: String, (from, to)| {
        text.replacen(from, to, 1)
    })
}

/// A vertex stage whose triangle runs from the square's corner as far along
/// each side as [`is_covered`]'s pixels do, between two pixels' centres, and
/// gives a generated fragment stage what it reads.
const ACROSS: &str = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Vertex %main "main" %index %position %flat %slope
OpDecorate %index BuiltIn VertexIndex
OpDecorate %position BuiltIn Position
OpDecorate %flat Location 0
OpDecorate %flat Flat
OpDecorate %slope Location 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%int = OpTypeInt 32 1
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%v4 = OpTypeVector %float 4
%pii = OpTypePointer Input %int
%po4 = OpTypePointer Output %v4
%pou = OpTypePointer Output %uint
%pof = OpTypePointer Output %float
%index = OpVariable %pii Input
%position = OpVariable %po4 Output
%flat = OpVariable %pou Output
%slope = OpVariable %pof Output
%i1 = OpConstant %int 1
%i2 = OpConstant %int 2
%low = OpConstant %float -1.0
%high = OpConstant %float 1.9375
%zero = OpConstant %float 0.0
%one = OpConstant %float 1.0
%rise = OpConstant %float 0.75
%tint = OpConstant %uint 12648430
%main = OpFunction %void None %fn
%entry = OpLabel
%i = OpLoad %int %index
%second = OpIEqual %bool %i %i1
%third = OpIEqual %bool %i %i2
%x = OpSelect %float %second %high %low
%y = OpSelect %float %third %high %low
%at = OpCompositeConstruct %v4 %x %y %zero %one
OpStore %position %at
OpStore %flat %tint
OpStore %slope %rise
OpReturn
OpFunctionEnd
"#;

/// What the model left held to what the software device does: the output
/// buffer, and the first `words` of each vertex's and of each pixel's a fragment
/// was kept of, one discarded or uncovered leaving its target as it was cleared.
fn same(model: &Left, software: &Left, words: usize, inputs: &Inputs, text: &str) {
    let unlike = |a: &[u32], b: &[u32]| a.iter().zip(b).position(|(a, b)| a != b);
    if let Some(at) = unlike(&model.output, &software.output) {
        panic!(
            "word {at} of the output is {:#x} on the model, {:#x} on the software device, over {} workgroups:\n{text}",
            model.output[at], software.output[at], inputs.groups
        );
    }
    for (at, (model, software)) in model.drawn.iter().zip(&software.drawn).enumerate() {
        let (model, software) = (model.unwrap_or_default(), software.unwrap_or_default());
        if let Some(word) = unlike(&model[..words], &software[..words]) {
            panic!(
                "word {word} at ({}, {}) is {:#x} on the model, {:#x} on the software device:\n{text}",
                at % SIDE as usize,
                at / SIDE as usize,
                model[word],
                software[word]
            );
        }
    }
}

fn run_round(rng: &mut Prng, gpu: &SoftwareGpu, stage: Stage) {
    let exact = rng.below(2) == 0;
    let text = generate(rng, stage, if exact { EXACT } else { V3D });
    let admitted = tairix_spirv::assemble::admit(&text)
        .unwrap_or_else(|refusal| panic!("{refusal:?} refused the generated module\n{text}"));
    let inputs = Inputs::draw(rng);
    let module = admitted.module().bytes().to_vec();
    let taken = rng.pick(&[1, 2, 3, 4]).to_owned();
    let fixed = setting(&admitted, stage, taken).expect("its own stage");
    let another = rng.below(WAYS);
    let mut left = Vec::new();
    for way in [None, Some(another)] {
        match compiled(&admitted, &fixed, way) {
            Some(Ok(program)) => left.push(check(&program, &fixed, &inputs, true)),
            Some(Err(Refusal::Budget)) => {}
            Some(Err(refusal)) => panic!("{refusal:?} compiling, {way:?}\n{text}"),
            None => assert!(way.is_some(), "no entry point of {stage:?} in\n{text}"),
        }
    }
    if let Some(text) = in_floats(&text).filter(|_| stage == Stage::Fragment) {
        let admitted = tairix_spirv::assemble::admit(&text)
            .unwrap_or_else(|refusal| panic!("{refusal:?} refused the module in floats\n{text}"));
        let any = any_pipeline(rng);
        match compiled(&admitted, &any, None).expect("its own stage") {
            Ok(program) => drop(check(&program, &any, &inputs, true)),
            Err(Refusal::Budget) => {}
            Err(refusal) => panic!("{refusal:?} compiling for {any:?}\n{text}"),
        }
    }
    if exact && !left.is_empty() {
        let software = on_software(gpu, admitted, stage, &inputs);
        for left in left {
            let left = left.unwrap_or_else(|| panic!("not admitted:\n{text}"));
            let words = if stage == Stage::Vertex {
                OWN_WORDS as usize
            } else {
                usize::from(taken)
            };
            same(&left, &software, words, &inputs, &text);
        }
    }
    for _ in 0..MUTANTS_PER_ROUND {
        let bytes = mutant(rng, &module);
        let Ok(module) = Module::decode(&bytes) else {
            continue;
        };
        let Ok(admitted) = Admitted::new(module) else {
            continue;
        };
        let Some(fixed) = setting(&admitted, stage, taken) else {
            continue;
        };
        match compiled(&admitted, &fixed, None) {
            Some(Ok(program)) => {
                check(&program, &fixed, &inputs, false);
            }
            Some(Err(Refusal::Malformed)) => {
                panic!("an admitted mutant broke a guarantee of the front end's")
            }
            Some(Err(_)) | None => {}
        }
    }
}

/// A module of 16 invocations whose each lane computes `values` words, all
/// live at the first of its stores to the output.
fn spilling(values: u32) -> String {
    let mut text = String::from(
        r#"OpCapability Shader
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %out %in
OpExecutionMode %main LocalSize 16 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %rta ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %out DescriptorSet 0
OpDecorate %out Binding 0
OpDecorate %in DescriptorSet 0
OpDecorate %in Binding 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%vec = OpTypeVector %uint 3
%pvec = OpTypePointer Input %vec
%gid = OpVariable %pvec Input
%rta = OpTypeRuntimeArray %uint
%block = OpTypeStruct %rta
%pblock = OpTypePointer StorageBuffer %block
%out = OpVariable %pblock StorageBuffer
%in = OpVariable %pblock StorageBuffer
%puint = OpTypePointer StorageBuffer %uint
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
"#,
    );
    writeln!(text, "%count = OpConstant %uint {values}").expect("written");
    for k in 0..values {
        writeln!(text, "%c{k} = OpConstant %uint {}", 1000 + 3 * k).expect("written");
    }
    text.push_str(
        "%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %vec %gid
%x = OpCompositeExtract %uint %id 0
%a0 = OpIMul %uint %x %count
",
    );
    for k in 0..values {
        writeln!(text, "%v{k} = OpIAdd %uint %x %c{k}").expect("written");
    }
    for k in 0..values {
        if k > 0 {
            writeln!(text, "%a{k} = OpIAdd %uint %a{} %one", k - 1).expect("written");
        }
        writeln!(
            text,
            "%p{k} = OpAccessChain %puint %out %zero %a{k}\nOpStore %p{k} %v{k}"
        )
        .expect("written");
    }
    text.push_str("OpReturn\nOpFunctionEnd\n");
    text
}

#[test]
fn a_program_given_the_scratch_it_declares_runs_its_spills_contained() {
    // Its spills take a slot more scratch than the workgroup region gives it:
    // provisioned as it declares, it is admitted and runs contained.
    let admitted = tairix_spirv::assemble::admit(&spilling(128)).expect("admitted");
    let fixed = setting(&admitted, Stage::Compute(16), 4).expect("a compute stage");
    let program = compiled(&admitted, &fixed, None)
        .expect("a compute entry point")
        .expect("compiled");
    assert!(
        program.scratch_bytes > REGION_BYTES / WORKGROUP_SLOTS,
        "{} bytes of scratch a slot",
        program.scratch_bytes
    );
    let inputs = Inputs::draw(&mut Prng::new(1));
    assert!(
        check(&program, &fixed, &inputs, true).is_some(),
        "not admitted"
    );
}

/// Sweeps of rounds of the stages `stage` draws, from the seed `name` logs,
/// for as long as the budget lasts.
fn sweeps(name: &str, stage: impl Fn(&mut Prng) -> Stage) {
    let mut rng = Prng::new(tairix_fuzzseed::start(name, tairix_fuzzseed::FUZZ_SEED_ENV));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    loop {
        for _ in 0..ROUNDS_PER_SWEEP {
            let stage = stage(&mut rng);
            run_round(&mut rng, &gpu, stage);
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
}

#[test]
fn compiling_is_total_and_what_it_compiles_is_admitted_and_runs_contained() {
    sweeps(
        "compiling_is_total_and_what_it_compiles_is_admitted_and_runs_contained",
        |rng| Stage::Compute(*rng.pick(&[1u32, 7, 16, 32, 64, 100])),
    );
}

#[test]
fn a_vertex_stage_compiled_gives_what_the_software_device_draws() {
    sweeps(
        "a_vertex_stage_compiled_gives_what_the_software_device_draws",
        |_| Stage::Vertex,
    );
}

#[test]
fn a_fragment_stage_compiled_writes_what_the_software_device_draws() {
    sweeps(
        "a_fragment_stage_compiled_writes_what_the_software_device_draws",
        |_| Stage::Fragment,
    );
}
