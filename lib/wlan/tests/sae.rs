//! SAE end to end: the station's initiator against the test AP's responder,
//! over both password-element methods, with tokens, refusals and losses.

use tairix_crypto::sae::{Pt, SAE_GROUP};
use tairix_test_wlanap::sae::{Responder, ResponderError};
use tairix_test_wlanap::Stream;
use tairix_wlan::ie::{self, ext};
use tairix_wlan::sae::{
    Credential, Initiator, SaeFailure, Step, AUTH_ALGORITHM_SAE, MAX_SYNC, SEQ_COMMIT,
};
use tairix_wlan::status::ANTI_CLOGGING_TOKEN_REQUIRED;
use tairix_wlan::MacAddress;

const AP: MacAddress = MacAddress::new([0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0x01]);
const STA: MacAddress = MacAddress::new([0x06, 0x11, 0x22, 0x33, 0x44, 0x55]);

/// Run the exchange to quiescence: every body each side sends is delivered,
/// so the AP has seen the station's confirm by the time the station's PMK is
/// returned.
fn exchange(
    mut sta: Initiator,
    first: Vec<u8>,
    ap: &mut Responder,
) -> Result<[u8; 32], SaeFailure> {
    let mut to_ap = vec![first];
    let mut pmk = None;
    while let Some(body) = to_ap.pop() {
        let answers = ap.on_frame(&body).map_err(|err| match err {
            ResponderError::Confirm => SaeFailure::Confirm,
            ResponderError::Malformed => SaeFailure::Malformed,
        })?;
        for answer in answers {
            match sta.on_frame(&answer)? {
                Step::Send(next) => to_ap.push(next),
                Step::Accepted(accepted) => pmk = Some(*accepted.pmk),
                Step::Wait => {}
            }
        }
    }
    pmk.ok_or(SaeFailure::Malformed)
}

#[test]
fn hunting_and_pecking_agrees_on_one_pmk() {
    let mut rng = Stream::new(11);
    let mut ap = Responder::new(&AP, &STA, b"home", b"mekmitasdigoat", false, &mut rng);
    let (sta, first) = Initiator::start(
        &STA,
        &AP,
        Credential::HuntAndPeck {
            password: b"mekmitasdigoat",
        },
        &mut rng,
    )
    .unwrap();
    let pmk = exchange(sta, first, &mut ap).unwrap();
    // The station accepts on the AP's confirm; the AP accepts on the
    // station's, which the exchange delivered first.
    assert_eq!(ap.pmk(), Some(pmk));
}

#[test]
fn hash_to_element_agrees_on_one_pmk() {
    let mut rng = Stream::new(12);
    let mut ap = Responder::new(&AP, &STA, b"home", b"correct horse battery", true, &mut rng);
    let pt = Pt::derive(b"home", b"correct horse battery", None).unwrap();
    let (sta, first) =
        Initiator::start(&STA, &AP, Credential::HashToElement { pt: &pt }, &mut rng).unwrap();
    let pmk = exchange(sta, first, &mut ap).unwrap();
    assert_eq!(ap.pmk(), Some(pmk));
}

#[test]
fn a_wrong_password_fails_the_confirm() {
    let mut rng = Stream::new(13);
    let mut ap = Responder::new(&AP, &STA, b"home", b"right password", false, &mut rng);
    let (sta, first) = Initiator::start(
        &STA,
        &AP,
        Credential::HuntAndPeck {
            password: b"wrong password",
        },
        &mut rng,
    )
    .unwrap();
    assert_eq!(exchange(sta, first, &mut ap), Err(SaeFailure::Confirm));
    assert!(!ap.accepted());
}

#[test]
fn an_anti_clogging_token_is_echoed_in_both_methods() {
    for h2e in [false, true] {
        let mut rng = Stream::new(14);
        let mut ap = Responder::new(&AP, &STA, b"home", b"tokens please", h2e, &mut rng)
            .demanding_token(b"cookie-0123".to_vec());
        let pt = Pt::derive(b"home", b"tokens please", None).unwrap();
        let credential = if h2e {
            Credential::HashToElement { pt: &pt }
        } else {
            Credential::HuntAndPeck {
                password: b"tokens please",
            }
        };
        let (sta, first) = Initiator::start(&STA, &AP, credential, &mut rng).unwrap();
        let pmk = exchange(sta, first, &mut ap).unwrap();
        assert_eq!(ap.pmk(), Some(pmk), "h2e {h2e}");
    }
}

