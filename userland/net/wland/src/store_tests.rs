//! The store's document: what it keeps comes back exactly, and anything
//! damaged is refused whole.

use alloc::vec::Vec;

use tairix_abi::wlan::{NetworkKey, SecurityFamily, Ssid, KNOWN_NETWORKS_MAX, PASSPHRASE_MAX};
use tairix_abi::Errno;
use tairix_wlan::profile::{Credential, Known, Profile};
use tairix_wlan::{MacAddress, Rng};

use super::{decode, encode, Powers, Stored, RADIOS_REMEMBERED, STORE_MAX};

const KEY: [u8; 32] = [7; 32];

struct Counting(u8);

impl Rng for Counting {
    fn fill(&mut self, out: &mut [u8]) {
        for byte in out {
            self.0 = self.0.wrapping_add(1);
            *byte = self.0;
        }
    }
}

fn network(ssid: &[u8], family: SecurityFamily) -> NetworkKey {
    NetworkKey {
        ssid: Ssid::new(ssid).unwrap(),
        family,
    }
}

fn sample() -> (Known, Powers) {
    let mut known = Known::new(&KEY);
    known
        .insert(Profile::new(network(b"cafe", SecurityFamily::Open), b"").unwrap())
        .unwrap();
    let mut home =
        Profile::new(network(b"home", SecurityFamily::Personal), b"correct horse").unwrap();
    home.hidden = true;
    home.wpa3_only = true;
    known.insert(home).unwrap();
    let mut office = Profile::new(
        network(&[0xff, 0, b'\n'], SecurityFamily::Personal),
        &[b'4'; 64],
    )
    .unwrap();
    office.autojoin = false;
    office.private = false;
    known.insert(office).unwrap();
    let mut radios = Powers::default();
    radios.set(MacAddress::new([0xdc, 0xa6, 0x32, 4, 5, 6]), true);
    radios.set(MacAddress::new([0xb8, 0x27, 0xeb, 1, 2, 3]), false);
    (known, radios)
}

fn encoded() -> Vec<u8> {
    let (known, radios) = sample();
    encode(&known, &radios).unwrap().to_vec()
}

#[test]
fn what_is_kept_comes_back_exactly() {
    let (known, radios) = sample();
    let stored = decode(&encoded()).unwrap();
    assert_eq!(*stored.known.address_key(), KEY);
    assert_eq!(stored.radios, radios);
    assert_eq!(stored.known.len(), known.len());
    for profile in known.iter() {
        let back = stored.known.get(profile.network()).expect("kept");
        assert_eq!(back.credential(), profile.credential());
        assert_eq!(
            (back.autojoin, back.hidden, back.private, back.wpa3_only),
            (
                profile.autojoin,
                profile.hidden,
                profile.private,
                profile.wpa3_only
            )
        );
    }
    let office = stored
        .known
        .get(&network(&[0xff, 0, b'\n'], SecurityFamily::Personal))
        .unwrap();
    assert_eq!(office.credential(), Credential::Passphrase(&[b'4'; 64]));
    assert_eq!(
        office.pmk(),
        Some(&[0x44; 32]),
        "kept as typed, keyed as a PSK"
    );
    let address = MacAddress::new([0xb8, 0x27, 0xeb, 1, 2, 3]);
    assert_eq!(
        stored.known.private_address(&address, office.network()),
        known.private_address(&address, office.network()),
        "the secret keys the same addresses"
    );
}

#[test]
fn a_first_store_draws_its_secret_and_remembers_nothing() {
    let fresh = Stored::fresh(&mut Counting(0));
    assert_ne!(*fresh.known.address_key(), [0; 32]);
    assert!(fresh.known.is_empty() && fresh.radios.is_empty());
    let again = encode(&fresh.known, &fresh.radios).unwrap();
    assert_eq!(
        decode(&again).unwrap().known.address_key(),
        fresh.known.address_key()
    );
}

#[test]
fn the_largest_store_fits_its_bound() {
    let mut known = Known::new(&KEY);
    for at in 0..KNOWN_NETWORKS_MAX {
        let mut ssid = [b's'; 32];
        ssid[..2].copy_from_slice(&u16::try_from(at).unwrap().to_le_bytes());
        known
            .insert(
                Profile::new(
                    network(&ssid, SecurityFamily::Personal),
                    &[b'p'; PASSPHRASE_MAX],
                )
                .unwrap(),
            )
            .unwrap();
    }
    let mut radios = Powers::default();
    for at in 0..RADIOS_REMEMBERED {
        radios.set(
            MacAddress::new([2, 0, 0, 0, 0, u8::try_from(at).unwrap()]),
            true,
        );
    }
    let document = encode(&known, &radios).unwrap();
    assert_eq!(document.len(), STORE_MAX);
    assert_eq!(decode(&document).unwrap().known.len(), KNOWN_NETWORKS_MAX);
}

