//! Profiles' credentials and the known set's bounds and addresses.

use alloc::format;
use alloc::vec::Vec;

use tairix_abi::wlan::{NetworkKey, SecurityFamily, Ssid, KNOWN_NETWORKS_MAX, PASSPHRASE_MAX};
use tairix_crypto::ieee80211::psk_from_passphrase;

use super::{Credential, Known, Profile, ProfileError};
use crate::MacAddress;

fn key(ssid: &[u8], family: SecurityFamily) -> NetworkKey {
    NetworkKey {
        ssid: Ssid::new(ssid).unwrap(),
        family,
    }
}

#[test]
fn a_passphrase_must_suit_its_family() {
    assert!(Profile::new(key(b"cafe", SecurityFamily::Open), b"").is_ok());
    assert_eq!(
        Profile::new(key(b"cafe", SecurityFamily::Open), b"secret").err(),
        Some(ProfileError::Passphrase)
    );
    let personal = key(b"home", SecurityFamily::Personal);
    assert_eq!(
        Profile::new(personal, b"").err(),
        Some(ProfileError::Passphrase)
    );
    let longest = [b'p'; PASSPHRASE_MAX];
    assert!(Profile::new(personal, &longest).is_ok());
    let too_long = [b'p'; PASSPHRASE_MAX + 1];
    assert_eq!(
        Profile::new(personal, &too_long).err(),
        Some(ProfileError::Passphrase)
    );
}

#[test]
fn a_new_passphrase_keeps_every_setting() {
    let mut stored =
        Profile::new(key(b"home", SecurityFamily::Personal), b"correct horse").unwrap();
    stored.autojoin = false;
    stored.hidden = true;
    stored.private = false;
    stored.wpa3_only = true;
    let changed = stored.with_passphrase(b"battery staple").unwrap();
    assert_eq!(changed.network(), stored.network());
    assert!(!changed.autojoin && changed.hidden && !changed.private);
    assert!(
        changed.wpa3_only && !changed.can_psk(),
        "transition stays ended"
    );
    assert_eq!(changed.sae_password(), Some(&b"battery staple"[..]));
    assert_eq!(
        stored.with_passphrase(b"").err(),
        Some(ProfileError::Passphrase)
    );
}

#[test]
fn a_wpa2_passphrase_serves_both_psk_and_sae() {
    let profile = Profile::new(key(b"home", SecurityFamily::Personal), b"correct horse").unwrap();
    assert!(profile.can_psk() && profile.can_sae());
    let mut expected = [0u8; 32];
    psk_from_passphrase(b"correct horse", b"home", &mut expected);
    assert_eq!(profile.pmk(), Some(&expected));
    assert_eq!(profile.pmk(), Some(&expected), "derived once and kept");
    assert_eq!(profile.sae_password(), Some(&b"correct horse"[..]));
    assert!(profile.pt().is_some());
}

#[test]
fn a_short_or_long_passphrase_serves_sae_alone() {
    for passphrase in [&b"short"[..], &[b'x'; 64], &[b'y'; 100]] {
        let profile = Profile::new(key(b"home", SecurityFamily::Personal), passphrase).unwrap();
        assert!(
            !profile.can_psk() && profile.can_sae(),
            "{} octets",
            passphrase.len()
        );
        assert_eq!(profile.pmk(), None);
        assert!(profile.pt().is_some());
    }
}

#[test]
fn a_passphrase_beyond_printable_ascii_serves_sae_alone() {
    for passphrase in ["pässwörd-ok", "tab\there-ok", "del\u{7f}here"] {
        let profile = Profile::new(
            key(b"home", SecurityFamily::Personal),
            passphrase.as_bytes(),
        )
        .unwrap();
        assert!(!profile.can_psk() && profile.can_sae(), "{passphrase:?}");
        assert_eq!(profile.pmk(), None);
    }
}

