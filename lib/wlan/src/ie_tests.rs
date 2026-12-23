use alloc::vec::Vec;

use tairix_abi::wlan::ChannelWidth;

use super::{bss_elements, elements, ext, first, id, push, push_ext, IeError, MAX_ELEMENTS};

fn list(parts: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (element, body) in parts {
        push(&mut out, *element, body).unwrap();
    }
    out
}

#[test]
fn the_walk_yields_each_element_with_its_raw_bytes() {
    let bytes = list(&[(id::SSID, b"home"), (id::VENDOR, &[6])]);
    let found: Vec<_> = elements(&bytes).collect::<Result<_, _>>().unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].id, id::SSID);
    assert_eq!(found[0].body, b"home");
    assert_eq!(found[0].raw, &bytes[..6]);
    assert_eq!(found[1].body, &[6]);
}

#[test]
fn an_extension_element_splits_off_its_extension_id() {
    let mut bytes = Vec::new();
    push_ext(&mut bytes, ext::REJECTED_GROUPS, &[20, 0]).unwrap();
    let element = elements(&bytes).next().unwrap().unwrap();
    assert_eq!(element.id, id::EXTENSION);
    assert_eq!(element.ext, Some(ext::REJECTED_GROUPS));
    assert_eq!(element.body, &[20, 0]);
    let empty_extension = [id::EXTENSION, 0];
    assert_eq!(
        elements(&empty_extension).next(),
        Some(Err(IeError::Malformed(id::EXTENSION)))
    );
}

#[test]
fn a_truncated_list_yields_one_error_then_nothing() {
    let mut bytes = list(&[(id::SSID, b"ok")]);
    bytes.extend_from_slice(&[id::RSN, 10, 1, 0]);
    let mut walk = elements(&bytes);
    assert!(walk.next().unwrap().is_ok());
    assert_eq!(walk.next(), Some(Err(IeError::Truncated)));
    assert_eq!(walk.next(), None);
    assert_eq!(elements(&[id::SSID]).next(), Some(Err(IeError::Truncated)));
}

#[test]
fn the_first_element_is_found_as_far_as_the_list_is_well_formed() {
    let mut bytes = list(&[(id::SSID, b"ok"), (id::RSN, &[1, 0]), (id::RSN, &[2, 0])]);
    bytes.extend_from_slice(&[id::RSNX, 9, 0]);
    assert_eq!(first(&bytes, id::RSN).unwrap().body, &[1, 0]);
    assert_eq!(first(&bytes, id::RSNX), None);
    bytes.extend_from_slice(&[0; 8]);
    assert!(first(&bytes, id::RSNX).is_some());
    assert_eq!(first(&[], id::RSN), None);
}

#[test]
fn the_walk_stops_at_its_element_bound() {
    let bytes: Vec<u8> = (0..=MAX_ELEMENTS).flat_map(|_| [200u8, 0]).collect();
    let results: Vec<_> = elements(&bytes).collect();
    assert_eq!(results.len(), MAX_ELEMENTS + 1);
    assert_eq!(results[MAX_ELEMENTS], Err(IeError::TooMany));
}

#[test]
fn push_refuses_a_body_no_element_can_hold() {
    let mut out = Vec::new();
    assert_eq!(
        push(&mut out, id::VENDOR, &[0; 256]),
        Err(IeError::Malformed(id::VENDOR))
    );
    assert_eq!(
        push_ext(&mut out, 1, &[0; 255]),
        Err(IeError::Malformed(id::EXTENSION))
    );
    assert!(out.is_empty());
}

fn ht_operation(primary: u8, offset: u8, any_width: bool) -> [u8; 22] {
    let mut body = [0u8; 22];
    body[0] = primary;
    body[1] = offset | if any_width { 0b100 } else { 0 };
    body
}

#[test]
fn a_bss_list_is_read_once_per_element() {
    let rsne = [1u8, 0, 0x00, 0x0f, 0xac, 4];
    let bytes = list(&[
        (id::SSID, b"home"),
        (id::SUPPORTED_RATES, &[0x82, 0x84, 0xfb]),
        (id::BSS_LOAD, &[3, 0, 128, 0, 0]),
        (id::RSN, &rsne),
        (id::RSNX, &[0x20]),
        (id::HT_OPERATION, &ht_operation(36, 1, true)),
        (id::VENDOR, &[0x00, 0x50, 0xf2, 2, 0, 1]),
    ]);
    let read = bss_elements(&bytes).unwrap();
    assert_eq!(read.ssid, Some(&b"home"[..]));
    assert_eq!(read.utilization, Some(128));
    assert_eq!(read.rsne.unwrap()[2..], rsne);
    assert_eq!(read.rsnxe, Some(&[id::RSNX, 1, 0x20][..]));
    assert!(read.h2e_only);
    assert!(!read.wpa1, "a WMM element is not WPA1");
    assert_eq!(read.width, ChannelWidth::Mhz40);
}

