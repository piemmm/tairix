//! What the model holds a draw's threads to: each rule of the VPM, the
//! varyings, the coverage and the tile buffer broken by one instruction of a
//! program otherwise run.

use alloc::vec;
use alloc::vec::Vec;

use tairix_spirv::Interpolation;

use super::{run_fragments, run_vertices, FragmentBatch, Shaded, VertexBatch, UNGIVEN};
use crate::admit::tests::{
    branch, end, last_switch, magic, mov, nop, op, program, rf, sig, test, together, under,
    Operand, LAST,
};
use crate::model::{Fault, Lanes, Memory, Supply, Tiled, N};
use crate::program::{
    tile_opening, Form, FragmentForm, Pixel, Program, Tests, TileAccess, Uniform, Varying,
    VertexForm,
};
use crate::qpu::{AddOp, Alu, BranchCond, Cond, Dest, Instruction, Magic, Mux, Signals};

/// What the stream gives `access` to open with.
fn open(access: TileAccess) -> Uniform {
    Uniform::Constant(tile_opening(access.config()))
}

/// A target written `pixel`, one value a pixel.
const fn colour(target: u8, pixel: Pixel) -> TileAccess {
    TileAccess::Colour {
        target,
        pixel,
        by_sample: false,
    }
}

fn memory() -> Memory {
    Memory { words: Vec::new() }
}

const NUMBERED: VertexForm = VertexForm {
    instance: true,
    vertex: true,
};

/// `code` run over three vertices of instance seven, given eight rows.
fn gave(code: &[Instruction], uniforms: Vec<Uniform>) -> Result<Vec<Option<Lanes>>, Fault> {
    let program = Program {
        form: Form::Vertex(NUMBERED),
        ..program(code, uniforms)
    };
    let batch = VertexBatch {
        vertices: vec![40, 41, 50],
        instance: 7,
        form: NUMBERED,
        rows: 8,
    };
    run_vertices(&program, &mut memory(), &Supply::default(), &batch)
}

fn read(row: u32, r: u8) -> Instruction {
    op(
        AddOp::LdVpmVIn,
        Some(Dest::Reg(rf(r))),
        Some(Operand::Imm(row)),
        None,
    )
}

fn give(row: Operand, r: u8) -> Instruction {
    op(AddOp::StVpmV, None, Some(row), Some(Operand::Rf(r)))
}

fn wait() -> Instruction {
    op(AddOp::VpmWt, Some(magic(Magic::Nop)), None, None)
}

fn ended(run: &[Instruction]) -> Vec<Instruction> {
    [run, &end()].concat()
}

/// `run` past the thread's last switch, then the end.
fn past_last(run: &[Instruction]) -> Vec<Instruction> {
    [&last_switch(), run, &end()].concat()
}

#[test]
fn a_batch_is_given_its_numbers_and_gives_its_rows_over_them() {
    let run = [
        read(0, 5),
        read(1, 6),
        give(Operand::Imm(3), 5),
        give(Operand::Imm(0), 6),
        wait(),
    ];
    let rows = gave(&ended(&run), Vec::new()).expect("run");
    assert_eq!(rows[3], Some([7; N]), "its instance's");
    let mut numbers = [UNGIVEN; N];
    numbers[..3].copy_from_slice(&[40, 41, 50]);
    assert_eq!(rows[0], Some(numbers), "its vertices', and what no lane is");
    // What it was given lies under what it gives.
    assert!([1, 2, 4, 5, 6, 7].iter().all(|&row| rows[row].is_none()));
    // The attribute no program reads is not one it is given.
    let fault = |run: &[Instruction]| gave(&ended(run), Vec::new()).err();
    assert_eq!(fault(&[read(2, 5)]), Some(Fault::Vpm(0)));
    assert_eq!(fault(&[read(8, 5)]), Some(Fault::Vpm(0)));
    // Nothing is read once anything is given.
    let after = [read(0, 5), give(Operand::Imm(4), 5), read(1, 6), wait()];
    assert_eq!(fault(&after), Some(Fault::Vpm(2)));
    // Past its room, at a row unlike from lane to lane, or by some alone.
    let past = [read(0, 5), give(Operand::Imm(8), 5), wait()];
    assert_eq!(fault(&past), Some(Fault::Vpm(1)));
    let lanes = op(AddOp::Eidx, Some(magic(Magic::R1)), None, None);
    let apart = [read(0, 5), lanes, give(Operand::Acc(Mux::R1), 5), wait()];
    assert_eq!(fault(&apart), Some(Fault::Vpm(2)));
    // Ended while one lands.
    let unwaited = [read(0, 5), give(Operand::Imm(0), 5)];
    assert!(matches!(fault(&unwaited), Some(Fault::Vpm(_))));
}

