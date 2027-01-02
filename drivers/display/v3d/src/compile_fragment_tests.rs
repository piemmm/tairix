//! Compiled fragment stages run on the QPU model over quads of their own
//! (`plans/GPU.md` GP9.8.2): what each writes of the tile buffer held to what
//! its shader means.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

use tairix_spirv::Interpolation;
use tairix_util::mathf::{from_half, to_half};

use super::tests::{admitted_text, try_compiled_for};
use super::{Refusal, Unsupported};
use crate::model::{listing, run_fragments, FragmentBatch, Lanes, Memory, Shaded, Supply, N};
use crate::program::{
    Form, FragmentForm, FragmentSetting, Pixel, Program, Setting, Tests, Uniform, Varying,
};

/// A fragment stage: the capabilities it adds, what its interface names, its
/// execution modes past its origin, its decorations, what it declares past the
/// types below, and what it runs.
#[derive(Copy, Clone, Default)]
pub(super) struct Stage<'a> {
    pub(super) capabilities: &'a str,
    pub(super) interface: &'a str,
    pub(super) modes: &'a str,
    pub(super) decorations: &'a str,
    pub(super) decls: &'a str,
    pub(super) body: &'a str,
}

impl Stage<'_> {
    pub(super) fn text(&self) -> String {
        let Self {
            capabilities,
            interface,
            modes,
            decorations,
            decls,
            body,
        } = self;
        format!(
            r#"OpCapability Shader
{capabilities}
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main" {interface}
OpExecutionMode %main OriginUpperLeft
{modes}
{decorations}
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%float = OpTypeFloat 32
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%v2 = OpTypeVector %float 2
%v3 = OpTypeVector %float 3
%v4 = OpTypeVector %float 4
%v4u = OpTypeVector %uint 4
%if = OpTypePointer Input %float
%iu = OpTypePointer Input %uint
%ii = OpTypePointer Input %int
%ib = OpTypePointer Input %bool
%i2 = OpTypePointer Input %v2
%i4 = OpTypePointer Input %v4
%of = OpTypePointer Output %float
%ou = OpTypePointer Output %uint
%oi = OpTypePointer Output %int
%o2 = OpTypePointer Output %v2
%o3 = OpTypePointer Output %v3
%o4 = OpTypePointer Output %v4
%o4u = OpTypePointer Output %v4u
%f0 = OpConstant %float 0.0
%f1 = OpConstant %float 1.0
%u0 = OpConstant %uint 0
%u1 = OpConstant %uint 1
%u2 = OpConstant %uint 2
%u3 = OpConstant %uint 3
{decls}
%main = OpFunction %void None %fn
%entry = OpLabel
{body}
OpReturn
OpFunctionEnd
"#
        )
    }
}

/// Every channel of the first target as `pixel`, one sample a pixel.
const fn writing(pixel: Pixel) -> FragmentSetting {
    FragmentSetting {
        targets: [Some(pixel), None, None, None],
        halves: false,
        multisample: false,
        points: false,
        alpha_to_coverage: false,
        tests_write: true,
    }
}

/// Four words of the first target, which hold a colour's singles whole.
pub(super) const WORDS: FragmentSetting = writing(Pixel::Words(4));

fn try_compiled(text: &str, setting: &FragmentSetting) -> Result<Program, Refusal> {
    try_compiled_for(&admitted_text(text), &Setting::Fragment(*setting))
}

/// `text`'s fragment stage compiled for `setting` and admitted.
pub(super) fn compiled(text: &str, setting: &FragmentSetting) -> Program {
    try_compiled(text, setting).unwrap_or_else(|refusal| panic!("{refusal:?}"))
}

pub(super) fn form(program: &Program) -> &FragmentForm {
    match &program.form {
        Form::Fragment(form) => form,
        form => panic!("{form:?}"),
    }
}

/// Four quads in a row from pixel (8, 4), one sample of every pixel covered,
/// its W one, its depth a quarter, facing front.
pub(super) fn quads() -> FragmentBatch {
    let pixels = core::array::from_fn(|lane| {
        let lane = u32::try_from(lane).expect("small");
        (8 + lane / 4 * 2 + lane % 2, 4 + lane / 2 % 2)
    });
    FragmentBatch {
        pixels,
        coverage: [1; N],
        centre_w: [1.0; N],
        centroid_w: [1.0; N],
        depth: [0.25; N],
        back: [false; N],
        varyings: Vec::new(),
    }
}

/// A component holding `values` in each lane where it is interpolated by `w`:
/// its slope from `constant`.
fn component(values: [f32; N], w: [f32; N], constant: f32) -> ([f32; N], Lanes) {
    let slopes = core::array::from_fn(|lane| (values[lane] - constant) / w[lane]);
    (slopes, [constant.to_bits(); N])
}

/// Each lane's value of `f`.
fn each<T>(f: impl Fn(f32) -> T) -> [T; N] {
    core::array::from_fn(|lane| f(f32::from(u8::try_from(lane).expect("small"))))
}

/// Memory of its own for what a program spills or privately indexes, the
/// binding at each place of `buffers` holding its words.
fn supplied(program: &Program, buffers: &[&[u32]]) -> (Memory, Supply, Vec<u32>) {
    let mut memory = Memory {
        words: vec![0; 1 << 18],
    };
    let mut places = Vec::new();
    for (k, words) in (1u32..).zip(buffers) {
        let at = (k * 0x400) as usize;
        memory.words[at..at + words.len()].copy_from_slice(words);
        places.push(k * 0x1000);
    }
    let descriptors = program
        .bindings
        .iter()
        .map(|binding| {
            let k = binding.number as usize;
            vec![(
                places[k],
                u32::try_from(buffers[k].len() * 4).expect("small"),
            )]
        })
        .collect();
    let supply = Supply {
        descriptors,
        scratch: 0x8_0000,
        discard: 0x7_0000,
        ..Supply::default()
    };
    (memory, supply, places)
}

/// `program` run over `batch` with `buffers` bound, and what they hold after.
fn shaded_over(
    program: &Program,
    batch: &FragmentBatch,
    buffers: &[&[u32]],
) -> (Shaded, Vec<Vec<u32>>) {
    let (mut memory, supply, places) = supplied(program, buffers);
    let shaded = run_fragments(program, &mut memory, &supply, batch).unwrap_or_else(|fault| {
        panic!(
            "{fault:?}:\n{}",
            listing(program, fault.at().unwrap_or(0), 40)
        )
    });
    let held = places
        .iter()
        .zip(buffers)
        .map(|(&at, words)| {
            let at = (at / 4) as usize;
            memory.words[at..at + words.len()].to_vec()
        })
        .collect();
    (shaded, held)
}

fn shaded(program: &Program, batch: &FragmentBatch) -> Shaded {
    shaded_over(program, batch, &[]).0
}

/// Each value's bits.
fn bits<const W: usize>(values: [f32; W]) -> [u32; W] {
    values.map(f32::to_bits)
}

/// The words written of target `target`, a single or an integer each.
fn words(shaded: &Shaded, target: usize) -> &[Lanes] {
    let written = shaded.colours[target].as_ref().expect("written");
    assert!(!written.halves);
    &written.words
}

/// The singles written of target `target`.
fn floats(shaded: &Shaded, target: usize) -> Vec<[f32; N]> {
    words(shaded, target)
        .iter()
        .map(|word| word.map(f32::from_bits))
        .collect()
}

/// A varying of each kind at its own location, stored as one colour.
fn varying_kinds() -> String {
    Stage {
        interface: "%smooth %linear %centroid %flat %colour",
        decorations: "OpDecorate %smooth Location 0
OpDecorate %linear Location 1
OpDecorate %linear NoPerspective
OpDecorate %centroid Location 2
OpDecorate %centroid Centroid
OpDecorate %flat Location 3
OpDecorate %flat Flat
OpDecorate %colour Location 0",
        decls: "%smooth = OpVariable %if Input
%linear = OpVariable %if Input
%centroid = OpVariable %if Input
%flat = OpVariable %iu Input
%colour = OpVariable %o4 Output",
        body: "%a = OpLoad %float %smooth
%b = OpLoad %float %linear
%c = OpLoad %float %centroid
%n = OpLoad %uint %flat
%d = OpConvertUToF %float %n
%all = OpCompositeConstruct %v4 %a %b %c %d
OpStore %colour %all",
        ..Stage::default()
    }
    .text()
}

