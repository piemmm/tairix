//! Unit tests for the NTLMv2 constructions.
//!
//! The NTLMv2 answers are MS-NLMP §4.2.4's worked example (user `User`,
//! domain `Domain`, password `Password`, server challenge
//! `0123456789abcdef`, client challenge `aa…aa`, time zero). The HMAC-MD5
//! answers are RFC 2202's, and the signing key is §4.2.4's for the exported
//! session key `55…55`, cross-checked with `CPython`'s `hashlib`.

use md4::{Digest as _, Md4};

use super::{
    ntlm_checksum, ntlm_checksum_verify, ntlm_hmac, ntlm_hmac_verify, ntlm_signing_key,
    ntlmv2_verify, AvPairs, NtHash, NtlmDirection, AV_TARGET_NAME,
};
use crate::test_hex::hex;

/// `text` as UTF-16LE, the encoding NTLM hashes every string in.
fn utf16le<const N: usize>(text: &str) -> [u8; N] {
    let mut out = [0u8; N];
    let mut units = text.encode_utf16();
    for pair in out.as_chunks_mut::<2>().0 {
        *pair = units.next().expect("long enough").to_le_bytes();
    }
    assert!(units.next().is_none(), "exactly long enough");
    out
}

const SERVER_CHALLENGE: [u8; 8] = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];

const CLIENT_CHALLENGE: [u8; 8] = [0xaa; 8];

fn response_key() -> [u8; 16] {
    NtHash::of_password("Password").response_key(&utf16le::<20>("USERDomain"))
}

/// The NTLMv2 `temp` blob of the worked example: the versions, time zero,
/// the client challenge and the server's target info (`Domain`, `Server`).
fn temp() -> [u8; 68] {
    hex("0101000000000000\
         0000000000000000\
         aaaaaaaaaaaaaaaa\
         00000000\
         02000c0044006f006d00610069006e00\
         01000c00530065007200760065007200\
         00000000\
         00000000")
}

#[test]
fn ntowfv2_matches_the_worked_example() {
    assert_eq!(response_key(), hex("0c868a403bfd7a93a3001ef22ef02e3f"));
}

#[test]
fn the_ntlmv2_proof_and_session_base_key_match_the_worked_example() {
    let key = response_key();
    let proof = ntlm_hmac(&key, &[&SERVER_CHALLENGE, &temp()]);
    assert_eq!(proof, hex("68cd0ab851e51c96aabc927bebef6a1c"));
    assert_eq!(
        ntlm_hmac(&key, &[&proof]),
        hex("8de40ccadbc14a82f15cb0ad0de95ca3")
    );
}

#[test]
fn the_lmv2_response_matches_the_worked_example() {
    assert_eq!(
        ntlm_hmac(&response_key(), &[&SERVER_CHALLENGE, &CLIENT_CHALLENGE]),
        hex("86c35097ac9cec102554764a57cccc19")
    );
}

#[test]
fn hmac_md5_matches_rfc_2202() {
    assert_eq!(
        ntlm_hmac(&[0x0b; 16], &[b"Hi There"]),
        hex("9294727a3638bb1c13f48ef8158bfc9d")
    );
    assert_eq!(
        ntlm_hmac(&[0xaa; 16], &[&[0xdd; 50]]),
        hex("56be34521d144c88dbb8c733f0e8b3f6")
    );
}

#[test]
fn hmac_md5_parts_are_their_concatenation() {
    assert_eq!(
        ntlm_hmac(&[0xaa; 16], &[&[0xdd; 20], &[0xdd; 30]]),
        ntlm_hmac(&[0xaa; 16], &[&[0xdd; 50]])
    );
}

#[test]
fn hmac_md5_verification_refuses_any_other_value() {
    let tag = ntlm_hmac(&[0x0b; 16], &[b"Hi There"]);
    assert!(ntlm_hmac_verify(&[0x0b; 16], &[b"Hi There"], &tag));
    let mut forged = tag;
    forged[15] ^= 1;
    assert!(!ntlm_hmac_verify(&[0x0b; 16], &[b"Hi There"], &forged));
    assert!(!ntlm_hmac_verify(&[0x0b; 16], &[b"Hi there"], &tag));
}

#[test]
fn the_signing_key_matches_the_worked_example_and_depends_on_direction() {
    let exported = [0x55; 16];
    let client = ntlm_signing_key(&exported, NtlmDirection::ClientToServer);
    assert_eq!(client, hex("4788dc861b4782f35d43fd98fe1a2d39"));
    assert_ne!(
        ntlm_signing_key(&exported, NtlmDirection::ServerToClient),
        client
    );
}

#[test]
fn the_checksum_is_the_hmac_of_the_sequence_and_message_truncated() {
    let key = ntlm_signing_key(&[0x55; 16], NtlmDirection::ClientToServer);
    let message = b"Plaintext";
    let full = ntlm_hmac(&key, &[&7u32.to_le_bytes(), message]);
    let checksum = ntlm_checksum(&key, 7, message);
    assert_eq!(checksum, full[..8]);
    assert!(ntlm_checksum_verify(&key, 7, message, &checksum));
    assert!(!ntlm_checksum_verify(&key, 8, message, &checksum));
    assert!(!ntlm_checksum_verify(&key, 7, b"Plaintexu", &checksum));
}

#[test]
fn keying_an_hmac_has_no_panic_path() {
    assert!(
        !include_str!("ntlm.rs").contains(concat!(".expect", "(")),
        "an HMAC is keyed through the padded block `KeyInit::new` takes, which cannot fail"
    );
}