fn form(varyings: usize) -> FragmentForm {
    FragmentForm {
        varyings: vec![
            Varying {
                location: 0,
                component: 0,
                interpolation: Interpolation::Smooth,
                centroid: false,
            };
            varyings
        ],
        point_place: false,
        centre_w: true,
        quads: false,
        tests: Tests::Early,
    }
}

/// `code` run over four quads of varyings whose slopes are their lanes' numbers
/// and whose constants a hundred and what turn they come in.
fn shaded(code: &[Instruction], uniforms: Vec<Uniform>, varyings: usize) -> Result<Shaded, Fault> {
    shaded_over(code, uniforms, varyings, |_, _, _| None)
}

/// [`shaded`], over a tile holding what `held` answers of a target's pixel's
/// sample: each lane's pixel is its own in a row.
fn shaded_over(
    code: &[Instruction],
    uniforms: Vec<Uniform>,
    varyings: usize,
    held: impl Fn(u8, (u32, u32), Option<u8>) -> Option<[f32; 4]>,
) -> Result<Shaded, Fault> {
    let program = Program {
        form: Form::Fragment(form(varyings)),
        single_segment: false,
        ..program(code, uniforms)
    };
    let lane = |lane: usize| f32::from(u8::try_from(lane).expect("small"));
    let batch = FragmentBatch {
        pixels: core::array::from_fn(|lane| (u32::try_from(lane).expect("small"), 0)),
        coverage: [0b0111; N],
        centre_w: core::array::from_fn(lane),
        centroid_w: [1.0; N],
        depth: [0.5; N],
        back: [false; N],
        varyings: (0..varyings)
            .map(|k| {
                let constant = u32::try_from(100 + k).expect("small");
                (core::array::from_fn(lane), [constant; N])
            })
            .collect(),
    };
    let mut memory = memory();
    let mut tiled = Tiled {
        memory: &mut memory,
        held,
    };
    run_fragments(&program, &mut tiled, &Supply::default(), &batch)
}

/// A varying's slope is in its register at once and its constant in `r5` an
/// instruction on, the one before's until then.
#[test]
fn a_varying_s_constant_lands_an_instruction_after_its_slope() {
    let slope = |r| sig(Signals::LDVARY, Some(Dest::Reg(rf(r))));
    let taken = |r| {
        op(
            AddOp::Or,
            Some(Dest::Reg(rf(r))),
            Some(Operand::Acc(Mux::R5)),
            Some(Operand::Acc(Mux::R5)),
        )
    };
    let word = |r| mov(magic(Magic::Tlb), r, Cond::Always);
    let opening = colour(0, Pixel::Words(4));
    let loads = [slope(5), slope(6), taken(7), taken(8)];
    let writes = [
        mov(magic(Magic::Tlbu), 5, Cond::Always),
        word(6),
        word(7),
        word(8),
    ];
    let code = [&loads[..], &past_last(&writes)].concat();
    let written = shaded(&code, vec![open(opening)], 2).expect("run");
    let words = &written.colours[0].as_ref().expect("written").words;
    assert_eq!(words[0], words[1], "one slope each");
    assert_eq!(words[2], [100; N], "as the second is loaded");
    assert_eq!(words[3], [101; N]);
    let fault = |run: &[Instruction], varyings| {
        let code = [run, &past_last(&[])].concat();
        shaded(&code, vec![Uniform::Constant(0)], varyings).err()
    };
    assert_eq!(fault(&[slope(5), taken(6)], 1), Some(Fault::Undefined(1)));
    assert_eq!(
        fault(&[slope(5), nop(), slope(6)], 1),
        Some(Fault::Varying(2))
    );
    assert!(matches!(fault(&[nop()], 1), Some(Fault::Varying(_))));
    for at in 0..3 {
        let mut code = past_last(&[mov(magic(Magic::Tlbu), 2, Cond::Always)]);
        let first = code.len() - 3;
        let raised = [Signals::THRSW, Signals::NONE, Signals::NONE][at];
        code[first + at] = sig(Signals::LDVARY | raised, Some(magic(Magic::R0)));
        let depth = open(TileAccess::Depth { own: true });
        let fault = shaded(&code, vec![depth], 1).err();
        assert_eq!(
            fault,
            Some(Fault::Varying(first + at)),
            "as the thread ends"
        );
    }
    // A uniform where the constant lands.
    let load = sig(Signals::LDUNIF, None);
    assert_eq!(fault(&[slope(5), load], 1), Some(Fault::Varying(1)));
    // One asked for as the thread switches lands in another's.
    let switched = [sig(Signals::THRSW, None), slope(5), nop()];
    let program = Program {
        form: Form::Fragment(form(1)),
        single_segment: false,
        ..program(&[&switched[..], &past_last(&[])].concat(), Vec::new())
    };
    let batch = FragmentBatch {
        pixels: [(0, 0); N],
        coverage: [1; N],
        centre_w: [1.0; N],
        centroid_w: [1.0; N],
        depth: [0.0; N],
        back: [false; N],
        varyings: vec![([0.0; N], [0; N])],
    };
    assert_eq!(
        run_fragments(&program, &mut memory(), &Supply::default(), &batch).err(),
        Some(Fault::Varying(1))
    );
}

