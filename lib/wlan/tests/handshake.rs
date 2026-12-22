//! The 4-way and group handshakes end to end: the supplicant against the test
//! AP's authenticator, including the replays the key-reinstallation attacks
//! are built from.

use tairix_abi::driver::wlan_channel::KeyKind;
use tairix_abi::wlan::{Akm, Cipher};
use tairix_crypto::ieee80211::psk_from_passphrase;
use tairix_test_wlanap::authenticator::{ApError, Authenticator, AuthenticatorConfig, GroupKeys};
use tairix_test_wlanap::beacon::{self, ApSecurity};
use tairix_test_wlanap::Stream;
use tairix_wlan::supplicant::{HandshakeConfig, HandshakeError, Supplicant};
use tairix_wlan::MacAddress;

const AA: MacAddress = MacAddress::new([0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0x01]);
const SPA: MacAddress = MacAddress::new([0x06, 0x11, 0x22, 0x33, 0x44, 0x55]);

const GROUPS: GroupKeys = GroupKeys {
    gtk_index: 1,
    gtk: [0x61; 16],
    igtk_index: 4,
    igtk: [0x71; 16],
};

struct Pair {
    sta: Supplicant,
    ap: Authenticator,
    rng: Stream,
}

fn pair(security: ApSecurity, akm: Akm, sta_pmk: [u8; 32], ap_pmk: [u8; 32]) -> Pair {
    let ap_rsne = beacon::rsne(security).unwrap();
    let group_mgmt = matches!(
        security,
        ApSecurity::Wpa2Protected | ApSecurity::Wpa3 { .. }
    )
    .then_some(Cipher::BipCmac128);
    let sta_ies = ap_rsne.clone();
    let mut rng = Stream::new(7);
    let ap = Authenticator::new(
        AuthenticatorConfig {
            akm,
            pairwise: Cipher::Ccmp128,
            group: Cipher::Ccmp128,
            group_mgmt,
            aa: AA,
            spa: SPA,
            pmk: ap_pmk,
            ap_rsne: ap_rsne.clone(),
            ap_rsnxe: beacon::rsnxe(security),
            sta_ies: sta_ies.clone(),
        },
        GROUPS,
        &mut rng,
    );
    let sta = Supplicant::new(
        HandshakeConfig {
            akm,
            pairwise: Cipher::Ccmp128,
            group: Cipher::Ccmp128,
            group_mgmt,
            aa: AA,
            spa: SPA,
            own_ies: sta_ies,
            ap_rsne,
            ap_rsnxe: beacon::rsnxe(security),
        },
        &sta_pmk,
    );
    Pair { sta, ap, rng }
}

fn psk(passphrase: &[u8]) -> [u8; 32] {
    let mut pmk = [0u8; 32];
    psk_from_passphrase(passphrase, b"home", &mut pmk);
    pmk
}

#[test]
fn wpa2_completes_and_both_ends_hold_one_temporal_key() {
    let mut p = pair(
        ApSecurity::Wpa2,
        Akm::Psk,
        psk(b"correct horse"),
        psk(b"correct horse"),
    );
    let m1 = p.ap.message_1();
    let m2 = p.sta.on_frame(&m1, &mut p.rng).unwrap().reply.unwrap();
    let m3 = p.ap.on_frame(&m2).unwrap().unwrap();
    let step = p.sta.on_frame(&m3, &mut p.rng).unwrap();
    assert!(step.authorized);
    assert_eq!(p.ap.on_frame(&step.reply.unwrap()), Ok(None));
    assert!(p.ap.done() && p.sta.completed());
    let kinds: Vec<_> = step
        .installs
        .iter()
        .map(|install| install.params().kind)
        .collect();
    assert_eq!(kinds, [KeyKind::Pairwise, KeyKind::Group]);
    assert_eq!(step.installs[0].params().key, p.ap.tk().unwrap());
    assert_eq!(step.installs[1].params().key, &GROUPS.gtk);
    assert_eq!(step.installs[1].params().index, 1);
}

#[test]
fn a_protected_network_installs_its_integrity_key_too() {
    let mut p = pair(
        ApSecurity::Wpa2Protected,
        Akm::PskSha256,
        psk(b"pw-pw-pw"),
        psk(b"pw-pw-pw"),
    );
    let m1 = p.ap.message_1();
    let m2 = p.sta.on_frame(&m1, &mut p.rng).unwrap().reply.unwrap();
    let m3 = p.ap.on_frame(&m2).unwrap().unwrap();
    let step = p.sta.on_frame(&m3, &mut p.rng).unwrap();
    let igtk = step
        .installs
        .iter()
        .find(|install| install.params().kind == KeyKind::Igtk)
        .unwrap();
    assert_eq!(igtk.params().key, &GROUPS.igtk);
    assert_eq!(igtk.params().index, 4);
    assert_eq!(igtk.params().cipher, Cipher::BipCmac128);
}