/// Regression: the radio with the lowest address gave way rather than the
/// one set longest ago, which the store did not record.
#[test]
fn the_radio_set_longest_ago_gives_way_and_the_order_is_kept() {
    let radio = |at: usize| MacAddress::new([2, 0, 0, 0, 0, u8::try_from(at).unwrap()]);
    let mut radios = Powers::default();
    for at in (0..RADIOS_REMEMBERED).rev() {
        radios.set(radio(at), true);
    }
    radios.set(radio(RADIOS_REMEMBERED - 2), false);
    radios.set(radio(RADIOS_REMEMBERED), true);
    assert_eq!(radios.len(), RADIOS_REMEMBERED);
    assert_eq!(
        radios.get(radio(RADIOS_REMEMBERED - 1)),
        None,
        "set first, gone first"
    );
    assert_eq!(radios.get(radio(0)), Some(true), "the lowest address stays");
    assert_eq!(radios.get(radio(RADIOS_REMEMBERED - 2)), Some(false));
    let back = decode(&encode(&Known::new(&KEY), &radios).unwrap()).unwrap();
    assert_eq!(back.radios, radios);
}

#[test]
fn a_damaged_document_is_refused_whole() {
    let good = encoded();
    assert!(decode(&good).is_ok());
    for len in 0..good.len() {
        assert!(decode(&good[..len]).is_err(), "cut at {len}");
    }
    let mut longer = good.clone();
    longer.push(0);
    assert_eq!(decode(&longer).err(), Some(Errno::OutOfRange));
    let patched = |at: usize, byte: u8| {
        let mut bytes = good.clone();
        bytes[at] = byte;
        decode(&bytes).err()
    };
    assert_eq!(patched(0, b'X'), Some(Errno::BadMagic));
    assert_eq!(patched(4, 2), Some(Errno::BadMagic), "another version");
    assert_eq!(patched(6, 1), Some(Errno::BadMagic));
    // The first radio's power byte, then its reserved byte.
    let radios_at = 4 + 2 + 2 + 32 + 2 + 2;
    assert_eq!(patched(radios_at + 6, 2), Some(Errno::OutOfRange));
    assert_eq!(patched(radios_at + 7, 1), Some(Errno::OutOfRange));
}

/// The document's header for `radios` radios and `networks` networks.
fn header(radios: u16, networks: u16) -> Vec<u8> {
    let mut out = Vec::from(*b"WLKS");
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&KEY);
    out.extend_from_slice(&radios.to_le_bytes());
    out.extend_from_slice(&networks.to_le_bytes());
    out
}

/// One network record.
fn record(ssid: &[u8], family: u8, flags: u8, kind: u8, secret: &[u8]) -> Vec<u8> {
    let mut out = Vec::from([u8::try_from(ssid.len()).unwrap()]);
    out.extend_from_slice(ssid);
    out.extend_from_slice(&[family, flags, kind]);
    out.extend_from_slice(&u16::try_from(secret.len()).unwrap().to_le_bytes());
    out.extend_from_slice(secret);
    out
}

#[test]
fn every_network_field_is_held_to_its_bounds() {
    let open = SecurityFamily::Open as u8;
    let personal = SecurityFamily::Personal as u8;
    let refused: [(&str, Vec<u8>); 7] = [
        ("an undefined flag", record(b"a", open, 1 << 4, 0, b"")),
        ("an unknown family", record(b"a", 9, 0, 0, b"")),
        ("an unknown credential", record(b"a", personal, 0, 3, b"x")),
        (
            "an open network's passphrase",
            record(b"a", open, 0, 1, b"x"),
        ),
        (
            "a secured network's none",
            record(b"a", personal, 0, 0, b""),
        ),
        ("an empty passphrase", record(b"a", personal, 0, 1, b"")),
        (
            "an over-long passphrase",
            record(b"a", personal, 0, 1, &[b'p'; PASSPHRASE_MAX + 1]),
        ),
    ];
    for (what, network) in refused {
        let mut document = header(0, 1);
        document.extend_from_slice(&network);
        assert_eq!(decode(&document).err(), Some(Errno::OutOfRange), "{what}");
    }
    let mut ssid_too_long = header(0, 1);
    ssid_too_long.extend_from_slice(&record(&[b's'; 33], open, 0, 0, b""));
    assert_eq!(decode(&ssid_too_long).err(), Some(Errno::OutOfRange));
    let mut twice = header(0, 2);
    twice.extend_from_slice(&record(b"a", open, 0, 0, b""));
    twice.extend_from_slice(&record(b"a", open, 1, 0, b""));
    assert_eq!(
        decode(&twice).err(),
        Some(Errno::OutOfRange),
        "one network twice"
    );
    // Regression: networks and radios were taken in any order, so two
    // documents could spell one store.
    let mut out_of_order = header(0, 2);
    out_of_order.extend_from_slice(&record(b"b", open, 0, 0, b""));
    out_of_order.extend_from_slice(&record(b"a", open, 0, 0, b""));
    assert_eq!(decode(&out_of_order).err(), Some(Errno::OutOfRange));
    let mut radio_twice = header(2, 0);
    for _ in 0..2 {
        radio_twice.extend_from_slice(&[2, 0, 0, 0, 0, 1, 1, 0]);
    }
    assert_eq!(decode(&radio_twice).err(), Some(Errno::OutOfRange));
    let too_many = u16::try_from(KNOWN_NETWORKS_MAX + 1).unwrap();
    assert_eq!(decode(&header(0, too_many)).err(), Some(Errno::OutOfRange));
    let too_many = u16::try_from(RADIOS_REMEMBERED + 1).unwrap();
    assert_eq!(decode(&header(too_many, 0)).err(), Some(Errno::OutOfRange));
}
