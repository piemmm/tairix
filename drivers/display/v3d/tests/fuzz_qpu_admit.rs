//! Deterministic fuzz harness for the driver's admission of compiled
//! programs, the trust boundary past the compile sandbox.
//!
//! Each round takes a compiled program — one of the pinned set's, one that looks
//! textures up, or one of a generated module of any stage
//! (`tairix_fuzzseed::shader`) — and changes it as a subverted compiler might:
//! words flipped, replaced, swapped or dropped, uniform entries changed, a
//! lookup left a configuration word short, its thread count and segmenting
//! flipped, what it says it runs as changed, and what a register holds taken
//! from another lane, by its quad, a rotation, a spread or an election, stored
//! for one or branched on.
//! The invariants are:
//!
//! 1. Admission is total: nothing panics, every program admitted or refused.
//! 2. What admission accepts the QPU model runs without reading a register,
//!    accumulator or flag no path wrote, a register past the thread's part
//!    of the file, a uniform past the stream, the TMU's queues past their
//!    depth or empty, or leaving the program; and a draw's without reading a
//!    row of the VPM it was not given or leaving one of its own unwritten,
//!    loading a varying out of turn, covering a sample that is not its lane's,
//!    or reading or writing the tile buffer but as its pipeline states: what
//!    admission exists to rule out. A memory fault, a lookup of a texel its
//!    texture does not hold or a runaway it does not rule out — the context's
//!    own MMU and the reset contain those.
//! 3. It shows nothing of what a lane given nothing holds, which may be another
//!    context's: a lane never started, one of a quad no fragment covers any of,
//!    and, where it reads the tile back, a pixel none of its covers. What it
//!    writes to memory, gives of the vertices it was given and writes of the
//!    pixels it covers is the same whatever lies there.
//!
//! Random words alone are held to the first.
//!
//! The compile sandbox's reply is mutated the same way as bytes — bits
//! flipped, bytes set, inserted and dropped, words set to bounds, the reply
//! cut short or spliced from another's — and decoded as the driver decodes
//! it: totally, every program it believes admitted for the module's layout
//! and its pipeline's setting, held to the model as above, and its worker
//! retired exactly when what it answered cannot be believed.
//!
//! Runs a fixed sweep under plain `cargo test`; keeps drawing from the logged
//! seed until `TAIRIX_FUZZ_BUDGET_SECS` elapses under `cargo xtask fuzz`.

use std::cell::RefCell;
use std::rc::Rc;

use tairix_drv_display_v3d::admit::{self, admit, Layout};
use tairix_drv_display_v3d::compile::{compile, lanes, Refusal};
use tairix_drv_display_v3d::image::ViewWords;
use tairix_drv_display_v3d::layout::{ImageLayout, Shape};
use tairix_drv_display_v3d::model::{
    listing, run, run_fragments, run_vertices, Fault, FragmentBatch, Memory, Shaded, Supply, Tiled,
    VertexBatch,
};
use tairix_drv_display_v3d::program::{
    Attribute, Axis, Binding, Form, FragmentSetting, Gives, OwnBlend, Pixel, Program, Record,
    RecordKind, Setting, Tests, Threads, TileAccess, Uniform, VertexSetting, ViewField,
    ViewportTerm, LANES, RECORD_BYTES,
};
use tairix_drv_display_v3d::qpu::{
    AddOp, Alu, Branch, BranchCond, Cond, CondField, Dest, Flags, Input, Instruction, Magic,
    MsfIgnore, MulOp, Mux, Push, ReadB, Reg, Rotation, Signals, Slot, SmallImm, Target,
    UniformTarget,
};
use tairix_drv_display_v3d::service::{self, CompileService, Request};
use tairix_drv_display_v3d::texture::{texel_bytes, SamplerState, TextureState};
use tairix_fuzzseed::shader::{generate, Profile, Stage};
use tairix_fuzzseed::Prng;
use tairix_gpu::{
    CompareOp, Extent3d, Format, ImageDesc, ImageDimension, ImageRange, ImageUsage, ImageViewDesc,
    SamplerDesc, ViewDimension,
};
use tairix_log::DiscardSink;
use tairix_sandbox::loopback::LoopbackLauncher;
use tairix_sandbox::{ParserSandbox, Service, Unbelieved};
use tairix_spirv::{Admitted, BindingKind, Module};

mod common;

/// Rounds run once by a plain `cargo test` (no budget set).
const SMOKE_ROUNDS: u64 = 600;

/// The instructions a mutant's thread runs before it is held to have run
/// away: enough for every pinned pass, few enough to keep rounds short.
const STEPS: u64 = 200_000;

/// The generated modules of each stage mutated beside the pinned set.
const GENERATED: usize = 8;

/// The workgroups of those of a compute stage: some leaving lanes of a batch
/// unstarted, by themselves or sharing one, and some none.
const SIZES: [u32; 4] = [5, 16, 24, 1];

/// How far from its end a program is made to spy on what it holds: about as
/// far as one reading the tile does so.
const LATE: usize = 48;

/// What the V3D runs of the generator's modules.
const V3D: Profile = Profile {
    nested_barriers: false,
    ..Profile::ALL
};