#[test]
fn the_nt_hash_is_md4_of_the_password_as_utf16le() {
    assert_eq!(
        NtHash::of_password("Password").as_bytes(),
        &hex::<16>("a4f49c406510bdcab6824ee7c30fd852")
    );
    // Across the encoding buffer's edge, and past the Basic Multilingual Plane.
    for text in [
        "",
        "a",
        "abababababababababababababababab",
        "ababababababababababababababababab",
        "pässwörd\u{1F600}x",
    ] {
        let mut units = [0u8; 128];
        let mut len = 0;
        for unit in text.encode_utf16() {
            units[len..len + 2].copy_from_slice(&unit.to_le_bytes());
            len += 2;
        }
        let expected: [u8; 16] = Md4::digest(&units[..len]).into();
        assert_eq!(NtHash::of_password(text).as_bytes(), &expected, "{text:?}");
    }
}

#[test]
fn the_nt_hash_is_never_shown() {
    use core::fmt::Write as _;
    let hash = NtHash::of_password("Password");
    let mut shown = Shown::default();
    write!(shown, "{hash:?}").expect("fits");
    assert_eq!(shown.as_str(), "NtHash(..)", "shows nothing of itself");
}

/// A small fixed buffer a value is formatted into.
struct Shown {
    bytes: [u8; 64],
    len: usize,
}

impl Default for Shown {
    fn default() -> Self {
        Self {
            bytes: [0; 64],
            len: 0,
        }
    }
}

impl Shown {
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).expect("text")
    }
}

impl core::fmt::Write for Shown {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = self.len + text.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(core::fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

#[test]
fn an_ntlmv2_response_verifies_to_its_session_base_key_and_nothing_else() {
    let key = response_key();
    let blob = temp();
    let proof: [u8; 16] = hex("68cd0ab851e51c96aabc927bebef6a1c");
    let verified = ntlmv2_verify(&key, &SERVER_CHALLENGE, &proof, &blob).expect("verifies");
    assert_eq!(
        verified.session_base_key,
        hex::<16>("8de40ccadbc14a82f15cb0ad0de95ca3")
    );
    assert_eq!(verified.target_name, None, "the example names no target");
    let mut shown = Shown::default();
    core::fmt::Write::write_fmt(&mut shown, format_args!("{verified:?}")).expect("fits");
    assert_eq!(
        shown.as_str(),
        "Ntlmv2Verified { target_name: None, .. }",
        "no key shown"
    );

    let mut forged = proof;
    forged[0] ^= 1;
    assert!(ntlmv2_verify(&key, &SERVER_CHALLENGE, &forged, &blob).is_none());
    let mut replayed = SERVER_CHALLENGE;
    replayed[7] ^= 1;
    assert!(
        ntlmv2_verify(&key, &replayed, &proof, &blob).is_none(),
        "another challenge"
    );
    let mut tampered = blob;
    tampered[20] ^= 1;
    assert!(ntlmv2_verify(&key, &SERVER_CHALLENGE, &proof, &tampered).is_none());
    assert!(
        ntlmv2_verify(&key, &SERVER_CHALLENGE, &proof, &blob[..27]).is_none(),
        "short"
    );
}

/// A client challenge of the worked example's head with `pairs` after it,
/// in `buf`.
fn blob_with<'b>(buf: &'b mut [u8; 128], pairs: &[u8]) -> &'b [u8] {
    buf[..28].copy_from_slice(&temp()[..28]);
    buf[28..28 + pairs.len()].copy_from_slice(pairs);
    &buf[..28 + pairs.len()]
}

#[test]
fn the_target_a_client_signed_is_read_and_a_malformed_list_refused() {
    let key = response_key();
    let target: [u8; 18] = utf16le("cifs/hall");
    let mut pairs = [0u8; 64];
    pairs[..2].copy_from_slice(&AV_TARGET_NAME.to_le_bytes());
    pairs[2..4].copy_from_slice(&18u16.to_le_bytes());
    pairs[4..22].copy_from_slice(&target);
    // The terminator, then the four zero bytes a client pads with.
    let listed = &pairs[..30];
    let mut buf = [0u8; 128];
    let blob = blob_with(&mut buf, listed);
    let proof = ntlm_hmac(&key, &[&SERVER_CHALLENGE, blob]);
    let verified = ntlmv2_verify(&key, &SERVER_CHALLENGE, &proof, blob).expect("verifies");
    assert_eq!(verified.target_name, Some(&target[..]));

    // Two targets, a pair running past the list, and no terminator are each
    // refused though the proof over them is good.
    let mut twice = [0u8; 64];
    twice[..22].copy_from_slice(&pairs[..22]);
    twice[22..52].copy_from_slice(listed);
    let bad: [&[u8]; 3] = [&twice[..52], &pairs[..10], &pairs[..22]];
    for list in bad {
        let mut buf = [0u8; 128];
        let blob = blob_with(&mut buf, list);
        let proof = ntlm_hmac(&key, &[&SERVER_CHALLENGE, blob]);
        assert!(ntlmv2_verify(&key, &SERVER_CHALLENGE, &proof, blob).is_none());
    }
    let mut empty = AvPairs::of(&[]);
    assert_eq!(empty.next(), Some(Err(())));
    assert_eq!(empty.next(), None, "refused once, then ended");
}
