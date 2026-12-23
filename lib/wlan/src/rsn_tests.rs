use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::{DeviceFeatures, Mfp};
use tairix_abi::wlan::{Akm, AkmSet, Cipher, CipherSet, SecurityClass};

use super::{
    build_rsne, build_rsnxe, classify, negotiate, LocalCaps, Negotiated, Refusal, Rsne, SaePwe,
};

const OUI: [u8; 3] = [0x00, 0x0f, 0xac];

/// An RSNE body: group, pairwise and AKM suite types, capabilities, and an
/// optional group management cipher.
fn body(group: u8, pairwise: &[u8], akms: &[u8], capabilities: u16, mgmt: Option<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&OUI);
    out.push(group);
    out.extend_from_slice(&u16::try_from(pairwise.len()).unwrap().to_le_bytes());
    for kind in pairwise {
        out.extend_from_slice(&OUI);
        out.push(*kind);
    }
    out.extend_from_slice(&u16::try_from(akms.len()).unwrap().to_le_bytes());
    for kind in akms {
        out.extend_from_slice(&OUI);
        out.push(*kind);
    }
    out.extend_from_slice(&capabilities.to_le_bytes());
    if let Some(kind) = mgmt {
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&OUI);
        out.push(kind);
    }
    out
}

const MFPC: u16 = 1 << 7;
const MFPR: u16 = 1 << 6;

fn everything() -> LocalCaps {
    LocalCaps {
        akms: AkmSet::EMPTY
            .with(Akm::Psk)
            .with(Akm::PskSha256)
            .with(Akm::Sae),
        ciphers: CipherSet::EMPTY
            .with(Cipher::Ccmp128)
            .with(Cipher::Gcmp256)
            .with(Cipher::BipCmac128)
            .with(Cipher::BipGmac256),
        features: DeviceFeatures::SAE_HOST
            .with(DeviceFeatures::MFP)
            .with(DeviceFeatures::JOIN_ELEMENTS),
    }
}

#[test]
fn a_minimal_element_takes_the_standard_defaults() {
    let rsne = Rsne::parse(&[1, 0]).unwrap();
    assert_eq!(rsne.group.cipher(), Some(Cipher::Ccmp128));
    assert_eq!(rsne.pairwise()[0].cipher(), Some(Cipher::Ccmp128));
    assert!(rsne.akms()[0].is_enterprise());
    assert_eq!(
        classify(Some(&rsne), false, true),
        SecurityClass::Enterprise
    );
}

#[test]
fn every_field_is_read() {
    let mut bytes = body(4, &[4, 9], &[2, 8], MFPC, None);
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&[0xab; 16]);
    bytes.extend_from_slice(&OUI);
    bytes.push(12);
    let rsne = Rsne::parse(&bytes).unwrap();
    assert_eq!(rsne.pairwise().len(), 2);
    assert_eq!(rsne.akms().len(), 2);
    assert!(rsne.mfp_capable() && !rsne.mfp_required());
    assert_eq!(rsne.pmkids(), &[[0xab; 16]]);
    assert_eq!(rsne.group_mgmt.unwrap().cipher(), Some(Cipher::BipGmac256));
    let mut trailing = bytes.clone();
    trailing.extend_from_slice(&[0, 0]);
    assert!(
        Rsne::parse(&trailing).is_ok(),
        "a later revision's fields are tolerated"
    );
}

#[test]
fn malformed_elements_are_refused() {
    let good = body(4, &[4], &[2], 0, None);
    for bad in [
        Vec::from([2u8, 0]),
        Vec::from([1u8]),
        good[..5].to_vec(),
        good[..9].to_vec(),
        body(4, &[], &[2], 0, None),
        body(4, &[4; 9], &[2], 0, None),
        body(4, &[4], &[], 0, None),
    ] {
        assert!(Rsne::parse(&bad).is_err(), "{bad:?}");
    }
    let mut pmkids = good.clone();
    pmkids.extend_from_slice(&5u16.to_le_bytes());
    assert!(Rsne::parse(&pmkids).is_err());
    let mut short_pmkid = good;
    short_pmkid.extend_from_slice(&1u16.to_le_bytes());
    short_pmkid.extend_from_slice(&[0; 8]);
    assert!(Rsne::parse(&short_pmkid).is_err());
}