/// A fragment stage looking a colour and a depth up in every way one may: at the level its
/// quad gives, as singles and as halves, a level biased and one given, a texel where it lies,
/// the level itself and a comparison; each way's answer changed by how steep it is, and the
/// whole written to a picture as well.
const LOOKING: &str = r#"OpCapability Shader
OpCapability ImageQuery
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main" %at %colour %seen %cast %kept
OpExecutionMode %main OriginUpperLeft
OpDecorate %at Location 0
OpDecorate %colour Location 0
OpDecorate %seen DescriptorSet 0
OpDecorate %seen Binding 0
OpDecorate %cast DescriptorSet 0
OpDecorate %cast Binding 1
OpDecorate %kept DescriptorSet 0
OpDecorate %kept Binding 2
OpDecorate %b RelaxedPrecision
%void = OpTypeVoid
%fn = OpTypeFunction %void
%float = OpTypeFloat 32
%int = OpTypeInt 32 1
%v2 = OpTypeVector %float 2
%v4 = OpTypeVector %float 4
%i2 = OpTypeVector %int 2
%in2 = OpTypePointer Input %v2
%out4 = OpTypePointer Output %v4
%at = OpVariable %in2 Input
%colour = OpVariable %out4 Output
%flat = OpTypeImage %float 2D 0 0 0 1 Unknown
%looks = OpTypeSampledImage %flat
%to_looks = OpTypePointer UniformConstant %looks
%seen = OpVariable %to_looks UniformConstant
%depths = OpTypeImage %float 2D 1 0 0 1 Unknown
%compares = OpTypeSampledImage %depths
%to_compares = OpTypePointer UniformConstant %compares
%cast = OpVariable %to_compares UniformConstant
%held = OpTypeImage %float 2D 0 0 0 2 Rgba8
%to_held = OpTypePointer UniformConstant %held
%kept = OpVariable %to_held UniformConstant
%one = OpConstant %float 1.0
%nought = OpConstant %float 0.0
%eight = OpConstant %float 8.0
%first = OpConstant %int 0
%main = OpFunction %void None %fn
%entry = OpLabel
%p = OpLoad %v2 %at
%t = OpLoad %looks %seen
%d = OpLoad %compares %cast
%a = OpImageSampleImplicitLod %v4 %t %p
%da = OpDPdx %v4 %a
%b = OpImageSampleImplicitLod %v4 %t %p Bias %one
%db = OpDPdy %v4 %b
%q = OpVectorShuffle %v2 %a %b 0 5
%c = OpImageSampleExplicitLod %v4 %t %q Lod %one
%dc = OpDPdx %v4 %c
%scaled = OpVectorTimesScalar %v2 %p %eight
%texel = OpConvertFToS %i2 %scaled
%image = OpImage %flat %t
%e = OpImageFetch %v4 %image %texel Lod %first
%de = OpDPdy %v4 %e
%lod = OpImageQueryLod %v2 %t %p
%dlod = OpDPdx %v2 %lod
%level = OpCompositeExtract %float %dlod 0
%ref = OpCompositeExtract %float %c 2
%passes = OpImageSampleDrefExplicitLod %float %d %q %ref Lod %nought
%dpasses = OpDPdx %float %passes
%share = OpFAdd %float %dpasses %level
%ab = OpFAdd %v4 %da %db
%ce = OpFAdd %v4 %dc %de
%abce = OpFAdd %v4 %ab %ce
%all = OpVectorTimesScalar %v4 %abce %share
%sum = OpFAdd %v4 %all %a
OpStore %colour %sum
%keeps = OpLoad %held %kept
OpImageWrite %keeps %texel %sum
OpReturn
OpFunctionEnd
"#;

/// A module and what its pipeline fixes of the stage of its first entry
/// point.
fn modules(rng: &mut Prng) -> Vec<(Admitted, Setting)> {
    let mut modules: Vec<(Admitted, Setting)> = tairix_shaders::SET
        .iter()
        .map(|pinned| {
            let admitted =
                Admitted::new(Module::decode(pinned.spirv).expect("decoded")).expect("admitted");
            let specialized = admitted.specialize(&[]).expect("specialized");
            let setting = Setting::Compute(specialized.workgroup_size(0).expect("a size"));
            (admitted, setting)
        })
        .collect();
    for target in [Pixel::Words(4), Pixel::Halves { four: true }] {
        let looking = tairix_spirv::assemble::admit(LOOKING).expect("admitted");
        modules.push((
            looking,
            Setting::Fragment(FragmentSetting {
                targets: [Some(target), None, None, None],
                halves: true,
                multisample: false,
                points: false,
                alpha_to_coverage: false,
                tests_write: false,
            }),
        ));
    }
    for k in 0..GENERATED {
        let size = SIZES[k % SIZES.len()];
        for stage in [Stage::Compute(size), Stage::Vertex, Stage::Fragment] {
            let text = generate(rng, stage, V3D);
            let admitted = tairix_spirv::assemble::admit(&text).expect("generated");
            let setting = match stage {
                Stage::Compute(size) => Setting::Compute([size, 1, 1]),
                _ => drawing(rng, stage, k),
            };
            modules.push((admitted, setting));
        }
    }
    modules
}

/// What a draw's pipeline fixes of a generated module's `stage`, unlike from
/// one `k` to the next.
fn drawing(rng: &mut Prng, stage: Stage, k: usize) -> Setting {
    if stage == Stage::Vertex {
        let attribute = |location, format, instanced| Attribute {
            location,
            format,
            stride: 12,
            instanced,
            aligned: k.is_multiple_of(2),
            phase: [0, 4, 8, 12][k / 2 % 4],
        };
        let shaded = (0..6).map(|word| (u32::from(word) / 4, word % 4)).collect();
        return Setting::Vertex(VertexSetting {
            attributes: vec![
                attribute(0, Format::Rgba8Uint, false),
                attribute(1, Format::Rg16Sint, true),
            ],
            points: !k.is_multiple_of(3),
            gives: if k.is_multiple_of(2) {
                Gives::Shaded(shaded)
            } else {
                Gives::Place
            },
        });
    }
    let mut blended = || {
        Some(Pixel::Blended(OwnBlend {
            blend: common::blend(rng),
            normalised: rng.below(2) == 0,
            channels: *rng.pick(&[1, 2, 3, 4]),
        }))
    };
    let [first, second] = match k % 4 {
        _ if k % 5 == 4 => [None; 2],
        0 => [Some(Pixel::Words(4)), None],
        1 => [Some(Pixel::Halves { four: true }), None],
        2 => [blended(), None],
        _ => [blended(), blended()],
    };
    Setting::Fragment(FragmentSetting {
        targets: [first, second, None, None],
        halves: rng.below(2) == 0,
        multisample: k % 3 == 1,
        points: false,
        alpha_to_coverage: k % 3 == 2,
        tests_write: k % 4 != 3,
    })
}

