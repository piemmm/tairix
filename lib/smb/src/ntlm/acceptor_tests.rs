//! Unit tests for the NTLMv2 acceptor, answered by the initiator in this
//! crate, with the kernel's part — the proof and the session base key it
//! establishes — computed here from the account's credential.

use alloc::vec::Vec;

use tairix_abi::time::Time64;
use tairix_crypto::ct_eq;
use tairix_crypto::ntlm::{ntlm_hmac, NtlmKey};

use super::{mech_list_mics, Acceptor, Authenticate, Negotiate, ServerNames, CHALLENGE_FLAGS};
use crate::ntlm::{Challenge, NtlmCredential, NtlmInitiator, NtlmInputs};
use crate::spnego;
use crate::wire::{from_utf16le, Reader};
use crate::SmbError;

const SERVER_CHALLENGE: [u8; 8] = [0x5e, 0xed, 1, 2, 3, 4, 5, 6];
const FILETIME: u64 = 134_051_616_000_000_000;
const NAMES: ServerNames<'static> = ServerNames {
    netbios: "NAS",
    workgroup: "WORKGROUP",
    dns: "nas.local",
};

/// Where an `AUTHENTICATE_MESSAGE`'s fields lie.
const NT_FIELD: usize = 20;
const USER_FIELD: usize = 36;
const FLAGS: core::ops::Range<usize> = 60..64;
const VERSION_AT: usize = 64;

fn credential() -> NtlmCredential {
    NtlmCredential::new("alice", "WORKGROUP", "correct horse battery staple").expect("fits")
}

/// One exchange up to the client's `AUTHENTICATE_MESSAGE`.
fn exchange() -> (Acceptor, NtlmInitiator, Vec<u8>) {
    let inputs = NtlmInputs {
        client_challenge: [0xaa; 8],
        now: Time64::from_secs(1_790_000_000),
    };
    let mut initiator = NtlmInitiator::new(credential(), "cifs/nas.local", inputs).expect("ok");
    let negotiate = initiator.negotiate().expect("encodes");
    let acceptor = Negotiate::read(&negotiate)
        .and_then(|read| read.challenge(SERVER_CHALLENGE, &NAMES, FILETIME))
        .expect("answers");
    let authenticate = initiator
        .authenticate(acceptor.challenge_message())
        .expect("authenticates");
    (acceptor, initiator, authenticate)
}

/// The kernel's verification: the proof under the account's response key,
/// and the session base key it establishes.
fn kernel_verify(authenticate: &Authenticate<'_>) -> Option<NtlmKey> {
    let credential = credential();
    let key = credential.response_key();
    let proof = ntlm_hmac(key, &[&SERVER_CHALLENGE, authenticate.blob]);
    ct_eq(&proof, &authenticate.proof).then(|| ntlm_hmac(key, &[&authenticate.proof]))
}

fn field_offset(message: &[u8], field: usize) -> usize {
    let mut r = Reader::new(&message[field + 4..field + 8]);
    usize::try_from(r.u32().expect("offset")).expect("fits")
}

#[test]
fn a_challenge_agrees_to_ntlmv2_and_names_the_server() {
    let (acceptor, _, _) = exchange();
    let challenge = Challenge::decode(acceptor.challenge_message()).expect("decodes");
    assert_eq!(challenge.flags, CHALLENGE_FLAGS);
    assert_eq!(challenge.server_challenge, SERVER_CHALLENGE);
    assert_eq!(acceptor.server_challenge(), SERVER_CHALLENGE);
    assert_eq!(challenge.timestamp, Some(FILETIME.to_le_bytes()));
    let names: Vec<_> = challenge
        .pairs
        .iter()
        .filter(|(id, _)| (1..=4).contains(id))
        .map(|(id, value)| (*id, from_utf16le(value).expect("UTF-16")))
        .collect();
    assert_eq!(
        names,
        [
            (2, "WORKGROUP".into()),
            (1, "NAS".into()),
            (4, "nas.local".into()),
            (3, "nas.local".into()),
        ]
    );
}