#[test]
fn a_wrong_passphrase_fails_at_the_authenticator() {
    let mut p = pair(
        ApSecurity::Wpa2,
        Akm::Psk,
        psk(b"wrong guess"),
        psk(b"correct horse"),
    );
    let m1 = p.ap.message_1();
    let m2 = p.sta.on_frame(&m1, &mut p.rng).unwrap().reply.unwrap();
    assert_eq!(p.ap.on_frame(&m2), Err(ApError::Mic));
}

#[test]
fn a_replayed_message_3_is_answered_and_reinstalls_nothing() {
    let mut p = pair(
        ApSecurity::Wpa2,
        Akm::Psk,
        psk(b"correct horse"),
        psk(b"correct horse"),
    );
    let m1 = p.ap.message_1();
    let m2 = p.sta.on_frame(&m1, &mut p.rng).unwrap().reply.unwrap();
    let m3 = p.ap.on_frame(&m2).unwrap().unwrap();
    let first = p.sta.on_frame(&m3, &mut p.rng).unwrap();
    assert_eq!(first.installs.len(), 2);
    let retransmitted = p.ap.message_3();
    let again = p.sta.on_frame(&retransmitted, &mut p.rng).unwrap();
    assert!(again.reply.is_some(), "message 4 is sent again");
    assert!(again.installs.is_empty(), "no key is installed twice");
    assert!(!again.authorized);
    assert_eq!(
        p.sta.on_frame(&m3, &mut p.rng).err(),
        Some(HandshakeError::Replayed)
    );
}

#[test]
fn a_group_rekey_installs_a_new_key_once() {
    let mut p = pair(
        ApSecurity::Wpa2,
        Akm::Psk,
        psk(b"correct horse"),
        psk(b"correct horse"),
    );
    let m1 = p.ap.message_1();
    let m2 = p.sta.on_frame(&m1, &mut p.rng).unwrap().reply.unwrap();
    let m3 = p.ap.on_frame(&m2).unwrap().unwrap();
    p.sta.on_frame(&m3, &mut p.rng).unwrap();
    let fresh = GroupKeys {
        gtk_index: 2,
        gtk: [0x62; 16],
        ..GROUPS
    };
    let g1 = p.ap.rekey_group(fresh);
    let step = p.sta.on_frame(&g1, &mut p.rng).unwrap();
    assert_eq!(step.installs.len(), 1);
    assert_eq!(step.installs[0].params().key, &fresh.gtk);
    assert_eq!(p.ap.on_frame(&step.reply.unwrap()), Ok(None));
    let same = p.ap.rekey_group(fresh);
    let repeat = p.sta.on_frame(&same, &mut p.rng).unwrap();
    assert!(
        repeat.installs.is_empty(),
        "the installed GTK is not installed again"
    );
    assert!(repeat.reply.is_some());
}

#[test]
fn a_message_3_whose_rsne_differs_from_the_beacon_is_a_downgrade() {
    let security = ApSecurity::Transition { h2e: false };
    let ap_rsne = beacon::rsne(security).unwrap();
    let mut rng = Stream::new(3);
    let mut ap = Authenticator::new(
        AuthenticatorConfig {
            akm: Akm::Psk,
            pairwise: Cipher::Ccmp128,
            group: Cipher::Ccmp128,
            group_mgmt: None,
            aa: AA,
            spa: SPA,
            pmk: psk(b"pw-pw-pw"),
            ap_rsne: ap_rsne.clone(),
            ap_rsnxe: None,
            sta_ies: ap_rsne,
        },
        GROUPS,
        &mut rng,
    );
    let forged_beacon = beacon::rsne(ApSecurity::Wpa2).unwrap();
    let mut sta = Supplicant::new(
        HandshakeConfig {
            akm: Akm::Psk,
            pairwise: Cipher::Ccmp128,
            group: Cipher::Ccmp128,
            group_mgmt: None,
            aa: AA,
            spa: SPA,
            own_ies: beacon::rsne(security).unwrap(),
            ap_rsne: forged_beacon,
            ap_rsnxe: None,
        },
        &psk(b"pw-pw-pw"),
    );
    let m1 = ap.message_1();
    let m2 = sta.on_frame(&m1, &mut rng).unwrap().reply.unwrap();
    let m3 = ap.on_frame(&m2).unwrap().unwrap();
    assert_eq!(
        sta.on_frame(&m3, &mut rng).err(),
        Some(HandshakeError::Downgrade)
    );
    assert!(!sta.completed());
}