/// Every module's first entry point compiled, but any past the compiler's
/// bounds: the programs mutated, each with what it was compiled for.
fn corpus(rng: &mut Prng) -> Vec<(Program, Setting)> {
    modules(rng)
        .into_iter()
        .filter_map(|(admitted, setting)| {
            let entry = admitted.entry_points().first().expect("an entry point");
            let specialized = admitted.specialize(&[]).expect("specialized");
            let size = match setting {
                Setting::Compute(size) => size,
                _ => [1; 3],
            };
            let shader =
                tairix_shaderir::lower(&admitted, entry, &specialized, size, lanes(&setting))
                    .expect("lowered");
            match compile(shader, entry, &setting) {
                Ok(program) => Some((program, setting)),
                Err(Refusal::Budget) if !matches!(setting, Setting::Compute(_)) => None,
                Err(refusal) => panic!("{}: {refusal:?}", entry.name()),
            }
        })
        .collect()
}

fn below(rng: &mut Prng, n: usize) -> usize {
    rng.below(n.max(1))
}

/// A uniform entry of any kind.
fn uniform(rng: &mut Prng) -> Uniform {
    let small = |rng: &mut Prng| u32::try_from(rng.below(4)).expect("small");
    match rng.below(26) {
        0 => Uniform::Constant(rng.next_u32()),
        1 => Uniform::Push(small(rng) * 4),
        2 => Uniform::PushAddress,
        3 => Uniform::PushRange,
        4 => Uniform::Address {
            binding: small(rng),
            element: small(rng),
        },
        5 => Uniform::Range {
            binding: small(rng),
            element: small(rng),
        },
        6 => Uniform::Workgroups([Axis::X, Axis::Y, Axis::Z][rng.below(3)]),
        7 => Uniform::WorkgroupMemory,
        8 => Uniform::Scratch,
        9 => Uniform::ScratchStride,
        10 => Uniform::VertexBase,
        11 => Uniform::InstanceBase,
        12 => Uniform::Attribute(small(rng)),
        13 => Uniform::AttributeLast(small(rng)),
        14 => Uniform::Zeros,
        15 => Uniform::Viewport(ViewportTerm::XScale),
        // A row of the VPM, or how the tile buffer is configured.
        16 => {
            let any = rng.next_u32();
            Uniform::Constant(*rng.pick(&[16, 17, 31, any & 0xff, 0xffff_ff00 | any]))
        }
        17 => Uniform::BlendConstant {
            channel: *rng.pick(&[0, 1, 2, 3, 4]),
            normalised: rng.below(2) == 0,
        },
        18 => Uniform::Within {
            binding: small(rng),
            element: small(rng),
            byte: *rng.pick(&[0, 4, 8, 14, 1024 - 8, u32::MAX - 3]),
            bytes: *rng.pick(&[2, 4, 8, 12, 16, 20]),
        },
        19 => Uniform::BoundOnBlocks,
        20 => Uniform::Discard,
        21 => Uniform::Texture {
            record: small(rng),
            words: rng.below(16).to_le_bytes()[0],
        },
        22 => Uniform::Sampler {
            record: small(rng),
            halves: rng.below(2) == 0,
            quads: rng.below(2) == 0,
        },
        // The same of no sampler.
        23 => Uniform::Constant(small(rng) * 2 + u32::from(rng.below(2) == 0)),
        24 => Uniform::Constant(LOOKUP | *rng.pick(&[0, 1 << 1, 1 << 7, 1 << 24])),
        _ => Uniform::View {
            binding: small(rng),
            element: small(rng),
            field: *rng.pick(&[ViewField::Width, ViewField::Levels, ViewField::Alpha]),
        },
    }
}

/// What `program` says it runs as changed, within its stage.
fn reformed(rng: &mut Prng, form: &mut Form) {
    match form {
        Form::Compute(form) if rng.below(2) == 0 => form.apart = !form.apart,
        Form::Compute(form) => form.workgroup_bytes ^= 4 << rng.below(4),
        Form::Vertex(form) => {
            if rng.below(2) == 0 {
                form.vertex = !form.vertex;
            } else {
                form.instance = !form.instance;
            }
        }
        Form::Fragment(form) => match rng.below(5) {
            0 => form.quads = !form.quads,
            1 => form.centre_w = !form.centre_w,
            2 => {
                form.varyings.pop();
            }
            3 => form.varyings.extend(form.varyings.first().copied()),
            _ => {
                form.tests = match form.tests {
                    Tests::Early | Tests::First => Tests::Late {
                        own: rng.below(2) == 0,
                    },
                    Tests::Late { .. } => Tests::Early,
                }
            }
        },
    }
}

/// A lookup's third configuration word, of nothing but what it is; its level of detail left
/// off, a gather, or the level asked for are a bit more each.
const LOOKUP: u32 = 15 << 20;

/// A word stored by every lane of a quad any of whose lanes is covered, and by
/// each lane alone.
const QUADS_STORE: u32 = 0xffff_ff7f;
const LANES_STORE: u32 = 0xffff_ffff;

/// Instructions, and the entry of the uniform stream they read, if any.
type Run = (Vec<Instruction>, Option<Uniform>);

/// An instruction doing nothing.
fn idle() -> Alu {
    Alu {
        add: Slot::<AddOp>::NOP,
        mul: Slot::<MulOp>::NOP,
        raddr_a: Reg::default(),
        raddr_b: ReadB::Reg(Reg::default()),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags::NONE),
    }
}

/// Any register four threads have.
fn register(rng: &mut Prng) -> Reg {
    Reg::new(rng.below(16).to_le_bytes()[0]).expect("a register")
}

/// `value` moved to `dest`.
fn moving(dest: Magic, value: Input) -> Slot<MulOp> {
    Slot {
        op: MulOp::Mov,
        dest: Some(Dest::Magic(dest)),
        a: Some(value),
        ..Slot::<MulOp>::NOP
    }
}

/// What `reading` reads as `from` stored at one of a few words, by each lane or
/// by each quad.
fn storing(rng: &mut Prng, (from, reading): (Mux, Alu)) -> Run {
    let asked = *rng.pick(&[QUADS_STORE, LANES_STORE]);
    let place = SmallImm::of_value(4 * u32::try_from(rng.below(4)).expect("small"));
    let given = Alu {
        mul: moving(Magic::Tmud, Input::from(from)),
        ..reading
    };
    let issued = Alu {
        mul: moving(Magic::Tmuau, Input::from(Mux::B)),
        raddr_b: ReadB::Imm(place.expect("a small immediate")),
        ..idle()
    };
    let run = [given, issued].map(Instruction::Alu).to_vec();
    (run, Some(Uniform::Constant(asked)))
}