#[test]
fn classification_refuses_broken_ciphers_and_names_the_personal_kinds() {
    let parse = |b: &[u8]| Rsne::parse(b).unwrap();
    assert_eq!(classify(None, false, false), SecurityClass::Open);
    assert_eq!(
        classify(None, false, true),
        SecurityClass::Unsupported,
        "WEP"
    );
    assert_eq!(
        classify(None, true, true),
        SecurityClass::Unsupported,
        "WPA1"
    );
    assert_eq!(
        classify(Some(&parse(&body(4, &[4], &[2], 0, None))), false, true),
        SecurityClass::Wpa2Personal
    );
    assert_eq!(
        classify(Some(&parse(&body(4, &[4], &[6], 0, None))), false, true),
        SecurityClass::Wpa2Personal
    );
    assert_eq!(
        classify(
            Some(&parse(&body(4, &[4], &[8], MFPC | MFPR, None))),
            false,
            true
        ),
        SecurityClass::Wpa3Personal
    );
    assert_eq!(
        classify(
            Some(&parse(&body(4, &[4], &[2, 8], MFPC, None))),
            false,
            true
        ),
        SecurityClass::Wpa3Transition
    );
    assert_eq!(
        classify(Some(&parse(&body(2, &[4], &[2], 0, None))), false, true),
        SecurityClass::Unsupported,
        "TKIP group"
    );
    assert_eq!(
        classify(Some(&parse(&body(4, &[2], &[2], 0, None))), false, true),
        SecurityClass::Unsupported,
        "TKIP pairwise"
    );
    assert_eq!(
        classify(Some(&parse(&body(4, &[4], &[18], 0, None))), false, true),
        SecurityClass::Unsupported,
        "OWE"
    );
}

#[test]
fn wpa2_negotiates_psk_and_the_strongest_common_cipher() {
    let rsne = Rsne::parse(&body(4, &[4, 9], &[2], 0, None)).unwrap();
    let joined = negotiate(&rsne, None, false, &everything()).unwrap();
    assert_eq!(
        joined,
        Negotiated {
            akm: Akm::Psk,
            pairwise: Cipher::Gcmp256,
            group: Cipher::Ccmp128,
            group_mgmt: None,
            mfp: Mfp::Disabled,
            sae_pwe: None,
        }
    );
    let ccmp_only = LocalCaps {
        ciphers: CipherSet::EMPTY.with(Cipher::Ccmp128),
        ..everything()
    };
    assert_eq!(
        negotiate(&rsne, None, false, &ccmp_only).unwrap().pairwise,
        Cipher::Ccmp128
    );
}

#[test]
fn a_transition_network_is_joined_as_wpa3_with_protection_required() {
    let rsne = Rsne::parse(&body(4, &[4], &[2, 8], MFPC, None)).unwrap();
    let joined = negotiate(&rsne, None, false, &everything()).unwrap();
    assert_eq!(joined.akm, Akm::Sae);
    assert_eq!(joined.mfp, Mfp::Required);
    assert_eq!(joined.group_mgmt, Some(Cipher::BipCmac128));
    assert_eq!(joined.sae_pwe, Some(SaePwe::HuntAndPeck));
    let extension = [244u8, 1, 0x20];
    assert_eq!(
        negotiate(&rsne, Some(&extension), false, &everything())
            .unwrap()
            .sae_pwe,
        Some(SaePwe::HashToElement)
    );
    assert_eq!(
        negotiate(&rsne, None, true, &everything()).unwrap().sae_pwe,
        Some(SaePwe::HashToElement)
    );

    let no_sae = LocalCaps {
        akms: AkmSet::EMPTY.with(Akm::Psk),
        ..everything()
    };
    let fallback = negotiate(&rsne, None, false, &no_sae).unwrap();
    assert_eq!(fallback.akm, Akm::Psk);
    assert_eq!(fallback.mfp, Mfp::Capable);
}