#[test]
fn a_verified_response_concludes_with_the_initiators_session_key() {
    let (acceptor, mut initiator, bytes) = exchange();
    let authenticate = Authenticate::read(&bytes).expect("reads");
    assert_eq!(from_utf16le(authenticate.user), Ok("alice".into()));
    assert_eq!(from_utf16le(authenticate.domain), Ok("WORKGROUP".into()));
    assert_eq!(
        authenticate.target.map(from_utf16le),
        Some(Ok("cifs/nas.local".into()))
    );
    let base = kernel_verify(&authenticate).expect("the proof verifies");
    let session_key = acceptor
        .conclude(&authenticate, &base)
        .expect("the MIC verifies");
    assert_eq!(Some(&session_key), initiator.session_key());

    // The mechListMIC each way, over the list the client offered.
    let mech_types = spnego::mech_list(crate::ntlm::OID).expect("encodes");
    let client_mic = initiator.sign(&mech_types).expect("signs");
    let server_mic = mech_list_mics(&session_key, &mech_types, &client_mic).expect("verifies");
    initiator
        .verify(&mech_types, &server_mic)
        .expect("the client accepts it");
    let mut forged = client_mic;
    forged[6] ^= 1;
    assert_eq!(
        mech_list_mics(&session_key, &mech_types, &forged),
        Err(SmbError::Integrity)
    );
}

#[test]
fn a_message_altered_outside_the_proof_fails_its_mic() {
    let (acceptor, _, mut bytes) = exchange();
    bytes[VERSION_AT] ^= 0x01;
    let authenticate = Authenticate::read(&bytes).expect("reads");
    let base = kernel_verify(&authenticate).expect("the proof still verifies");
    assert_eq!(
        acceptor.conclude(&authenticate, &base),
        Err(SmbError::Integrity)
    );
}

#[test]
fn a_sign_in_weaker_than_ntlmv2_with_a_mic_is_refused() {
    let (_, _, bytes) = exchange();
    let nt_at = field_offset(&bytes, NT_FIELD);
    let lm_at = field_offset(&bytes, 12);
    let find = |pattern: &[u8]| {
        bytes[nt_at..]
            .windows(pattern.len())
            .position(|window| window == pattern)
            .map(|at| nt_at + at + pattern.len())
            .expect("the pair")
    };
    let flags_value = find(&[6, 0, 4, 0]);
    let bindings_value = find(&[10, 0, 16, 0]);
    let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
    let mut patch = |what, edit: &dyn Fn(&mut Vec<u8>)| {
        let mut altered = bytes.clone();
        edit(&mut altered);
        cases.push((what, altered));
    };
    patch("key exchange", &|m| m[FLAGS.start + 3] |= 0x40);
    patch("anonymous", &|m| m[FLAGS.start + 1] |= 0x08);
    patch("no extended session security", &|m| {
        m[FLAGS.start + 2] &= !0x08;
    });
    patch("an LM response", &|m| m[lm_at] = 1);
    patch("no MIC", &|m| m[flags_value] &= !0x02);
    patch("bound to a channel", &|m| m[bindings_value] = 1);
    patch("no account", &|m| m[USER_FIELD..USER_FIELD + 4].fill(0));
    patch("NTLMv1", &|m| {
        m[NT_FIELD..NT_FIELD + 4].copy_from_slice(&[24, 0, 24, 0]);
    });
    patch("not an AUTHENTICATE", &|m| m[8] = 2);
    for (what, message) in &cases {
        assert_eq!(
            Authenticate::read(message).map(|_| ()),
            Err(SmbError::Malformed),
            "{what}"
        );
    }
}

#[test]
fn a_negotiate_asking_for_less_than_ntlmv2_is_refused() {
    let mut initiator = NtlmInitiator::new(
        credential(),
        "cifs/nas.local",
        NtlmInputs {
            client_challenge: [0; 8],
            now: Time64::from_secs(0),
        },
    )
    .expect("ok");
    let negotiate = initiator.negotiate().expect("encodes");
    for clear in [0x01_u8, 0x00] {
        let mut weak = negotiate.clone();
        if clear == 0x01 {
            weak[12] &= !0x01;
        } else {
            weak[14] &= !0x08;
        }
        assert_eq!(Negotiate::read(&weak).map(|_| ()), Err(SmbError::Malformed));
    }
    let mut long = negotiate.clone();
    long.resize(2048, 0);
    assert_eq!(Negotiate::read(&long).map(|_| ()), Err(SmbError::TooLarge));
    assert_eq!(
        Negotiate::read(&negotiate[..10]).map(|_| ()),
        Err(SmbError::Malformed)
    );
}