#[test]
fn each_varying_is_interpolated_as_it_is_declared() {
    let program = compiled(&varying_kinds(), &WORDS);
    let varying = |location, interpolation, centroid| Varying {
        location,
        component: 0,
        interpolation,
        centroid,
    };
    assert_eq!(
        form(&program),
        &FragmentForm {
            varyings: vec![
                varying(0, Interpolation::Smooth, false),
                varying(1, Interpolation::NoPerspective, false),
                varying(2, Interpolation::Smooth, true),
                varying(3, Interpolation::Flat, false),
            ],
            point_place: false,
            centre_w: true,
            quads: false,
            tests: Tests::Early,
        }
    );
    let mut batch = quads();
    batch.centre_w = each(|lane| if lane < 8.0 { 0.5 } else { 4.0 });
    batch.centroid_w = each(|lane| if lane < 8.0 { 2.0 } else { 0.25 });
    let smooth = each(|lane| lane * 3.0 - 7.0);
    let linear = each(|lane| lane * 0.5);
    let centroid = each(|lane| 100.0 - lane);
    batch.varyings = vec![
        component(smooth, batch.centre_w, 2.0),
        component(linear, [1.0; N], -8.0),
        component(centroid, batch.centroid_w, 64.0),
        // A flat value's bits are its constant's, whatever its slope.
        ([f32::NAN; N], [7; N]),
    ];
    let shaded = shaded(&program, &batch);
    assert_eq!(
        words(&shaded, 0),
        [smooth, linear, centroid, [7.0; N]].map(bits),
        "each by its own W, or none"
    );
    assert_eq!(shaded.depth, None, "the hardware tests what cannot change");
    assert_eq!(shaded.coverage, [1; N]);
}

#[test]
fn a_program_reading_no_centre_w_asks_for_none() {
    let flat = Stage {
        interface: "%flat %colour",
        decorations: "OpDecorate %flat Location 5
OpDecorate %flat Component 2
OpDecorate %flat Flat
OpDecorate %colour Location 0",
        decls: "%flat = OpVariable %if Input
%colour = OpVariable %of Output",
        body: "%a = OpLoad %float %flat
OpStore %colour %a",
        ..Stage::default()
    };
    let program = compiled(&flat.text(), &writing(Pixel::Words(1)));
    let form = form(&program);
    assert!(!form.centre_w);
    assert_eq!(
        (form.varyings[0].location, form.varyings[0].component),
        (5, 2)
    );
}

/// Sixteen locations of four components, each scaled by its own number and
/// summed from the last to the first, then scaled by the fragment's depth over
/// its W.
fn every_varying() -> String {
    let mut decorations =
        String::from("OpDecorate %colour Location 0\nOpDecorate %coord BuiltIn FragCoord\n");
    let mut decls =
        String::from("%colour = OpVariable %of Output\n%coord = OpVariable %i4 Input\n");
    let mut body = String::new();
    let mut interface = String::from("%colour %coord");
    for k in 0..16 {
        let _ = writeln!(decorations, "OpDecorate %in{k} Location {k}");
        let _ = write!(
            decls,
            "%in{k} = OpVariable %i4 Input\n%k{k} = OpConstant %float {}.0\n",
            k + 1
        );
        let _ = write!(interface, " %in{k}");
        let _ = write!(
            body,
            "%l{k} = OpLoad %v4 %in{k}\n%s{k} = OpVectorTimesScalar %v4 %l{k} %k{k}\n"
        );
    }
    let mut sum = String::from("%s15");
    for k in (0..15).rev() {
        let _ = writeln!(body, "%t{k} = OpFAdd %v4 {sum} %s{k}");
        sum = format!("%t{k}");
    }
    let _ = write!(
        body,
        "%x = OpCompositeExtract %float {sum} 0
%y = OpCompositeExtract %float {sum} 1
%z = OpCompositeExtract %float {sum} 2
%w = OpCompositeExtract %float {sum} 3
%xy = OpFAdd %float %x %y
%zw = OpFAdd %float %z %w
%all = OpFAdd %float %xy %zw
%at = OpLoad %v4 %coord
%deep = OpCompositeExtract %float %at 2
%over = OpCompositeExtract %float %at 3
%by = OpFMul %float %deep %over
%scaled = OpFMul %float %all %by
OpStore %colour %scaled"
    );
    Stage {
        interface: &interface,
        decorations: &decorations,
        decls: &decls,
        body: &body,
        ..Stage::default()
    }
    .text()
}

/// The most varyings are more than a thread's registers hold beside what
/// interpolates them, so some are spilled between one load and the next.
#[test]
fn varyings_past_the_registers_are_spilled_and_still_loaded_in_turn() {
    let program = compiled(&every_varying(), &writing(Pixel::Words(1)));
    assert_eq!(form(&program).varyings.len(), 64);
    assert!(program.scratch_bytes > 0, "spilled");
    let mut batch = quads();
    let mut expected = [0.0f32; N];
    for k in 0..64u8 {
        let values = each(|lane| lane + f32::from(k));
        batch.varyings.push(component(values, [1.0; N], 1.0));
        for (sum, value) in expected.iter_mut().zip(values) {
            *sum += value * f32::from(k / 4 + 1);
        }
    }
    // A quarter deep, its W one.
    let expected = expected.map(|sum| sum * 0.25);
    assert_eq!(words(&shaded(&program, &batch), 0), [bits(expected)]);
}

#[test]
fn a_fragment_is_told_where_it_lies_how_it_faces_and_what_is_covered() {
    let places = Stage {
        interface: "%coord %front %mask %first %second",
        decorations: "OpDecorate %coord BuiltIn FragCoord
OpDecorate %front BuiltIn FrontFacing
OpDecorate %mask BuiltIn SampleMask
OpDecorate %mask Flat
OpDecorate %first Location 0
OpDecorate %second Location 1",
        decls: "%masks = OpTypeArray %int %u1
%pmasks = OpTypePointer Input %masks
%coord = OpVariable %i4 Input
%front = OpVariable %ib Input
%mask = OpVariable %pmasks Input
%first = OpVariable %o4 Output
%second = OpVariable %o4u Output",
        body: "%at = OpLoad %v4 %coord
OpStore %first %at
%faces = OpLoad %bool %front
%facing = OpSelect %uint %faces %u1 %u0
%pm = OpAccessChain %ii %mask %u0
%m = OpLoad %int %pm
%covered = OpBitcast %uint %m
%two = OpCompositeConstruct %v4u %facing %covered %u0 %u0
OpStore %second %two",
        ..Stage::default()
    };
    for multisample in [false, true] {
        let setting = FragmentSetting {
            targets: [Some(Pixel::Words(4)), Some(Pixel::Words(2)), None, None],
            multisample,
            ..WORDS
        };
        let program = compiled(&places.text(), &setting);
        assert!(form(&program).centre_w);
        // What tests leave of the coverage read may only be what they are
        // given after.
        let tests = if multisample {
            Tests::Late { own: false }
        } else {
            Tests::Early
        };
        assert_eq!(form(&program).tests, tests);
        let mut batch = quads();
        batch.centre_w = each(|lane| if lane < 4.0 { 0.5 } else { 2.0 });
        batch.depth = each(|lane| lane / 16.0);
        batch.back = core::array::from_fn(|lane| lane >= 8);
        batch.coverage = core::array::from_fn(|lane| match lane {
            0 => 0,
            1 => 0b0101,
            _ => 0b1111,
        });
        let shaded = shaded(&program, &batch);
        let pixel = |at: u32| f32::from(u16::try_from(at).expect("small")) + 0.5;
        let place = [
            batch.pixels.map(|(x, _)| pixel(x)),
            batch.pixels.map(|(_, y)| pixel(y)),
            batch.depth,
            batch.centre_w.map(|w| 1.0 / w),
        ];
        assert_eq!(words(&shaded, 0), place.map(bits));
        let told = &shaded.colours[1].as_ref().expect("written").words;
        assert_eq!(told[0], core::array::from_fn(|lane| u32::from(lane < 8)));
        let samples = batch.coverage.map(|samples| {
            if multisample {
                u32::from(samples)
            } else {
                u32::from(samples != 0)
            }
        });
        assert_eq!(told[1], samples);
    }
}

