extern crate std;

use std::string::ToString;
use std::vec::Vec;

use super::alu::{dest_of, match_form, Fields};
use super::field::{
    Field, ADD_A, ADD_B, BRANCH_ADDR_HIGH, BRANCH_ADDR_LOW, BRANCH_BDI, BRANCH_BDU, BRANCH_COND,
    BRANCH_MSFIGN, BRANCH_SIG, BRANCH_UB, COND, MA, MM, MUL_A, MUL_B, OP_ADD, OP_MUL, RADDR_A,
    RADDR_B, SIG, WADDR_A, WADDR_M,
};
use super::op::Operation;
use super::{
    AddOp, Alu, Branch, BranchCond, Cond, CondField, Dest, Flags, Input, Instruction, Magic,
    MsfIgnore, MulOp, Mux, Pack, Push, ReadB, Refusal, Reg, Rotation, Signals, Slot, SmallImm,
    Target, UniformTarget, Unit, Unpack, Update,
};

/// Mesa's V3D 4.2 disassembler vectors (`src/broadcom/qpu/tests/qpu_disasm.c`,
/// MIT): each word and the text Mesa's disassembler gives it.
const MESA_VECTORS: [(u64, &str); 45] = [
    (
        0x3d00_3186_bb80_0000,
        "nop                           ; nop                         ; ldvary.rf0",
    ),
    (
        0x3c20_3181_0582_9000,
        "fadd r1, r1, r5               ; nop                         ; thrsw",
    ),
    (
        0x3c40_3186_bb81_d000,
        "vpmsetup -, r5                ; nop                         ; ldunif",
    ),
    (
        0x3c00_2380_b6ed_b000,
        "or rf0, r3, r3                ; mov vpm, r3",
    ),
    (
        0x9c09_4ade_f634_b000,
        "ffloor.ifb rf30.l, r3         ; fmul.pushz rf43.l, r5, r1.h",
    ),
    (
        0xb004_4c56_ba32_6840,
        "flpop rf22, rf33              ; fmul.pushz rf49.l, r4.h, r1.abs",
    ),
    (
        0x101e_8b6e_8aad_4000,
        "fmax.nornn rf46, r4.l, r2.l   ; vfmul.ifnb rf45, r3, r5",
    ),
    (
        0x1857_d3c2_1982_5000,
        "faddnf.norc r2.l, r5.l, r4    ; vfmul.ifb rf15, r0.ll, r4   ; ldunif",
    ),
    (
        0x1c0a_0dfd_e229_4000,
        "fcmp.ifna rf61.h, r4.abs, r2.l; vfmul rf55, r2.hh, r1",
    ),
    (
        0x2011_c89b_402c_c000,
        "fsub.norz rf27, r4.abs, r1.abs; vfmul.ifa rf34, r3.swp, r1",
    ),
    (
        0xe01b_42ab_3bb0_63c0,
        "vfpack.andnc rf43, rf15.l, r0.h; fmul.ifna rf10.h, r4.l, r5.abs",
    ),
    (
        0x600b_8b87_fb4d_1000,
        "fdx.ifnb rf7.h, r1.l          ; fmul.pushn rf46, r3.l, r2.abs",
    ),
    (
        0x5de2_4398_bbdc_6218,
        "vflb.andnn rf24               ; fmul rf14, -8, rf8.h",
    ),
    (
        0x25ef_83d8_b166_f00f,
        "vfmin.pushn rf24, 15.ff, r5   ; smul24.ifnb rf15, r1, r3",
    ),
    (
        0xaded_cdf7_0839_f990,
        "faddnf.pushc rf55, -16.l, r3.abs; fmul.ifb rf55.l, rf38.l, r1.h",
    ),
    (
        0x7dff_89fa_6a01_f020,
        "fsub.nornc rf58.h, 0x3b800000.l, r3.l; fmul.ifnb rf39, r0.h, r0.h",
    ),
    (0x0200_0006_0020_34c0, "b.anyap  rf19"),
    (0x0267_9356_b420_1000, "b.anyap  -1268280496"),
    (0x02b7_6a2d_d040_0000, "b.anynaq  zero_addr+0xd0b76a28"),
    (0x0200_0005_0040_2000, "b.anynaq  lri"),
    (0x0216_fe16_7301_c8c0, "bu.anya  zero_addr+0x7316fe10, rf35"),
    (0x0200_0005_0040_e000, "bu.anynaq  lri, r:unif"),
    (0x0200_0003_0000_6000, "bu.na0  lri, a:unif"),
    (0x3c00_3187_3580_8000, "vfpack tlb, r0, r1            ; nop"),
    (
        0xe057_1c93_8e8d_5000,
        "fmax.andc recip, r5.h, r2.l   ; fmul.ifb rf50.h, r3.l, r4.abs; ldunif",
    ),
    (
        0xc040_98d4_382c_9000,
        "add.pushn rsqrt, r1, r1       ; fmul rf35.h, r3.abs, r1.abs ; ldunif",
    ),
    (
        0x481e_dcd6_b318_4500,
        "vfmin.norn log, r4.hh, r0     ; fmul.ifnb rf51, rf20.abs, r0.l",
    ),
    (
        0x0416_18d5_7c45_3000,
        "shl.andn exp, r3, r2          ; add.ifb rf35, r1, r2",
    ),
    (
        0x7048_e5da_4927_2800,
        "fsub.ifa rf26, r2.l, rf32     ; fmul.pushc sin, r1.h, r1.abs; ldunif",
    ),
    (
        0x1f01_0520_cf60_a000,
        "fcmp.andz rf32, r2.h, r1.h    ; vfmul rf20, r0.hh, r3       ; ldunifa",
    ),
    (
        0x9320_45e6_c16e_a000,
        "fcmp rf38, r2.abs, r5         ; fmul rf23.l, r3, r3.abs     ; ldunifarf.rf1",
    ),
    (
        0xd72f_0434_e43a_e5c0,
        "fcmp rf52.h, rf23, r5.abs     ; fmul rf16.h, rf23, r1       ; ldunifarf.rf60",
    ),
    (
        0xdb30_48eb_9d53_3780,
        "fmax rf43.l, r3.h, rf30       ; fmul rf35.h, r4, r2.l       ; ldunifarf.r1",
    ),
    (
        0x7336_2047_1e6c_e700,
        "faddnf rf7.l, rf28.h, r1.l    ; fmul r1, r3.h, r3.abs       ; ldunifarf.rsqrt2",
    ),
    (
        0x9c09_4ade_f634_b000,
        "ffloor.ifb rf30.l, r3         ; fmul.pushz rf43.l, r5, r1.h",
    ),
    (
        0x3de0_20c7_bdfd_200d,
        "ldvpmg_in rf7, r2, r2         ; mov r3, 13",
    ),
    (
        0x3de0_2040_f8ff_7201,
        "stvpmv 1, rf8                 ; mov r1, 1",
    ),
    (
        0xd800_0e50_bb2d_3000,
        "sampid rf16                   ; fmul rf57.h, r3, r1.l",
    ),
    (
        0xe98d_60c1_ba2a_ef80,
        "recip rf1, rf62               ; fmul r3.h, r2.l, r1.l       ; ldunifrf.rf53",
    ),
    (
        0x7d87_c2de_bc51_c000,
        "rsqrt rf30, r4                ; fmul rf11, r4.h, r2.h       ; ldunifrf.rf31",
    ),
    (
        0xb182_475a_bc2b_b000,
        "rsqrt2 rf26, r3               ; fmul rf29.l, r2.h, r1.abs   ; ldunifrf.rf9",
    ),
    (
        0x7988_0808_bc0b_6900,
        "sin rf8, rf36                 ; fmul rf32, r2.h, r0.l       ; ldunifrf.rf32",
    ),
    (
        0x0409_2094_bc5a_28c0,
        "exp.ifb rf20, r2              ; add r2, rf35, r2",
    ),
    (
        0xe006_48bf_bc32_a000,
        "log rf63, r2                  ; fmul.andnn rf34.h, r4.l, r1.abs",
    ),
    (
        0x3c20_3192_bb81_4000,
        "barrierid syncb               ; nop                         ; thrsw",
    ),
];

