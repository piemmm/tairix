use alloc::vec::Vec;

use super::*;

fn span_of(text: &str, fallback: u32) -> Option<Span> {
    span(words(text.as_bytes()), fallback)
}

#[test]
fn a_range_is_an_end_a_length_on_or_back_or_an_offset_and_a_length() {
    let at = |start, length| Some(Span { start, length });
    assert_eq!(span_of("92AC", 256), at(0x92AC, 256));
    assert_eq!(
        span_of("92AC 92C4", 256),
        at(0x92AC, 0x18),
        "the end not shown"
    );
    assert_eq!(span_of("92AC +40", 256), at(0x92AC, 0x40));
    assert_eq!(span_of("92AC + 40", 256), at(0x92AC, 0x40));
    assert_eq!(span_of("92CC - 10", 256), at(0x92BC, 0x10));
    assert_eq!(span_of("92CC -10", 256), at(0x92BC, 0x10));
    assert_eq!(span_of("92AC + 8 + 4", 256), at(0x92B4, 4));
    assert_eq!(
        span_of("&92AC +&40", 256),
        at(0x92AC, 0x40),
        "OS_ReadUnsigned's prefixes"
    );
    for refused in [
        "",
        "zz",
        "8000 +",
        "8000 7000",
        "8000 + 4 - 2",
        "8000 + 1 + 2 + 3",
        "8000 +zz",
    ] {
        assert_eq!(span_of(refused, 256), None, "{refused}");
    }
}

#[test]
fn a_number_is_a_whole_word() {
    assert_eq!(number(b"9a"), Some(0x9A));
    assert_eq!(number(b"2_101"), Some(5));
    assert_eq!(number(b"9g"), None);
    assert_eq!(number(b"100000000"), None);
    assert_eq!(
        wide_number(b"123456789ABCDEF0"),
        Some(0x1234_5678_9ABC_DEF0)
    );
}

fn display(unit: Unit, start: u32, bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (mut head, mut line) = (Vec::new(), Vec::new());
    heading(&mut head, unit, start, b"Location", b"Characters");
    row(&mut line, unit, start, bytes);
    (head, line)
}

fn ramp() -> [u8; 16] {
    let mut ramp = [0; 16];
    for (i, byte) in (0u8..).zip(&mut ramp) {
        *byte = i.wrapping_mul(5).wrapping_add(32);
    }
    ramp
}

#[test]
fn each_unit_is_laid_out_as_debugger_2_08_lays_it() {
    let (head, line) = display(Unit::Word, 0x92AC, &ramp());
    assert_eq!(
        head,
        b"Location :     F E D C     3 2 1 0     7 6 5 4     B A 9 8 :    Characters"
    );
    assert_eq!(
        line,
        b"000092AC :    2F2A2520    433E3934    57524D48    6B66615C :  %*/49>CHMRW\\afk"
    );
    let (head, line) = display(Unit::Byte, 0x92AC, &ramp());
    assert_eq!(
        &head[..58],
        b"Location :  C  D  E  F  0  1  2  3  4  5  6  7  8  9  A  B"
    );
    assert_eq!(
        &line[..58],
        b"000092AC : 20 25 2A 2F 34 39 3E 43 48 4D 52 57 5C 61 66 6B"
    );
    let (head, line) = display(Unit::Half, 0x92AC, &ramp());
    assert_eq!(
        &head[..58],
        b"Location :   D C   F E   1 0   3 2   5 4   7 6   9 8   B A"
    );
    assert_eq!(
        &line[..58],
        b"000092AC :  2520  2F2A  3934  433E  4D48  5752  615C  6B66"
    );
    let (head, line) = display(Unit::Double, 0x92AC, &ramp());
    assert_eq!(
        &head[..58],
        b"Location :         3 2 1 0 F E D C         B A 9 8 7 6 5 4"
    );
    assert_eq!(
        &line[..58],
        b"000092AC :        433E39342F2A2520        6B66615C57524D48"
    );
}

#[test]
fn a_short_row_leaves_its_columns_blank_and_shows_only_its_characters() {
    let (_, line) = display(
        Unit::Word,
        0x92BC,
        &[0x70, 0x75, 0x7A, 0x7F, 0x84, 0x89, 0x8E, 0x93],
    );
    let mut expected = b"000092BC :    7F7A7570    938E8984".to_vec();
    expected.extend_from_slice(&[b' '; 24]);
    expected.extend_from_slice(b" : puz.");
    expected.extend_from_slice(&[0x84, 0x89, 0x8E, 0x93]);
    assert_eq!(
        line, expected,
        "top-bit characters as they are, control ones as dots"
    );
}

#[test]
fn a_long_location_word_still_leaves_a_space() {
    let mut head = Vec::new();
    heading(&mut head, Unit::Word, 0, b"Speicherstelle", b"Zeichen");
    assert!(head.starts_with(b"Speicherstelle :"));
}

#[test]
fn a_psr_is_its_mode_and_flags() {
    let mut flags = Vec::new();
    psr_flags(&mut flags, 0x2000_0010);
    assert_eq!(flags, b"nzCvqjggggeaift");
    flags.clear();
    psr_flags(&mut flags, 0xF90F_03E0);
    assert_eq!(flags, b"NZCVQJGGGGEAIFT");
    assert_eq!(mode_name(0x2000_0010), b"USR32");
    assert_eq!(mode_name(0x13), b"SVC32");
    assert_eq!(mode_name(psr_of_r15(0x2C00_8003)), b"SVC26");
    assert_eq!(
        psr_of_r15(0x2C00_8003),
        0x2000_00C3,
        "the flags and the interrupt masks"
    );
}

#[test]
fn an_fpsr_is_its_system_and_three_sets_of_flags() {
    let mut out = Vec::new();
    fpsr_enables(&mut out, 0x0107_0000);
    assert_eq!(out, b"ix uf OF DZ IO");
    out.clear();
    fpsr_cumulative(&mut out, 0x0107_0011);
    assert_eq!(out, b"IX uf of dz IO");
    out.clear();
    fpsr_control(&mut out, 0x0107_1100);
    assert_eq!(out, b"AC ep so ne ND");
    assert_eq!(fp_system(0x0107_0000), b"FPE 400");
    assert_eq!(fp_system(0x8100_0000), b"FPA");
}

#[test]
fn an_fpa_register_is_its_fields_and_its_value() {
    let names = FpNames {
        infinity: b"Inf",
        nan: b"NaN",
    };
    let shown = |words: [u32; 3]| {
        let (mut fields, mut value) = (Vec::new(), Vec::new());
        fp_fields(&mut fields, words);
        fp_value(&mut value, words, &names);
        (fields, value)
    };
    assert_eq!(
        shown([0, 0, 0]),
        (
            b"0 0000 0 0000000000000000".to_vec(),
            b"0.000000000000000000".to_vec()
        )
    );
    assert_eq!(
        shown([0x3FFF, 0xC000_0000, 0]),
        (
            b"0 3FFF 1 4000000000000000".to_vec(),
            b"1.500000000000000000E+0".to_vec()
        )
    );
    assert_eq!(
        shown([0x8000_3FFB, 0xCCCC_CCCC, 0xCCCC_CCCD]).1,
        b"-1.000000000000000000E-1"
    );
    assert_eq!(shown([0x7FFF, 0x8000_0000, 0]).1, b"Inf");
    assert_eq!(shown([0x8000_7FFF, 0xC000_0000, 0]).1, b"-NaN");
}