/// What `reading` reads as `from` taken from the lane beside.
fn beside(rng: &mut Prng, (from, reading): (Mux, Alu)) -> Instruction {
    let accumulator = *rng.pick(&[Magic::R0, Magic::R1, Magic::R2, Magic::R3]);
    let op = *rng.pick(&[AddOp::FDx, AddOp::FDy]);
    let dest = if rng.below(3) == 0 {
        Dest::Reg(register(rng))
    } else {
        Dest::Magic(accumulator)
    };
    Instruction::Alu(Alu {
        add: Slot {
            op,
            dest: Some(dest),
            a: Some(Input::from(from)),
            ..Slot::<AddOp>::NOP
        },
        ..reading
    })
}

/// What `reading` reads as `from` branched by.
fn voting(rng: &mut Prng, (from, reading): (Mux, Alu)) -> Run {
    let tested = Alu {
        mul: moving(Magic::Nop, Input::from(from)),
        cond: CondField::Flags(Flags {
            mul_push: Push::Z,
            ..Flags::NONE
        }),
        ..reading
    };
    let past = 1 + i32::try_from(rng.below(3)).expect("small");
    let voted = Branch {
        cond: *rng.pick(&[BranchCond::AnyA, BranchCond::AnyNa, BranchCond::AllA]),
        ignore: *rng.pick(&[MsfIgnore::Lane, MsfIgnore::Quad]),
        target: Target::Relative(past * 8),
        uniforms: Some(UniformTarget::Relative),
    };
    let voting = [Instruction::Alu(tested), Instruction::Branch(voted)];
    let slots = [Instruction::Alu(idle()); 3];
    let run = voting.into_iter().chain(slots).collect();
    (run, Some(Uniform::Constant(0)))
}

/// Something taken across the batch — an accumulator rotated, what `reading`
/// reads as `from` spread, or a lane elected — and where that leaves it.
fn crossing(rng: &mut Prng, (from, reading): (Mux, Alu)) -> (Alu, Mux) {
    match rng.below(3) {
        0 => {
            let source = *rng.pick(&[Mux::R0, Mux::R1, Mux::R2, Mux::R3, Mux::R4]);
            let (dest, held) = *rng.pick(&[(Magic::R0, Mux::R0), (Magic::R5rep, Mux::R5)]);
            let by = Rotation::new(rng.below(16).to_le_bytes()[0]);
            let mut flags = Flags::NONE;
            if rng.below(4) == 0 {
                flags.mul_cond = *rng.pick(&[Cond::IfA, Cond::IfNa]);
            }
            let rotated = Alu {
                mul: moving(dest, Input::from(source)),
                raddr_b: ReadB::Rotate(by.unwrap_or(Rotation::BY_R5)),
                signals: Signals::ROT,
                cond: CondField::Flags(flags),
                ..idle()
            };
            (rotated, held)
        }
        1 => {
            let dest = *rng.pick(&[Magic::R5rep, Magic::R5]);
            let spread = Alu {
                mul: moving(dest, Input::from(from)),
                ..reading
            };
            (spread, Mux::R5)
        }
        _ => {
            let elected = Alu {
                add: Slot {
                    op: *rng.pick(&[AddOp::FlaFirst, AddOp::FlnaFirst]),
                    dest: Some(Dest::Magic(Magic::R0)),
                    ..Slot::<AddOp>::NOP
                },
                ..idle()
            };
            (elected, Mux::R0)
        }
    }
}

/// A word each lane its coverage asks for is given, kept by the lanes flag A tells of: flag
/// A told of what they cover, and that narrowed to none in some, in either order or but one
/// of them; then taken across the batch, and stored by each lane where no other stores.
fn asking(rng: &mut Prng) -> Run {
    let answer = |op, dest, [a, b]: [Option<Mux>; 2]| Alu {
        add: Slot {
            op,
            dest: Some(Dest::Magic(dest)),
            a: a.map(Input::from),
            b: b.map(Input::from),
            ..Slot::<AddOp>::NOP
        },
        ..idle()
    };
    let none = [None; 2];
    let told = Alu {
        cond: CondField::Flags(Flags {
            add_push: Push::Z,
            ..Flags::NONE
        }),
        ..answer(AddOp::Msf, Magic::Nop, none)
    };
    let fewer = [
        answer(AddOp::Msf, Magic::R2, none),
        answer(AddOp::Eidx, Magic::R3, none),
        answer(AddOp::And, Magic::R2, [Some(Mux::R2), Some(Mux::R3)]),
        answer(AddOp::SetMsf, Magic::Nop, [Some(Mux::R2), None]),
    ];
    let small = |value| ReadB::Imm(SmallImm::of_value(value).expect("a small immediate"));
    let mut run = vec![
        answer(AddOp::Eidx, Magic::R1, none),
        Alu {
            raddr_b: small(2),
            ..answer(AddOp::Shl, Magic::R4, [Some(Mux::R1), Some(Mux::B)])
        },
    ];
    match rng.below(4) {
        0 => run.push(told),
        1 => run.extend(fewer),
        2 => run.extend(fewer.into_iter().chain([told])),
        _ => run.extend([told].into_iter().chain(fewer)),
    }
    let loaded = register(rng);
    let up = Rotation::up(rng.below(16).to_le_bytes()[0]).unwrap_or(Rotation::BY_R5);
    let moved = |dest, from| Alu {
        mul: moving(dest, Input::from(from)),
        ..idle()
    };
    run.extend([
        Alu {
            raddr_b: small(0),
            ..moved(Magic::Tmua, Mux::B)
        },
        Alu {
            signals: Signals::LDTMU,
            cond: CondField::SignalDest(Dest::Reg(loaded)),
            ..idle()
        },
        Alu {
            raddr_a: loaded,
            cond: CondField::Flags(Flags {
                mul_cond: *rng.pick(&[Cond::IfA, Cond::IfNa]),
                ..Flags::NONE
            }),
            ..moved(Magic::R1, Mux::A)
        },
        idle(),
        Alu {
            raddr_b: ReadB::Rotate(up),
            signals: Signals::ROT,
            ..moved(Magic::R0, Mux::R1)
        },
        moved(Magic::Tmud, Mux::R0),
        moved(Magic::Tmuau, Mux::R4),
    ]);
    let run = run.into_iter().map(Instruction::Alu).collect();
    (run, Some(Uniform::Constant(LANES_STORE)))
}

