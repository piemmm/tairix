use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::BssRecord;
use tairix_abi::wlan::{Band, Channel, NetworkKey, SecurityClass, SecurityFamily, Ssid};

use super::{fold_networks, Bss};
use crate::ie::{id, push, IeError};
use crate::MacAddress;

fn ies(ssid: &[u8], rsne: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    push(&mut out, id::SSID, ssid).unwrap();
    if let Some(body) = rsne {
        push(&mut out, id::RSN, body).unwrap();
    }
    out
}

const WPA2: [u8; 20] = [
    1, 0, 0, 0x0f, 0xac, 4, 1, 0, 0, 0x0f, 0xac, 4, 1, 0, 0, 0x0f, 0xac, 2, 0, 0,
];
const WPA3: [u8; 20] = [
    1, 0, 0, 0x0f, 0xac, 4, 1, 0, 0, 0x0f, 0xac, 4, 1, 0, 0, 0x0f, 0xac, 8, 0xc0, 0,
];

fn bss(ssid: &[u8], rsne: Option<&[u8]>, band: Band, number: u8, signal_dbm: i8, last: u8) -> Bss {
    let elements = ies(ssid, rsne);
    let record = BssRecord {
        bssid: MacAddress::new([2, 0, 0, 0, 0, last]),
        channel: Channel::new(band, number).unwrap(),
        signal_dbm,
        beacon_interval: 100,
        capability: if rsne.is_some() { 0x0411 } else { 0x0401 },
        age_ms: 0,
        ies: &elements,
    };
    Bss::from_record(&record).unwrap()
}

#[test]
fn a_record_reads_into_a_bss_with_its_security_and_elements() {
    let read = bss(b"home", Some(&WPA3), Band::Ghz5, 36, -55, 1);
    assert_eq!(read.ssid, Ssid::new(b"home").unwrap());
    assert_eq!(read.security, SecurityClass::Wpa3Personal);
    assert_eq!(read.rsne.as_deref().map(|raw| &raw[2..]), Some(&WPA3[..]));
    assert_eq!(
        read.network(),
        Some(NetworkKey {
            ssid: Ssid::new(b"home").unwrap(),
            family: SecurityFamily::Personal
        })
    );
    let open = bss(b"cafe", None, Band::Ghz2_4, 6, -70, 2);
    assert_eq!(open.security, SecurityClass::Open);
    assert_eq!(open.network().unwrap().family, SecurityFamily::Open);
}

#[test]
fn a_malformed_rsne_refuses_the_record() {
    let elements = ies(b"bad", Some(&[1, 0, 0, 0x0f]));
    let record = BssRecord {
        bssid: MacAddress::new([2, 0, 0, 0, 0, 3]),
        channel: Channel::new(Band::Ghz2_4, 1).unwrap(),
        signal_dbm: -60,
        beacon_interval: 100,
        capability: 0x0411,
        age_ms: 0,
        ies: &elements,
    };
    assert_eq!(Bss::from_record(&record), Err(IeError::Malformed(id::RSN)));
}

#[test]
fn networks_fold_by_name_and_family_in_the_order_of_their_names() {
    let bsses = [
        bss(b"home", Some(&WPA2), Band::Ghz2_4, 1, -70, 1),
        bss(b"home", Some(&WPA3), Band::Ghz5, 36, -60, 2),
        bss(b"cafe", None, Band::Ghz2_4, 6, -40, 3),
        bss(b"", None, Band::Ghz2_4, 11, -30, 4),
        bss(b"office", Some(&WPA2), Band::Ghz5, 44, -80, 5),
        bss(b"zz", None, Band::Ghz2_4, 1, -50, 6),
    ];
    let home = NetworkKey {
        ssid: Ssid::new(b"home").unwrap(),
        family: SecurityFamily::Personal,
    };
    let office = NetworkKey {
        ssid: Ssid::new(b"office").unwrap(),
        family: SecurityFamily::Personal,
    };
    let networks = fold_networks(&bsses, |key| *key == office || *key == home, Some(&home));
    assert_eq!(networks.len(), 4, "the hidden BSS is left out");
    let names: Vec<&[u8]> = networks
        .iter()
        .map(|network| network.ssid.as_bytes())
        .collect();
    assert_eq!(
        names,
        [&b"cafe"[..], b"home", b"office", b"zz"],
        "by name, whatever their signals or lengths"
    );
    let home_record = &networks[1];
    assert!(home_record.connected && home_record.known);
    assert_eq!(home_record.security, SecurityClass::Wpa3Personal);
    assert_eq!(home_record.signal_dbm, -60);
    assert_eq!(home_record.bss_count, 2);
    assert!(home_record.bands.contains(Band::Ghz2_4) && home_record.bands.contains(Band::Ghz5));
    assert!(networks[2].known && !networks[0].known);
}

#[test]
fn an_open_and_a_secured_network_of_one_name_stay_apart() {
    let bsses = [
        bss(b"same", None, Band::Ghz2_4, 1, -50, 1),
        bss(b"same", Some(&WPA2), Band::Ghz2_4, 6, -50, 2),
    ];
    assert_eq!(fold_networks(&bsses, |_| false, None).len(), 2);
}