/// Regression: hash-to-element was chosen whatever the radio, and a radio
/// whose association request carries the RSNE alone met a message 2 whose
/// RSNXE its request never carried, which the AP refuses.
#[test]
fn hash_to_element_needs_the_radio_to_carry_the_rsnxe() {
    let rsne_only = LocalCaps {
        features: DeviceFeatures::SAE_HOST.with(DeviceFeatures::MFP),
        ..everything()
    };
    let extension = [244u8, 1, 0x20];
    let wpa3 = Rsne::parse(&body(4, &[4], &[8], MFPC | MFPR, None)).unwrap();
    let joined = negotiate(&wpa3, Some(&extension), false, &rsne_only).unwrap();
    assert_eq!(
        (joined.akm, joined.sae_pwe),
        (Akm::Sae, Some(SaePwe::HuntAndPeck))
    );
    let mut rsnxe = Vec::new();
    build_rsnxe(&joined, &mut rsnxe);
    assert!(rsnxe.is_empty(), "nothing the request cannot carry");
    assert_eq!(
        negotiate(&wpa3, Some(&extension), true, &rsne_only),
        Err(Refusal::NoCommonAkm),
        "a BSS admitting hash-to-element alone"
    );
    let transition = Rsne::parse(&body(4, &[4], &[2, 8], MFPC, None)).unwrap();
    assert_eq!(
        negotiate(&transition, Some(&extension), true, &rsne_only)
            .unwrap()
            .akm,
        Akm::Psk,
        "is joined another way where it allows one"
    );
}

#[test]
fn sae_needs_the_radio_to_protect_management_frames() {
    let rsne = Rsne::parse(&body(4, &[4], &[8], MFPC | MFPR, None)).unwrap();
    let no_mfp = LocalCaps {
        features: DeviceFeatures::SAE_HOST,
        ..everything()
    };
    assert_eq!(
        negotiate(&rsne, None, false, &no_mfp),
        Err(Refusal::NoCommonAkm)
    );
    let offload = LocalCaps {
        features: DeviceFeatures::SAE_OFFLOAD.with(DeviceFeatures::MFP),
        ..everything()
    };
    assert_eq!(
        negotiate(&rsne, None, false, &offload).unwrap().akm,
        Akm::Sae
    );
    let broken_ap = Rsne::parse(&body(4, &[4], &[8], 0, None)).unwrap();
    assert_eq!(
        negotiate(&broken_ap, None, false, &everything()),
        Err(Refusal::NoCommonAkm)
    );
}

#[test]
fn required_protection_without_the_radio_refuses_and_broken_groups_refuse() {
    let required = Rsne::parse(&body(4, &[4], &[2], MFPC | MFPR, None)).unwrap();
    let no_mfp = LocalCaps {
        features: DeviceFeatures::empty(),
        ..everything()
    };
    assert_eq!(
        negotiate(&required, None, false, &no_mfp),
        Err(Refusal::MfpUnsupported)
    );
    let tkip_group = Rsne::parse(&body(2, &[4], &[2], 0, None)).unwrap();
    assert_eq!(
        negotiate(&tkip_group, None, false, &everything()),
        Err(Refusal::UnsupportedGroup)
    );
    let tkip_pairwise = Rsne::parse(&body(4, &[2], &[2], 0, None)).unwrap();
    assert_eq!(
        negotiate(&tkip_pairwise, None, false, &everything()),
        Err(Refusal::NoCommonPairwise)
    );
    let enterprise = Rsne::parse(&body(4, &[4], &[1], 0, None)).unwrap();
    assert_eq!(
        negotiate(&enterprise, None, false, &everything()),
        Err(Refusal::NoCommonAkm)
    );
}

#[test]
fn an_unsupported_management_cipher_drops_optional_protection() {
    let rsne = Rsne::parse(&body(4, &[4], &[2], MFPC, Some(13))).unwrap();
    let joined = negotiate(&rsne, None, false, &everything()).unwrap();
    assert_eq!(joined.mfp, Mfp::Disabled);
    assert_eq!(joined.group_mgmt, None);
}

