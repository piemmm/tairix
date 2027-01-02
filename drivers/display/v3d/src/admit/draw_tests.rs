//! What a draw's programs are admitted by (`plans/GPU.md` GP9.8 decision 17):
//! each rule broken by one instruction of a program otherwise admitted.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{Blend, Format};
use tairix_spirv::Interpolation;

use super::cross_tests::{rotated, uncovered};
use super::tests::{
    end, last_switch, layout, magic, mov, nop, op, program, rf, sig, test, together, under,
    Operand, LAST,
};
use super::{admit, Refusal};
use crate::program::{
    tile_opening, Attribute, Axis, Binding, Form, FragmentForm, FragmentSetting, Gives, OwnBlend,
    Pixel, Program, Record, RecordKind, Setting, Tests, TileAccess, Uniform, Varying, VertexForm,
    VertexSetting, ViewportTerm, PLACE_ROWS,
};
use crate::qpu::{
    AddOp, Branch, BranchCond, Cond, Dest, Instruction, Magic, MsfIgnore, Mux, Push, ReadB,
    Signals, Target, UniformTarget, Update,
};
use crate::texture::{LOOKUP_OP, P2_AUTOLOD_OFF, P2_LEVEL_QUERY, P2_OP};

pub(super) const NOWHERE: Option<Dest> = Some(Dest::Magic(Magic::Nop));

fn deciding(ignore: MsfIgnore, by: i32) -> Instruction {
    Instruction::Branch(Branch {
        cond: BranchCond::AnyA,
        ignore,
        target: Target::Relative(by * 8),
        uniforms: Some(UniformTarget::Relative),
    })
}

// A vertex stage.

/// A batch given its vertex's number, giving its place alone.
pub(super) fn placing() -> (VertexSetting, VertexForm) {
    (
        VertexSetting {
            attributes: vec![Attribute {
                location: 0,
                format: Format::R32Uint,
                stride: 4,
                instanced: false,
                aligned: true,
                phase: 0,
            }],
            points: false,
            gives: Gives::Place,
        },
        VertexForm {
            instance: false,
            vertex: true,
        },
    )
}

fn row_read(row: Operand) -> Instruction {
    op(AddOp::LdVpmVIn, Some(Dest::Reg(rf(5))), Some(row), None)
}

fn row_given(row: Operand) -> Instruction {
    op(AddOp::StVpmV, None, Some(row), Some(Operand::Rf(5)))
}

fn vpm_wait() -> Instruction {
    op(AddOp::VpmWt, NOWHERE, None, None)
}

/// A vertex program of `code`.
fn vertex(code: &[Instruction], uniforms: Vec<Uniform>, form: VertexForm) -> Program {
    Program {
        form: Form::Vertex(form),
        ..program(code, uniforms)
    }
}

/// Whether a vertex stage's program of `code` is admitted for `setting`.
pub(super) fn vertices(
    code: &[Instruction],
    uniforms: Vec<Uniform>,
    (setting, form): (VertexSetting, VertexForm),
) -> Result<(), Refusal> {
    admit(
        &vertex(code, uniforms, form),
        &Setting::Vertex(setting),
        &layout(&[]),
    )
}

/// A wait or a row's read under a flag some lanes may not set is not known to be one.
#[test]
fn a_wait_and_a_row_s_read_go_by_no_flag() {
    let tmu_wait = op(AddOp::TmuWt, NOWHERE, None, None);
    for inst in [vpm_wait(), tmu_wait, row_read(Operand::Imm(0))] {
        let verdict = |inst| {
            let mut code = vec![row_read(Operand::Imm(0)), test(5), inst];
            code.extend(placed().into_iter().skip(1));
            vertices(&code, Vec::new(), placing())
        };
        assert_eq!(verdict(inst), Ok(()), "{inst:?}");
        let refused = Err(Refusal::Operation(2));
        assert_eq!(verdict(under(inst, Cond::IfA)), refused, "{inst:?}");
    }
}

/// The number read, each row of a vertex's place given it, and the end.
pub(super) fn placed() -> Vec<Instruction> {
    let mut code = vec![row_read(Operand::Imm(0))];
    code.extend((0..PLACE_ROWS).map(|row| row_given(Operand::Imm(row))));
    code.push(vpm_wait());
    code.extend(end());
    code
}

#[test]
fn a_vertex_program_reads_the_rows_it_is_given_and_gives_every_row_it_is_asked_for() {
    assert_eq!(vertices(&placed(), Vec::new(), placing()), Ok(()));
    // The attribute no program reads, and past it another context's.
    for row in [1, 2] {
        let mut past = placed();
        past[0] = row_read(Operand::Imm(row));
        assert_eq!(
            vertices(&past, Vec::new(), placing()),
            Err(Refusal::Rows(0)),
            "row {row}"
        );
    }
    // What is given lies over what is read.
    let mut late = placed();
    late.insert(2, row_read(Operand::Imm(0)));
    assert_eq!(
        vertices(&late, Vec::new(), placing()),
        Err(Refusal::Rows(2))
    );
    // A row that varies from lane to lane, or that nothing proves.
    let mut apart = placed();
    apart[1] = row_given(Operand::Rf(5));
    assert_eq!(
        vertices(&apart, Vec::new(), placing()),
        Err(Refusal::Rows(1))
    );
    let mut more = placed();
    more.insert(1, row_given(Operand::Imm(PLACE_ROWS)));
    assert_eq!(
        vertices(&more, Vec::new(), placing()),
        Err(Refusal::Rows(1))
    );
    // One never given holds what another context's vertices left.
    let mut less = placed();
    less.remove(3);
    let ends = less.len() - 1;
    assert_eq!(
        vertices(&less, Vec::new(), placing()),
        Err(Refusal::Rows(ends))
    );
    // Given by some lanes alone.
    let mut some = placed();
    some[1] = under(some[1], Cond::IfA);
    some.insert(1, test(5));
    assert_eq!(
        vertices(&some, Vec::new(), placing()),
        Err(Refusal::Operation(2))
    );
}