#[test]
fn a_repeated_or_malformed_element_refuses_the_bss() {
    for bad in [
        list(&[(id::SSID, b"a"), (id::SSID, b"b")]),
        list(&[(id::RSN, &[1, 0]), (id::RSN, &[1, 0])]),
        list(&[(id::SSID, &[b'x'; 33])]),
        list(&[(id::HT_OPERATION, &[1; 10])]),
        list(&[(id::BSS_LOAD, &[1, 2, 3])]),
        list(&[(id::RSNX, &[])]),
        list(&[(id::VHT_OPERATION, &[1, 42, 0, 0])]),
        list(&[
            (id::HT_OPERATION, &ht_operation(36, 1, true)),
            (id::HT_OPERATION, &ht_operation(36, 0, false)),
        ]),
    ] {
        assert!(bss_elements(&bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_repeated_rates_or_he_operation_element_refuses_the_bss() {
    let rates = list(&[
        (id::SUPPORTED_RATES, &[0x82]),
        (id::SUPPORTED_RATES, &[0xfb]),
    ]);
    assert_eq!(
        bss_elements(&rates),
        Err(IeError::Duplicate(id::SUPPORTED_RATES))
    );
    let ext_rates = list(&[
        (id::EXT_SUPPORTED_RATES, &[0x0c]),
        (id::EXT_SUPPORTED_RATES, &[0xfb]),
    ]);
    assert_eq!(
        bss_elements(&ext_rates),
        Err(IeError::Duplicate(id::EXT_SUPPORTED_RATES))
    );
    // The first carries no 6 GHz information, the second does: the second
    // must not be taken.
    let mut he = Vec::new();
    push_ext(&mut he, ext::HE_OPERATION, &[0, 0, 0, 0, 0, 0]).unwrap();
    push_ext(
        &mut he,
        ext::HE_OPERATION,
        &[0, 0, 0b10, 0, 0, 0, 37, 2, 39, 0, 0],
    )
    .unwrap();
    assert_eq!(bss_elements(&he), Err(IeError::Duplicate(id::EXTENSION)));
}

#[test]
fn widths_follow_the_widest_operation_element() {
    let mut six = Vec::new();
    // HE parameters with the 6 GHz Operation Information present (bit 17),
    // then colour, MCS, and the 6 GHz information: primary 37, 80 MHz.
    push_ext(
        &mut six,
        ext::HE_OPERATION,
        &[0, 0, 0b10, 0, 0, 0, 37, 2, 39, 0, 0],
    )
    .unwrap();
    assert_eq!(bss_elements(&six).unwrap().width, ChannelWidth::Mhz80);

    let vht160 = list(&[
        (id::HT_OPERATION, &ht_operation(36, 1, true)),
        (id::VHT_OPERATION, &[1, 42, 50, 0, 0]),
    ]);
    assert_eq!(bss_elements(&vht160).unwrap().width, ChannelWidth::Mhz160);
    let vht80_80 = list(&[(id::VHT_OPERATION, &[1, 42, 155, 0, 0])]);
    assert_eq!(
        bss_elements(&vht80_80).unwrap().width,
        ChannelWidth::Mhz160,
        "80+80 MHz spans 160"
    );
    let vht80 = list(&[(id::VHT_OPERATION, &[1, 42, 0, 0, 0])]);
    assert_eq!(bss_elements(&vht80).unwrap().width, ChannelWidth::Mhz80);
    let vht_defers = list(&[
        (id::HT_OPERATION, &ht_operation(36, 3, true)),
        (id::VHT_OPERATION, &[0, 0, 0, 0, 0]),
    ]);
    assert_eq!(
        bss_elements(&vht_defers).unwrap().width,
        ChannelWidth::Mhz40
    );
    let ht20 = list(&[(id::HT_OPERATION, &ht_operation(6, 1, false))]);
    assert_eq!(bss_elements(&ht20).unwrap().width, ChannelWidth::Mhz20);

    let mut short = Vec::new();
    push_ext(&mut short, ext::HE_OPERATION, &[0, 0, 0b10, 0, 0, 0, 37]).unwrap();
    assert!(bss_elements(&short).is_err());
}

#[test]
fn a_wpa1_element_is_recognised_to_be_refused() {
    let bytes = list(&[(id::VENDOR, &[0x00, 0x50, 0xf2, 1, 1, 0])]);
    assert!(bss_elements(&bytes).unwrap().wpa1);
}
