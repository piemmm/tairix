use super::*;

fn regs() -> Regs {
    let mut regs = Regs::default();
    regs.gpr[gpr::SI] = 0x0080;
    regs.gpr[gpr::SP] = 0xFFFE;
    regs.set_sreg(Seg::Ds, 0x1234);
    regs.set_sreg(Seg::Ss, 0x2000);
    regs.ip = 0x0100;
    regs
}

#[test]
fn an_address_is_numbers_or_registers_either_side_of_a_colon() {
    let regs = regs();
    for (text, expected) in [
        ("1234:0100", Address::Far(0x1234, 0x0100)),
        ("f000:e05b", Address::Far(0xF000, 0xE05B)),
        ("0F000h:0E05Bh", Address::Far(0xF000, 0xE05B)),
        ("ds:si", Address::Far(0x1234, 0x0080)),
        (" SS : SP ", Address::Far(0x2000, 0xFFFE)),
        ("ip", Address::Near(0x0100)),
        ("80", Address::Near(0x0080)),
        ("B8000", Address::Physical(0xB_8000)),
        ("FFFFF", Address::Physical(0xF_FFFF)),
    ] {
        assert_eq!(parse(text, Some(&regs)), Ok(expected), "{text}");
    }
}

#[test]
fn what_names_no_address_is_refused() {
    let regs = regs();
    for text in [
        "", ":", "1234:", ":0100", "10000:0", "0:10000", "100000", "XX", "AL", "1:2:3", "12 34",
        "-1", "+5",
    ] {
        assert!(parse(text, Some(&regs)).is_err(), "{text:?}");
    }
    assert!(
        parse(&"1".repeat(MOST_TYPED + 1), Some(&regs)).is_err(),
        "too long to be one"
    );
}

#[test]
fn a_register_names_an_address_only_once_the_machine_has_stopped() {
    assert_eq!(parse("B800:10", None), Ok(Address::Far(0xB800, 0x10)));
    assert_eq!(parse("B8000", None), Ok(Address::Physical(0xB_8000)));
    assert_eq!(parse("80", None), Ok(Address::Near(0x80)));
    for text in ["SI", "DS:0", "0:IP"] {
        let refused = parse(text, None);
        assert_ne!(refused, parse("nowhere", None), "{text}: said why");
        assert!(refused.is_err(), "{text}");
    }
}

#[test]
fn a_hexadecimal_number_may_end_in_h_and_is_bounded() {
    assert_eq!(hexadecimal(" 3F8h ", 0xFFFF), Some(0x3F8));
    assert_eq!(hexadecimal("FF", 0xFF), Some(0xFF));
    assert_eq!(hexadecimal("100", 0xFF), None);
    assert_eq!(
        hexadecimal("1234567", 0xFFFF_FFFF),
        None,
        "six digits at most"
    );
    assert_eq!(hexadecimal("h", 0xFF), None);
}

#[test]
fn an_address_resolves_in_the_segment_its_view_reads() {
    assert_eq!(
        Address::Near(0x20).resolve(Some(0x0050)),
        Ok((0x0050, 0x20))
    );
    assert_eq!(Address::Far(1, 2).resolve(Some(0x0050)), Ok((1, 2)));
    assert_eq!(
        Address::Physical(0xB_8001).resolve(Some(0)),
        Ok((0xB800, 1))
    );
    assert_eq!(Address::Far(1, 2).resolve(None), Ok((1, 2)));
    assert_eq!(Address::Physical(0x10).resolve(None), Ok((1, 0)));
    assert!(Address::Near(0x20).resolve(None).is_err(), "no segment yet");
}