#[test]
fn a_row_is_given_on_every_path_and_waited_for() {
    // Round a store: the row is given on one path of two.
    let mut around = vec![row_read(Operand::Imm(0)), test(5)];
    around.extend((1..PLACE_ROWS).map(|row| row_given(Operand::Imm(row))));
    let fork = around.len();
    around.push(deciding(MsfIgnore::Lane, 1));
    around.extend([nop(), nop(), nop()]);
    around.push(row_given(Operand::Imm(0)));
    around.push(vpm_wait());
    around.extend(end());
    let skip = vec![Uniform::Constant(0)];
    assert_eq!(
        vertices(&around, skip.clone(), placing()),
        Err(Refusal::Rows(around.len() - 1))
    );
    around.insert(fork, row_given(Operand::Imm(0)));
    assert_eq!(vertices(&around, skip, placing()), Ok(()));
    // The writes land before the thread ends, waited for outside its end.
    let mut unwaited = placed();
    unwaited.retain(|inst| *inst != vpm_wait());
    let ends = unwaited.len() - 1;
    assert_eq!(
        vertices(&unwaited, Vec::new(), placing()),
        Err(Refusal::Rows(ends))
    );
    unwaited[ends] = vpm_wait();
    assert_eq!(
        vertices(&unwaited, Vec::new(), placing()),
        Err(Refusal::Sequence(ends))
    );
}

/// A row past a small immediate is named by the stream's own constant, in the
/// accumulator it is loaded to and nowhere the program could have changed it.
#[test]
fn a_row_no_immediate_names_is_the_stream_s_constant() {
    let shading = |varyings: u32| {
        let (setting, form) = placing();
        let gives = Gives::Shaded(
            (0..varyings)
                .map(|k| (k / 4, u8::try_from(k % 4).expect("small")))
                .collect(),
        );
        (VertexSetting { gives, ..setting }, form)
    };
    let load = sig(Signals::LDUNIF, None);
    let r5 = Operand::Acc(Mux::R5);
    let given = |before: &[Instruction]| {
        let mut code = vec![row_read(Operand::Imm(0))];
        code.extend((0..16).map(|row| row_given(Operand::Imm(row))));
        code.extend(before);
        code.push(row_given(r5));
        code.push(vpm_wait());
        code.extend(end());
        code
    };
    let sixteen = || vec![Uniform::Constant(16)];
    assert_eq!(vertices(&given(&[load]), sixteen(), shading(13)), Ok(()));
    let at = 18;
    // A word of the draw's, a row past those given, and one the program made.
    for uniform in [Uniform::Constant(17), Uniform::VertexBase] {
        assert_eq!(
            vertices(&given(&[load]), vec![uniform], shading(13)),
            Err(Refusal::Rows(at)),
            "{uniform:?}"
        );
    }
    let beside = sig(Signals::LDUNIFRF, Some(Dest::Reg(rf(6))));
    let changed = |by| {
        let code = given(&[beside, load, by]);
        let uniforms = vec![Uniform::Constant(16), Uniform::Constant(16)];
        vertices(&code, uniforms, shading(13))
    };
    let spread = mov(magic(Magic::R5rep), 6, Cond::Always);
    assert_eq!(changed(nop()), Ok(()));
    assert_eq!(changed(spread), Err(Refusal::Rows(at + 2)));
}

#[test]
fn a_stage_does_only_what_its_own_can() {
    let foreign = |inst| {
        let mut code = placed();
        code.insert(1, inst);
        vertices(&code, vec![Uniform::Constant(0)], placing())
    };
    for (name, inst) in [
        (
            "a pixel's place",
            op(AddOp::FxCd, Some(Dest::Reg(rf(6))), None, None),
        ),
        (
            "a coverage narrowed",
            op(AddOp::SetMsf, NOWHERE, Some(Operand::Imm(0)), None),
        ),
        (
            "a derivative",
            op(
                AddOp::FDx,
                Some(Dest::Reg(rf(6))),
                Some(Operand::Rf(5)),
                None,
            ),
        ),
        ("the tile buffer", mov(magic(Magic::Tlb), 5, Cond::Always)),
        ("a varying", sig(Signals::LDVARY, Some(Dest::Reg(rf(6))))),
    ] {
        assert_eq!(foreign(inst), Err(Refusal::Operation(1)), "{name}");
    }
    let mut given = shaded(&[]);
    given.insert(0, row_given(Operand::Imm(0)));
    assert_eq!(fragments(&given, Vec::new()), Err(Refusal::Operation(0)));
    // Nor is it told what only another's is.
    let load = sig(Signals::LDUNIF, None);
    let told = |uniform| {
        let mut code = placed();
        code.insert(1, load);
        vertices(&code, vec![uniform], placing())
    };
    for uniform in [
        Uniform::VertexBase,
        Uniform::InstanceBase,
        Uniform::Zeros,
        Uniform::BoundOnBlocks,
        Uniform::Attribute(0),
        Uniform::AttributeLast(0),
        Uniform::Viewport(ViewportTerm::ZOffset),
        Uniform::Scratch,
    ] {
        assert_eq!(told(uniform), Ok(()), "{uniform:?}");
        let mut code = shaded(&[]);
        code.insert(0, load);
        let fragment = fragments(&code, vec![uniform]);
        let shared = uniform == Uniform::Scratch;
        assert_eq!(fragment.is_ok(), shared, "{uniform:?}");
    }
    for uniform in [
        Uniform::Attribute(1),
        Uniform::AttributeLast(1),
        Uniform::Workgroups(Axis::X),
        Uniform::WorkgroupBase(Axis::Y),
        Uniform::WorkgroupMemory,
        Uniform::BlendConstant {
            channel: 0,
            normalised: true,
        },
    ] {
        assert_eq!(told(uniform), Err(Refusal::Entry(0)), "{uniform:?}");
    }
}