#[test]
fn a_request_sent_otherwise_makes_the_join_no_more_than_it_asks_for() {
    let sent = |group, pairwise: &[u8], akms: &[u8], capabilities, mgmt| {
        Rsne::parse(&body(group, pairwise, akms, capabilities, mgmt)).unwrap()
    };
    let capable = Negotiated {
        akm: Akm::Psk,
        pairwise: Cipher::Ccmp128,
        group: Cipher::Ccmp128,
        group_mgmt: Some(Cipher::BipCmac128),
        mfp: Mfp::Capable,
        sae_pwe: None,
    };
    let required = Negotiated {
        mfp: Mfp::Required,
        ..capable
    };
    let disabled = Negotiated {
        group_mgmt: None,
        mfp: Mfp::Disabled,
        ..capable
    };
    let protected = sent(4, &[4], &[2], MFPC, None);
    let named = sent(4, &[4], &[2], MFPC, Some(6));
    let unprotected = sent(4, &[4], &[2], 0, None);
    for asked in [capable, required, disabled] {
        assert_eq!(asked.as_sent(&protected), Some(asked));
        assert_eq!(asked.as_sent(&named), Some(asked));
    }
    assert_eq!(capable.as_sent(&unprotected), Some(disabled));
    assert_eq!(disabled.as_sent(&unprotected), Some(disabled));
    assert_eq!(required.as_sent(&unprotected), None);
    for other in [
        sent(2, &[4], &[2], MFPC, None),
        sent(4, &[9], &[2], MFPC, None),
        sent(4, &[4, 9], &[2], MFPC, None),
        sent(4, &[4], &[6], MFPC, None),
        sent(4, &[4], &[2, 6], MFPC, None),
        sent(4, &[4], &[2], MFPC, Some(12)),
    ] {
        assert_eq!(capable.as_sent(&other), None, "{other:?}");
    }
}

#[test]
fn the_station_element_is_built_exactly() {
    let negotiated = Negotiated {
        akm: Akm::Sae,
        pairwise: Cipher::Ccmp128,
        group: Cipher::Ccmp128,
        group_mgmt: Some(Cipher::BipCmac128),
        mfp: Mfp::Required,
        sae_pwe: Some(SaePwe::HashToElement),
    };
    let mut out = Vec::new();
    build_rsne(&negotiated, None, &mut out);
    assert_eq!(
        out,
        [
            48, 20, 1, 0, 0x00, 0x0f, 0xac, 4, 1, 0, 0x00, 0x0f, 0xac, 4, 1, 0, 0x00, 0x0f, 0xac,
            8, 0xc0, 0x00
        ]
    );
    let parsed = Rsne::parse(&out[2..]).unwrap();
    assert!(parsed.mfp_required());

    let mut with_pmkid = Vec::new();
    build_rsne(&negotiated, Some(&[0x11; 16]), &mut with_pmkid);
    assert_eq!(
        Rsne::parse(&with_pmkid[2..]).unwrap().pmkids(),
        &[[0x11; 16]]
    );

    let gmac = Negotiated {
        group_mgmt: Some(Cipher::BipGmac256),
        ..negotiated
    };
    let mut explicit = Vec::new();
    build_rsne(&gmac, None, &mut explicit);
    let parsed = Rsne::parse(&explicit[2..]).unwrap();
    assert_eq!(
        parsed.group_mgmt.unwrap().cipher(),
        Some(Cipher::BipGmac256)
    );
    assert!(parsed.pmkids().is_empty());

    let mut rsnxe = Vec::new();
    build_rsnxe(&negotiated, &mut rsnxe);
    assert_eq!(rsnxe, [244, 1, 0x20]);
    let mut none = Vec::new();
    build_rsnxe(
        &Negotiated {
            sae_pwe: Some(SaePwe::HuntAndPeck),
            ..negotiated
        },
        &mut none,
    );
    assert!(none.is_empty());
}