/// What a program showing another's would do with what a register holds: take it
/// from the lane beside, store it for one, branch by it, or take it across the
/// batch and have a lane that was started store it; or keep what a lane asks for no
/// more.
fn spying(rng: &mut Prng) -> Run {
    let from = *rng.pick(&[Mux::R0, Mux::R1, Mux::R2, Mux::R3, Mux::R4, Mux::A]);
    let mut reading = idle();
    if from == Mux::A {
        reading.raddr_a = register(rng);
    }
    let read = (from, reading);
    match rng.below(7) {
        0 => (vec![beside(rng, read)], None),
        1 => storing(rng, read),
        2 => voting(rng, read),
        3 => asking(rng),
        _ => {
            let (crosses, held) = crossing(rng, read);
            let nothing = Instruction::Alu(idle());
            let mut run = vec![nothing; rng.below(2)];
            run.extend([Instruction::Alu(crosses), nothing]);
            let (stored, entry) = storing(rng, (held, idle()));
            run.extend(stored);
            (run, entry)
        }
    }
}

/// How much of the uniform stream the instructions of `program` before `at` read.
fn read_before(program: &Program, at: usize) -> usize {
    let read: usize = program.code[..at]
        .iter()
        .filter_map(|&word| Instruction::decode(word).ok())
        .map(|instruction| match instruction {
            Instruction::Alu(alu) => alu.uniform_reads() as usize,
            Instruction::Branch(_) => 1,
        })
        .sum();
    read.min(program.uniforms.len())
}

/// `run` put into `program`'s code at `at`, and what it reads of the uniform
/// stream where it does.
fn splice(program: &mut Program, at: usize, (run, entry): Run) {
    let read = read_before(program, at);
    program.uniforms.splice(read..read, entry);
    let words = run.iter().map(|i| i.encode().expect("encodes"));
    program.code.splice(at..at, words);
}

/// A lookup of `program` left a configuration word short, and the stream the
/// entry it read.
fn unconfigured(rng: &mut Prng, program: &mut Program) {
    let configures = |&word: &u64| match Instruction::decode(word) {
        Ok(Instruction::Alu(alu)) if alu.signals == Signals::WRTMUC => Some(alu),
        _ => None,
    };
    let words = program.code.iter().enumerate();
    let found: Vec<(usize, Alu)> = words
        .filter_map(|(at, word)| Some((at, configures(word)?)))
        .collect();
    if found.is_empty() {
        return;
    }
    let (at, alu) = *rng.pick(&found);
    let read = read_before(program, at);
    if read < program.uniforms.len() {
        program.uniforms.remove(read);
    }
    let without = Alu {
        signals: Signals::NONE,
        ..alu
    };
    program.code[at] = Instruction::Alu(without).encode().expect("encodes");
}

/// `program` changed a few ways at once.
fn mutate(rng: &mut Prng, program: &Program) -> Program {
    let mut out = program.clone();
    for _ in 0..=rng.below(4) {
        let len = out.code.len();
        match rng.below(12) {
            0 | 1 => {
                let at = below(rng, len);
                if let Some(word) = out.code.get_mut(at) {
                    *word ^= 1 << rng.below(64);
                }
            }
            2 => {
                let at = below(rng, len);
                if let Some(word) = out.code.get_mut(at) {
                    *word = rng.next_u64();
                }
            }
            3 => {
                let (a, b) = (below(rng, len), below(rng, len));
                if a < len && b < len {
                    out.code.swap(a, b);
                }
            }
            4 => {
                if len > 1 {
                    let at = below(rng, len);
                    out.code.remove(at);
                }
            }
            5 => {
                let at = below(rng, out.uniforms.len());
                if let Some(entry) = out.uniforms.get_mut(at) {
                    *entry = uniform(rng);
                }
            }
            6 => {
                out.threads = if out.threads == Threads::Two {
                    Threads::Four
                } else {
                    Threads::Two
                };
            }
            7 => out.single_segment = !out.single_segment,
            8 => reformed(rng, &mut out.form),
            9 => unconfigured(rng, &mut out),
            _ => {
                let from = if rng.below(2) == 0 {
                    len
                } else {
                    len.min(LATE)
                };
                let late = below(rng, from);
                splice(&mut out, len - late, spying(rng));
            }
        }
    }
    out
}

/// Where a program's state records lie, and the pictures they are of.
const RECORDS: u32 = 0x7000;
const COLOURS: u32 = 0xa000;
const DEPTHS: u32 = 0xc000;

/// The picture every image a program looks up is: of depths where it `compares`.
fn picture(compares: bool) -> (ImageDesc, ImageLayout, u32) {
    let (format, at) = if compares {
        (Format::Depth32Float, DEPTHS)
    } else {
        (Format::Rgba8Unorm, COLOURS)
    };
    let desc = ImageDesc {
        dimension: ImageDimension::D2,
        format,
        extent: Extent3d {
            width: 8,
            height: 8,
            depth: 1,
        },
        mip_levels: 4,
        array_layers: 1,
        samples: 1,
        usage: ImageUsage::SAMPLED,
    };
    let layout = ImageLayout::new(Shape {
        texel: texel_bytes(format).expect("a texel"),
        dimension: desc.dimension,
        extent: desc.extent,
        levels: desc.mip_levels,
        layers: desc.array_layers,
        multisampled: false,
    })
    .expect("laid out");
    assert!(layout.size() <= u64::from(DEPTHS - COLOURS));
    (desc, layout, at)
}

/// The whole of `desc`.
fn viewed(desc: &ImageDesc) -> ImageViewDesc {
    ImageViewDesc {
        format: desc.format,
        dimension: ViewDimension::D2,
        range: ImageRange {
            aspects: desc.format.aspects(),
            base_level: 0,
            levels: desc.mip_levels,
            base_layer: 0,
            layers: desc.array_layers,
        },
    }
}