/// Coverage only narrows, and what is written of the tile is as it then
/// stands.
#[test]
fn a_lane_covers_no_more_than_it_did() {
    let narrow = |to| {
        op(
            AddOp::SetMsf,
            Some(magic(Magic::Nop)),
            Some(Operand::Imm(to)),
            None,
        )
    };
    let tile = mov(magic(Magic::Tlbu), 2, Cond::Always);
    let open = || vec![open(TileAccess::Depth { own: true })];
    let written = shaded(&past_last(&[narrow(0b0101), tile]), open(), 0).expect("run");
    assert_eq!(written.coverage, [0b0101; N]);
    assert_eq!(written.depth, Some(Some([0.5f32.to_bits(); N])));
    let fault = |run: &[Instruction], stream: Vec<Uniform>| {
        let stream = stream.into_iter().chain(open()).collect();
        shaded(&past_last(run), stream, 0).err()
    };
    assert_eq!(
        fault(&[narrow(0b1000), tile], Vec::new()),
        Some(Fault::Coverage(LAST)),
        "a sample its primitive does not"
    );
    // The tile's depth test takes samples too, in what order beside it nothing tells.
    let beside = together(narrow(0b0101), tile);
    assert_eq!(fault(&[beside], Vec::new()), Some(Fault::Tile(LAST)));
    // A branch votes over the coverage as it stood.
    let voted = |apart: &[Instruction]| {
        let branch = branch(BranchCond::AnyA, 0);
        let mut run = vec![test(5), narrow(0b0101)];
        run.extend_from_slice(apart);
        run.extend([branch, nop(), nop(), nop(), tile]);
        let whole = [&[mov(Dest::Reg(rf(5)), 0, Cond::Always)], &run[..]].concat();
        fault(&whole, vec![Uniform::Constant(0)])
    };
    assert_eq!(voted(&[]), Some(Fault::Coverage(LAST + 3)));
    assert_eq!(voted(&[nop()]), None);
}

/// The VPM is neither given a row nor waited for as a thread ends, and a wait or a row's
/// read is every lane's.
#[test]
fn the_vpm_is_settled_by_every_lane_before_the_thread_ends() {
    let fault = |code: &[Instruction]| gave(code, Vec::new()).err();
    let given = [read(0, 5), give(Operand::Imm(0), 5), wait()];
    assert_eq!(fault(&ended(&given)), None);
    for (at, late) in [(3, wait()), (4, give(Operand::Imm(0), 5)), (5, wait())] {
        let mut code = ended(&given);
        code[at] = match late {
            Instruction::Alu(alu) if at == 3 => Instruction::Alu(Alu {
                signals: Signals::THRSW,
                ..alu
            }),
            late => late,
        };
        assert_eq!(fault(&code), Some(Fault::Vpm(at)));
    }
    for some in [wait(), read(0, 6)] {
        let run = [read(0, 5), test(5), under(some, Cond::IfA)];
        assert_eq!(fault(&ended(&run)), Some(Fault::Unmodelled(2)));
    }
}