/// A fragment's place converted to an integer, signed or not and however it was copied,
/// is the column or row the hardware counts, no conversion made; and one computed from it
/// is converted as any float is.
#[test]
fn a_fragment_s_column_and_row_are_what_its_place_truncates_to() {
    let stage = |place: &str| {
        Stage {
            interface: "%coord %first",
            decorations: "OpDecorate %coord BuiltIn FragCoord\nOpDecorate %first Location 0",
            decls: "%coord = OpVariable %i4 Input\n%first = OpVariable %o4u Output",
            body: "%at = OpLoad %v4 %coord
%column = OpCompositeExtract %float %at 0
%row = OpCompositeExtract %float %at 1
%turned = OpVectorShuffle %v2 %at %at 1 0
PLACE
%x = OpConvertFToS %int %across
%y = OpConvertFToU %uint %down
%xw = OpBitcast %uint %x
%two = OpCompositeConstruct %v4u %xw %y %u0 %u0
OpStore %first %two",
            ..Stage::default()
        }
        .text()
        .replace("PLACE", place)
    };
    let counted = |program: &Program| {
        let made = listing(program, program.code.len(), usize::MAX);
        [" xcd ", " ycd ", "fcmp"].map(|op| made.contains(op))
    };
    let batch = quads();
    let copied = "%across = OpCopyObject %float %column\n%down = OpCopyObject %float %row";
    let turned = "%across = OpCompositeExtract %float %turned 1
%down = OpCompositeExtract %float %turned 0";
    let past = "%across = OpFAdd %float %column %f1\n%down = OpFAdd %float %row %f1";
    for (place, by, own) in [(copied, 0, true), (turned, 0, true), (past, 1, false)] {
        let program = compiled(&stage(place), &writing(Pixel::Words(2)));
        assert_eq!(counted(&program), [own, own, !own], "{place}");
        let shaded = shaded(&program, &batch);
        let expected = [
            batch.pixels.map(|(x, _)| x + by),
            batch.pixels.map(|(_, y)| y + by),
        ];
        assert_eq!(words(&shaded, 0), expected, "{place}");
    }
}

/// A point's place comes ahead of its varyings, its row counted up from its
/// square's lower edge and given counted down; what draws no points has none,
/// and is given nought.
#[test]
fn a_point_s_place_is_loaded_only_where_points_are_drawn() {
    let points = Stage {
        interface: "%place %tint %colour",
        decorations: "OpDecorate %place BuiltIn PointCoord
OpDecorate %tint Location 0
OpDecorate %colour Location 0",
        decls: "%place = OpVariable %i2 Input
%tint = OpVariable %if Input
%colour = OpVariable %o3 Output",
        body: "%at = OpLoad %v2 %place
%by = OpLoad %float %tint
%all = OpCompositeConstruct %v3 %at %by
OpStore %colour %all",
        ..Stage::default()
    };
    let across = each(|lane| lane / 16.0);
    let up = each(|lane| lane / 32.0);
    let down = up.map(|up| 1.0 - up);
    let tint = each(|lane| lane * lane);
    let at = |values| component(values, [1.0; N], 0.5);
    for drawn in [true, false] {
        let setting = FragmentSetting {
            points: drawn,
            ..writing(Pixel::Words(3))
        };
        let program = compiled(&points.text(), &setting);
        assert_eq!(form(&program).point_place, drawn);
        assert_eq!(form(&program).varyings.len(), 1);
        let mut batch = quads();
        let place = if drawn {
            batch.varyings = vec![at(across), at(up), at(tint)];
            [across, down]
        } else {
            batch.varyings = vec![at(tint)];
            [[0.0; N]; 2]
        };
        let shaded = shaded(&program, &batch);
        assert_eq!(words(&shaded, 0), [place[0], place[1], tint].map(bits));
    }
}

/// A fragment stage discarding where its varying is below one, inside a
/// branch only lanes of a varying below two take, then storing the varying.
fn discarding(modes: &str) -> String {
    Stage {
        interface: "%level %colour",
        modes,
        decorations: "OpDecorate %level Location 0
OpDecorate %colour Location 0",
        decls: "%level = OpVariable %if Input
%colour = OpVariable %of Output
%f2 = OpConstant %float 2.0",
        body: "%v = OpLoad %float %level
%low = OpFOrdLessThan %bool %v %f2
OpSelectionMerge %after None
OpBranchConditional %low %inner %after
%inner = OpLabel
%lower = OpFOrdLessThan %bool %v %f1
OpSelectionMerge %kept None
OpBranchConditional %lower %gone %kept
%gone = OpLabel
OpKill
%kept = OpLabel
OpBranch %after
%after = OpLabel
OpStore %colour %v",
        ..Stage::default()
    }
    .text()
}

#[test]
fn a_discarded_fragment_is_written_nowhere() {
    let program = compiled(&discarding(""), &writing(Pixel::Words(1)));
    assert_eq!(form(&program).tests, Tests::Late { own: false });
    let mut batch = quads();
    let level = each(|lane| lane / 4.0);
    batch.varyings = vec![component(level, [1.0; N], 0.0)];
    batch.coverage[15] = 0;
    let written = shaded(&program, &batch);
    let kept = core::array::from_fn(|lane| u8::from((4..15).contains(&lane)));
    assert_eq!(written.coverage, kept);
    assert_eq!(
        written.depth,
        Some(None),
        "its primitive's, once it is known"
    );
    let colour = floats(&written, 0)[0];
    for lane in 4..15 {
        assert!((colour[lane] - level[lane]).abs() < f32::EPSILON);
    }
    // Tests asked for before shading leave their depth to the hardware, and
    // the discard the colour alone.
    let early = "OpExecutionMode %main EarlyFragmentTests";
    let program = compiled(&discarding(early), &writing(Pixel::Words(1)));
    assert_eq!(form(&program).tests, Tests::First);
    let written = shaded(&program, &batch);
    assert_eq!((written.coverage, written.depth), (kept, None));
    // So does a stage whose tests leave what they test as it was, which then
    // tells nothing of when they were made.
    let kept_as_it_was = FragmentSetting {
        tests_write: false,
        ..writing(Pixel::Words(1))
    };
    for mode in ["", early] {
        let program = compiled(&discarding(mode), &kept_as_it_was);
        assert_eq!(form(&program).tests, Tests::Early);
        let written = shaded(&program, &batch);
        assert_eq!((written.coverage, written.depth), (kept, None));
    }
}

/// A fragment dropped by what it looked up, as a cut-out's is, its coverage narrowed with
/// little left to do but write it.
#[test]
fn a_fragment_dropped_by_what_it_loaded_is_written_nowhere() {
    let early = "OpExecutionMode %main EarlyFragmentTests";
    let words: Vec<u32> = (0..16u8)
        .map(|lane| (f32::from(lane) / 4.0).to_bits())
        .collect();
    let mut batch = quads();
    batch.coverage[15] = 0;
    let number = |lane| u32::try_from(lane).expect("small");
    batch.varyings = vec![([0.0; N], core::array::from_fn(number))];
    let level = each(|lane| lane / 4.0);
    let kept: [u8; N] = core::array::from_fn(|lane| u8::from((4..15).contains(&lane)));
    for (channels, of) in [(1, "%of"), (2, "%o2"), (4, "%o4")] {
        let value = match channels {
            1 => String::from("%value = OpFMul %float %v %f1"),
            2 => String::from("%value = OpCompositeConstruct %v2 %v %v"),
            _ => String::from("%value = OpCompositeConstruct %v4 %v %v %v %v"),
        };
        for (modes, tests_write) in [("", true), ("", false), (early, true), (early, false)] {
            let text = Stage {
                interface: "%number %colour %buf",
                modes,
                decorations: &format!(
                    "{}OpDecorate %number Location 0
OpDecorate %number Flat
OpDecorate %colour Location 0",
                    BUFFER.0
                ),
                decls: &format!(
                    "{}%number = OpVariable %iu Input
%colour = OpVariable {of} Output",
                    BUFFER.1
                ),
                body: &format!(
                    "%k = OpLoad %uint %number
%p = OpAccessChain %pword %buf %u0 %k
%word = OpLoad %uint %p
%v = OpBitcast %float %word
%lower = OpFOrdLessThan %bool %v %f1
OpSelectionMerge %kept None
OpBranchConditional %lower %gone %kept
%gone = OpLabel
OpKill
%kept = OpLabel
{value}
OpStore %colour %value"
                ),
                ..Stage::default()
            }
            .text();
            for pixel in [
                Pixel::Words(channels),
                Pixel::Halves {
                    four: channels == 4,
                },
            ] {
                let setting = FragmentSetting {
                    tests_write,
                    ..writing(pixel)
                };
                let program = try_compiled(&text, &setting).unwrap_or_else(|refusal| {
                    panic!("{pixel:?} {modes:?} {tests_write}: {refusal:?}")
                });
                let (written, _) = shaded_over(&program, &batch, &[&words]);
                assert_eq!(written.coverage, kept, "{pixel:?} {modes:?} {tests_write}");
                let colour = written.colours[0].as_ref().expect("written");
                let first = colour.words[0];
                for lane in 4..15 {
                    let got = if colour.halves {
                        from_half((first[lane] & 0xffff) as u16)
                    } else {
                        f32::from_bits(first[lane])
                    };
                    assert_eq!(got.to_bits(), level[lane].to_bits(), "{pixel:?} {lane}");
                }
            }
        }
    }
}