/// The binding of [`LOOKING`]'s written picture, each texel of which is a word.
const KEPT: u32 = 2;

/// The words a texel written through each of `program`'s bindings takes.
fn stores(program: &Program) -> Vec<u8> {
    let looks = !program.records.is_empty();
    let bindings = program.bindings.iter();
    bindings
        .map(|b| u8::from(looks && b.number == KEPT))
        .collect()
}

/// Whether `program` compares what it looks up of `binding`.
fn compares(program: &Program, binding: u32) -> bool {
    let of = |record: &Record| record.binding == binding && record.kind == RecordKind::Compared;
    program.records.iter().any(of)
}

/// The memory each run of `program` starts with: nought, but for its state records and the
/// pictures those are of.
fn memory(program: &Program) -> Memory {
    let mut memory = Memory {
        words: vec![0; 1 << 20],
    };
    if program.records.is_empty() {
        return memory;
    }
    let pictures = (COLOURS / 4) as usize..((DEPTHS + (DEPTHS - COLOURS)) / 4) as usize;
    for (k, word) in (0u32..).zip(&mut memory.words[pictures]) {
        // A colour's channels all differ, and a depth's share lies within nought and one.
        *word = 0x3e01_0203 ^ k.wrapping_mul(0x0009_0f35) & 0x00ff_ffff;
    }
    for (k, record) in (0..).zip(&program.records) {
        let compared = compares(program, record.binding);
        let (desc, layout, at) = picture(compared);
        let state = if record.kind == RecordKind::Sampler {
            SamplerState::of(&SamplerDesc {
                compare: compared.then_some(CompareOp::Less),
                ..SamplerDesc::LINEAR
            })
            .pack()
        } else {
            TextureState::of_view((&layout, at), &desc, &viewed(&desc), record.kind)
                .and_then(|state| state.pack())
        };
        let from = ((RECORDS + k * RECORD_BYTES) / 4) as usize;
        let state = state.expect("a state of the kind the record names");
        memory.words[from..from + state.len()].copy_from_slice(&state);
    }
    memory
}

/// What the model holds a run of `program` to: each binding's descriptors and
/// each attribute a buffer apart, and room for workgroup memory and scratch.
fn supply(program: &Program) -> Supply {
    let descriptors = (0u32..)
        .zip(&program.bindings)
        .map(|(b, binding)| {
            (0..binding.count)
                .map(|e| (0x1_0000 + (b * 8 + e) * 0x1000, 0x400))
                .collect()
        })
        .collect();
    let views = (0u32..).zip(&program.bindings).map(|(b, binding)| {
        let (desc, layout, at) = picture(compares(program, b));
        let words = ViewWords::of_view((&layout, at), &desc, &viewed(&desc));
        vec![words.expect("its words"); binding.count as usize]
    });
    let counted = |binding: &Binding| vec![false; binding.count as usize];
    Supply {
        push: vec![7; 16],
        push_address: 0x8000,
        descriptors,
        views: views.collect(),
        unnormalized: program.bindings.iter().map(counted).collect(),
        records: RECORDS,
        // Two of the smallest share a batch, and leave most of it unstarted.
        workgroups: [2, 1, 1],
        workgroup_memory: 0x20_0000,
        scratch: 0x30_0000,
        discard: 0x38_0000,
        attributes: vec![(0x4000, 20), (0x5000, 20)],
        zeros: 0x6000,
        blend_constant: [0.25, -1.0, 2.0, 0.5],
        steps: STEPS,
        ..Supply::default()
    }
}

/// What another context may have left where a program is given nothing: in a
/// lane, and in a pixel none of its fragments covers.
#[derive(Copy, Clone)]
struct Others {
    lane: u32,
    pixel: f32,
}

/// `program` run over `batch` on a tile holding `beside` in each pixel none of
/// it covers: what it wrote of the pixels it is left covering, and to memory.
fn shaded(
    program: &Program,
    supply: &Supply,
    batch: &FragmentBatch,
    beside: f32,
) -> (Result<Shaded, Fault>, Memory) {
    let share = |of: usize| f32::from(u8::try_from(of).expect("small")) / 16.0;
    let mut memory = memory(program);
    let mut tiled = Tiled {
        memory: &mut memory,
        held: |target: u8, pixel: (u32, u32), sample: Option<u8>| {
            let lane = batch.pixels.iter().position(|&at| at == pixel)?;
            Some(if batch.coverage[lane] == 0 {
                [beside; 4]
            } else {
                let sample = sample.unwrap_or(0);
                [share(lane), share(sample.into()), share(target.into()), 0.5]
            })
        },
    };
    let mut written = run_fragments(program, &mut tiled, supply, batch);
    if let Ok(written) = &mut written {
        let colours = written.colours.iter_mut().flatten();
        let depth = written.depth.iter_mut().flatten();
        for word in colours.flat_map(|colour| &mut colour.words).chain(depth) {
            for (value, kept) in word.iter_mut().zip(written.coverage) {
                if kept == 0 {
                    *value = 0;
                }
            }
        }
    }
    (written, memory)
}

/// The vertices a batch of a vertex stage's is part full of.
const VERTICES: std::ops::Range<u32> = 3..14;

/// The samples a fragment stage's four quads cover: a quad of nothing, one
/// whole, and two in part.
fn covered() -> [u8; LANES as usize] {
    std::array::from_fn(|k| match k {
        0..=3 => 0,
        4..=7 => 0xf,
        _ => [1, 0, 0b1010, 0][k % 4],
    })
}

/// What a run showed: what it gave of each of its vertices or wrote of what it
/// covers, and memory.
type Shown = (Result<Vec<[u32; LANES as usize]>, Fault>, Memory);