// A fragment stage.

/// A varying of the first location's component `component`.
const fn varying(component: u8) -> Varying {
    Varying {
        location: 0,
        component,
        interpolation: Interpolation::Smooth,
        centroid: false,
    }
}

/// A stage writing one word of the first target, tested before it runs.
fn writing() -> (FragmentSetting, FragmentForm) {
    (
        FragmentSetting {
            targets: [Some(Pixel::Words(1)), None, None, None],
            halves: false,
            multisample: false,
            points: false,
            alpha_to_coverage: false,
            tests_write: true,
        },
        FragmentForm {
            varyings: Vec::new(),
            point_place: false,
            centre_w: true,
            quads: false,
            tests: Tests::Early,
        },
    )
}

/// The configuration `access` opens with, as the stream carries it.
fn opening(access: TileAccess) -> Uniform {
    Uniform::Constant(tile_opening(access.config()))
}

/// Target `target` written `pixel`, one value a pixel.
const fn colour(target: u8, pixel: Pixel) -> TileAccess {
    TileAccess::Colour {
        target,
        pixel,
        by_sample: false,
    }
}

const COLOUR: TileAccess = colour(0, Pixel::Words(1));

/// `run`, then, past the last switch, a word of the first target written from
/// the rasterised depth, and the end.
pub(super) fn shaded(run: &[Instruction]) -> Vec<Instruction> {
    let mut code = run.to_vec();
    code.extend(last_switch());
    code.push(mov(magic(Magic::Tlbu), 2, Cond::Always));
    code.extend(end());
    code
}

/// Whether a fragment stage's program of `code` is admitted for `stage`, its
/// stream `uniforms` before the target's configuration.
fn fragments_of(
    code: &[Instruction],
    mut uniforms: Vec<Uniform>,
    (setting, form): (FragmentSetting, FragmentForm),
) -> Result<(), Refusal> {
    uniforms.push(opening(COLOUR));
    painted(code, uniforms, (setting, form))
}

/// Whether a fragment stage's program of `code`, given `uniforms`, is admitted
/// for `stage`.
fn painted(
    code: &[Instruction],
    uniforms: Vec<Uniform>,
    (setting, form): (FragmentSetting, FragmentForm),
) -> Result<(), Refusal> {
    let program = Program {
        form: Form::Fragment(form),
        single_segment: false,
        ..program(code, uniforms)
    };
    admit(&program, &Setting::Fragment(setting), &layout(&[]))
}

/// The same of `code` past the last switch and then the end.
fn past_last(
    code: &[Instruction],
    uniforms: Vec<Uniform>,
    stage: (FragmentSetting, FragmentForm),
) -> Result<(), Refusal> {
    let code = [&last_switch(), code, &end()].concat();
    painted(&code, uniforms, stage)
}

pub(super) fn fragments(code: &[Instruction], uniforms: Vec<Uniform>) -> Result<(), Refusal> {
    fragments_of(code, uniforms, writing())
}

#[test]
fn a_fragment_program_reads_the_payload_its_record_asks_for() {
    assert_eq!(fragments(&shaded(&[]), Vec::new()), Ok(()));
    let reads = |r| shaded(&[mov(Dest::Reg(rf(5)), r, Cond::Always)]);
    assert_eq!(fragments(&reads(0), Vec::new()), Ok(()));
    assert_eq!(fragments(&reads(3), Vec::new()), Err(Refusal::Undefined(0)));
    let (setting, form) = writing();
    let unasked = FragmentForm {
        centre_w: false,
        ..form
    };
    assert_eq!(
        fragments_of(&reads(0), Vec::new(), (setting, unasked)),
        Err(Refusal::Undefined(0)),
        "its centre's W, which nothing wrote"
    );
}

/// The hardware hands varyings out in turn: each is loaded once on every path,
/// and its constant read only once it has landed.
#[test]
fn each_varying_is_loaded_once_and_its_constant_read_as_it_lands() {
    let (setting, form) = writing();
    let two = FragmentForm {
        varyings: vec![varying(0), varying(1)],
        ..form
    };
    let load = |r| sig(Signals::LDVARY, Some(Dest::Reg(rf(r))));
    let take = op(
        AddOp::FAdd,
        Some(Dest::Reg(rf(7))),
        Some(Operand::Rf(5)),
        Some(Operand::Acc(Mux::R5)),
    );
    let verdict = |run: &[Instruction]| {
        fragments_of(
            &shaded(run),
            vec![Uniform::Constant(3)],
            (setting, two.clone()),
        )
    };
    let loads = sig(Signals::LDUNIF, None);
    assert_eq!(
        verdict(&[loads, load(5), load(6), take, nop(), take]),
        Ok(())
    );
    // Read in the instruction it lands in, it is the one before's.
    let early = [loads, load(5), take, load(6), nop(), nop()];
    assert_eq!(verdict(&early), Ok(()), "a uniform's, whose place it takes");
    let unloaded = [load(5), take, load(6), loads, nop(), nop()];
    assert_eq!(verdict(&unloaded), Err(Refusal::Undefined(1)));
    // Nothing else lands in the register it lands in.
    let beside = [load(5), loads, nop(), load(6), nop(), nop()];
    assert_eq!(verdict(&beside), Err(Refusal::Sequence(1)));
    let written = [
        loads,
        sig(Signals::LDUNIFRF, Some(Dest::Reg(rf(8)))),
        load(5),
        mov(magic(Magic::R5rep), 8, Cond::Always),
        load(6),
        nop(),
        nop(),
    ];
    let given = vec![Uniform::Constant(3), Uniform::Constant(3)];
    assert_eq!(
        fragments_of(&shaded(&written), given, (setting, two.clone())),
        Err(Refusal::Sequence(3))
    );
    let into = [
        loads,
        sig(Signals::LDVARY, Some(magic(Magic::R5))),
        load(6),
        nop(),
    ];
    assert_eq!(verdict(&into), Err(Refusal::Operation(1)));
    // As many as the program names, and no fewer.
    let third = [loads, load(5), load(6), load(7), nop(), nop()];
    assert_eq!(verdict(&third), Err(Refusal::Varyings(3)));
    let one = [loads, load(5), nop(), nop()];
    assert_eq!(verdict(&one), Err(Refusal::Varyings(one.len() + LAST + 3)));
}

