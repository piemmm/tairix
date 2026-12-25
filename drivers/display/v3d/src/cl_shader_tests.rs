use super::*;
use crate::program::Threads;

const fn stage(
    code: Address,
    uniforms: Address,
    threads: Threads,
    single_segment: bool,
) -> StageRecord {
    StageRecord {
        program: ProgramWord {
            code,
            threads,
            single_segment,
        },
        uniforms,
    }
}

const RECORD: ShaderRecord = ShaderRecord {
    asked: Asked::POINT_SIZE
        .with(Asked::COORDINATE_VERTEX)
        .with(Asked::VERTEX_INSTANCE)
        .with(Asked::WRITES_DEPTH)
        .with(Asked::LATE_TESTS)
        .with(Asked::CENTRE_W),
    varyings: 0x2a,
    defaults: 0x00ab_c000,
    coordinate: VertexRecord {
        stage: stage(0x0060_0018, 0x0070_000c, Threads::Four, true),
        sectors: 2,
    },
    vertex: VertexRecord {
        stage: stage(0x0040_0010, 0x0050_0008, Threads::Two, true),
        sectors: 9,
    },
    fragment: stage(0x0020_0008, 0x0030_0004, Threads::Four, false),
};

/// The record's words as Mesa's `v3d_packet.xml` (MIT) places its fields:
/// packed from the XML by a script that reads nothing of this crate's.
const WORDS: [u32; SHADER_RECORD_WORDS] = [
    0x2a00_1347,
    0x0109_0102,
    0x00ab_c000,
    0x0020_000d,
    0x0030_0004,
    0x0040_0016,
    0x0050_0008,
    0x0060_001f,
    0x0070_000c,
];

#[test]
fn the_records_pack_as_mesa_s_table_places_them() {
    assert_eq!(RECORD.pack(), Ok(WORDS));
    assert_eq!(ShaderRecord::unpack(WORDS), Some(RECORD));
    assert_eq!(unread_attribute(0x00ab_c000), [0x00ab_c000, 0x1109, 0, 0]);
}

/// A bit no draw of the driver's sets, or one it never clears cleared, is no
/// record: one read back packs to its every word.
#[test]
fn a_record_no_draw_has_is_refused() {
    for bit in 0..u32::BITS as usize * SHADER_RECORD_WORDS {
        let mut words = WORDS;
        words[bit / 32] ^= 1 << (bit % 32);
        if let Some(record) = ShaderRecord::unpack(words) {
            assert_eq!(record.pack(), Ok(words), "bit {bit}");
            assert_ne!(record, RECORD, "bit {bit}");
        }
    }
    let unmodelled = |word: usize, bits: u32| {
        let mut words = WORDS;
        words[word] ^= bits;
        words
    };
    for (words, why) in [
        (unmodelled(0, 1 << 1), "unclipped"),
        (unmodelled(0, 1 << 4), "its base instance read"),
        (unmodelled(0, 1 << 13), "run for each sample"),
        (unmodelled(1, 1 << 8), "an input of no size"),
        (unmodelled(1, 0b10), "an output of none"),
        (unmodelled(1, 1 << 12), "two batches in play"),
        (unmodelled(3, 1 << 2), "NaNs not propagated"),
    ] {
        assert_eq!(ShaderRecord::unpack(words), None, "{why}");
    }
}

#[test]
fn a_record_past_its_fields_has_no_words() {
    let mut record = RECORD;
    record.vertex.sectors = 16;
    assert_eq!(record.pack(), Err(Unencodable::Range));
    record.vertex.sectors = 0;
    assert_eq!(record.pack(), Err(Unencodable::Range), "a segment of none");
    let mut record = RECORD;
    record.fragment.program.code += 4;
    assert_eq!(record.pack(), Err(Unencodable::Misaligned));
    let mut record = RECORD;
    record.asked = Asked::from_bits(1 << 4);
    assert_eq!(record.pack(), Err(Unencodable::Range));
}