/// `program` run on the model as `setting`'s stage is, `others` lying where it
/// is given nothing: two workgroups, a batch of vertices part full, or four
/// quads part covered.
fn run_as(program: &Program, setting: &Setting, supply: &Supply, others: Others) -> Shown {
    let supply = &Supply {
        leftover: others.lane,
        ..supply.clone()
    };
    match (setting, &program.form) {
        (Setting::Vertex(setting), Form::Vertex(form)) => {
            let batch = VertexBatch {
                vertices: VERTICES.collect(),
                instance: 2,
                form: *form,
                rows: form.sectors(setting.rows()) * 8,
            };
            let mut memory = memory(program);
            let given = run_vertices(program, &mut memory, supply, &batch).map(|rows| {
                rows[..setting.rows() as usize]
                    .iter()
                    .map(|row| {
                        let mut row = row.expect("a row of another's left in what it gives");
                        row[VERTICES.len()..].fill(0);
                        row
                    })
                    .collect()
            });
            (given, memory)
        }
        (Setting::Fragment(setting), Form::Fragment(form)) => {
            let coverage = covered();
            // A quad nothing covers was given nothing of its own.
            let nothing = |k: usize| k < 4;
            let word = |k: usize, own: f32| {
                if nothing(k) {
                    f32::from_bits(others.lane)
                } else {
                    own
                }
            };
            let lane = |lane: usize| u32::try_from(lane).expect("small");
            let batch = FragmentBatch {
                pixels: std::array::from_fn(|k| (lane(k) / 4 * 2 + lane(k) % 2, lane(k) / 2 % 2)),
                coverage,
                centre_w: std::array::from_fn(|k| word(k, 1.0)),
                centroid_w: std::array::from_fn(|k| word(k, 1.0)),
                depth: std::array::from_fn(|k| word(k, 0.5)),
                back: std::array::from_fn(|k| nothing(k) && others.lane & 1 != 0),
                varyings: vec![
                    (
                        std::array::from_fn(|k| word(k, 0.5)),
                        std::array::from_fn(|k| if nothing(k) { others.lane } else { 9 }),
                    );
                    form.loads()
                ],
            };
            let (written, memory) = shaded(program, supply, &batch, others.pixel);
            let written = written.map(|shaded| {
                for (target, written) in (0u8..).zip(&shaded.colours) {
                    let asked = setting
                        .tile_accesses(form.tests)
                        .any(|access| match access {
                            TileAccess::Colour { target: at, .. } => at == target,
                            TileAccess::Masked { .. } => target == 0,
                            TileAccess::Read { .. } | TileAccess::Depth { .. } => false,
                        });
                    assert_eq!(asked, written.is_some(), "target {target} left unwritten");
                }
                for (kept, covered) in shaded.coverage.iter().zip(&coverage) {
                    assert_eq!(kept & !covered, 0, "a sample its lane does not cover");
                }
                let colours = shaded.colours.iter().flatten();
                colours
                    .flat_map(|colour| colour.words.iter().copied())
                    .chain(shaded.depth.flatten())
                    .chain([shaded.coverage.map(u32::from)])
                    .collect()
            });
            (written, memory)
        }
        _ => {
            let mut memory = memory(program);
            let ran = run(program, &mut memory, supply);
            (ran.map(|()| Vec::new()), memory)
        }
    }
}

/// `program`, if admitted for `setting`, run on the model, which must find
/// nothing admission rules out, and nothing shown of what `other` leaves a lane
/// given nothing: why it is not where it is refused.
fn check(program: &Program, setting: &Setting, other: u32) -> Result<(), admit::Refusal> {
    let bindings = program.bindings.clone();
    let layout = Layout {
        bindings: &bindings,
        stores: &stores(program),
        max_workgroup_bytes: 1 << 16,
        max_scratch_bytes: 1 << 16,
        push_bytes: 256,
    };
    admit(program, setting, &layout)?;
    // A draw's vertex buffers lie either way.
    let supply = Supply {
        on_blocks: other.is_multiple_of(2),
        ..supply(program)
    };
    let left = |lane, pixel| run_as(program, setting, &supply, Others { lane, pixel });
    let (shown, memory) = left(0, 0.0);
    if let Err(fault) = &shown {
        assert!(
            matches!(fault, Fault::Memory(_) | Fault::Texel(_) | Fault::Runaway),
            "admitted, then {fault:?}:\n{}",
            listing(program, fault.at().unwrap_or(0), 12)
        );
    }
    let (elsewhere, theirs) = left(other, -3.0);
    assert_eq!(
        shown,
        elsewhere,
        "given what another left, {other:#x}, of {setting:?} run as {:?}:\n{}",
        program.form,
        listing(program, program.code.len(), program.code.len())
    );
    let stored = memory.words.iter().zip(&theirs.words);
    let differs = stored
        .enumerate()
        .find(|(_, (ours, theirs))| ours != theirs);
    assert!(
        differs.is_none(),
        "stored what another left, {other:#x}, {differs:x?} of {setting:?} run as {:?}:\n{}",
        program.form,
        listing(program, program.code.len(), program.code.len())
    );
    Ok(())
}