#[test]
fn a_token_demand_naming_two_tokens_is_refused() {
    let mut rng = Stream::new(17);
    let pt = Pt::derive(b"home", b"tokens please", None).unwrap();
    let (mut sta, _) =
        Initiator::start(&STA, &AP, Credential::HashToElement { pt: &pt }, &mut rng).unwrap();
    let mut demand = Vec::new();
    for field in [
        AUTH_ALGORITHM_SAE,
        SEQ_COMMIT,
        ANTI_CLOGGING_TOKEN_REQUIRED,
        SAE_GROUP,
    ] {
        demand.extend_from_slice(&field.to_le_bytes());
    }
    ie::push_ext(&mut demand, ext::ANTI_CLOGGING_TOKEN, b"cookie-one").unwrap();
    ie::push_ext(&mut demand, ext::ANTI_CLOGGING_TOKEN, b"cookie-two").unwrap();
    assert!(matches!(sta.on_frame(&demand), Err(SaeFailure::Malformed)));
}

#[test]
fn a_refused_group_ends_the_attempt() {
    let mut rng = Stream::new(15);
    let mut ap =
        Responder::new(&AP, &STA, b"home", b"group nineteen", false, &mut rng).refusing_group();
    let (sta, first) = Initiator::start(
        &STA,
        &AP,
        Credential::HuntAndPeck {
            password: b"group nineteen",
        },
        &mut rng,
    )
    .unwrap();
    assert_eq!(
        exchange(sta, first, &mut ap),
        Err(SaeFailure::UnsupportedGroup)
    );
}

#[test]
fn a_reflected_commit_is_discarded() {
    let mut rng = Stream::new(16);
    let (mut sta, first) = Initiator::start(
        &STA,
        &AP,
        Credential::HuntAndPeck {
            password: b"mirror",
        },
        &mut rng,
    )
    .unwrap();
    assert!(matches!(sta.on_frame(&first), Ok(Step::Wait)));
}

#[test]
fn retransmissions_are_bounded_and_advance_the_send_confirm() {
    let mut rng = Stream::new(17);
    let mut ap = Responder::new(&AP, &STA, b"home", b"lossy link", false, &mut rng);
    let (mut sta, first) = Initiator::start(
        &STA,
        &AP,
        Credential::HuntAndPeck {
            password: b"lossy link",
        },
        &mut rng,
    )
    .unwrap();
    let answers = ap.on_frame(&first).unwrap();
    let Step::Send(confirm) = sta.on_frame(&answers[0]).unwrap() else {
        panic!("a commit is answered with a confirm");
    };
    let resent = sta.retransmit().unwrap();
    assert_ne!(resent, confirm, "the send-confirm counter moved");
    assert!(ap.on_frame(&resent).unwrap().is_empty());
    assert!(ap.accepted());
    for _ in 1..MAX_SYNC {
        sta.retransmit().unwrap();
    }
    assert_eq!(sta.retransmit(), Err(SaeFailure::Retries));
}

#[test]
fn a_mismatched_method_is_refused() {
    let mut rng = Stream::new(18);
    let mut ap = Responder::new(&AP, &STA, b"home", b"methods", true, &mut rng);
    let pt = Pt::derive(b"home", b"methods", None).unwrap();
    let (mut sta, _) = Initiator::start(
        &STA,
        &AP,
        Credential::HuntAndPeck {
            password: b"methods",
        },
        &mut rng,
    )
    .unwrap();
    let (_, h2e_first) =
        Initiator::start(&STA, &AP, Credential::HashToElement { pt: &pt }, &mut rng).unwrap();
    let answers = ap.on_frame(&h2e_first).unwrap();
    assert_eq!(sta.on_frame(&answers[0]).err(), Some(SaeFailure::Malformed));
}
