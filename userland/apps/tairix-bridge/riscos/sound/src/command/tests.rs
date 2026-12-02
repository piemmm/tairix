use super::*;

#[test]
fn numbers_read_decimal_hexadecimal_and_negative() {
    assert_eq!(number(b"300"), Some(300));
    assert_eq!(number(b"&1800"), Some(0x1800));
    assert_eq!(number(b"-15"), Some(-15));
    assert_eq!(number(b"&FFFF"), Some(0xFFFF));
    for refused in [&b"x"[..], b"1x", b"", b"-", b"--1", b"&"] {
        assert_eq!(number(refused), None, "{refused:?}");
    }
}

#[test]
fn on_and_off_in_either_case() {
    assert_eq!(on_off(b"On"), Some(true));
    assert_eq!(on_off(b"OFF"), Some(false));
    assert_eq!(on_off(b"onn"), None);
}