/// A constant lands in the thread that asked for it, so none is asked for as
/// a switch takes effect; nor may a path load what another does not.
#[test]
fn no_varying_is_loaded_past_a_switch_or_on_one_path() {
    let (setting, form) = writing();
    let one = FragmentForm {
        varyings: vec![varying(0)],
        ..form
    };
    let load = sig(Signals::LDVARY, Some(Dest::Reg(rf(5))));
    let switching = |delay: Instruction, before: &[Instruction]| {
        let mut run = before.to_vec();
        run.extend([sig(Signals::THRSW, None), delay, nop()]);
        fragments_of(&shaded(&run), Vec::new(), (setting, one.clone()))
    };
    assert_eq!(switching(nop(), &[load, nop()]), Ok(()));
    assert_eq!(switching(load, &[]), Err(Refusal::Sequence(1)));
    let forked = [
        test(2),
        deciding(MsfIgnore::Lane, 1),
        nop(),
        nop(),
        nop(),
        load,
        nop(),
    ];
    let mut code = shaded(&forked);
    // Both ways meet past the load.
    assert_eq!(
        fragments_of(&code, vec![Uniform::Constant(0)], (setting, one.clone())),
        Err(Refusal::End(6))
    );
    code.insert(0, load);
    code.insert(1, nop());
    code[7] = nop();
    assert_eq!(
        fragments_of(&code, vec![Uniform::Constant(0)], (setting, one)),
        Ok(())
    );
}

/// The tile buffer is written past the last switch alone, whole, each target
/// once in order and as its pipeline states it.
#[test]
fn the_tile_buffer_is_written_as_the_pipeline_states_it() {
    let (setting, form) = writing();
    let depth = TileAccess::Depth { own: false };
    let halves = colour(0, Pixel::Halves { four: true });
    let words = colour(2, Pixel::Words(2));
    let setting = FragmentSetting {
        targets: [
            Some(Pixel::Halves { four: true }),
            None,
            Some(Pixel::Words(2)),
            None,
        ],
        ..setting
    };
    let form = FragmentForm {
        tests: Tests::Late { own: false },
        ..form
    };
    let verdict = |code: &[Instruction], uniforms: Vec<Uniform>| {
        past_last(code, uniforms, (setting, form.clone()))
    };
    let word = |dest| mov(magic(dest), 2, Cond::Always);
    let pair = |dest| {
        op(
            AddOp::VfPack,
            Some(magic(dest)),
            Some(Operand::Rf(2)),
            Some(Operand::Rf(2)),
        )
    };
    let code = [
        word(Magic::Tlbu),
        pair(Magic::Tlbu),
        pair(Magic::Tlb),
        word(Magic::Tlbu),
        word(Magic::Tlb),
    ];
    let uniforms = vec![opening(depth), opening(halves), opening(words)];
    assert_eq!(verdict(&code, uniforms.clone()), Ok(()));
    // The first target's halves are the default, which needs no saying.
    let mut plain = code;
    plain[1] = pair(Magic::Tlb);
    assert_eq!(verdict(&plain, vec![uniforms[0], uniforms[2]]), Ok(()));
    // Until its last switch a thread's pixels may be another's, and one
    // started past it has made none.
    let unswitched = [&code[..], &end()].concat();
    for single_segment in [false, true] {
        let program = Program {
            form: Form::Fragment(form.clone()),
            single_segment,
            ..program(&unswitched, uniforms.clone())
        };
        assert_eq!(
            admit(&program, &Setting::Fragment(setting), &layout(&[])),
            Err(Refusal::Tile(0)),
            "{single_segment}"
        );
    }
    // Out of order, of another kind, of another configuration, too few and
    // too many.
    let refused = |at| Err(Refusal::Tile(LAST + at));
    let mut swapped = uniforms.clone();
    swapped.swap(1, 2);
    assert_eq!(verdict(&code, swapped), refused(1));
    let mut unlike = code;
    unlike[2] = word(Magic::Tlb);
    assert_eq!(verdict(&unlike, uniforms.clone()), refused(2));
    let mut own = uniforms.clone();
    own[0] = opening(TileAccess::Depth { own: true });
    assert_eq!(verdict(&code, own), refused(0));
    let mut unsaid = uniforms.clone();
    unsaid[2] = Uniform::Scratch;
    assert_eq!(verdict(&code, unsaid), refused(3));
    assert_eq!(verdict(&code[..4], uniforms.clone()), refused(6));
    let mut more = code.to_vec();
    more.push(word(Magic::Tlb));
    assert_eq!(verdict(&more, uniforms.clone()), refused(5));
    // By some lanes alone.
    let mut some = code;
    some[4] = mov(magic(Magic::Tlb), 2, Cond::IfA);
    assert_eq!(verdict(&some, uniforms), Err(Refusal::Operation(LAST + 4)));
}

