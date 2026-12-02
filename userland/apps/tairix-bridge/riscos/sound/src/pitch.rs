//! Pitch: `Sound_Pitch`'s phase-accumulator increments, the tuning they are
//! read under, and the automatic tuning RISC OS 5 keeps for each sample rate.
//!
//! An increment is a 1/256-octave step of the fifteenth octave's table —
//! RISC OS 5.30's answers to `Sound_Pitch` there, as recorded — halved for
//! each octave below. The table is two to the power 30 and a 256th of an octave
//! for each step, a bit above the exact value in 76 of its steps; it is kept
//! as recorded rather than derived.

/// A pitch past which `Sound_Pitch` takes its value as the increment itself.
pub const DIRECT: u32 = 0x8000;
/// A pitch index past which no increment fits a word.
const OCTAVES: u32 = 0x1_0000;

/// The increments of the fifteenth octave, by 1/256-octave step.
const OCTAVE: [u32; 256] = [
    0x4000_0000,
    0x402C_6BEA,
    0x4058_F6A8,
    0x4085_A051,
    0x40B2_68FA,
    0x40DF_50B9,
    0x410C_57A2,
    0x4139_7DCC,
    0x4166_C34D,
    0x4194_2839,
    0x41C1_ACA8,
    0x41EF_50AE,
    0x421D_1462,
    0x424A_F7DA,
    0x4278_FB2B,
    0x42A7_1E6D,
    0x42D5_61B4,
    0x4303_C518,
    0x4332_48AE,
    0x4360_EC8D,
    0x438F_B0CC,
    0x43BE_9580,
    0x43ED_9AC0,
    0x441C_C0A4,
    0x444C_0741,
    0x447B_6EAE,
    0x44AA_F702,
    0x44DA_A054,
    0x450A_6ABB,
    0x453A_564E,
    0x456A_6323,
    0x459A_9152,
    0x45CA_E0F2,
    0x45FB_521B,
    0x462B_E4E2,
    0x465C_9961,
    0x468D_6FAE,
    0x46BE_67E1,
    0x46EF_8210,
    0x4720_BE55,
    0x4752_1CC6,
    0x4783_9D7B,
    0x47B5_408C,
    0x47E7_0611,
    0x4818_EE22,
    0x484A_F8D6,
    0x487D_2646,
    0x48AF_768A,
    0x48E1_E9BA,
    0x4914_7FEE,
    0x4947_393F,
    0x497A_15C5,
    0x49AD_1598,
    0x49E0_38D1,
    0x4A13_7F88,
    0x4A46_E9D7,
    0x4A7A_77D5,
    0x4AAE_299C,
    0x4AE1_FF44,
    0x4B15_F8E6,
    0x4B4A_169C,
    0x4B7E_587E,
    0x4BB2_BEA5,
    0x4BE7_492B,
    0x4C1B_F829,
    0x4C50_CBB8,
    0x4C85_C3F1,
    0x4CBA_E0EF,
    0x4CF0_22CA,
    0x4D25_899C,
    0x4D5B_157F,
    0x4D90_C68C,
    0x4DC6_9CDD,
    0x4DFC_988D,
    0x4E32_B9B4,
    0x4E69_006E,
    0x4E9F_6CD4,
    0x4ED5_FF00,
    0x4F0C_B70D,
    0x4F43_9514,
    0x4F7A_9931,
    0x4FB1_C37D,
    0x4FE9_1413,
    0x5020_8B0E,
    0x5058_2888,
    0x508F_EC9C,
    0x50C7_D765,
    0x50FF_E8FE,
    0x5138_2182,
    0x5170_810B,
    0x51A9_07B5,
    0x51E1_B59A,
    0x521A_8AD7,
    0x5253_8787,
    0x528C_ABC4,
    0x52C5_F7AA,
    0x52FF_6B55,
    0x5339_06E1,
    0x5372_CA68,
    0x53AC_B608,
    0x53E6_C9DB,
    0x5421_05FD,
    0x545B_6A8C,
    0x5495_F7A1,
    0x54D0_AD5B,
    0x550B_8BD4,
    0x5546_932A,
    0x5581_C378,
    0x55BD_1CDB,
    0x55F8_9F70,
    0x5634_4B53,
    0x5670_20A0,
    0x56AC_1F75,
    0x56E8_47EF,
    0x5724_9A2A,
    0x5761_1643,
    0x579D_BC57,
    0x57DA_8C84,
    0x5817_86E6,
    0x5854_AB9C,
    0x5891_FAC1,
    0x58CF_7475,
    0x590D_18D4,
    0x594A_E7FB,
    0x5988_E20A,
    0x59C7_071D,
    0x5A05_5751,
    0x5A43_D2C7,
    0x5A82_799A,
    0x5AC1_4BEA,
    0x5B00_49D5,
    0x5B3F_7378,
    0x5B7E_C8F2,
    0x5BBE_4A62,
    0x5BFD_F7E6,
    0x5C3D_D19C,
    0x5C7D_D7A4,
    0x5CBE_0A1C,
    0x5CFE_6923,
    0x5D3E_F4D8,
    0x5D7F_AD59,
    0x5DC0_92C7,
    0x5E01_A540,
    0x5E42_E4E3,
    0x5E84_51D0,
    0x5EC5_EC26,
    0x5F07_B405,
    0x5F49_A98C,
    0x5F8B_CCDC,
    0x5FCE_1E13,
    0x6010_9D51,
    0x6053_4AB7,
    0x6096_2665,
    0x60D9_307B,
    0x611C_6919,
    0x615F_D05F,
    0x61A3_666D,
    0x61E7_2B65,
    0x622B_1F66,
    0x626F_4292,
    0x62B3_9509,
    0x62F8_16EC,
    0x633C_C85B,
    0x6381_A978,
    0x63C6_BA64,
    0x640B_FB41,
    0x6451_6C2E,
    0x6497_0D4F,
    0x64DC_DEC3,
    0x6522_E0AE,
    0x6569_132F,
    0x65AF_766A,
    0x65F6_0A80,
    0x663C_CF92,
    0x6683_C5C3,
    0x66CA_ED36,
    0x6712_460B,
    0x6759_D065,
    0x67A1_8C68,
    0x67E9_7A34,
    0x6831_99EE,
    0x6879_EBB6,
    0x68C2_6FB1,
    0x690B_2601,
    0x6954_0EC9,
    0x699D_2A2C,
    0x69E6_784D,
    0x6A2F_F94F,
    0x6A79_AD56,
    0x6AC3_9485,
    0x6B0D_AF00,
    0x6B57_FCE9,
    0x6BA2_7E66,
    0x6BED_3399,
    0x6C38_1CA6,
    0x6C83_39B3,
    0x6CCE_8AE1,
    0x6D1A_1057,
    0x6D65_CA38,
    0x6DB1_B8A8,
    0x6DFD_DBCC,
    0x6E4A_33C9,
    0x6E96_C0C3,
    0x6EE3_82DF,
    0x6F30_7A41,
    0x6F7D_A710,
    0x6FCB_0970,
    0x7018_A185,
    0x7066_6F76,
    0x70B4_7368,
    0x7102_AD80,
    0x7151_1DE4,
    0x719F_C4BA,
    0x71EE_A226,
    0x723D_B650,
    0x728D_015E,
    0x72DC_8374,
    0x732C_3CBA,
    0x737C_2D56,
    0x73CC_556E,
    0x741C_B528,
    0x746D_4CAC,
    0x74BE_1C20,
    0x750F_23AB,
    0x7560_6374,
    0x75B1_DBA2,
    0x7603_8C5B,
    0x7655_75C8,
    0x76A7_9810,
    0x76F9_F359,
    0x774C_87CC,
    0x779F_5591,
    0x77F2_5CCE,
    0x7845_9DAD,
    0x7899_1854,
    0x78EC_CCED,
    0x7940_BB9E,
    0x7994_E492,
    0x79E9_47EF,
    0x7A3D_E5DF,
    0x7A92_BE8B,
    0x7AE7_D21A,
    0x7B3D_20B6,
    0x7B92_AA89,
    0x7BE8_6FBA,
    0x7C3E_7073,
    0x7C94_ACDE,
    0x7CEB_2524,
    0x7D41_D96E,
    0x7D98_C9E6,
    0x7DEF_F6B7,
    0x7E47_6009,
    0x7E9F_0607,
    0x7EF6_E8DB,
    0x7F4F_08AE,
    0x7FA7_65AD,
];