/// A stage giving its varying as its colour, once what `dropped` runs of it has.
fn cut_out(dropped: &str) -> String {
    Stage {
        interface: "%level %colour",
        decorations: "OpDecorate %level Location 0
OpDecorate %colour Location 0",
        decls: "%level = OpVariable %if Input
%colour = OpVariable %of Output
%u9 = OpConstant %uint 9",
        body: &format!(
            "%v = OpLoad %float %level
%lower = OpFOrdLessThan %bool %v %f1
%higher = OpFOrdGreaterThanEqual %bool %v %f1
{dropped}
OpStore %colour %v"
        ),
        ..Stage::default()
    }
    .text()
}

/// The fragments of a varying below one dropped, by a choice of either sense.
const DROPPED: [&str; 2] = [
    "OpSelectionMerge %kept None
OpBranchConditional %lower %gone %kept
%gone = OpLabel
OpKill
%kept = OpLabel",
    "OpSelectionMerge %kept None
OpBranchConditional %higher %kept %gone
%gone = OpLabel
OpKill
%kept = OpLabel",
];

/// Fragments discarded run on covering nothing: a discard takes its test, its narrowing and
/// a switch of threads past them, whose immediates no switch is raised beside, and nothing
/// after it is made for some lanes alone.
#[test]
fn a_discard_parts_no_lanes() {
    let setting = FragmentSetting {
        tests_write: false,
        ..writing(Pixel::Words(1))
    };
    let plain = compiled(&cut_out(""), &setting).code.len();
    let level = each(|lane| lane / 4.0);
    let mut batch = quads();
    batch.varyings = vec![component(level, [1.0; N], 0.0)];
    let kept = core::array::from_fn(|lane| u8::from(lane >= 4));
    for dropped in DROPPED {
        let program = compiled(&cut_out(dropped), &setting);
        let more = program.code.len() - plain;
        assert!(
            more <= 5,
            "{more} more:\n{}",
            listing(&program, program.code.len() - 1, usize::MAX)
        );
        let written = shaded(&program, &batch);
        assert_eq!(written.coverage, kept, "{dropped}");
        let colour = floats(&written, 0)[0];
        assert_eq!(bits(colour)[4..], bits(level)[4..], "{dropped}");
    }
}

/// A batch whose every fragment is discarded has no vote, so a loop its lanes go round
/// together after that is left by none: it ends nonetheless.
#[test]
fn a_batch_discarded_whole_ends_the_loops_after_it() {
    let looped = "%flag = OpAccessChain %ppu %push %u0
%first = OpLoad %uint %flag
%leaves = OpIEqual %bool %first %u0
OpBranch %head
%head = OpLabel
OpLoopMerge %done %turn None
OpBranchConditional %leaves %done %turn
%turn = OpLabel
OpBranch %head
%done = OpLabel";
    for dropped in DROPPED {
        let text = cut_out(&format!("{dropped}\n{looped}"))
            .replace("%level %colour", "%level %colour %push")
            .replace(
                "OpDecorate %level Location 0\n",
                "OpDecorate %level Location 0
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0\n",
            )
            .replace(
                "%level = OpVariable %if Input\n",
                "%level = OpVariable %if Input
%block = OpTypeStruct %uint
%pblock = OpTypePointer PushConstant %block
%ppu = OpTypePointer PushConstant %uint
%push = OpVariable %pblock PushConstant\n",
            );
        let program = compiled(&text, &writing(Pixel::Words(1)));
        for (level, kept) in [(0.5, 0), (2.0, 1)] {
            let mut batch = quads();
            batch.varyings = vec![component([level; N], [1.0; N], 0.0)];
            let (mut memory, supply, _) = supplied(&program, &[]);
            let supply = Supply {
                push: vec![0],
                ..supply
            };
            let written = run_fragments(&program, &mut memory, &supply, &batch);
            let written = written.unwrap_or_else(|fault| {
                let end = program.code.len() - 1;
                panic!("{fault:?}:\n{}", listing(&program, end, usize::MAX))
            });
            assert_eq!(written.coverage, [kept; N], "{dropped}");
        }
    }
}

/// A loop each lane leaves by being discarded ends once the last has.
#[test]
fn a_loop_left_by_a_discard_alone_ends() {
    let looped = "OpBranch %before
%before = OpLabel
OpBranch %head
%head = OpLabel
%i = OpPhi %uint %u0 %before %more %head
%more = OpIAdd %uint %i %u1
%counted = OpConvertUToF %float %more
%past = OpFOrdGreaterThan %bool %counted %v
OpLoopMerge %gone %head None
OpBranchConditional %past %gone %head
%gone = OpLabel
OpKill
%never = OpLabel";
    let program = compiled(&cut_out(looped), &writing(Pixel::Words(1)));
    let mut batch = quads();
    batch.varyings = vec![component(each(|lane| lane), [1.0; N], 0.0)];
    assert_eq!(shaded(&program, &batch).coverage, [0; N]);
}

/// Of lanes a choice has parted, those that come to a discard alone are discarded by it,
/// whatever its condition is of the rest.
#[test]
fn a_discard_among_parted_lanes_is_theirs_alone() {
    let nested = "%u9f = OpConvertUToF %float %u9
%high = OpFOrdGreaterThan %bool %v %u9f
OpSelectionMerge %out None
OpBranchConditional %high %in %out
%in = OpLabel
%twice = OpFMul %float %v %v
%far = OpFOrdGreaterThanEqual %bool %twice %f0
OpSelectionMerge %kept None
OpBranchConditional %far %gone %kept
%gone = OpLabel
OpKill
%kept = OpLabel
OpBranch %out
%out = OpLabel";
    let program = compiled(&cut_out(nested), &writing(Pixel::Words(1)));
    let mut batch = quads();
    batch.varyings = vec![component(each(|lane| lane), [1.0; N], 0.0)];
    let kept = core::array::from_fn(|lane| u8::from(lane <= 9));
    assert_eq!(shaded(&program, &batch).coverage, kept);
}

#[test]
fn every_fragment_discarded_together_still_ends_its_thread() {
    let uniform = Stage {
        interface: "%colour",
        decorations: "OpDecorate %colour Location 0",
        decls: "%colour = OpVariable %of Output",
        body: "OpStore %colour %f1
OpKill
%never = OpLabel",
        ..Stage::default()
    };
    let program = compiled(&uniform.text(), &writing(Pixel::Halves { four: false }));
    let written = shaded(&program, &quads());
    assert_eq!(written.coverage, [0; N]);
    assert_eq!(written.depth, Some(None));
}

/// Derivatives of the squares of a fragment's place, and the magnitudes of
/// both together.
#[test]
fn a_derivative_subtracts_the_lanes_of_a_quad_a_row_and_a_column_at_a_time() {
    let squares = Stage {
        capabilities: "OpCapability DerivativeControl",
        interface: "%coord %colour",
        decorations: "OpDecorate %coord BuiltIn FragCoord
OpDecorate %colour Location 0",
        decls: "%coord = OpVariable %i4 Input
%colour = OpVariable %o4 Output",
        body: "%at = OpLoad %v4 %coord
%x = OpCompositeExtract %float %at 0
%y = OpCompositeExtract %float %at 1
%xx = OpFMul %float %x %x
%yy = OpFMul %float %y %y
%yn = OpFNegate %float %yy
%s = OpFAdd %float %xx %yn
%dx = OpDPdx %float %s
%dy = OpDPdyFine %float %s
%dw = OpFwidthCoarse %float %s
%all = OpCompositeConstruct %v4 %dx %dy %dw %f0
OpStore %colour %all",
        ..Stage::default()
    };
    let program = compiled(&squares.text(), &WORDS);
    assert!(form(&program).quads);
    let mut batch = quads();
    // One lane of the first quad covered, and none of the last.
    batch.coverage = core::array::from_fn(|lane| u8::from(lane == 3 || (4..12).contains(&lane)));
    let shaded = shaded(&program, &batch);
    let colour = floats(&shaded, 0);
    let square = |at: u32| {
        let at = f32::from(u16::try_from(at).expect("small")) + 0.5;
        at * at
    };
    for (lane, &(x, y)) in batch.pixels.iter().enumerate() {
        let (left, top) = (x & !1, y & !1);
        let across = square(left + 1) - square(left);
        let down = square(top) - square(top + 1);
        let expected = [across, down, across.abs() + down.abs()];
        for (channel, want) in expected.into_iter().enumerate() {
            let got = colour[channel][lane];
            assert!(
                (got - want).abs() < f32::EPSILON,
                "lane {lane}: {got} {want}"
            );
        }
    }
}