/// A stage blending its second target itself, of one sample a pixel, beside a
/// word of its third.
fn blending() -> (FragmentSetting, FragmentForm) {
    let (setting, form) = writing();
    let own = Pixel::Blended(OwnBlend {
        blend: Blend::OVER,
        normalised: true,
        channels: 4,
    });
    let setting = FragmentSetting {
        targets: [None, Some(own), Some(Pixel::Words(1)), None],
        ..setting
    };
    (setting, form)
}

/// A pixel is read back only where the pipeline has the stage blend it: past
/// the last switch, whole, each target once and before anything is written.
#[test]
fn the_tile_buffer_is_read_as_the_pipeline_states_it() {
    let (setting, form) = blending();
    let read = TileAccess::Read {
        target: 1,
        by_sample: false,
    };
    let Some(own) = setting.targets[1] else {
        panic!("blended");
    };
    let uniforms = vec![
        opening(read),
        opening(colour(1, own)),
        opening(colour(2, Pixel::Words(1))),
    ];
    let verdict_of = |setting, code: &[Instruction], uniforms: Vec<Uniform>| {
        past_last(code, uniforms, (setting, form.clone()))
    };
    let verdict = |code: &[Instruction]| verdict_of(setting, code, uniforms.clone());
    let tile = |at| Err(Refusal::Tile(LAST + at));
    let into = |signals, r| sig(signals, Some(Dest::Reg(rf(r))));
    let word = |dest, r| mov(magic(dest), r, Cond::Always);
    let code = [
        into(Signals::LDTLBU, 5),
        into(Signals::LDTLB, 6),
        nop(),
        word(Magic::Tlbu, 5),
        word(Magic::Tlb, 6),
        word(Magic::Tlbu, 5),
    ];
    assert_eq!(verdict(&code), Ok(()));
    let unswitched = [&code[..], &end()].concat();
    assert_eq!(
        painted(&unswitched, uniforms.clone(), (setting, form.clone())),
        Err(Refusal::Tile(0)),
        "before the last switch"
    );

    // Half read, read of another target, and read once anything is written.
    let mut half = code.to_vec();
    half.remove(1);
    assert_eq!(verdict(&half), tile(2));
    let mut other = uniforms.clone();
    other[0] = opening(TileAccess::Read {
        target: 2,
        by_sample: false,
    });
    assert_eq!(verdict_of(setting, &code, other), tile(0));
    let mut late = code;
    late.swap(1, 3);
    assert_eq!(verdict(&late), tile(1));

    // Every sample's, where a pixel holds four.
    let four = FragmentSetting {
        multisample: true,
        ..setting
    };
    assert_eq!(
        verdict_of(four, &code, uniforms.clone()),
        tile(0),
        "configured for a pixel's one value"
    );

    // No pipeline whose tile buffer makes every blend reads it back.
    let (plain, _) = writing();
    assert_eq!(
        verdict_of(
            plain,
            &[code[1], word(Magic::Tlbu, 5)],
            vec![opening(COLOUR)]
        ),
        Err(Refusal::Operation(LAST))
    );

    // One word of the tile an instruction, and one of the stream.
    let mut paired = code;
    let Instruction::Alu(alu) = &mut paired[1] else {
        panic!("an ALU instruction");
    };
    let Instruction::Alu(writes) = word(Magic::Tlb, 5) else {
        panic!("an ALU instruction");
    };
    alu.mul = writes.mul;
    (alu.raddr_a, alu.raddr_b) = (writes.raddr_a, writes.raddr_b);
    assert_eq!(verdict(&paired), Err(Refusal::Sequence(LAST + 1)));
}

/// Once a stage has read the tile, a lane beside no fragment may hold what
/// another context left there: no lane takes another's value, votes with it,
/// or hands the TMU its own.
#[test]
fn a_lane_that_read_the_tile_keeps_what_it_read() {
    let (setting, form) = blending();
    let form = FragmentForm {
        quads: true,
        ..form
    };
    let Some(own) = setting.targets[1] else {
        panic!("blended");
    };
    let openings = [
        opening(TileAccess::Read {
            target: 1,
            by_sample: false,
        }),
        opening(colour(1, own)),
        opening(colour(2, Pixel::Words(1))),
    ];
    let into = |signals, r| sig(signals, Some(Dest::Reg(rf(r))));
    let word = |dest, r| mov(magic(dest), r, Cond::Always);
    let across = |r| {
        op(
            AddOp::FDx,
            Some(Dest::Reg(rf(7))),
            Some(Operand::Rf(r)),
            None,
        )
    };
    // What a run before the reads, between them and before the writes does,
    // with what it reads of the stream.
    let verdict = |before: &[Instruction], after: &[Instruction], extra: Option<Uniform>| {
        let mut code = before.to_vec();
        code.extend([into(Signals::LDTLBU, 5), into(Signals::LDTLB, 6)]);
        code.extend(after);
        code.extend([
            word(Magic::Tlbu, 5),
            word(Magic::Tlb, 6),
            word(Magic::Tlbu, 5),
        ]);
        let [read, blended, plain] = openings;
        let mut uniforms = vec![read];
        uniforms.extend(extra);
        uniforms.extend([blended, plain]);
        past_last(&code, uniforms, (setting, form.clone()))
    };
    let tile = |at| Err(Refusal::Tile(LAST + at));
    assert_eq!(verdict(&[across(2)], &[], None), Ok(()));
    assert_eq!(verdict(&[], &[across(2)], None), tile(2));
    let stored = [mov(magic(Magic::Tmud), 5, Cond::Always)];
    assert_eq!(verdict(&[], &stored, None), tile(2));
    let configured = [sig(Signals::WRTMUC, None)];
    let extra = Some(Uniform::Constant(0));
    assert_eq!(verdict(&[], &configured, extra), tile(2));
    let voted = [test(5), deciding(MsfIgnore::Quad, 0), nop(), nop(), nop()];
    assert_eq!(verdict(&[], &voted, extra), tile(3));
    // Its own number, which nothing left there changes, crosses before alone.
    let lane = op(AddOp::Eidx, Some(magic(Magic::R1)), None, None);
    let told = [lane, test(2)];
    let nought = Some(Operand::Imm(0));
    for (name, crosses) in [
        ("a rotation", rotated()),
        (
            "a spread",
            op(AddOp::Or, Some(magic(Magic::R5rep)), nought, nought),
        ),
    ] {
        let run = [&told[..], &[crosses]].concat();
        assert_eq!(verdict(&run, &[], None), Ok(()), "{name}");
        assert_eq!(verdict(&[], &run, None), tile(4), "{name}");
    }
    let first = op(AddOp::FlaFirst, Some(Dest::Reg(rf(7))), None, None);
    let covered = uncovered(Push::Z, Update::None);
    assert_eq!(verdict(&[covered, first], &[], None), Ok(()));
    let after = Err(Refusal::Tile(LAST + 3));
    assert_eq!(verdict(&[covered], &[first], None), after);
}

