//! Choosing what to join and when to roam.

use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::{BssRecord, DeviceFeatures};
use tairix_abi::wlan::{
    Akm, AkmSet, Band, Channel, Cipher, CipherSet, NetworkKey, SecurityFamily, Ssid,
};

use super::{
    admit, caps_for, choose, roam_target, score, tier, Strength, Unjoinable, BAND_BONUS_DB,
    JOIN_FLOOR_DBM,
};
use crate::bss::Bss;
use crate::ie::{self, id};
use crate::profile::Profile;
use crate::rsn::{LocalCaps, Refusal};
use crate::MacAddress;

const OUI: [u8; 3] = [0x00, 0x0f, 0xac];

fn radio() -> LocalCaps {
    LocalCaps {
        akms: Akm::ALL.into_iter().fold(AkmSet::EMPTY, AkmSet::with),
        ciphers: Cipher::ALL
            .into_iter()
            .fold(CipherSet::EMPTY, CipherSet::with),
        features: DeviceFeatures::SAE_HOST
            .with(DeviceFeatures::MFP)
            .with(DeviceFeatures::JOIN_ELEMENTS),
    }
}

/// A BSS of `ssid` offering `akms` (none: open), at `signal_dbm` on
/// `band`'s first channel.
fn bss(last: u8, ssid: &[u8], akms: &[u8], signal_dbm: i8, band: Band) -> Bss {
    let capabilities: u16 = if akms.contains(&8) { 0x00c0 } else { 0 };
    bss_with_rsn_caps(last, ssid, akms, capabilities, signal_dbm, band)
}

/// As [`bss`], its RSNE's capabilities `capabilities`.
fn bss_with_rsn_caps(
    last: u8,
    ssid: &[u8],
    akms: &[u8],
    capabilities: u16,
    signal_dbm: i8,
    band: Band,
) -> Bss {
    let mut ies = Vec::new();
    ie::push(&mut ies, id::SSID, ssid).unwrap();
    let privacy = !akms.is_empty();
    if privacy {
        let mut body = Vec::new();
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&OUI);
        body.push(4);
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&OUI);
        body.push(4);
        body.extend_from_slice(&u16::try_from(akms.len()).unwrap().to_le_bytes());
        for akm in akms {
            body.extend_from_slice(&OUI);
            body.push(*akm);
        }
        body.extend_from_slice(&capabilities.to_le_bytes());
        ie::push(&mut ies, id::RSN, &body).unwrap();
    }
    let number = match band {
        Band::Ghz2_4 => 6,
        Band::Ghz5 => 36,
        Band::Ghz6 => 37,
    };
    Bss::from_record(&BssRecord {
        bssid: MacAddress::new([2, 0, 0, 0, 0, last]),
        channel: Channel::new(band, number).unwrap(),
        signal_dbm,
        beacon_interval: 100,
        capability: if privacy { 0x0411 } else { 0x0401 },
        age_ms: 0,
        ies: &ies,
    })
    .unwrap()
}

fn profile(ssid: &[u8], passphrase: &[u8]) -> Profile {
    let family = if passphrase.is_empty() {
        SecurityFamily::Open
    } else {
        SecurityFamily::Personal
    };
    Profile::new(
        NetworkKey {
            ssid: Ssid::new(ssid).unwrap(),
            family,
        },
        passphrase,
    )
    .unwrap()
}

#[test]
fn the_faster_bands_carry_their_bonus() {
    assert_eq!(score(-60, Band::Ghz2_4), -60);
    assert_eq!(score(-60, Band::Ghz5), -60 + BAND_BONUS_DB);
    assert_eq!(score(-60, Band::Ghz6), -60 + BAND_BONUS_DB);
}

#[test]
fn a_credential_limits_the_akms_offered() {
    let short = profile(b"home", b"short");
    let caps = caps_for(&radio(), &short);
    assert!(
        caps.akms.contains(Akm::Sae)
            && !caps.akms.contains(Akm::Psk)
            && !caps.akms.contains(Akm::PskSha256)
    );
    let mut wpa3_only = profile(b"home", b"correct horse");
    wpa3_only.wpa3_only = true;
    assert!(!caps_for(&radio(), &wpa3_only).akms.contains(Akm::Psk));
    let full = caps_for(&radio(), &profile(b"home", b"correct horse"));
    assert_eq!(full.akms, radio().akms);
}

#[test]
fn a_bss_is_admitted_only_in_its_profiles_family() {
    let open = bss(1, b"cafe", &[], -50, Band::Ghz2_4);
    assert_eq!(admit(&open, &profile(b"cafe", b""), &radio()), Ok(None));
    assert_eq!(
        admit(&open, &profile(b"cafe", b"secret pass"), &radio()),
        Err(Unjoinable::Family)
    );
    let wpa2 = bss(2, b"home", &[2], -50, Band::Ghz5);
    assert_eq!(
        admit(&wpa2, &profile(b"home", b""), &radio()),
        Err(Unjoinable::Family)
    );
    let joined = admit(&wpa2, &profile(b"home", b"correct horse"), &radio())
        .unwrap()
        .unwrap();
    assert_eq!(joined.akm, Akm::Psk);
    assert_eq!(
        admit(&wpa2, &profile(b"home", b"short"), &radio()),
        Err(Unjoinable::Refused(Refusal::NoCommonAkm)),
        "a WPA2 network needs a WPA2 passphrase"
    );
}