/// A storage buffer of words at binding 0, read and written at the lane's
/// own number.
const BUFFER: (&str, &str) = (
    "OpDecorate %words ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 0
",
    "%words = OpTypeRuntimeArray %uint
%block = OpTypeStruct %words
%pblock = OpTypePointer StorageBuffer %block
%buf = OpVariable %pblock StorageBuffer
%pword = OpTypePointer StorageBuffer %uint
",
);

/// What a lane beside a covered one of its quad reads is what its own place
/// holds, so a derivative of it is the quad's; what it writes is nothing, and
/// an atomic answers it nought.
#[test]
fn a_helper_lane_reads_what_its_quad_needs_and_writes_nothing() {
    let decorations = format!(
        "{}OpDecorate %number Location 0
OpDecorate %number Flat
OpDecorate %helper BuiltIn HelperInvocation
OpDecorate %colour Location 0",
        BUFFER.0
    );
    let decls = format!(
        "{}%number = OpVariable %iu Input
%helper = OpVariable %ib Input
%colour = OpVariable %o4 Output
%u16 = OpConstant %uint 16
%u32 = OpConstant %uint 32
%u100 = OpConstant %uint 100",
        BUFFER.1
    );
    let fragment = Stage {
        interface: "%number %helper %colour %buf",
        decorations: &decorations,
        decls: &decls,
        body: "%n = OpLoad %uint %number
%from = OpAccessChain %pword %buf %u0 %n
%word = OpLoad %uint %from
%value = OpConvertUToF %float %word
%dx = OpDPdx %float %value
%at = OpIAdd %uint %n %u16
%to = OpAccessChain %pword %buf %u0 %at
OpStore %to %u100
%count = OpAccessChain %pword %buf %u0 %u32
%old = OpAtomicIAdd %uint %count %u1 %u0 %u1
%was = OpConvertUToF %float %old
%dold = OpDPdy %float %was
%help = OpLoad %bool %helper
%h = OpSelect %float %help %f1 %f0
%dhelp = OpDPdx %float %h
%all = OpCompositeConstruct %v4 %dx %dold %dhelp %was
OpStore %colour %all",
        ..Stage::default()
    };
    let program = compiled(&fragment.text(), &WORDS);
    assert_eq!(form(&program).tests, Tests::Late { own: false });
    let mut batch = quads();
    batch.coverage = [0; N];
    // The first quad's last lane, and the second's first two.
    let covered = [3usize, 4, 5];
    for lane in covered {
        batch.coverage[lane] = 1;
    }
    batch.varyings = vec![(
        [0.0; N],
        core::array::from_fn(|lane| u32::try_from(lane).expect("small")),
    )];
    let mut words: Vec<u32> = (0..16).map(|k| k * k).collect();
    words.resize(33, 0);
    words[32] = 7;
    let (shaded, held) = shaded_over(&program, &batch, &[&words]);
    let mut expected = words.clone();
    for lane in covered {
        expected[16 + lane] = 100;
    }
    expected[32] = 7 + 3;
    assert_eq!(held[0], expected, "covered lanes alone write");
    let colour = floats(&shaded, 0);
    // Lanes 2 and 3 hold the squares 4 and 9, lanes 4 and 5 the squares 16
    // and 25.
    let of = |channel: usize| [3, 4, 5].map(|lane| colour[channel][lane]);
    assert_eq!(bits(of(0)), bits([5.0, 9.0, 9.0]));
    // An atomic answers its covered lanes what the word held, in turn, and
    // the lane above or below them nought.
    assert_eq!(bits(of(3)), bits([7.0, 8.0, 9.0]));
    assert_eq!(bits(of(1)), bits([7.0, -8.0, -9.0]));
    // Lane 2 helps lane 3; lanes 4 and 5 are both covered.
    assert_eq!(bits(of(2))[..2], bits([-1.0, 0.0]));
}

/// Fragments discarded between two sums over the batch count in the first alone, and a word
/// the rest load after is summed of them alone, whatever those gone were left holding. What
/// tells the lanes apart is asked again once some are gone.
#[test]
fn fragments_discarded_between_two_sums_are_in_the_first_alone() {
    let decorations = format!(
        "{}OpDecorate %number Location 0\nOpDecorate %number Flat\n\
         OpDecorate %colour Location 0",
        BUFFER.0
    );
    let decls = format!(
        "{}%number = OpVariable %iu Input\n%colour = OpVariable %o4u Output",
        BUFFER.1
    );
    let fragment = Stage {
        capabilities: "OpCapability GroupNonUniform\nOpCapability GroupNonUniformArithmetic",
        interface: "%number %colour %buf",
        decorations: &decorations,
        decls: &decls,
        body: "%n = OpLoad %uint %number
%before = OpGroupNonUniformIAdd %uint %u3 Reduce %n
%third = OpUMod %uint %n %u3
%goes = OpIEqual %bool %third %u0
OpSelectionMerge %stays None
OpBranchConditional %goes %out %stays
%out = OpLabel
OpKill
%stays = OpLabel
%from = OpAccessChain %pword %buf %u0 %n
%word = OpLoad %uint %from
%after = OpGroupNonUniformIAdd %uint %u3 Reduce %word
%all = OpCompositeConstruct %v4u %before %word %after %n
OpStore %colour %all",
        ..Stage::default()
    };
    let program = compiled(&fragment.text(), &WORDS);
    let buffer: Vec<u32> = (0..16).map(|k| k * k + 100).collect();
    let mut batch = quads();
    batch.coverage = core::array::from_fn(|lane| u8::from(lane % 5 != 1));
    let number = |lane: usize| u32::try_from(lane).expect("small");
    batch.varyings = vec![([0.0; N], core::array::from_fn(number))];
    let covered = |lane: &usize| batch.coverage[*lane] != 0;
    let kept = |lane: &usize| covered(lane) && !lane.is_multiple_of(3);
    let before: u32 = (0..N).filter(covered).map(number).sum();
    let after: u32 = (0..N).filter(kept).map(|lane| buffer[lane]).sum();
    for leftover in [0, 1, 0x7fba_dbad] {
        let (mut memory, supply, _) = supplied(&program, &[&buffer]);
        let supply = Supply { leftover, ..supply };
        let shaded = run_fragments(&program, &mut memory, &supply, &batch).expect("shaded");
        let words = words(&shaded, 0);
        for lane in (0..N).filter(kept) {
            let got: Vec<u32> = words.iter().map(|word| word[lane]).collect();
            assert_eq!(got, [before, buffer[lane], after, number(lane)], "{lane}");
        }
        let left = shaded.coverage.map(|samples| samples != 0);
        assert_eq!(left, core::array::from_fn(|lane| kept(&lane)));
    }
}