/// A depth written to the tile takes the samples it hides from the lanes' coverage, so
/// nothing reads, narrows, votes over or hands the TMU work by that once the tile is
/// reached. Regression: a lane was given back samples its depth had been refused.
#[test]
fn nothing_goes_by_the_lanes_coverage_once_the_tile_is_reached() {
    let (setting, form) = writing();
    let form = FragmentForm {
        tests: Tests::Late { own: true },
        ..form
    };
    let depth = opening(TileAccess::Depth { own: true });
    let word = |dest| mov(magic(dest), 0, Cond::Always);
    let [read, _] = covered();
    let verdict = |between: &[Instruction], uniforms: usize| {
        let mut code = vec![read, test(0), word(Magic::Tlbu)];
        code.extend_from_slice(between);
        code.push(word(Magic::Tlbu));
        let mut stream = vec![depth];
        stream.extend(core::iter::repeat_n(Uniform::Constant(0), uniforms));
        stream.push(opening(COLOUR));
        past_last(&code, stream, (setting, form.clone()))
    };
    assert_eq!(verdict(&[nop()], 0), Ok(()));
    let tile = Err(Refusal::Tile(LAST + 3));
    for (name, inst) in [
        ("read", read),
        ("narrowed", narrow(Operand::Rf(5))),
        (
            "a word stored by it",
            mov(magic(Magic::Tmud), 0, Cond::Always),
        ),
        ("an address", mov(magic(Magic::Tmua), 0, Cond::Always)),
    ] {
        assert_eq!(verdict(&[inst], 0), tile, "{name}");
    }
    // Nor beside what reaches it first, whose order against it nothing tells.
    for (name, beside) in [("read", read), ("narrowed", narrow(Operand::Rf(5)))] {
        let mut code = vec![read, test(0)];
        code.push(together(beside, mov(magic(Magic::Tlbu), 5, Cond::Always)));
        code.push(word(Magic::Tlbu));
        let stream = vec![depth, opening(COLOUR)];
        let verdict = past_last(&code, stream, (setting, form.clone()));
        assert_eq!(verdict, Err(Refusal::Tile(LAST + 2)), "{name}");
    }
    let configured = sig(Signals::WRTMUC, None);
    assert_eq!(verdict(&[configured], 1), tile);
    let voted = [deciding(MsfIgnore::Lane, 0), nop(), nop(), nop()];
    assert_eq!(verdict(&voted, 1), tile);
}

/// A draw's constant is given a fragment stage alone, a channel it has.
#[test]
fn a_blend_constant_is_a_fragment_stage_s() {
    let of = |channel| Uniform::BlendConstant {
        channel,
        normalised: true,
    };
    let load = sig(Signals::LDUNIFRF, Some(Dest::Reg(rf(5))));
    assert_eq!(fragments(&shaded(&[load]), vec![of(3)]), Ok(()));
    assert_eq!(
        fragments(&shaded(&[load]), vec![of(4)]),
        Err(Refusal::Entry(0))
    );
}

/// The lanes' coverage read into register five, and what of it a mask in
/// register two leaves into register six.
fn covered() -> [Instruction; 2] {
    [
        op(AddOp::Msf, Some(Dest::Reg(rf(5))), None, None),
        op(
            AddOp::And,
            Some(Dest::Reg(rf(6))),
            Some(Operand::Rf(5)),
            Some(Operand::Imm(1)),
        ),
    ]
}

fn narrow(to: Operand) -> Instruction {
    op(AddOp::SetMsf, NOWHERE, Some(to), None)
}

/// The lanes' coverage is narrowed into nothing else, never as a thread ends,
/// and never just before a branch votes over it.
#[test]
fn a_coverage_narrowed_is_settled_before_anything_votes_over_it() {
    let [read, masked] = covered();
    let run = [read, masked, narrow(Operand::Rf(6))];
    assert_eq!(fragments(&shaded(&run), Vec::new()), Ok(()));
    let into = op(
        AddOp::SetMsf,
        Some(Dest::Reg(rf(5))),
        Some(Operand::Imm(0)),
        None,
    );
    assert_eq!(
        fragments(&shaded(&[into]), Vec::new()),
        Err(Refusal::Operation(0))
    );
    let mut late = shaded(&[]);
    let ends = late.len() - 2;
    late[ends] = narrow(Operand::Imm(0));
    assert_eq!(fragments(&late, Vec::new()), Err(Refusal::Sequence(ends)));
    let voted = |apart: bool| {
        let mut run = vec![test(2), narrow(Operand::Imm(0))];
        if apart {
            run.push(nop());
        }
        run.push(deciding(MsfIgnore::Lane, 0));
        run.extend([nop(), nop(), nop()]);
        fragments(&shaded(&run), vec![Uniform::Constant(0)])
    };
    assert_eq!(voted(false), Err(Refusal::Sequence(2)));
    assert_eq!(voted(true), Ok(()));
}