/// What `Sound_Pitch` answers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pitched {
    /// The increment for the pitch.
    Increment(u32),
    /// The pitch was the increment itself: R0 is kept.
    Kept,
    /// A pitch whose comparison with [`DIRECT`] overflows: RISC OS 5 answers
    /// it with V set over what it worked out, which a caller sees as a bad
    /// error pointer.
    Overflowed(u32),
}

/// The increment for 15-bit `pitch` — three bits of octave over twelve of
/// fraction — under `tuning`.
#[must_use]
pub const fn increment(pitch: u32, tuning: u16) -> Pitched {
    if pitch.cast_signed() >= DIRECT.cast_signed() {
        return Pitched::Kept;
    }
    let worked = worked_out(pitch, tuning);
    if pitch
        .cast_signed()
        .checked_sub(DIRECT.cast_signed())
        .is_none()
    {
        Pitched::Overflowed(worked)
    } else {
        Pitched::Increment(worked)
    }
}

/// The increment the table gives `pitch` under `tuning`, as RISC OS 5 works
/// it out: the index's low 24 bits, nothing past the fifteenth octave. A BBC
/// pitch reaches the table this way, its conversion never taken as direct.
#[must_use]
pub const fn worked_out(pitch: u32, tuning: u16) -> u32 {
    let index = pitch.wrapping_add(tuning as u32) & 0x00FF_FFFF;
    if index >= OCTAVES {
        return 0;
    }
    let octave = index >> 12;
    OCTAVE[((index >> 4) & 0xFF) as usize] >> (15 - octave)
}

/// The BBC pitch of middle C.
const BBC_MIDDLE_C: i32 = 53;
/// The 15-bit pitch of middle C.
pub const MIDDLE_C: u32 = 0x4000;

/// A BBC pitch, 0 to 255 in quarter semitones with 53 middle C, as a 15-bit
/// pitch: 4096/48 of an octave a step.
#[must_use]
pub const fn from_bbc(pitch: u8) -> u32 {
    let steps = pitch as i32 - BBC_MIDDLE_C;
    (MIDDLE_C.cast_signed() + (steps * 256).div_euclid(3)).cast_unsigned()
}

#[cfg(test)]
mod tests;