/// An access's configuration, as Mesa's compiler packs it, names it again, and
/// no other byte names any; the word opening one leaves each after it the
/// default, four halves of the first target.
#[test]
fn a_tile_access_is_named_by_its_configuration() {
    let of = |target, pixel, by_sample| TileAccess::Colour {
        target,
        pixel,
        by_sample,
    };
    let mut named = vec![
        (0x84, TileAccess::Depth { own: false }),
        (0x8c, TileAccess::Depth { own: true }),
        (0xff, of(0, Pixel::Halves { four: true }, false)),
        (0xfb, of(0, Pixel::Halves { four: true }, true)),
        (0xde, of(4, Pixel::Halves { four: false }, false)),
    ];
    for target in 0..8 {
        for channels in 1..=4 {
            for (each, by_sample) in [(1 << 2, false), (0, true)] {
                let config = (7 - target) << 3 | each | (channels - 1);
                named.push((config, of(target, Pixel::Words(channels), by_sample)));
            }
        }
    }
    for &(config, write) in &named {
        assert_eq!(
            (write.config(), TileAccess::of(config, false)),
            (config, Some(write))
        );
    }
    let every = 0..=u8::MAX;
    let known = |reads| {
        every
            .clone()
            .filter_map(|c| TileAccess::of(c, reads))
            .count()
    };
    assert_eq!(known(false), 2 + 8 * 2 * 2 + 8 * 4 * 2);
    assert_eq!(tile_opening(0x84), 0xffff_ff84);
    // One its pipeline masks is configured as the least of the first target's.
    for (halves, least) in [
        (false, Pixel::Words(1)),
        (true, Pixel::Halves { four: false }),
    ] {
        let (masked, colour) = (TileAccess::Masked { halves }, of(0, least, false));
        assert_eq!(
            (masked.config(), masked.parts()),
            (colour.config(), colour.parts())
        );
    }

    // A read is configured as the write of the same four halves.
    for (config, target, by_sample) in [(0xff, 0, false), (0xfb, 0, true), (0xe3, 3, true)] {
        let read = TileAccess::Read { target, by_sample };
        assert_eq!(
            (read.config(), TileAccess::of(config, true)),
            (config, Some(read))
        );
    }
    assert_eq!(known(true), 8 * 2);
}

/// The tile buffer takes each target's words in turn and whole, configured as
/// the driver's programs configure them, past the last switch alone.
#[test]
fn a_tile_write_out_of_turn_is_a_fault() {
    let word = |dest| mov(magic(dest), 2, Cond::Always);
    let words = |target, words| colour(target, Pixel::Words(words));
    let fault = |run: &[Instruction], uniforms| shaded(&past_last(run), uniforms, 0).err();
    let tile = |at| Some(Fault::Tile(LAST + at));
    let two = [word(Magic::Tlbu), word(Magic::Tlb)];
    assert_eq!(fault(&two, vec![open(words(1, 2))]), None);
    // The default takes four halves, which a pair of words may hold already.
    assert_eq!(fault(&[word(Magic::Tlb); 2], Vec::new()), None);
    let halves = op(
        AddOp::VfPack,
        Some(magic(Magic::Tlbu)),
        Some(Operand::Rf(2)),
        Some(Operand::Rf(2)),
    );
    // Halves where a word is taken.
    assert_eq!(fault(&[halves], vec![open(words(0, 1))]), tile(0));
    // A configuration while a write is open.
    let twice = [word(Magic::Tlbu), word(Magic::Tlbu)];
    let both = vec![open(words(1, 2)), open(words(2, 1))];
    assert_eq!(fault(&twice, both), tile(1));
    // One left open, and a target written again.
    assert!(matches!(
        fault(&two[..1], vec![open(words(1, 2))]),
        Some(Fault::Tile(_))
    ));
    let again = vec![open(words(1, 1)), open(words(1, 1))];
    assert_eq!(fault(&twice, again), tile(1));
    // A byte the driver configures no write by.
    let unknown = vec![Uniform::Constant(0xffff_ff40)];
    assert_eq!(fault(&[word(Magic::Tlbu)], unknown), tile(0));
    // By some lanes alone.
    let some = [test(2), mov(magic(Magic::Tlbu), 2, Cond::IfA)];
    assert_eq!(fault(&some, vec![open(words(0, 1))]), tile(1));
    let batch = FragmentBatch {
        pixels: [(0, 0); N],
        coverage: [1; N],
        centre_w: [1.0; N],
        centroid_w: [1.0; N],
        depth: [0.0; N],
        back: [false; N],
        varyings: Vec::new(),
    };
    // Before it, or in a thread started past it, which waits for no other's
    // fragments.
    for single_segment in [false, true] {
        let early = Program {
            form: Form::Fragment(form(0)),
            single_segment,
            ..program(&ended(&two[..1]), vec![open(words(0, 1))])
        };
        assert_eq!(
            run_fragments(&early, &mut memory(), &Supply::default(), &batch).err(),
            Some(Fault::Tile(0)),
            "{single_segment}"
        );
    }
}