#[test]
fn sixty_four_hex_digits_are_the_psk_itself_and_sae_s_password() {
    let hex: Vec<u8> = (0..32u8)
        .flat_map(|octet| format!("{octet:02x}").into_bytes())
        .collect();
    let profile = Profile::new(key(b"home", SecurityFamily::Personal), &hex).unwrap();
    assert!(profile.spells_raw_psk());
    assert!(profile.can_psk() && profile.can_sae());
    let expected: Vec<u8> = (0..32u8).collect();
    assert_eq!(profile.pmk().map(|pmk| pmk.to_vec()), Some(expected));
    assert_eq!(profile.sae_password(), Some(&hex[..]));
    assert!(profile.pt().is_some());
    assert_eq!(profile.credential(), Credential::Passphrase(&hex[..]));
}

#[test]
fn a_credential_comes_back_as_it_was_given() {
    let personal = key(b"home", SecurityFamily::Personal);
    let open = Profile::new(key(b"cafe", SecurityFamily::Open), b"").unwrap();
    assert_eq!(open.credential(), Credential::None);
    let phrase = Profile::new(personal, b"correct horse").unwrap();
    assert_eq!(
        phrase.credential(),
        Credential::Passphrase(&b"correct horse"[..])
    );
    assert!(!phrase.spells_raw_psk());
    assert!(!format!("{:?}", phrase.credential()).contains("horse"));
}

#[test]
fn a_wpa3_only_network_takes_no_psk() {
    let mut profile =
        Profile::new(key(b"home", SecurityFamily::Personal), b"correct horse").unwrap();
    profile.wpa3_only = true;
    assert!(!profile.can_psk() && profile.can_sae());
}

#[test]
fn a_profile_never_shows_its_passphrase() {
    let profile = Profile::new(key(b"home", SecurityFamily::Personal), b"hunter22hunter").unwrap();
    let shown = format!("{profile:?}");
    assert!(!shown.contains("hunter"), "{shown}");
}

#[test]
fn the_known_set_replaces_by_network_and_is_bounded() {
    let mut known = Known::new(&[1; 32]);
    let home = key(b"home", SecurityFamily::Personal);
    assert!(known
        .insert(Profile::new(home, b"first pass").unwrap())
        .unwrap()
        .is_none());
    let replaced = known
        .insert(Profile::new(home, b"second pass").unwrap())
        .unwrap();
    assert!(replaced.is_some());
    assert_eq!(known.len(), 1);
    assert_eq!(
        known.get(&home).unwrap().sae_password(),
        Some(&b"second pass"[..])
    );
    known.get_mut(&home).unwrap().autojoin = false;
    assert!(!known.get(&home).unwrap().autojoin);
    for at in 1..KNOWN_NETWORKS_MAX {
        let name = format!("net{at}");
        known
            .insert(Profile::new(key(name.as_bytes(), SecurityFamily::Open), b"").unwrap())
            .unwrap();
    }
    assert_eq!(known.len(), KNOWN_NETWORKS_MAX);
    let one_more = Profile::new(key(b"overflow", SecurityFamily::Open), b"").unwrap();
    assert_eq!(known.insert(one_more).err(), Some(ProfileError::Full));
    assert!(
        known
            .insert(Profile::new(home, b"third pass").unwrap())
            .is_ok(),
        "a replacement still fits"
    );
    assert!(known.remove(&home).is_some());
    assert!(known.get(&home).is_none());
}

#[test]
fn private_addresses_are_stable_unlinkable_and_local() {
    let known = Known::new(&[1; 32]);
    let radio = MacAddress::new([0xb8, 0x27, 0xeb, 1, 2, 3]);
    let home = key(b"home", SecurityFamily::Personal);
    let address = known.private_address(&radio, &home);
    assert_eq!(address, known.private_address(&radio, &home));
    assert_eq!(address.as_octets()[0] & 0x03, 0x02);
    let others = [
        known.private_address(&radio, &key(b"work", SecurityFamily::Personal)),
        known.private_address(&radio, &key(b"home", SecurityFamily::Open)),
        known.private_address(&MacAddress::new([0xb8, 0x27, 0xeb, 1, 2, 4]), &home),
        Known::new(&[2; 32]).private_address(&radio, &home),
    ];
    for other in others {
        assert_ne!(other, address);
    }
}