/// An atomic load is an atomic: a helper lane makes none and reads nought,
/// where a plain load reads it what is there.
#[test]
fn a_helper_lane_s_atomic_load_reads_nought() {
    let decorations = format!(
        "{}OpDecorate %number Location 0
OpDecorate %number Flat
OpDecorate %colour Location 0",
        BUFFER.0
    );
    let decls = format!(
        "{}%number = OpVariable %iu Input
%colour = OpVariable %o2 Output",
        BUFFER.1
    );
    let fragment = Stage {
        interface: "%number %colour %buf",
        decorations: &decorations,
        decls: &decls,
        body: "%n = OpLoad %uint %number
%from = OpAccessChain %pword %buf %u0 %n
%word = OpLoad %uint %from
%loaded = OpConvertUToF %float %word
%a = OpDPdx %float %loaded
%atom = OpAtomicLoad %uint %from %u1 %u0
%asked = OpConvertUToF %float %atom
%b = OpDPdx %float %asked
%both = OpCompositeConstruct %v2 %a %b
OpStore %colour %both",
        ..Stage::default()
    };
    let program = compiled(&fragment.text(), &writing(Pixel::Words(2)));
    let mut batch = quads();
    // The first of each row of each quad.
    batch.coverage = core::array::from_fn(|lane| u8::from(lane % 2 == 0));
    batch.varyings = vec![(
        [0.0; N],
        core::array::from_fn(|lane| u32::try_from(lane).expect("small")),
    )];
    let words: Vec<u32> = (0..16).map(|k| 100 + k * k).collect();
    let (shaded, _) = shaded_over(&program, &batch, &[&words]);
    let colour = floats(&shaded, 0);
    let held = each(|lane| 100.0 + lane * lane);
    for lane in (0..N).step_by(2) {
        let rates = [held[lane + 1] - held[lane], -held[lane]];
        let got = [colour[0][lane], colour[1][lane]];
        assert_eq!(bits(got), bits(rates), "lane {lane}");
    }
}

/// A stage of four outputs unlike in number and kind.
fn targets() -> String {
    Stage {
        interface: "%a %b %c %d %tint",
        decorations: "OpDecorate %a Location 0
OpDecorate %b Location 1
OpDecorate %c Location 2
OpDecorate %d Location 3
OpDecorate %tint Location 0",
        decls: "%a = OpVariable %o4 Output
%b = OpVariable %ou Output
%c = OpVariable %o2 Output
%d = OpVariable %of Output
%tint = OpVariable %if Input
%f3 = OpConstant %float 3.0
%k = OpConstant %uint 123456789",
        body: "%v = OpLoad %float %tint
%w = OpFMul %float %v %f3
%four = OpCompositeConstruct %v4 %v %w %f1 %v
OpStore %a %four
OpStore %b %k
%two = OpCompositeConstruct %v2 %w %v
OpStore %c %two
OpStore %d %w",
        ..Stage::default()
    }
    .text()
}

#[test]
fn each_target_is_written_as_its_pipeline_has_it() {
    let setting = FragmentSetting {
        targets: [
            Some(Pixel::Halves { four: true }),
            Some(Pixel::Words(1)),
            Some(Pixel::Halves { four: false }),
            Some(Pixel::Words(3)),
        ],
        ..WORDS
    };
    let program = compiled(&targets(), &setting);
    let mut batch = quads();
    let tint = each(|lane| lane / 7.0);
    batch.varyings = vec![component(tint, [1.0; N], 0.0)];
    let shaded = shaded(&program, &batch);
    let halves = |low: [f32; N], high: [f32; N]| -> Lanes {
        core::array::from_fn(|lane| {
            u32::from(to_half(low[lane])) | u32::from(to_half(high[lane])) << 16
        })
    };
    let trebled = tint.map(|v| v * 3.0);
    let written = |target: usize| {
        let written = shaded.colours[target].as_ref().expect("written");
        (written.halves, written.words.clone())
    };
    assert_eq!(
        written(0),
        (true, vec![halves(tint, trebled), halves([1.0; N], tint)])
    );
    assert_eq!(written(1), (false, vec![[123_456_789; N]]));
    assert_eq!(written(2), (true, vec![halves(trebled, tint)]));
    // A channel its stage writes nothing of is written nought.
    let bits = trebled.map(f32::to_bits);
    assert_eq!(written(3), (false, vec![bits, [0; N], [0; N]]));
    // The first target's halves are the tile's own default.
    let configured =
        |uniform: &&Uniform| matches!(uniform, Uniform::Constant(word) if *word >= 0xffff_ff00);
    assert_eq!(program.uniforms.iter().filter(configured).count(), 3);
}

/// What a stage of 16-bit inputs and outputs adds to its own.
const NARROW: &str = "OpCapability StorageInputOutput16";

/// A stage writing a half interpolated each way to one target, and a 16-bit
/// integer of each sign to one each.
fn crossed() -> String {
    Stage {
        capabilities: NARROW,
        interface: "%smooth %linear %flat %signed %counted %colour %below %above",
        decorations: "OpDecorate %smooth Location 0
OpDecorate %linear Location 1
OpDecorate %linear NoPerspective
OpDecorate %flat Location 2
OpDecorate %flat Flat
OpDecorate %signed Location 3
OpDecorate %signed Flat
OpDecorate %counted Location 4
OpDecorate %counted Flat
OpDecorate %colour Location 0
OpDecorate %below Location 1
OpDecorate %above Location 2",
        decls: "%half = OpTypeFloat 16
%short = OpTypeInt 16 1
%ushort = OpTypeInt 16 0
%v3half = OpTypeVector %half 3
%ih = OpTypePointer Input %half
%is = OpTypePointer Input %short
%ius = OpTypePointer Input %ushort
%o3h = OpTypePointer Output %v3half
%os = OpTypePointer Output %short
%ous = OpTypePointer Output %ushort
%smooth = OpVariable %ih Input
%linear = OpVariable %ih Input
%flat = OpVariable %ih Input
%signed = OpVariable %is Input
%counted = OpVariable %ius Input
%colour = OpVariable %o3h Output
%below = OpVariable %os Output
%above = OpVariable %ous Output",
        body: "%a = OpLoad %half %smooth
%b = OpLoad %half %linear
%c = OpLoad %half %flat
%s = OpLoad %short %signed
%u = OpLoad %ushort %counted
%part0 = OpAccessChain %oh %colour %u0
%part1 = OpAccessChain %oh %colour %u1
%part2 = OpAccessChain %oh %colour %u2
OpStore %part0 %a
OpStore %part1 %b
OpStore %part2 %c
OpStore %below %s
OpStore %above %u",
        ..Stage::default()
    }
    .text()
    .replace(
        "%os = OpTypePointer Output %short\n",
        "%os = OpTypePointer Output %short\n%oh = OpTypePointer Output %half\n",
    )
}

/// Halves interpolated each way are the nearest to what the hardware
/// interpolates of them as singles, and a colour is taken as the kind it is: a
/// half as its single or the tile's own half, a signed integer with its sign and
/// an unsigned one without.
#[test]
fn a_16_bit_value_crosses_a_fragment_stage_as_the_kind_it_is() {
    // Singles no half is, about each way one rounds.
    let smooth = each(|lane| (lane - 7.0) / 3.0);
    let linear = each(|lane| 1.0 + lane / 2048.0);
    let flat = each(|lane| lane * 0.25);
    let codes: Lanes = core::array::from_fn(|lane| [0x7fff, 0x8000, 0xfffe, 3][lane % 4]);
    let mut batch = quads();
    batch.centre_w = [0.5; N];
    batch.varyings = vec![
        component(smooth, batch.centre_w, 2.0),
        component(linear, [1.0; N], 0.0),
        ([0.0; N], bits(flat)),
        ([0.0; N], codes),
        ([0.0; N], codes),
    ];
    let nearest = |value: f32| u32::from(to_half(value));
    let single = |value: f32| from_half(to_half(value)).to_bits();
    let ones = Some(Pixel::Words(1));
    for (first, colour) in [
        (
            Pixel::Words(4),
            vec![
                smooth.map(single),
                linear.map(single),
                flat.map(single),
                [0; N],
            ],
        ),
        (
            Pixel::Halves { four: true },
            vec![
                core::array::from_fn(|at| nearest(smooth[at]) | nearest(linear[at]) << 16),
                flat.map(nearest),
            ],
        ),
    ] {
        let setting = FragmentSetting {
            targets: [Some(first), ones, ones, None],
            ..WORDS
        };
        let shaded = shaded(&compiled(&crossed(), &setting), &batch);
        let written = |target: usize| &shaded.colours[target].as_ref().expect("written").words;
        assert_eq!(*written(0), colour, "{first:?}");
        let signed = codes.map(|code| {
            if code >> 15 == 1 {
                code | 0xffff_0000
            } else {
                code
            }
        });
        assert_eq!(*written(1), [signed], "beside {first:?}");
        assert_eq!(*written(2), [codes], "beside {first:?}");
    }
}