#[test]
fn an_rsnxe_missing_from_message_3_is_a_downgrade() {
    let security = ApSecurity::Wpa3 { h2e: true };
    let ap_rsne = beacon::rsne(security).unwrap();
    let mut rng = Stream::new(5);
    let mut ap = Authenticator::new(
        AuthenticatorConfig {
            akm: Akm::Sae,
            pairwise: Cipher::Ccmp128,
            group: Cipher::Ccmp128,
            group_mgmt: Some(Cipher::BipCmac128),
            aa: AA,
            spa: SPA,
            pmk: [9; 32],
            ap_rsne: ap_rsne.clone(),
            ap_rsnxe: None,
            sta_ies: ap_rsne.clone(),
        },
        GROUPS,
        &mut rng,
    );
    let mut sta = Supplicant::new(
        HandshakeConfig {
            akm: Akm::Sae,
            pairwise: Cipher::Ccmp128,
            group: Cipher::Ccmp128,
            group_mgmt: Some(Cipher::BipCmac128),
            aa: AA,
            spa: SPA,
            own_ies: ap_rsne.clone(),
            ap_rsne,
            ap_rsnxe: beacon::rsnxe(security),
        },
        &[9; 32],
    );
    let m1 = ap.message_1();
    let m2 = sta.on_frame(&m1, &mut rng).unwrap().reply.unwrap();
    let m3 = ap.on_frame(&m2).unwrap().unwrap();
    assert_eq!(
        sta.on_frame(&m3, &mut rng).err(),
        Some(HandshakeError::Downgrade)
    );
}

#[test]
fn a_ptk_rekey_installs_the_new_pairwise_key() {
    let mut p = pair(
        ApSecurity::Wpa2,
        Akm::Psk,
        psk(b"correct horse"),
        psk(b"correct horse"),
    );
    let m1 = p.ap.message_1();
    let m2 = p.sta.on_frame(&m1, &mut p.rng).unwrap().reply.unwrap();
    let m3 = p.ap.on_frame(&m2).unwrap().unwrap();
    p.sta.on_frame(&m3, &mut p.rng).unwrap();
    let first_tk = p.ap.tk().unwrap().to_vec();

    let mut rng = Stream::new(99);
    let mut rekey = Authenticator::new(
        AuthenticatorConfig {
            akm: Akm::Psk,
            pairwise: Cipher::Ccmp128,
            group: Cipher::Ccmp128,
            group_mgmt: None,
            aa: AA,
            spa: SPA,
            pmk: psk(b"correct horse"),
            ap_rsne: beacon::rsne(ApSecurity::Wpa2).unwrap(),
            ap_rsnxe: None,
            sta_ies: beacon::rsne(ApSecurity::Wpa2).unwrap(),
        },
        GROUPS,
        &mut rng,
    );
    // The rekeying authenticator's counter must pass the one the station
    // verified, as a real AP's continues.
    for _ in 0..3 {
        rekey.message_1();
    }
    let m1 = rekey.message_1();
    let m2 = p.sta.on_frame(&m1, &mut p.rng).unwrap().reply.unwrap();
    let m3 = rekey.on_frame(&m2).unwrap().unwrap();
    let step = p.sta.on_frame(&m3, &mut p.rng).unwrap();
    let pairwise = step
        .installs
        .iter()
        .find(|install| install.params().kind == KeyKind::Pairwise)
        .unwrap();
    assert_eq!(pairwise.params().key, rekey.tk().unwrap());
    assert_ne!(pairwise.params().key, first_tk.as_slice());
    assert!(!step.authorized, "the port was already open");
    assert!(
        step.installs
            .iter()
            .all(|install| install.params().kind != KeyKind::Group),
        "the GTK is unchanged"
    );
}

fn complete(p: &mut Pair) {
    let m1 = p.ap.message_1();
    let m2 = p.sta.on_frame(&m1, &mut p.rng).unwrap().reply.unwrap();
    let m3 = p.ap.on_frame(&m2).unwrap().unwrap();
    let step = p.sta.on_frame(&m3, &mut p.rng).unwrap();
    assert!(step.authorized);
    p.ap.on_frame(&step.reply.unwrap()).unwrap();
}