#[test]
fn security_outranks_signal_above_the_floor() {
    let bsses = [
        bss(1, b"cafe", &[], -40, Band::Ghz5),
        bss(2, b"home", &[8], -70, Band::Ghz2_4),
        bss(3, b"flat", &[2], -45, Band::Ghz5),
    ];
    let profiles = [
        profile(b"cafe", b""),
        profile(b"home", b"correct horse"),
        profile(b"flat", b"flat pass"),
    ];
    let chosen = choose(
        &bsses,
        |network| profiles.iter().find(|profile| profile.network() == network),
        &radio(),
        |_| true,
    )
    .unwrap();
    assert_eq!(
        chosen.bss.bssid, bsses[1].bssid,
        "WPA3 first, a spoofable open network last"
    );
    assert_eq!(tier(chosen.negotiated.as_ref()), 2);
}

#[test]
fn a_link_below_the_floor_is_a_last_resort() {
    let weak_wpa3 = bss(1, b"home", &[8], JOIN_FLOOR_DBM - 5, Band::Ghz5);
    let good_wpa2 = bss(2, b"flat", &[2], -60, Band::Ghz2_4);
    let bsses = [weak_wpa3, good_wpa2];
    let profiles = [
        profile(b"home", b"correct horse"),
        profile(b"flat", b"flat pass"),
    ];
    let lookup =
        |network: &NetworkKey| profiles.iter().find(|profile| profile.network() == network);
    assert_eq!(
        choose(&bsses, lookup, &radio(), |_| true)
            .unwrap()
            .bss
            .bssid,
        bsses[1].bssid
    );
    let only_weak = [bsses[0].clone()];
    assert_eq!(
        choose(&only_weak, lookup, &radio(), |_| true)
            .unwrap()
            .bss
            .bssid,
        bsses[0].bssid
    );
}

#[test]
fn no_open_network_outbids_a_secured_one_however_loud() {
    let loud_open = bss(1, b"cafe", &[], -30, Band::Ghz5);
    let faint_secured = bss(2, b"home", &[2], JOIN_FLOOR_DBM - 5, Band::Ghz2_4);
    let bsses = [loud_open, faint_secured];
    let profiles = [profile(b"cafe", b""), profile(b"home", b"correct horse")];
    let chosen = choose(
        &bsses,
        |network| profiles.iter().find(|profile| profile.network() == network),
        &radio(),
        |_| true,
    )
    .unwrap();
    assert_eq!(chosen.bss.bssid, bsses[1].bssid);
}

#[test]
fn the_faster_band_wins_within_its_bonus_and_the_bssid_breaks_ties() {
    let profiles = [profile(b"home", b"correct horse")];
    let lookup =
        |network: &NetworkKey| profiles.iter().find(|profile| profile.network() == network);
    let near_slow = bss(1, b"home", &[2], -55, Band::Ghz2_4);
    let far_fast = bss(2, b"home", &[2], -62, Band::Ghz5);
    let both = [near_slow.clone(), far_fast.clone()];
    assert_eq!(
        choose(&both, lookup, &radio(), |_| true).unwrap().bss.bssid,
        far_fast.bssid
    );
    let much_nearer = bss(3, b"home", &[2], -45, Band::Ghz2_4);
    let pair = [much_nearer.clone(), far_fast];
    assert_eq!(
        choose(&pair, lookup, &radio(), |_| true).unwrap().bss.bssid,
        much_nearer.bssid
    );
    let twins = [
        bss(9, b"home", &[2], -60, Band::Ghz5),
        bss(4, b"home", &[2], -60, Band::Ghz5),
    ];
    assert_eq!(
        choose(&twins, lookup, &radio(), |_| true)
            .unwrap()
            .bss
            .bssid,
        twins[1].bssid
    );
    assert!(choose(&twins, lookup, &radio(), |_| false).is_none());
    assert!(choose(&twins, |_| None, &radio(), |_| true).is_none());
}

#[test]
fn a_roam_needs_its_margin_and_no_weaker_security() {
    let home = profile(b"home", b"correct horse");
    let current = MacAddress::new([2, 0, 0, 0, 0, 1]);
    let bsses = [
        bss(1, b"home", &[8], -80, Band::Ghz5),
        bss(2, b"home", &[8], -73, Band::Ghz5),
        bss(3, b"home", &[2], -50, Band::Ghz5),
    ];
    let sae = Strength::of(admit(&bsses[0], &home, &radio()).unwrap().as_ref());
    assert!(
        roam_target(
            &bsses[..2],
            &home,
            &radio(),
            (&current, -80, Band::Ghz5),
            sae,
            |_| true
        )
        .is_none(),
        "7 dB is short of the margin"
    );
    assert!(
        roam_target(
            &bsses,
            &home,
            &radio(),
            (&current, -80, Band::Ghz5),
            sae,
            |_| true
        )
        .is_none(),
        "a PSK-only BSS would weaken the link"
    );
    let better = [bsses[0].clone(), bss(4, b"home", &[8], -60, Band::Ghz5)];
    let target = roam_target(
        &better,
        &home,
        &radio(),
        (&current, -80, Band::Ghz5),
        sae,
        |_| true,
    )
    .unwrap();
    assert_eq!(target.bss.bssid, better[1].bssid);
    assert!(roam_target(
        &better,
        &home,
        &radio(),
        (&current, -80, Band::Ghz5),
        sae,
        |_| false
    )
    .is_none());
}

#[test]
fn a_roam_never_gives_up_protected_management_frames() {
    let home = profile(b"home", b"correct horse");
    let current = bss_with_rsn_caps(1, b"home", &[2], 0x0080, -80, Band::Ghz5);
    let louder_unprotected = bss(2, b"home", &[2], -40, Band::Ghz5);
    let strength = Strength::of(admit(&current, &home, &radio()).unwrap().as_ref());
    assert!(
        roam_target(
            &[current.clone(), louder_unprotected],
            &home,
            &radio(),
            (&current.bssid, -80, Band::Ghz5),
            strength,
            |_| true,
        )
        .is_none(),
        "one AKM, but its management frames would go unprotected"
    );
}