/// Outputs of targets a pipeline does not draw into are dropped, with all
/// only they needed; a program left writing nothing leaves its tests to the
/// hardware as any does, and gives the tile the pixel its pipeline masks.
#[test]
fn a_program_computes_only_what_its_targets_take() {
    let one = FragmentSetting {
        targets: [None, Some(Pixel::Words(1)), None, None],
        ..WORDS
    };
    let program = compiled(&targets(), &one);
    assert!(form(&program).varyings.is_empty(), "its colour is constant");
    for halves in [false, true] {
        let none = FragmentSetting {
            targets: [None; 4],
            halves,
            ..WORDS
        };
        let program = compiled(&targets(), &none);
        assert_eq!(form(&program).tests, Tests::Early);
        let written = shaded(&program, &quads());
        assert_eq!(written.depth, None);
        masked(&written, halves);
        assert_eq!(
            program.code.len(),
            6,
            "two switches and the tile's one write"
        );
    }
}

/// A stage whose last work is the function unit's: one value in every channel.
fn ending_on(function: &str) -> String {
    Stage {
        interface: "%tint %colour",
        decorations: "OpDecorate %tint Location 0
OpDecorate %colour Location 0",
        decls: "%tint = OpVariable %if Input
%colour = OpVariable %o4 Output
%gamma = OpConstant %float 0.4545454680919647",
        body: &format!(
            "%v = OpLoad %float %tint
{function}
%all = OpCompositeConstruct %v4 %last %last %last %last
OpStore %colour %all"
        ),
        ..Stage::default()
    }
    .text()
    .replace(
        "OpMemoryModel Logical GLSL450",
        "%std = OpExtInstImport \"GLSL.std.450\"\nOpMemoryModel Logical GLSL450",
    )
}

/// A program may end on any of the function unit's results, which lands before the
/// end's own instructions.
#[test]
fn a_program_ends_on_what_the_function_unit_answers() {
    let functions = [
        ("%last = OpFDiv %float %f1 %v", 0.25),
        ("%last = OpExtInst %float %std InverseSqrt %v", 0.5),
        ("%last = OpExtInst %float %std Exp2 %v", 16.0),
        ("%last = OpExtInst %float %std Log2 %v", 2.0),
        ("%last = OpExtInst %float %std Pow %v %gamma", 1.877_618),
    ];
    let mut batch = quads();
    batch.varyings = vec![component([4.0; N], [1.0; N], 0.0)];
    for (function, answer) in functions {
        let text = ending_on(function);
        for pixel in [
            Pixel::Halves { four: true },
            Pixel::Halves { four: false },
            Pixel::Words(1),
            Pixel::Words(2),
            Pixel::Words(4),
        ] {
            let program = try_compiled(&text, &writing(pixel))
                .unwrap_or_else(|refusal| panic!("{function} to {pixel:?}: {refusal:?}"));
            let shaded = shaded(&program, &batch);
            let written = shaded.colours[0].as_ref().expect("written");
            for word in &written.words {
                let first = if written.halves {
                    from_half((word[0] & 0xffff) as u16)
                } else {
                    f32::from_bits(word[0])
                };
                let error = (first - answer).abs();
                assert!(error < answer / 512.0, "{function} to {pixel:?}: {first}");
            }
        }
    }
}

/// A fragment's own depth is held to the range every depth is, a number no
/// comparison orders the nearest.
#[test]
fn a_fragment_s_own_depth_is_held_to_the_depth_range() {
    let deep = |modes| Stage {
        interface: "%depth %level %colour",
        modes,
        decorations: "OpDecorate %depth BuiltIn FragDepth
OpDecorate %level Location 0
OpDecorate %colour Location 0",
        decls: "%depth = OpVariable %of Output
%level = OpVariable %if Input
%colour = OpVariable %of Output",
        body: "%v = OpLoad %float %level
OpStore %depth %v
OpStore %colour %v",
        ..Stage::default()
    };
    let replacing = "OpExecutionMode %main DepthReplacing";
    let program = compiled(&deep(replacing).text(), &writing(Pixel::Words(1)));
    assert_eq!(form(&program).tests, Tests::Late { own: true });
    let mut batch = quads();
    let given = each(|lane| match lane {
        0.0 => f32::NAN,
        1.0 => f32::INFINITY,
        2.0 => -0.5,
        lane => lane / 8.0,
    });
    batch.varyings = vec![(given, [0; N])];
    let depth = shaded(&program, &batch)
        .depth
        .expect("written")
        .expect("its own");
    let expected = given.map(|v| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) });
    assert_eq!(depth, bits(expected));
    // Tested before it ran, its own depth is no one's.
    let both = format!("{replacing}\nOpExecutionMode %main EarlyFragmentTests");
    let program = compiled(&deep(&both).text(), &writing(Pixel::Words(1)));
    assert_eq!(form(&program).tests, Tests::Early);
    assert_eq!(shaded(&program, &batch).depth, None);
}

/// A stage giving its first target's alpha from a varying, its colour halves
/// where `halves`, and, where `mask`, its own sample mask from another.
fn covering(mask: bool, halves: bool) -> String {
    let (interface, store) = if mask {
        (
            "%alpha %samples %colour %mask",
            "%pm = OpAccessChain %oi %mask %u0
%m = OpLoad %int %samples
OpStore %pm %m",
        )
    } else {
        ("%alpha %samples %colour", "")
    };
    let decorations = format!(
        "OpDecorate %alpha Location 0
OpDecorate %samples Location 1
OpDecorate %samples Flat
OpDecorate %colour Location 0
{}",
        if mask {
            "OpDecorate %mask BuiltIn SampleMask"
        } else {
            ""
        }
    );
    let (capabilities, colour, stored) = if halves {
        (
            NARROW,
            "%half = OpTypeFloat 16
%v4half = OpTypeVector %half 4
%o4h = OpTypePointer Output %v4half
%colour = OpVariable %o4h Output",
            "%narrowed = OpFConvert %v4half %all
OpStore %colour %narrowed",
        )
    } else {
        (
            "",
            "%colour = OpVariable %o4 Output",
            "OpStore %colour %all",
        )
    };
    let decls = format!(
        "%alpha = OpVariable %if Input
%samples = OpVariable %ii Input
{colour}
{}",
        if mask {
            "%masks = OpTypeArray %int %u1
%pmasks = OpTypePointer Output %masks
%mask = OpVariable %pmasks Output"
        } else {
            ""
        }
    );
    let body = format!(
        "%a = OpLoad %float %alpha
{store}
%all = OpCompositeConstruct %v4 %f1 %f0 %f1 %a
{stored}"
    );
    Stage {
        capabilities,
        interface,
        decorations: &decorations,
        decls: &decls,
        body: &body,
        ..Stage::default()
    }
    .text()
}

/// Coverage from alpha, a single or a half, is so many of the lowest samples,
/// and a written mask keeps those it names, of four samples a pixel or one.
#[test]
fn coverage_is_narrowed_as_the_software_device_narrows_it() {
    let alphas = each(|lane| match lane {
        0.0 => -1.0,
        1.0 => f32::NAN,
        2.0 => 2.0,
        lane => (lane - 3.0) / 12.0,
    });
    let masks: Lanes = core::array::from_fn(|lane| match lane % 4 {
        0 => u32::MAX,
        1 => 0b0110,
        2 => 0b1001,
        _ => 0b0011,
    });
    let shapes = [false, true]
        .into_iter()
        .flat_map(|multisample| [false, true].map(|halves| (multisample, halves)));
    for (multisample, halves) in shapes {
        let samples = if multisample { 4u32 } else { 1 };
        let alphas = alphas.map(|alpha| {
            if halves {
                from_half(to_half(alpha))
            } else {
                alpha
            }
        });
        for (mask, alpha_to_coverage) in [(true, false), (false, true), (true, true)] {
            let setting = FragmentSetting {
                multisample,
                alpha_to_coverage,
                ..writing(Pixel::Halves { four: true })
            };
            let program = compiled(&covering(mask, halves), &setting);
            assert_eq!(form(&program).tests, Tests::Late { own: false });
            let mut batch = quads();
            // A pixel of one sample is covered as four of the tile's are.
            batch.coverage = core::array::from_fn(|lane| match (multisample, lane) {
                (_, 9) => 0,
                (true, 10) => 0b1010,
                _ => 0b1111,
            });
            batch.varyings = vec![(alphas, [0; N])];
            if mask {
                batch.varyings.push(([0.0; N], masks));
            }
            let shaded = shaded(&program, &batch);
            for lane in 0..N {
                let mut kept = u32::MAX;
                if mask {
                    kept &= masks[lane];
                }
                if alpha_to_coverage {
                    // As `tairix_gpu`'s `alpha_coverage` rounds it.
                    let share = f64::from(alphas[lane]).clamp(0.0, 1.0) * f64::from(samples);
                    let count = (0..samples)
                        .filter(|&k| share >= f64::from(k) + 0.5)
                        .count();
                    kept &= (1u32 << count) - 1;
                }
                let covered = batch.coverage[lane];
                let expected = if multisample {
                    covered & u8::try_from(kept & 0xf).expect("small")
                } else if kept & 1 != 0 {
                    covered
                } else {
                    0
                };
                assert_eq!(
                    shaded.coverage[lane], expected,
                    "lane {lane} of {samples} samples, mask {mask}, alpha {alpha_to_coverage}, halves {halves}"
                );
            }
        }
    }
}