#[test]
fn a_forged_message_1_cannot_replace_the_keys_a_group_rekey_is_checked_with() {
    let mut p = pair(
        ApSecurity::Wpa2,
        Akm::Psk,
        psk(b"correct horse"),
        psk(b"correct horse"),
    );
    complete(&mut p);
    let forged = tairix_wlan::eapol::KeyFrameSpec {
        info: 2 | tairix_wlan::eapol::info::PAIRWISE | tairix_wlan::eapol::info::ACK,
        key_len: 16,
        replay: 1_000,
        nonce: [0xee; 32],
        rsc: [0; 8],
        data: &[],
    }
    .build()
    .unwrap();
    let answered = p.sta.on_frame(&forged, &mut p.rng).unwrap();
    assert!(answered.installs.is_empty() && !answered.authorized);
    assert!(answered.reply.is_some(), "a message 1 is answered");
    let fresh = GroupKeys {
        gtk_index: 2,
        gtk: [0x63; 16],
        ..GROUPS
    };
    let g1 = p.ap.rekey_group(fresh);
    let step = p.sta.on_frame(&g1, &mut p.rng).unwrap();
    assert_eq!(step.installs.len(), 1, "the group re-key still verifies");
    assert_eq!(step.installs[0].params().key, &fresh.gtk);
    assert_eq!(p.ap.on_frame(&step.reply.unwrap()), Ok(None));
}

#[test]
fn a_transition_disable_in_message_3_marks_the_network_wpa3_only() {
    for (bits, expected) in [(0b0001u8, true), (0b1110, false)] {
        let mut p = pair(
            ApSecurity::Wpa2,
            Akm::Psk,
            psk(b"correct horse"),
            psk(b"correct horse"),
        );
        let mut rng = Stream::new(7);
        let config = AuthenticatorConfig {
            akm: Akm::Psk,
            pairwise: Cipher::Ccmp128,
            group: Cipher::Ccmp128,
            group_mgmt: None,
            aa: AA,
            spa: SPA,
            pmk: psk(b"correct horse"),
            ap_rsne: beacon::rsne(ApSecurity::Wpa2).unwrap(),
            ap_rsnxe: None,
            sta_ies: beacon::rsne(ApSecurity::Wpa2).unwrap(),
        };
        p.ap = Authenticator::new(config, GROUPS, &mut rng).with_transition_disable(bits);
        let m1 = p.ap.message_1();
        let m2 = p.sta.on_frame(&m1, &mut p.rng).unwrap().reply.unwrap();
        let m3 = p.ap.on_frame(&m2).unwrap().unwrap();
        let step = p.sta.on_frame(&m3, &mut p.rng).unwrap();
        assert_eq!(step.wpa3_only, expected, "{bits:#06b}");
    }
}

#[test]
fn a_pairwise_assignment_is_kept_only_as_the_cipher_negotiated() {
    const CCMP_128: [u8; 4] = [0x00, 0x0f, 0xac, 4];
    const GCMP_256: [u8; 4] = [0x00, 0x0f, 0xac, 9];
    const PSK: [u8; 4] = [0x00, 0x0f, 0xac, 2];
    let assignment = |pairwise: &[[u8; 4]]| {
        let count = u8::try_from(pairwise.len()).unwrap();
        let mut body = vec![1, 0];
        body.extend_from_slice(&CCMP_128);
        body.extend_from_slice(&[count, 0]);
        for suite in pairwise {
            body.extend_from_slice(suite);
        }
        body.extend_from_slice(&[1, 0]);
        body.extend_from_slice(&PSK);
        body.extend_from_slice(&[0, 0]);
        let mut rsne = vec![48, u8::try_from(body.len()).unwrap()];
        rsne.extend_from_slice(&body);
        rsne
    };
    for (pairwise, accepted) in [
        (&[CCMP_128][..], true),
        (&[GCMP_256][..], false),
        (&[CCMP_128, GCMP_256][..], false),
    ] {
        let mut p = pair(
            ApSecurity::Wpa2,
            Akm::Psk,
            psk(b"correct horse"),
            psk(b"correct horse"),
        );
        let mut rng = Stream::new(7);
        let config = AuthenticatorConfig {
            akm: Akm::Psk,
            pairwise: Cipher::Ccmp128,
            group: Cipher::Ccmp128,
            group_mgmt: None,
            aa: AA,
            spa: SPA,
            pmk: psk(b"correct horse"),
            ap_rsne: beacon::rsne(ApSecurity::Wpa2).unwrap(),
            ap_rsnxe: None,
            sta_ies: beacon::rsne(ApSecurity::Wpa2).unwrap(),
        };
        p.ap = Authenticator::new(config, GROUPS, &mut rng)
            .with_pairwise_assignment(assignment(pairwise));
        let m1 = p.ap.message_1();
        let m2 = p.sta.on_frame(&m1, &mut p.rng).unwrap().reply.unwrap();
        let m3 = p.ap.on_frame(&m2).unwrap().unwrap();
        let answer = p.sta.on_frame(&m3, &mut p.rng);
        if accepted {
            assert!(answer.is_ok(), "{pairwise:?}");
        } else {
            assert!(
                matches!(answer, Err(HandshakeError::Downgrade)),
                "{pairwise:?}"
            );
        }
    }
}