#[test]
fn admission_is_total_and_what_it_admits_reads_nothing_unwritten() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "admission_is_total_and_what_it_admits_reads_nothing_unwritten",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let corpus = corpus(&mut rng);
    for (program, setting) in &corpus {
        if let Err(refusal) = check(program, setting, rng.next_u32()) {
            let at = refusal.at().unwrap_or(0);
            panic!(
                "{refusal:?} of a compiled program:\n{}",
                listing(program, at, 12)
            );
        }
    }
    let looking = corpus.iter().filter(|(p, _)| !p.records.is_empty());
    let mut looked = 0;
    for (program, setting) in looking {
        let given = Others {
            lane: 0,
            pixel: 0.0,
        };
        let (shown, _) = run_as(program, setting, &supply(program), given);
        assert!(shown.is_ok(), "{shown:?} looking textures up");
        looked += 1;
    }
    assert!(looked > 0, "no program looks a texture up");
    // Few of the corpus read the tile, and all of what they may not do is
    // theirs.
    let readers: Vec<usize> = (0..corpus.len())
        .filter(|&at| matches!(&corpus[at].1, Setting::Fragment(setting) if setting.reads_tile()))
        .collect();
    assert!(!readers.is_empty(), "no program reads the tile");
    let (mut admitted, mut rounds) = (0u64, 0u64);
    loop {
        for _ in 0..SMOKE_ROUNDS {
            let at = if rng.below(4) == 0 {
                *rng.pick(&readers)
            } else {
                rng.below(corpus.len())
            };
            let (base, setting) = &corpus[at];
            let program = if rng.below(8) == 0 {
                let mut random = base.clone();
                for word in &mut random.code {
                    *word = rng.next_u64();
                }
                random
            } else {
                mutate(&mut rng, base)
            };
            admitted += u64::from(check(&program, setting, rng.next_u32()).is_ok());
            rounds += 1;
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
    assert!(admitted > 0, "none of {rounds} programs was admitted");
}

/// Answers what the worker it stands for is set to answer.
struct Scripted(Rc<RefCell<Vec<u8>>>);

impl Service for Scripted {
    fn handle(&mut self, _request: &[u8]) -> Vec<u8> {
        self.0.borrow().clone()
    }
}

/// Answers as the compile worker does, keeping each reply.
struct Recording(Rc<RefCell<Vec<u8>>>);

impl Service for Recording {
    fn handle(&mut self, request: &[u8]) -> Vec<u8> {
        let reply = CompileService.handle(request);
        self.0.borrow_mut().clone_from(&reply);
        reply
    }
}

/// A module's first entry point as a pipeline asks for it, the bindings of
/// a layout holding exactly what it uses, and the honest worker's reply.
struct Asked {
    module: Admitted,
    setting: Setting,
    bindings: Vec<Binding>,
    stores: Vec<u8>,
    reply: Vec<u8>,
}

impl Asked {
    fn request(&self) -> Request<'_> {
        Request {
            module: &self.module,
            entry: self.module.entry_points()[0].name(),
            values: &[],
            setting: &self.setting,
        }
    }

    fn layout(&self) -> Layout<'_> {
        Layout {
            bindings: &self.bindings,
            stores: &self.stores,
            max_workgroup_bytes: 1 << 16,
            max_scratch_bytes: 1 << 16,
            push_bytes: 256,
        }
    }
}

/// Every module asked for, but any past the compiler's bounds, with the reply
/// the compile worker gives.
fn asked(rng: &mut Prng) -> Vec<Asked> {
    let kept = Rc::new(RefCell::new(Vec::new()));
    let recorder = Rc::clone(&kept);
    let mut sandbox = ParserSandbox::new(
        LoopbackLauncher::new(move || Recording(Rc::clone(&recorder))),
        DiscardSink,
    );
    modules(rng)
        .into_iter()
        .filter_map(|(module, setting)| {
            let point = &module.entry_points()[0];
            let bindings = point
                .bindings()
                .iter()
                .map(|b| Binding {
                    set: b.set,
                    number: b.binding,
                    count: b.count,
                })
                .collect();
            let images = point.bindings().iter();
            let stores = images
                .map(|b| u8::from(matches!(b.kind, BindingKind::StorageImage(_))))
                .collect();
            let mut asked = Asked {
                stores,
                module,
                setting,
                bindings,
                reply: Vec::new(),
            };
            match service::compile(&mut sandbox, &asked.request(), &asked.layout()) {
                Ok(_) => {}
                Err(service::CompileFailure::Refused(Refusal::Budget)) => return None,
                Err(failure) => panic!("{failure:?} compiling in the worker"),
            }
            asked.reply.clone_from(&kept.borrow());
            Some(asked)
        })
        .collect()
}

/// `reply` changed as bytes a few ways at once, `other` a reply to splice.
fn mutate_reply(rng: &mut Prng, reply: &[u8], other: &[u8]) -> Vec<u8> {
    let mut out = reply.to_vec();
    for _ in 0..=rng.below(3) {
        let len = out.len();
        match rng.below(7) {
            0 | 1 => {
                let at = below(rng, len);
                if let Some(byte) = out.get_mut(at) {
                    *byte ^= 1 << rng.below(8);
                }
            }
            2 => {
                let at = below(rng, len);
                if let Some(byte) = out.get_mut(at) {
                    *byte = rng.next_u32().to_le_bytes()[0];
                }
            }
            3 => {
                let at = below(rng, len + 1);
                if rng.below(2) == 0 {
                    out.insert(at, rng.next_u32().to_le_bytes()[0]);
                } else if at < len {
                    out.remove(at);
                }
            }
            4 => {
                let bounds = [0, 1, 2, 4, 16, u32::MAX, u32::MAX - 1, 0x8000_0000];
                let at = below(rng, len.saturating_sub(3));
                if at + 4 <= len {
                    let value = bounds[rng.below(bounds.len())];
                    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
                }
            }
            5 => out.truncate(below(rng, len)),
            _ => {
                let at = below(rng, len);
                let from = below(rng, other.len());
                let take = below(rng, 64).min(other.len() - from.min(other.len()));
                out.truncate(at);
                out.extend_from_slice(&other[from..from + take]);
                out.extend_from_slice(&reply[at.min(reply.len())..]);
            }
        }
    }
    out
}

#[test]
fn reply_decoding_is_total_and_believes_only_what_admission_passes() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "reply_decoding_is_total_and_believes_only_what_admission_passes",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let asked = asked(&mut rng);
    let answering = Rc::new(RefCell::new(Vec::new()));
    let scripted = Rc::clone(&answering);
    let mut sandbox = ParserSandbox::new(
        LoopbackLauncher::new(move || Scripted(Rc::clone(&scripted))),
        DiscardSink,
    );
    let (mut believed, mut rounds) = (0u64, 0u64);
    loop {
        for _ in 0..SMOKE_ROUNDS {
            let one = &asked[rng.below(asked.len())];
            let other = &asked[rng.below(asked.len())].reply;
            *answering.borrow_mut() = mutate_reply(&mut rng, &one.reply, other);
            match service::compile(&mut sandbox, &one.request(), &one.layout()) {
                Ok(program) => {
                    assert_eq!(admit(&program, &one.setting, &one.layout()), Ok(()));
                    let other = rng.next_u32();
                    assert_eq!(check(&program, &one.setting, other), Ok(()), "believed");
                    assert!(sandbox.is_live(), "a believed worker is kept");
                    believed += 1;
                }
                Err(failure) => assert_eq!(
                    sandbox.is_live(),
                    !failure.unbelieved(),
                    "{failure:?} keeps its worker exactly when it is believed"
                ),
            }
            rounds += 1;
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
    assert!(believed > 0, "none of {rounds} answers was believed");
}