/// What a stage may do to what is tested settles when it is: only a stage
/// that can change nothing of it leaves its tests to the hardware, unless it
/// asks for them first.
#[test]
fn a_fragment_is_tested_once_nothing_can_change_it() {
    let storing = |modes| {
        let decorations = format!("{}OpDecorate %colour Location 0", BUFFER.0);
        let decls = format!("{}%colour = OpVariable %of Output", BUFFER.1);
        let stage = Stage {
            interface: "%colour %buf",
            modes,
            decorations: &decorations,
            decls: &decls,
            body: "%to = OpAccessChain %pword %buf %u0 %u1
OpStore %to %u3
OpStore %colour %f1",
            ..Stage::default()
        };
        stage.text()
    };
    let one = writing(Pixel::Words(1));
    // A failing fragment stores all the same, whatever its tests write.
    for tests_write in [true, false] {
        let setting = FragmentSetting { tests_write, ..one };
        let program = compiled(&storing(""), &setting);
        assert_eq!(form(&program).tests, Tests::Late { own: false });
    }
    // Tested first, a stage leaves its depth to the hardware whatever the
    // tests write, and one writing no colour gives the tile one it masks.
    let early = "OpExecutionMode %main EarlyFragmentTests";
    let mut batch = quads();
    batch.coverage = [0; N];
    batch.coverage[2] = 1;
    for halves in [false, true] {
        for tests_write in [true, false] {
            let none = FragmentSetting {
                targets: [None; 4],
                halves,
                tests_write,
                ..one
            };
            let program = compiled(&storing(early), &none);
            assert_eq!(form(&program).tests, Tests::First);
            let (shaded, held) = shaded_over(&program, &batch, &[&[9, 9, 9]]);
            assert_eq!(held[0], [9, 3, 9]);
            assert_eq!(shaded.coverage, batch.coverage);
            assert_eq!(shaded.depth, None);
            masked(&shaded, halves);
        }
    }
}

/// Hold `shaded` to what a program with no colour to write gives the tile: a
/// pixel of the first target alone, as its halves or as a word, whatever it is.
fn masked(shaded: &Shaded, halves: bool) {
    let [Some(first), None, None, None] = &shaded.colours else {
        panic!("{:?}", shaded.colours);
    };
    assert_eq!(
        (first.halves, first.by_sample, first.words.len()),
        (halves, false, 1)
    );
}

/// A stage of no colour is tested as one of a colour is: by the depth its
/// program writes only where it drops what its tests write or gives a depth of
/// its own.
#[test]
fn a_stage_of_no_colour_is_tested_as_one_of_a_colour_is() {
    let deep = Stage {
        interface: "%depth %colour",
        modes: "OpExecutionMode %main DepthReplacing",
        decorations: "OpDecorate %depth BuiltIn FragDepth
OpDecorate %colour Location 0",
        decls: "%depth = OpVariable %of Output
%colour = OpVariable %of Output",
        body: "OpStore %depth %f1
OpStore %colour %f1",
        ..Stage::default()
    };
    let one = writing(Pixel::Words(1));
    let none = FragmentSetting {
        targets: [None; 4],
        ..one
    };
    let dropped = Tests::Late { own: false };
    for (stage, tests_write, tests) in [
        (targets(), true, Tests::Early),
        (targets(), false, Tests::Early),
        (discarding(""), true, dropped),
        (discarding(""), false, Tests::Early),
        (deep.text(), true, Tests::Late { own: true }),
    ] {
        for setting in [one, none] {
            let setting = FragmentSetting {
                tests_write,
                ..setting
            };
            let program = compiled(&stage, &setting);
            assert_eq!(form(&program).tests, tests, "{setting:?}");
        }
    }
}

/// A program of any setting writes something of the tile, whenever its samples
/// are tested.
#[test]
fn every_fragment_program_writes_the_tile() {
    for tests in [
        Tests::Early,
        Tests::First,
        Tests::Late { own: false },
        Tests::Late { own: true },
    ] {
        for targets in [[None; 4], [None, Some(Pixel::Words(2)), None, None]] {
            let setting = FragmentSetting {
                targets,
                ..writing(Pixel::Words(1))
            };
            let mut writes = setting.tile_accesses(tests);
            assert!(writes.next().is_some(), "{tests:?} of {targets:?}");
        }
    }
}

/// Tests asked for first of a stage nothing of which tells when they were made
/// are made as its setting would have them: so its coverage reads as it was
/// before them.
#[test]
fn tests_asked_for_first_are_made_whenever_nothing_tells() {
    let covering = Stage {
        interface: "%mask %colour",
        modes: "OpExecutionMode %main EarlyFragmentTests",
        decorations: "OpDecorate %mask BuiltIn SampleMask
OpDecorate %mask Flat
OpDecorate %colour Location 0",
        decls: "%one = OpTypeArray %int %u1
%pone = OpTypePointer Input %one
%mask = OpVariable %pone Input
%colour = OpVariable %ou Output",
        body: "%pm = OpAccessChain %ii %mask %u0
%m = OpLoad %int %pm
%covered = OpBitcast %uint %m
OpStore %colour %covered",
        ..Stage::default()
    };
    for multisample in [false, true] {
        let setting = FragmentSetting {
            multisample,
            ..writing(Pixel::Words(1))
        };
        let program = compiled(&covering.text(), &setting);
        let tests = if multisample {
            Tests::Late { own: false }
        } else {
            Tests::Early
        };
        assert_eq!(form(&program).tests, tests);
    }
}

#[test]
fn what_the_v3d_shades_no_fragment_by_is_refused() {
    let sampled = Stage {
        capabilities: "OpCapability SampleRateShading",
        interface: "%id %colour",
        decorations: "OpDecorate %id BuiltIn SampleId
OpDecorate %id Flat
OpDecorate %colour Location 0",
        decls: "%id = OpVariable %iu Input
%colour = OpVariable %ou Output",
        body: "%n = OpLoad %uint %id
OpStore %colour %n",
        ..Stage::default()
    };
    assert_eq!(
        try_compiled(&sampled.text(), &writing(Pixel::Words(1))),
        Err(Refusal::Unsupported(Unsupported::PerSample))
    );
}

/// A varying indexed by a lane's own number is held in scratch, loaded in its
/// turn all the same.
#[test]
fn a_varying_indexed_at_random_is_loaded_in_turn() {
    let indexed = Stage {
        interface: "%all %which %colour",
        decorations: "OpDecorate %all Location 0
OpDecorate %which Location 4
OpDecorate %which Flat
OpDecorate %colour Location 0",
        decls: "%u4 = OpConstant %uint 4
%four = OpTypeArray %float %u4
%pfour = OpTypePointer Input %four
%all = OpVariable %pfour Input
%which = OpVariable %iu Input
%colour = OpVariable %of Output",
        body: "%n = OpLoad %uint %which
%k = OpBitwiseAnd %uint %n %u3
%p = OpAccessChain %if %all %k
%v = OpLoad %float %p
OpStore %colour %v",
        ..Stage::default()
    };
    let program = compiled(&indexed.text(), &writing(Pixel::Words(1)));
    assert!(program.scratch_bytes > 0);
    let mut batch = quads();
    for k in 0..4u8 {
        let values = each(|lane| lane + 100.0 * f32::from(k));
        batch.varyings.push(component(values, [1.0; N], 1.0));
    }
    batch.varyings.push((
        [0.0; N],
        core::array::from_fn(|lane| u32::try_from(lane * 7).expect("small")),
    ));
    let expected = core::array::from_fn(|lane| {
        let k = f32::from(u8::try_from(lane * 7 % 4).expect("small"));
        f32::from(u8::try_from(lane).expect("small")) + 100.0 * k
    });
    assert_eq!(words(&shaded(&program, &batch), 0), [bits(expected)]);
}