/// The add, mul and signal fields of an instruction both ALUs of which do
/// nothing, raising no signal.
fn nops() -> u64 {
    Instruction::Alu(Alu {
        add: Slot::<AddOp>::NOP,
        mul: Slot::<MulOp>::NOP,
        raddr_a: Reg::default(),
        raddr_b: ReadB::default(),
        signals: Signals::NONE,
        cond: CondField::default(),
    })
    .encode()
    .expect("two nops encode")
}

fn with<const WIDTH: u32>(word: u64, field: Field<WIDTH>, value: u32) -> u64 {
    (word & !field.mask()) | field.put(value)
}

/// Every word decoded is canonical: it encodes back to itself.
fn holds_round_trip(word: u64) -> Option<Instruction> {
    let instruction = Instruction::decode(word).ok()?;
    assert_eq!(
        instruction.encode(),
        Ok(word),
        "{word:#018x} decoded to {instruction:?}"
    );
    Some(instruction)
}

#[test]
fn every_mesa_vector_decodes_to_its_text_and_encodes_back() {
    for (word, text) in MESA_VECTORS {
        let instruction = Instruction::decode(word)
            .unwrap_or_else(|refusal| panic!("{word:#018x} refused: {refusal:?}"));
        assert_eq!(instruction.to_string(), text, "{word:#018x}");
        assert_eq!(instruction.encode(), Ok(word), "{text}");
    }
}