/// A pixel read back is what the tile holds of its lane's own: two halves a
/// word, red's lowest, each sample's in turn where it is asked so.
#[test]
fn a_pixel_read_of_the_tile_is_its_lane_s_own() {
    let load = |signals, r| sig(signals, Some(Dest::Reg(rf(r))));
    let word = |dest, r| mov(magic(dest), r, Cond::Always);
    let held = |target: u8, (x, y): (u32, u32), sample: Option<u8>| {
        assert_eq!(y, 0);
        let x = f32::from(u8::try_from(x).expect("small"));
        let sample = sample.map_or(9.0, f32::from);
        Some([x, sample, f32::from(target), -0.5])
    };
    // The first target is read by the default, with no word of the stream.
    let run = [
        load(Signals::LDTLB, 5),
        load(Signals::LDTLB, 6),
        word(Magic::Tlbu, 5),
        word(Magic::Tlb, 6),
    ];
    let words = colour(1, Pixel::Words(2));
    let ran = shaded_over(&past_last(&run), vec![open(words)], 0, held).expect("run");
    let packed = |low: f32, high: f32| {
        let half = |value| u32::from(tairix_util::mathf::to_half(value));
        half(low) | half(high) << 16
    };
    let lane = |lane: usize| f32::from(u8::try_from(lane).expect("small"));
    let words = &ran.colours[1].as_ref().expect("written").words;
    assert_eq!(words[0], core::array::from_fn(|x| packed(lane(x), 9.0)));
    assert_eq!(words[1], [packed(0.0, -0.5); N]);

    // Each sample's in turn, of the third target.
    let read = TileAccess::Read {
        target: 2,
        by_sample: true,
    };
    assert_eq!(read.parts(), 8);
    let mut run = vec![load(Signals::LDTLBU, 5)];
    run.extend((6..13).map(|r| load(Signals::LDTLB, r)));
    let first = Magic::Tlbu;
    run.extend((5..13).map(|r| word(if r == 5 { first } else { Magic::Tlb }, r)));
    let written = TileAccess::Colour {
        target: 0,
        pixel: Pixel::Halves { four: true },
        by_sample: true,
    };
    let ran = shaded_over(&past_last(&run), vec![open(read), open(written)], 0, held).expect("run");
    let written = ran.colours[0].as_ref().expect("written");
    assert!(written.halves && written.by_sample);
    for sample in 0..4 {
        let first = core::array::from_fn(|x| packed(lane(x), lane(sample)));
        assert_eq!(written.words[2 * sample], first);
        assert_eq!(written.words[2 * sample + 1], [packed(2.0, -0.5); N]);
    }
}

/// Every read comes before any write, each target's once and whole, of a tile
/// that holds it.
#[test]
fn a_tile_read_out_of_turn_is_a_fault() {
    let plain = |r| sig(Signals::LDTLB, Some(Dest::Reg(rf(r))));
    let opened = |r| sig(Signals::LDTLBU, Some(Dest::Reg(rf(r))));
    let word = |dest| mov(magic(dest), 2, Cond::Always);
    let read = |target| {
        open(TileAccess::Read {
            target,
            by_sample: false,
        })
    };
    let fault = |run: &[Instruction], uniforms| {
        shaded_over(&past_last(run), uniforms, 0, |target, _, _| {
            (target < 2).then_some([0.0; 4])
        })
        .err()
    };
    let tile = |at| Some(Fault::Tile(LAST + at));
    let one = open(colour(3, Pixel::Words(1)));
    let whole = [plain(5), plain(6), word(Magic::Tlbu)];
    assert_eq!(fault(&whole, vec![one]), None);
    let late = [word(Magic::Tlbu), plain(5), plain(6)];
    assert_eq!(fault(&late, vec![one]), tile(1));
    let half = [plain(5), word(Magic::Tlbu)];
    assert_eq!(fault(&half, vec![one]), tile(1));
    let twice = [plain(5), plain(6), opened(7), plain(8), word(Magic::Tlbu)];
    assert_eq!(fault(&twice, vec![read(1), one]), None);
    assert_eq!(fault(&twice, vec![read(0), one]), tile(2));
    assert_eq!(fault(&twice, vec![read(2), one]), tile(2));
    let words = vec![open(colour(0, Pixel::Words(2))), one];
    assert_eq!(fault(&[opened(5), plain(6)], words), tile(0));
}