/// A lane covers no sample but those it is proved to: one the hardware gave
/// nothing holds what another context's fragments left there.
#[test]
fn a_lane_covers_no_sample_not_proved_its_own() {
    let [read, masked] = covered();
    let copied = |dest, from, cond| mov(Dest::Reg(rf(dest)), from, cond);
    let either = |a, b| {
        let mut either = op(
            AddOp::Or,
            Some(Dest::Reg(rf(7))),
            Some(Operand::Rf(a)),
            Some(Operand::Imm(0)),
        );
        if let Instruction::Alu(alu) = &mut either {
            alu.raddr_b = ReadB::Reg(rf(b));
        }
        either
    };
    let six = narrow(Operand::Rf(6));
    let seven = narrow(Operand::Rf(7));
    let own: [&[Instruction]; 5] = [
        &[narrow(Operand::Imm(0))],
        &[read, masked, six],
        &[read, copied(7, 5, Cond::Always), seven],
        &[read, masked, either(5, 6), seven],
        // Some lanes keep what was theirs, and the rest take what is.
        &[read, masked, test(2), copied(6, 5, Cond::IfA), six],
    ];
    for (k, run) in own.iter().enumerate() {
        assert_eq!(fragments(&shaded(run), Vec::new()), Ok(()), "run {k}");
    }
    let stray: [(&str, &[Instruction], usize); 6] = [
        ("a register's", &[narrow(Operand::Rf(2))], 0),
        ("an immediate's", &[narrow(Operand::Imm(1))], 0),
        ("either's", &[read, either(5, 2), seven], 2),
        (
            "some lanes'",
            &[read, masked, test(2), copied(6, 2, Cond::IfA), six],
            4,
        ),
        (
            "a register written since",
            &[read, copied(5, 2, Cond::Always), narrow(Operand::Rf(5))],
            2,
        ),
        // The coverage then is no part of the coverage now.
        (
            "what it was",
            &[read, narrow(Operand::Imm(0)), nop(), narrow(Operand::Rf(5))],
            3,
        ),
    ];
    for (whose, run, at) in stray {
        assert_eq!(
            fragments(&shaded(run), Vec::new()),
            Err(Refusal::Coverage(at)),
            "{whose}"
        );
    }
    // Where two paths meet, both must have it.
    let mut forked = vec![read, test(2), deciding(MsfIgnore::Lane, 1)];
    forked.extend([nop(), nop(), nop(), copied(5, 2, Cond::Always)]);
    forked.push(narrow(Operand::Rf(5)));
    assert_eq!(
        fragments(&shaded(&forked), vec![Uniform::Constant(0)]),
        Err(Refusal::Coverage(7))
    );
}

/// The end's three instructions read nothing the thread's successor is
/// started with.
#[test]
fn a_thread_ending_reads_no_register_its_successor_is_given() {
    let mut code = shaded(&[]);
    // The tile written as the thread ends, from its depth's own register.
    let at = code.len() - 3;
    let write = code.remove(at - 1);
    let Instruction::Alu(mut write) = write else {
        panic!("a write");
    };
    write.signals = Signals::THRSW;
    code[at - 1] = Instruction::Alu(write);
    assert_eq!(fragments(&code, Vec::new()), Err(Refusal::Sequence(at - 1)));
    write.raddr_a = rf(5);
    code[at - 1] = Instruction::Alu(write);
    code.insert(0, mov(Dest::Reg(rf(5)), 2, Cond::Always));
    assert_eq!(fragments(&code, Vec::new()), Ok(()));
}

const ONE_BINDING: &[Binding] = &[Binding {
    set: 0,
    number: 0,
    count: 1,
}];

/// Whether a program that runs `run`, given `uniforms`, and then has the threads switch and
/// takes `words` the TMU returns is admitted, `quads` saying whether its lanes read their
/// quads' others.
fn verdict(
    run: &[Instruction],
    uniforms: &[Uniform],
    words: usize,
    quads: bool,
) -> Result<(), Refusal> {
    let (setting, form) = writing();
    let mut code = run.to_vec();
    code.extend([sig(Signals::THRSW, None), nop(), nop()]);
    code.extend((0..words).map(|_| sig(Signals::LDTMU, Some(Dest::Reg(rf(6))))));
    code.extend(shaded(&[]));
    let mut uniforms = uniforms.to_vec();
    uniforms.push(opening(COLOUR));
    let record = |kind| Record {
        binding: 0,
        element: 0,
        kind,
    };
    let program = Program {
        form: Form::Fragment(FragmentForm {
            quads,
            ..form.clone()
        }),
        single_segment: false,
        bindings: ONE_BINDING.to_vec(),
        records: vec![record(RecordKind::Sampled), record(RecordKind::Sampler)],
        ..program(&code, uniforms)
    };
    admit(&program, &Setting::Fragment(setting), &layout(ONE_BINDING))
}