#[test]
fn the_operand_order_of_each_pair_told_apart_by_it_is_the_encodings() {
    let mut swapped = 0;
    for (word, text) in MESA_VECTORS {
        let Ok(Instruction::Alu(mut alu)) = Instruction::decode(word) else {
            continue;
        };
        if !alu.add.op.reorders_operands() {
            continue;
        }
        core::mem::swap(&mut alu.add.a, &mut alu.add.b);
        assert_eq!(Instruction::Alu(alu).encode(), Ok(word), "{text}");
        swapped += 1;
    }
    // One `fadd`, three `faddnf` and three `fmax`: Mesa's vectors hold no `fmin`.
    assert_eq!(swapped, 7);
}

#[test]
fn only_the_float_pairs_told_apart_by_operand_order_reorder_them() {
    let reordering: Vec<AddOp> = AddOp::ALL
        .into_iter()
        .filter(|op| op.reorders_operands())
        .collect();
    assert_eq!(
        reordering,
        [AddOp::FAdd, AddOp::FAddNf, AddOp::FMin, AddOp::FMax]
    );
}

#[test]
fn every_add_field_combination_encodes_back_or_is_refused_and_names_one_operation() {
    let base = nops();
    let mut decoded = 0_u32;
    for opcode in 0..=255_u8 {
        for (a, b) in (0..8_u8).flat_map(|a| (0..8_u8).map(move |b| (a, b))) {
            for magic in [false, true] {
                for waddr in [0, 1, 2, 3, 6, 9, 24, 25, 31, 32, 46, 47, 55, 63] {
                    let fields = Fields {
                        opcode,
                        a,
                        b,
                        waddr,
                        magic,
                    };
                    let matches = AddOp::ALL
                        .iter()
                        .filter(|op| {
                            match_form(op.form(), fields).is_some()
                                && dest_of(**op, fields).is_some()
                        })
                        .count();
                    assert!(matches <= 1, "{fields:?} names {matches} add operations");
                    let mut word = with(base, OP_ADD, opcode.into());
                    word = with(word, ADD_A, a.into());
                    word = with(word, ADD_B, b.into());
                    word = with(word, WADDR_A, waddr.into());
                    word = with(word, MA, magic.into());
                    if holds_round_trip(word).is_some() {
                        decoded += 1;
                    }
                }
            }
        }
    }
    assert!(decoded > 100_000, "only {decoded} add encodings decoded");
}

#[test]
fn every_mul_field_combination_encodes_back_or_is_refused_and_names_one_operation() {
    let base = nops();
    let mut decoded = 0_u32;
    for opcode in 1..=63_u8 {
        for (a, b) in (0..8_u8).flat_map(|a| (0..8_u8).map(move |b| (a, b))) {
            for magic in [false, true] {
                for waddr in [0, 5, 6, 7, 19, 25, 32, 40, 54, 55, 56, 63] {
                    let fields = Fields {
                        opcode,
                        a,
                        b,
                        waddr,
                        magic,
                    };
                    let matches = MulOp::ALL
                        .iter()
                        .filter(|op| {
                            match_form(op.form(), fields).is_some()
                                && dest_of(**op, fields).is_some()
                        })
                        .count();
                    assert!(matches <= 1, "{fields:?} names {matches} mul operations");
                    let mut word = with(base, OP_MUL, opcode.into());
                    word = with(word, MUL_A, a.into());
                    word = with(word, MUL_B, b.into());
                    word = with(word, WADDR_M, waddr.into());
                    word = with(word, MM, magic.into());
                    if holds_round_trip(word).is_some() {
                        decoded += 1;
                    }
                }
            }
        }
    }
    assert!(decoded > 20_000, "only {decoded} mul encodings decoded");
}

