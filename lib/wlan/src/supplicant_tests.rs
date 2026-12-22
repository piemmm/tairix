//! The supplicant's refusals, frame by frame. The handshakes end to end,
//! against an authenticator, are `tests/handshake.rs`'s.

use alloc::vec::Vec;

use tairix_abi::wlan::{Akm, Cipher};

use super::{HandshakeConfig, HandshakeError, Supplicant};
use crate::eapol::{info, KeyFrame, KeyFrameSpec, MAX_KEY_DATA};
use crate::keys::{derive_ptk, mic};
use crate::{MacAddress, Rng};

struct Counting(u8);

impl Rng for Counting {
    fn fill(&mut self, out: &mut [u8]) {
        for byte in out {
            self.0 = self.0.wrapping_add(1);
            *byte = self.0;
        }
    }
}

const AA: MacAddress = MacAddress::new([0x02, 0xaa, 0, 0, 0, 1]);
const SPA: MacAddress = MacAddress::new([0x02, 0x55, 0, 0, 0, 2]);
const PMK: [u8; 32] = [0x77; 32];

fn config() -> HandshakeConfig {
    HandshakeConfig {
        akm: Akm::Psk,
        pairwise: Cipher::Ccmp128,
        group: Cipher::Ccmp128,
        group_mgmt: None,
        aa: AA,
        spa: SPA,
        own_ies: Vec::from([48u8, 2, 1, 0]),
        ap_rsne: Vec::from([48u8, 2, 1, 0]),
        ap_rsnxe: None,
    }
}

fn message_1(replay: u64, anonce: [u8; 32]) -> Vec<u8> {
    KeyFrameSpec {
        info: 2 | info::PAIRWISE | info::ACK,
        key_len: 16,
        replay,
        nonce: anonce,
        rsc: [0; 8],
        data: &[],
    }
    .build()
    .unwrap()
}

#[test]
fn message_1_is_answered_with_a_message_2_the_authenticator_can_verify() {
    let mut supplicant = Supplicant::new(config(), &PMK);
    let step = supplicant
        .on_frame(&message_1(1, [0x11; 32]), &mut Counting(0))
        .unwrap();
    let reply = step.reply.unwrap();
    let m2 = KeyFrame::parse(&reply).unwrap();
    assert!(m2.has(info::PAIRWISE | info::MIC) && !m2.has(info::ACK) && !m2.has(info::SECURE));
    assert_eq!(m2.replay, 1);
    assert_eq!(m2.data, &[48, 2, 1, 0]);
    let ptk = derive_ptk(
        Akm::Psk,
        Cipher::Ccmp128,
        &PMK,
        &AA,
        &SPA,
        &[0x11; 32],
        &m2.nonce,
    )
    .unwrap();
    assert_eq!(mic(Akm::Psk, ptk.kck(), &m2.mic_input()), m2.mic);
    assert!(step.installs.is_empty() && !step.authorized);
}

#[test]
fn a_retransmitted_message_1_keeps_its_snonce_and_a_new_anonce_takes_a_new_one() {
    let mut supplicant = Supplicant::new(config(), &PMK);
    let mut rng = Counting(0);
    let first = supplicant
        .on_frame(&message_1(1, [0x11; 32]), &mut rng)
        .unwrap()
        .reply
        .unwrap();
    let again = supplicant
        .on_frame(&message_1(2, [0x11; 32]), &mut rng)
        .unwrap()
        .reply
        .unwrap();
    assert_eq!(
        KeyFrame::parse(&first).unwrap().nonce,
        KeyFrame::parse(&again).unwrap().nonce
    );
    let fresh = supplicant
        .on_frame(&message_1(3, [0x22; 32]), &mut rng)
        .unwrap()
        .reply
        .unwrap();
    assert_ne!(
        KeyFrame::parse(&first).unwrap().nonce,
        KeyFrame::parse(&fresh).unwrap().nonce
    );
    assert_eq!(supplicant.message_1_answers(), 3);
}

#[test]
fn a_message_1_that_cannot_be_answered_is_not_counted() {
    let mut oversized = config();
    oversized.own_ies = alloc::vec![0xdd; MAX_KEY_DATA + 1];
    let mut supplicant = Supplicant::new(oversized, &PMK);
    assert!(supplicant
        .on_frame(&message_1(1, [0x11; 32]), &mut Counting(0))
        .is_err());
    assert_eq!(supplicant.message_1_answers(), 0);
}

#[test]
fn frames_the_supplicant_does_not_expect_are_refused() {
    let mut supplicant = Supplicant::new(config(), &PMK);
    let mut rng = Counting(0);
    let build = |bits: u16| {
        KeyFrameSpec {
            info: bits,
            key_len: 16,
            replay: 1,
            nonce: [1; 32],
            rsc: [0; 8],
            data: &[],
        }
        .build()
        .unwrap()
    };
    assert_eq!(
        supplicant
            .on_frame(&build(2 | info::PAIRWISE), &mut rng)
            .err(),
        Some(HandshakeError::Unexpected),
        "no ack"
    );
    assert_eq!(
        supplicant
            .on_frame(
                &build(2 | info::PAIRWISE | info::ACK | info::REQUEST),
                &mut rng
            )
            .err(),
        Some(HandshakeError::Unexpected)
    );
    assert!(matches!(
        supplicant.on_frame(&build(3 | info::PAIRWISE | info::ACK), &mut rng),
        Err(HandshakeError::Malformed(_))
    ));
    assert_eq!(
        supplicant
            .on_frame(
                &build(
                    2 | info::PAIRWISE
                        | info::ACK
                        | info::MIC
                        | info::INSTALL
                        | info::SECURE
                        | info::ENCRYPTED
                ),
                &mut rng
            )
            .err(),
        Some(HandshakeError::Unexpected),
        "message 3 before message 1"
    );
    assert_eq!(
        supplicant
            .on_frame(
                &build(2 | info::ACK | info::MIC | info::SECURE | info::ENCRYPTED),
                &mut rng
            )
            .err(),
        Some(HandshakeError::Unexpected),
        "a group message before the 4-way"
    );
    assert_eq!(
        supplicant
            .on_frame(
                &build(2 | info::PAIRWISE | info::ACK | info::INSTALL),
                &mut rng
            )
            .err(),
        Some(HandshakeError::Unexpected),
        "message 1 asking to install"
    );
    assert!(matches!(
        supplicant.on_frame(&[1, 2, 3], &mut rng),
        Err(HandshakeError::Malformed(_))
    ));
}

#[test]
fn a_message_3_with_a_bad_mic_or_another_nonce_is_refused() {
    let mut supplicant = Supplicant::new(config(), &PMK);
    let mut rng = Counting(0);
    supplicant
        .on_frame(&message_1(1, [0x11; 32]), &mut rng)
        .unwrap();
    let m3 = |nonce: [u8; 32]| {
        KeyFrameSpec {
            info: 2
                | info::PAIRWISE
                | info::ACK
                | info::MIC
                | info::INSTALL
                | info::SECURE
                | info::ENCRYPTED,
            key_len: 16,
            replay: 2,
            nonce,
            rsc: [0; 8],
            data: &[0; 24],
        }
        .build()
        .unwrap()
    };
    assert_eq!(
        supplicant.on_frame(&m3([0x99; 32]), &mut rng).err(),
        Some(HandshakeError::Nonce)
    );
    assert_eq!(
        supplicant.on_frame(&m3([0x11; 32]), &mut rng).err(),
        Some(HandshakeError::Mic)
    );
    assert!(!supplicant.completed());
}