/// A quad's lanes read one another only where every one of them holds what
/// its own context gave it: a program doing so asks for whole quads' loads and
/// votes, and one that does not for covered lanes' alone.
#[test]
fn a_program_reading_its_quads_loads_and_votes_as_whole_quads() {
    for derivative in [AddOp::FDx, AddOp::FDy] {
        let run = [op(
            derivative,
            Some(Dest::Reg(rf(5))),
            Some(Operand::Rf(2)),
            None,
        )];
        assert_eq!(verdict(&run, &[], 0, true), Ok(()));
        assert_eq!(verdict(&run, &[], 0, false), Err(Refusal::Operation(0)));
    }
    // A word loaded: by whole quads, or by covered lanes.
    let load = [mov(magic(Magic::Tmuau), 2, Cond::Always)];
    let configured = |per_lane: bool| [Uniform::Constant(0xffff_ff7f | u32::from(per_lane) << 7)];
    for quads in [false, true] {
        assert_eq!(verdict(&load, &configured(!quads), 1, quads), Ok(()));
        assert_eq!(
            verdict(&load, &configured(quads), 1, quads),
            Err(Refusal::Operation(0))
        );
    }
    // A branch's vote.
    for (quads, ignore) in [(false, MsfIgnore::Lane), (true, MsfIgnore::Quad)] {
        let run = [test(2), deciding(ignore, 0), nop(), nop(), nop()];
        let skip = [Uniform::Constant(0)];
        assert_eq!(verdict(&run, &skip, 0, quads), Ok(()));
        assert_eq!(verdict(&run, &skip, 0, !quads), Err(Refusal::Operation(1)));
    }
}

/// A sample at the level its quad gives is for whole quads alone; and so is a query of that,
/// which answers two words, each a single.
#[test]
fn a_lookup_at_the_level_its_quad_gives_is_made_for_whole_quads() {
    let configure = sig(Signals::WRTMUC, None);
    let give = |register| mov(magic(register), 2, Cond::Always);
    let asking = |words, (halves, quads), third: Option<u32>| {
        let mut words = vec![
            Uniform::Texture { record: 0, words },
            Uniform::Sampler {
                record: 1,
                halves,
                quads,
            },
        ];
        words.extend(third.map(Uniform::Constant));
        words
    };
    let words = |words, quads, third| asking(words, (false, quads), third);
    let sample = [configure, configure, give(Magic::Tmut), give(Magic::Tmus)];
    assert_eq!(verdict(&sample, &words(1, true, None), 1, true), Ok(()));
    assert_eq!(
        verdict(&sample, &words(1, false, None), 1, false),
        Err(Refusal::Operation(3)),
        "its quad's other lanes hold no coordinates"
    );
    assert_eq!(
        verdict(&sample, &words(1, false, None), 1, true),
        Err(Refusal::Operation(3)),
        "for its covered lanes alone"
    );
    let configured = [
        configure,
        configure,
        configure,
        give(Magic::Tmut),
        give(Magic::Tmus),
    ];
    let query = P2_OP.put(LOOKUP_OP) | P2_LEVEL_QUERY.put(1);
    assert_eq!(
        verdict(&configured, &words(0b11, true, Some(query)), 2, true),
        Ok(())
    );
    assert_eq!(
        verdict(&configured, &words(0b111, true, Some(query)), 3, true),
        Err(Refusal::Operation(4)),
        "a query answers two words"
    );
    let halves = asking(0b1, (true, true), Some(query));
    assert_eq!(
        verdict(&configured, &halves, 1, true),
        Err(Refusal::Operation(4)),
        "each a single"
    );
    let off = query | P2_AUTOLOD_OFF.put(1);
    assert_eq!(
        verdict(&configured, &words(0b11, true, Some(off)), 2, true),
        Err(Refusal::Operation(4)),
        "of a level turned off"
    );
}

/// A lookup that never says whether it is made for whole quads is refused, in a stage run for
/// them as in one that is not, and so is a texel written so: the hardware then answers the
/// covered lanes alone, and a slope would be taken of what another context left the rest.
#[test]
fn a_lookup_says_whether_it_is_made_for_whole_quads() {
    let configure = sig(Signals::WRTMUC, None);
    let give = |register| mov(magic(register), 2, Cond::Always);
    let fetch = [configure, give(Magic::Tmut), give(Magic::Tmusf)];
    let write = [configure, give(Magic::Tmud), give(Magic::Tmusf)];
    for quads in [false, true] {
        for (run, words, back) in [(&fetch, 0b1, 1), (&write, 0, 0)] {
            let asked = [Uniform::Texture { record: 0, words }];
            assert_eq!(
                verdict(run, &asked, back, quads),
                Err(Refusal::Sequence(2)),
                "{words} words, {quads}"
            );
        }
    }
}

/// A program is of the form its pipeline's stage takes.
#[test]
fn a_form_unlike_its_setting_is_refused() {
    let (fragment, form) = writing();
    let (vertex, of_vertex) = placing();
    let code = shaded(&[]);
    let as_vertex = Program {
        form: Form::Vertex(of_vertex),
        ..program(&code, vec![opening(COLOUR)])
    };
    assert_eq!(
        admit(&as_vertex, &Setting::Fragment(fragment), &layout(&[])),
        Err(Refusal::Layout)
    );
    let as_fragment = Program {
        form: Form::Fragment(form.clone()),
        ..as_vertex
    };
    assert_eq!(
        admit(&as_fragment, &Setting::Vertex(vertex.clone()), &layout(&[])),
        Err(Refusal::Layout)
    );
    assert_eq!(
        admit(&as_fragment, &Setting::Compute([1; 3]), &layout(&[])),
        Err(Refusal::Layout)
    );
    let pointed = FragmentForm {
        point_place: true,
        ..form.clone()
    };
    assert_eq!(
        fragments_of(&code, Vec::new(), (fragment, pointed)),
        Err(Refusal::Layout),
        "a point's place where no points are drawn"
    );
    let crowded = FragmentForm {
        varyings: vec![varying(0); 65],
        ..form
    };
    assert_eq!(
        fragments_of(&code, Vec::new(), (fragment, crowded)),
        Err(Refusal::Layout)
    );
    let gives = Gives::Shaded(vec![(0, 0); 65]);
    let wide = VertexSetting {
        points: true,
        gives,
        ..vertex
    };
    assert_eq!(
        vertices(&placed(), Vec::new(), (wide, of_vertex)),
        Err(Refusal::Layout)
    );
}