#[test]
fn every_signal_and_condition_field_encodes_back_or_is_refused() {
    // A `mov` reading mux B, so a small immediate the signal places is read.
    let base = with(with(with(nops(), MUL_B, 7), MUL_A, 7), WADDR_M, 0);
    let base = with(base, MM, 0);
    let mut decoded = 0_u32;
    for sig in 0..32 {
        for cond in 0..128 {
            if holds_round_trip(with(with(base, SIG, sig), COND, cond)).is_some() {
                decoded += 1;
            }
        }
    }
    assert!(
        decoded > 2_000,
        "only {decoded} signal and condition fields decoded"
    );
}

#[test]
fn every_branch_field_combination_encodes_back_or_is_refused() {
    let base = BRANCH_SIG.put(0b10);
    let mut decoded = 0_u32;
    for cond in 0..8 {
        for msfign in 0..4 {
            for bdi in 0..4 {
                for (ub, bdu) in (0..2).flat_map(|ub| (0..8).map(move |bdu| (ub, bdu))) {
                    for raddr in [0, 5] {
                        for offset in [0_u32, 8, 0xffff_fff8, 0x7316_fe10] {
                            let word = base
                                | BRANCH_COND.put(cond)
                                | BRANCH_MSFIGN.put(msfign)
                                | BRANCH_BDI.put(bdi)
                                | BRANCH_UB.put(ub)
                                | BRANCH_BDU.put(bdu)
                                | RADDR_A.put(raddr)
                                | BRANCH_ADDR_LOW.put((offset & 0x00ff_ffff) >> 3)
                                | BRANCH_ADDR_HIGH.put(offset >> 24);
                            if holds_round_trip(word).is_some() {
                                decoded += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(decoded > 500, "only {decoded} branches decoded");
}

/// Every slot model of `op`: each pack, operand and unpack it could be given,
/// with or without a destination of each kind.
fn slot_models<Op: Operation>(op: Op) -> Vec<Slot<Op>> {
    let muxes = [Mux::R0, Mux::R3, Mux::R5, Mux::A, Mux::B];
    let inputs: Vec<Input> = muxes
        .iter()
        .flat_map(|&mux| Unpack::ALL.map(|unpack| Input { mux, unpack }))
        .collect();
    let operands = |count| -> Vec<Option<Input>> {
        if count {
            inputs.iter().copied().map(Some).collect()
        } else {
            std::vec![None]
        }
    };
    let dests = [
        None,
        Some(reg(0)),
        Some(reg(63)),
        Some(Dest::Magic(Magic::Nop)),
        Some(Dest::Magic(Magic::Tmud)),
        Some(Dest::Magic(Magic::R5rep)),
    ];
    let sources = op.form().sources();
    let mut models = Vec::new();
    for dest in dests {
        for pack in [Pack::None, Pack::L, Pack::H] {
            for &a in &operands(sources >= 1) {
                for &b in &operands(sources >= 2) {
                    models.push(Slot {
                        op,
                        dest,
                        pack,
                        a,
                        b,
                    });
                }
            }
        }
    }
    models
}

/// `alu` with each read address an operand could want, and the encoded
/// model's round trip held: it decodes back to itself, a pair's operands in
/// the order the encoding gives them. Returns whether any variant encoded.
fn holds_model_round_trip(alu: Alu) -> bool {
    let mut encoded = false;
    for raddr_b in [
        ReadB::default(),
        ReadB::Imm(SmallImm::new(5).expect("in range")),
    ] {
        let model = Instruction::Alu(Alu { raddr_b, ..alu });
        let Ok(word) = model.encode() else {
            continue;
        };
        encoded = true;
        let decoded = Instruction::decode(word).expect("an encoded word decodes");
        let Instruction::Alu(mut swapped) = model else {
            unreachable!("an ALU model");
        };
        core::mem::swap(&mut swapped.add.a, &mut swapped.add.b);
        assert!(
            decoded == model
                || (swapped.add.op.reorders_operands() && decoded == Instruction::Alu(swapped)),
            "{model:?} came back {decoded:?}"
        );
    }
    encoded
}

#[test]
fn every_slot_model_encodes_and_decodes_back_to_itself_or_is_refused() {
    let alu = |add, mul| Alu {
        add,
        mul,
        raddr_a: Reg::default(),
        raddr_b: ReadB::default(),
        signals: Signals::NONE,
        cond: CondField::default(),
    };
    for op in AddOp::ALL {
        let encoded = slot_models(op)
            .into_iter()
            .filter(|slot| holds_model_round_trip(alu(*slot, Slot::<MulOp>::NOP)))
            .count();
        assert!(encoded > 0, "no model of {op:?} encoded");
    }
    for op in MulOp::ALL {
        let encoded = slot_models(op)
            .into_iter()
            .filter(|slot| holds_model_round_trip(alu(Slot::<AddOp>::NOP, *slot)))
            .count();
        assert!(encoded > 0, "no model of {op:?} encoded");
    }
}

#[test]
fn every_operation_table_lists_each_operation_once() {
    for (at, op) in AddOp::ALL.iter().enumerate() {
        assert!(!AddOp::ALL[..at].contains(op), "{op:?} listed twice");
    }
    for (at, op) in MulOp::ALL.iter().enumerate() {
        assert!(!MulOp::ALL[..at].contains(op), "{op:?} listed twice");
    }
    for (at, magic) in Magic::ALL.iter().enumerate() {
        assert!(!Magic::ALL[..at].contains(magic), "{magic:?} listed twice");
        assert_eq!(Magic::of(magic.code()), Some(*magic));
    }
    for (at, mux) in Mux::ALL.iter().enumerate() {
        assert_eq!(usize::from(mux.code()), at, "{mux:?} out of place");
    }
    for (at, unpack) in Unpack::ALL.iter().enumerate() {
        assert!(
            !Unpack::ALL[..at].contains(unpack),
            "{unpack:?} listed twice"
        );
    }
}

#[test]
fn only_the_defined_magic_addresses_are_named() {
    let named: Vec<u8> = (0..64).filter(|code| Magic::of(*code).is_some()).collect();
    let expected: Vec<u8> = (0..=24).chain(32..=46).chain([55]).collect();
    assert_eq!(named, expected);
}

#[test]
fn the_small_immediates_are_the_v3d_table() {
    let mut expected: Vec<u32> = (0..16).collect();
    expected.extend((-16_i32..0).map(i32::cast_unsigned));
    let power_of_two_bits = |exponent: i32| (127 + exponent).cast_unsigned() << 23;
    expected.extend((-8_i32..=7).map(power_of_two_bits));
    let values: Vec<u32> = (0..SmallImm::COUNT)
        .map(|index| SmallImm::new(index).expect("in range").value())
        .collect();
    assert_eq!(values, expected);
    assert_eq!(SmallImm::new(SmallImm::COUNT), None);
    for value in expected {
        assert_eq!(SmallImm::of_value(value).map(SmallImm::value), Some(value));
    }
}

/// Each rotation the second read address holds under `rot`, by the lanes it
/// moves a value up as `py-videocore6` packs them: from 1 to 15 as itself, down
/// by so many as 32 less, and by `r5` as none. None is by sixteen or read from a
/// word past them, and one shows after its signal.
#[test]
fn a_rotation_is_the_second_read_address_under_its_signal() {
    let moved = Slot {
        op: MulOp::Mov,
        dest: Some(Dest::Magic(Magic::R1)),
        pack: Pack::None,
        a: Some(Input::from(Mux::R0)),
        b: None,
    };
    let rotating = |raddr_b| {
        Instruction::Alu(Alu {
            add: Slot::<AddOp>::NOP,
            mul: moved,
            raddr_a: Reg::default(),
            raddr_b,
            signals: Signals::ROT,
            cond: CondField::default(),
        })
    };
    let by = |code: u8| Rotation::new(code).map(|rotation| rotating(ReadB::Rotate(rotation)));
    let base = by(1).and_then(|one| one.encode().ok()).expect("encodes");
    for code in 0..Reg::COUNT {
        let word = with(base, RADDR_B, code.into());
        let lanes = match code {
            0 => Some(None),
            1..=15 => Some(Some(code)),
            17..=31 => Some(Some(code - 16)),
            _ => None,
        };
        assert_eq!(Rotation::new(code).map(Rotation::lanes), lanes, "{code}");
        assert_eq!(
            Instruction::decode(word),
            by(code).ok_or(Refusal::Rotation),
            "{code}"
        );
        if let Some(instruction) = holds_round_trip(word) {
            let shown = lanes.flatten().map_or("r5".into(), |up| up.to_string());
            let text = instruction.to_string();
            assert!(text.contains("; mov r1, r0"), "{text}");
            assert!(text.ends_with(&std::format!("; rot.{shown}")), "{text}");
        }
    }
    for up in 0..=Reg::COUNT {
        let one = Rotation::up(up);
        assert_eq!(
            one.and_then(Rotation::lanes),
            (1..=15).contains(&up).then_some(up)
        );
    }
}

/// A rotation goes with its signal alone, and no operand reads where it lies.
#[test]
fn a_rotation_without_its_signal_or_beside_an_operand_of_mux_b_is_refused() {
    let moved = |mux| Slot {
        op: MulOp::Mov,
        dest: Some(Dest::Magic(Magic::R1)),
        pack: Pack::None,
        a: Some(Input::from(mux)),
        b: None,
    };
    let three = ReadB::Rotate(Rotation::up(3).expect("in range"));
    for (mux, raddr_b, signals) in [
        (Mux::R0, three, Signals::NONE),
        (Mux::R0, ReadB::default(), Signals::ROT),
        (Mux::B, three, Signals::ROT),
    ] {
        let model = Instruction::Alu(Alu {
            add: Slot::<AddOp>::NOP,
            mul: moved(mux),
            raddr_a: Reg::default(),
            raddr_b,
            signals,
            cond: CondField::default(),
        });
        assert_eq!(model.encode(), Err(Refusal::Rotation), "{model:?}");
    }
}

/// An ALU instruction of `add` and `mul` that raises no signal.
fn alu(add: Slot<AddOp>, mul: Slot<MulOp>) -> Instruction {
    Instruction::Alu(Alu {
        add,
        mul,
        raddr_a: Reg::default(),
        raddr_b: ReadB::default(),
        signals: Signals::NONE,
        cond: CondField::default(),
    })
}

fn add(op: AddOp, dest: Option<Dest>, a: Option<Input>, b: Option<Input>) -> Slot<AddOp> {
    Slot {
        op,
        dest,
        pack: Pack::None,
        a,
        b,
    }
}

fn reg(index: u8) -> Dest {
    Dest::Reg(Reg::new(index).expect("in range"))
}

#[test]
fn each_model_no_word_encodes_is_refused_naming_why() {
    let r0 = Some(Input::from(Mux::R0));
    let r1 = Some(Input::from(Mux::R1));
    let nop = Slot::<MulOp>::NOP;
    let refused = |instruction: Instruction| instruction.encode().expect_err("refused");
    assert_eq!(
        refused(alu(add(AddOp::FAddNf, Some(reg(0)), r0, r0), nop)),
        Refusal::OperandOrder
    );
    assert_eq!(
        refused(alu(add(AddOp::FMax, Some(reg(0)), r1, r1), nop)),
        Refusal::OperandOrder
    );
    assert_eq!(
        refused(alu(add(AddOp::VpmSetup, Some(reg(0)), r0, None), nop)),
        Refusal::Operands(Unit::Add)
    );
    assert_eq!(
        refused(alu(add(AddOp::Nop, Some(reg(0)), None, None), nop)),
        Refusal::Destination(Unit::Add)
    );
    assert_eq!(
        refused(alu(add(AddOp::Add, Some(reg(0)), r0, None), nop)),
        Refusal::Operands(Unit::Add)
    );
    for load in [AddOp::LdVpmVOut, AddOp::LdVpmP] {
        assert_eq!(
            refused(alu(
                add(load, Some(Dest::Magic(Magic::Tmud)), r0, None),
                nop
            )),
            Refusal::Destination(Unit::Add),
            "{load:?}"
        );
    }
    let mut packed = add(AddOp::Add, Some(reg(0)), r0, r1);
    packed.pack = Pack::L;
    assert_eq!(refused(alu(packed, nop)), Refusal::Pack(Unit::Add));
    let abs = Some(Input {
        mux: Mux::R2,
        unpack: Unpack::Abs,
    });
    assert_eq!(
        refused(alu(add(AddOp::VfPack, Some(reg(0)), abs, r1), nop)),
        Refusal::Unpack(Unit::Add)
    );
    assert_eq!(
        refused(alu(add(AddOp::FFloor, Some(reg(0)), abs, None), nop)),
        Refusal::Unpack(Unit::Add)
    );
    let mov = |b, dest, pack, unpack| Slot {
        op: MulOp::Mov,
        dest,
        pack,
        a: Some(Input {
            mux: Mux::R3,
            unpack,
        }),
        b,
    };
    let to_r0 = Some(reg(0));
    let add_nop = Slot::<AddOp>::NOP;
    assert_eq!(
        refused(alu(add_nop, mov(None, None, Pack::None, Unpack::None))),
        Refusal::Destination(Unit::Mul)
    );
    assert_eq!(
        refused(alu(add_nop, mov(r1, to_r0, Pack::None, Unpack::None))),
        Refusal::Operands(Unit::Mul)
    );
    assert_eq!(
        refused(alu(add_nop, mov(None, to_r0, Pack::H, Unpack::None))),
        Refusal::Pack(Unit::Mul)
    );
    assert_eq!(
        refused(alu(add_nop, mov(None, to_r0, Pack::None, Unpack::Ff))),
        Refusal::Unpack(Unit::Mul)
    );
    let mut unread = alu(Slot::<AddOp>::NOP, nop);
    if let Instruction::Alu(alu) = &mut unread {
        alu.raddr_a = Reg::new(3).expect("in range");
    }
    assert_eq!(refused(unread), Refusal::Unread);
}

#[test]
fn signals_and_conditions_no_word_encodes_are_refused() {
    let nop = Slot::<MulOp>::NOP;
    let mut instruction = Alu {
        add: Slot::<AddOp>::NOP,
        mul: nop,
        raddr_a: Reg::default(),
        raddr_b: ReadB::default(),
        signals: Signals::THRSW | Signals::LDTLB,
        cond: CondField::default(),
    };
    assert_eq!(
        Instruction::Alu(instruction).encode(),
        Err(Refusal::Signals)
    );
    instruction.signals = Signals::LDTMU;
    assert_eq!(
        Instruction::Alu(instruction).encode(),
        Err(Refusal::Destination(Unit::Signal))
    );
    instruction.signals = Signals::NONE;
    instruction.cond = CondField::SignalDest(reg(4));
    assert_eq!(
        Instruction::Alu(instruction).encode(),
        Err(Refusal::Destination(Unit::Signal))
    );
    instruction.cond = CondField::Flags(Flags {
        add_push: Push::Z,
        mul_push: Push::N,
        ..Flags::NONE
    });
    assert_eq!(Instruction::Alu(instruction).encode(), Err(Refusal::Flags));
    instruction.cond = CondField::Flags(Flags {
        add_update: Update::AndZ,
        mul_update: Update::NorC,
        ..Flags::NONE
    });
    assert_eq!(Instruction::Alu(instruction).encode(), Err(Refusal::Flags));
}

#[test]
fn branches_no_word_encodes_are_refused() {
    let branch = |target, uniforms| {
        Instruction::Branch(Branch {
            cond: BranchCond::AnyA,
            ignore: MsfIgnore::None,
            target,
            uniforms,
        })
        .encode()
    };
    let r3 = Reg::new(3).expect("in range");
    let r4 = Reg::new(4).expect("in range");
    assert_eq!(
        branch(Target::Relative(12), None),
        Err(Refusal::BranchOffset)
    );
    assert_eq!(
        branch(Target::Absolute(0x1001), None),
        Err(Refusal::BranchOffset)
    );
    assert_eq!(
        branch(Target::Reg(r3), Some(UniformTarget::Reg(r4))),
        Err(Refusal::BranchTarget)
    );
    let both = branch(Target::Reg(r3), Some(UniformTarget::Reg(r3))).expect("one register");
    assert_eq!(
        Instruction::decode(both).map(|instruction| instruction.to_string()),
        Ok("bu.anya  rf3, rf3".into())
    );
}

#[test]
fn the_coordinate_reads_take_only_the_mux_a_mesas_packer_emits() {
    let reading = |a| with(with(nops(), ADD_B, 1), ADD_A, a);
    for a in [0, 3, 4, 7] {
        assert!(holds_round_trip(reading(a)).is_some(), "mux A {a}");
    }
    for a in [1, 2, 5, 6] {
        assert_eq!(
            Instruction::decode(reading(a)),
            Err(Refusal::Operation(Unit::Add)),
            "mux A {a}"
        );
    }
}

#[test]
fn opcode_187_with_both_muxes_2_shows_as_iid() {
    let iid = with(
        with(with(with(nops(), ADD_B, 2), ADD_A, 2), WADDR_A, 5),
        MA,
        0,
    );
    assert_eq!(
        holds_round_trip(iid).map(|instruction| instruction.to_string()),
        Some("iid rf5                       ; nop".into())
    );
}

#[test]
fn each_word_no_instruction_is_refused_naming_why() {
    let base = nops();
    let refused = |word| Instruction::decode(word).expect_err("refused");
    assert_eq!(
        refused(with(base, OP_ADD, 112)),
        Refusal::Operation(Unit::Add)
    );
    assert_eq!(
        refused(with(base, OP_ADD, 190)),
        Refusal::Operation(Unit::Add)
    );
    assert_eq!(
        refused(with(base, OP_MUL, 11)),
        Refusal::Operation(Unit::Mul)
    );
    assert_eq!(refused(with(base, SIG, 26)), Refusal::Signals);
    assert_eq!(refused(with(base, COND, 0x10)), Refusal::Flags);
    assert_eq!(
        refused(with(base, WADDR_A, 7)),
        Refusal::Destination(Unit::Add)
    );
    assert_eq!(
        refused(with(base, OP_MUL, 0)),
        Refusal::Operation(Unit::Mul)
    );
    let mov = with(
        with(with(with(base, MUL_B, 7), MUL_A, 7), WADDR_M, 0),
        MM,
        0,
    );
    assert_eq!(
        refused(with(with(mov, SIG, 15), RADDR_B, 48)),
        Refusal::SmallImmediate
    );
    let to_magic = |address| with(with(mov, WADDR_M, address), MM, 1);
    assert_eq!(refused(to_magic(25)), Refusal::Destination(Unit::Mul));
    assert_eq!(refused(to_magic(56)), Refusal::Destination(Unit::Mul));
    assert_eq!(refused(with(base, RADDR_A, 1)), Refusal::Unread);
    let ldvpmp = with(with(with(base, OP_ADD, 188), ADD_B, 2), MA, 0);
    assert!(holds_round_trip(ldvpmp).is_some());
    assert_eq!(
        refused(with(ldvpmp, MA, 1)),
        Refusal::Destination(Unit::Add)
    );
    // `ldtmu` into magic address 25, which the V3D does not define.
    let loading = with(base, SIG, 4);
    assert_eq!(
        refused(with(loading, COND, 0x40 | 0x19)),
        Refusal::Destination(Unit::Signal)
    );
    let branch = BRANCH_SIG.put(0b10);
    assert_eq!(
        refused(branch | BRANCH_COND.put(1)),
        Refusal::BranchCondition
    );
    assert_eq!(
        refused(branch | BRANCH_MSFIGN.put(3)),
        Refusal::BranchIgnore
    );
    assert_eq!(
        refused(branch | BRANCH_UB.put(1) | BRANCH_BDU.put(4)),
        Refusal::BranchTarget
    );
    assert_eq!(refused(branch | (1 << 23)), Refusal::Unread);
    assert_eq!(refused(branch | BRANCH_BDU.put(1)), Refusal::Unread);
    assert_eq!(
        refused(branch | BRANCH_BDI.put(2) | BRANCH_ADDR_LOW.put(1)),
        Refusal::Unread
    );
}

/// A condition turned answers of flags each the other way round as it did of them.
#[test]
fn a_condition_turned_reads_the_other_flag() {
    let writes = |cond: Cond, [a, b]: [bool; 2]| match cond {
        Cond::Always => true,
        Cond::IfA => a,
        Cond::IfB => b,
        Cond::IfNa => !a,
        Cond::IfNb => !b,
    };
    let taken = |cond: BranchCond, lanes: [bool; 3]| match cond {
        BranchCond::Always => true,
        BranchCond::A0 => lanes[0],
        BranchCond::Na0 => !lanes[0],
        BranchCond::AllA => lanes.iter().all(|&set| set),
        BranchCond::AnyNa => lanes.iter().any(|&set| !set),
        BranchCond::AnyA => lanes.iter().any(|&set| set),
        BranchCond::AllNa => lanes.iter().all(|&set| !set),
    };
    for bits in 0..8u32 {
        let set = core::array::from_fn(|lane| bits >> lane & 1 != 0);
        let clear = set.map(|set: bool| !set);
        for cond in [
            BranchCond::Always,
            BranchCond::A0,
            BranchCond::Na0,
            BranchCond::AllA,
            BranchCond::AnyNa,
            BranchCond::AnyA,
            BranchCond::AllNa,
        ] {
            assert_eq!(taken(cond.turned(), clear), taken(cond, set), "{cond:?}");
        }
        let (set, clear) = ([set[0], set[1]], [clear[0], clear[1]]);
        for cond in [Cond::Always, Cond::IfA, Cond::IfB, Cond::IfNa, Cond::IfNb] {
            assert_eq!(writes(cond.turned(), clear), writes(cond, set), "{cond:?}");
        }
    }
}
