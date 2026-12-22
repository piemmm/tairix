//! Known answers for the 802.11 constructions.
//!
//! The PRF answers are 802.11i Annex H.2's, the passphrase PSKs Annex J.4.2's,
//! the key wraps RFC 3394 §4.1's, HKDF RFC 5869 Appendix A.1's. The KDF is
//! pinned by SAE's Annex J.10 answers (`sae_tests.rs`), which run it over one
//! and two blocks; here it is also checked against an independently composed
//! HMAC.

use super::{
    aes128_key_unwrap, aes128_key_wrap, eapol_mic_hmac_sha1, hkdf_sha256_expand,
    hkdf_sha256_extract, kdf_sha256, kdf_sha256_into, kdf_sha384, prf_sha1, psk_from_passphrase,
    KEY_WRAP_OVERHEAD, PMK_LEN,
};
use crate::mac::{hmac_sha256_parts, hmac_sha384_parts};
use crate::test_hex::hex;

extern crate alloc;

#[test]
fn prf_sha1_matches_the_802_11i_answers() {
    let mut out = [0u8; 64];
    prf_sha1(&[0x0b; 20], b"prefix", b"Hi There", &mut out).unwrap();
    assert_eq!(
        out,
        hex::<64>(
            "bcd4c650b30b9684951829e0d75f9d54b862175ed9f00606e17d8da35402ffee\
             75df78c3d31e0f889f012120c0862beb67753e7439ae242edb8373698356cf5a"
        )
    );

    prf_sha1(
        b"Jefe",
        b"prefix",
        b"what do ya want for nothing?",
        &mut out,
    )
    .unwrap();
    assert_eq!(
        out,
        hex::<64>(
            "51f4de5b33f249adf81aeb713a3c20f4fe631446fabdfa58244759ae58ef9009\
             a99abf4eac2ca5fa87e692c440eb40023e7babb206d61de7b92f41529092b8fc"
        )
    );

    prf_sha1(&[0xaa; 20], b"prefix", &[0xdd; 50], &mut out).unwrap();
    assert_eq!(
        out,
        hex::<64>(
            "e1ac546ec4cb636f9976487be5c86be17a0252ca5d8d8df12cfb0473525249ce\
             9dd8d177ead710bc9b590547239107aef7b4abd43d87f0a68f1cbd9e2b6f7607"
        )
    );
}

#[test]
fn prf_sha1_truncates_and_refuses_nothing_or_too_much() {
    let mut whole = [0u8; 40];
    let mut part = [0u8; 23];
    prf_sha1(b"key", b"label", b"data", &mut whole).unwrap();
    prf_sha1(b"key", b"label", b"data", &mut part).unwrap();
    assert_eq!(whole[..23], part);
    assert!(prf_sha1(b"key", b"label", b"data", &mut []).is_err());
    let mut huge = alloc::vec![0u8; 257 * 20];
    assert!(prf_sha1(b"key", b"label", b"data", &mut huge).is_err());
}

#[test]
fn kdf_sha256_is_the_802_11_counter_construction() {
    let key = [0x42u8; 32];
    let mut out = [0u8; 48];
    kdf_sha256(&key, b"Pairwise key expansion", b"context", &mut out).unwrap();
    let bits = 384u16.to_le_bytes();
    let first = hmac_sha256_parts(
        &key,
        &[
            &1u16.to_le_bytes(),
            b"Pairwise key expansion",
            b"context",
            &bits,
        ],
    );
    let second = hmac_sha256_parts(
        &key,
        &[
            &2u16.to_le_bytes(),
            b"Pairwise key expansion",
            b"context",
            &bits,
        ],
    );
    assert_eq!(out[..32], first);
    assert_eq!(out[32..], second[..16]);
}

#[test]
fn kdf_sha384_is_the_802_11_counter_construction() {
    let key = [0x24u8; 48];
    let mut out = [0u8; 48];
    kdf_sha384(&key, b"label", b"ctx", &mut out).unwrap();
    let first = hmac_sha384_parts(
        &key,
        &[&1u16.to_le_bytes(), b"label", b"ctx", &384u16.to_le_bytes()],
    );
    assert_eq!(out, first);
}

#[test]
fn kdf_refuses_an_empty_or_unencodable_length() {
    assert!(kdf_sha256(b"k", b"l", b"c", &mut []).is_err());
    let mut wide = alloc::vec![0u8; 8192];
    assert!(kdf_sha256(b"k", b"l", b"c", &mut wide).is_err());
}

#[test]
fn passphrase_psk_matches_annex_j() {
    let cases: [(&[u8], &[u8], &str); 3] = [
        (
            b"password",
            b"IEEE",
            "f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e",
        ),
        (
            b"ThisIsAPassword",
            b"ThisIsASSID",
            "0dc0d6eb90555ed6419756b9a15ec3e3209b63df707dd508d14581f8982721af",
        ),
        (
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            b"ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ",
            "becb93866bb8c3832cb777c2f559807c8c59afcb6eae734885001300a981cc62",
        ),
    ];
    for (passphrase, ssid, expected) in cases {
        let mut pmk = [0u8; PMK_LEN];
        psk_from_passphrase(passphrase, ssid, &mut pmk);
        assert_eq!(pmk, hex::<32>(expected));
    }
}

#[test]
fn hkdf_matches_rfc_5869_case_1() {
    let salt = hex::<13>("000102030405060708090a0b0c");
    let mut prk = [0u8; 32];
    hkdf_sha256_extract(&salt, &[&[0x0b; 10], &[0x0b; 12]], &mut prk);
    assert_eq!(
        prk,
        hex::<32>("077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5")
    );
    let mut okm = [0u8; 42];
    hkdf_sha256_expand(&prk, &hex::<10>("f0f1f2f3f4f5f6f7f8f9"), &mut okm).unwrap();
    assert_eq!(
        okm,
        hex::<42>(
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
        )
    );
    assert!(hkdf_sha256_expand(&prk, b"", &mut []).is_err());
    let mut too_long = alloc::vec![0u8; 255 * 32 + 1];
    assert!(hkdf_sha256_expand(&prk, b"", &mut too_long).is_err());
}

#[test]
fn key_wrap_matches_rfc_3394_and_round_trips() {
    let kek = hex::<16>("000102030405060708090a0b0c0d0e0f");
    let plain = hex::<16>("00112233445566778899aabbccddeeff");
    let mut wrapped = [0u8; 16 + KEY_WRAP_OVERHEAD];
    aes128_key_wrap(&kek, &plain, &mut wrapped).unwrap();
    assert_eq!(
        wrapped,
        hex::<24>("1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5")
    );
    let mut unwrapped = [0u8; 16];
    aes128_key_unwrap(&kek, &wrapped, &mut unwrapped).unwrap();
    assert_eq!(unwrapped, plain);
}

#[test]
fn key_unwrap_refuses_a_forgery_and_leaves_nothing() {
    let kek = hex::<16>("000102030405060708090a0b0c0d0e0f");
    let mut wrapped = hex::<24>("1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5");
    wrapped[9] ^= 1;
    let mut out = [0x55u8; 16];
    assert!(aes128_key_unwrap(&kek, &wrapped, &mut out).is_err());
    assert_eq!(out, [0u8; 16]);
}

#[test]
fn key_wrap_refuses_malformed_lengths() {
    let kek = [0u8; 16];
    let mut out = [0u8; 32];
    assert!(aes128_key_wrap(&kek, &[0u8; 8], &mut out[..16]).is_err());
    assert!(aes128_key_wrap(&kek, &[0u8; 20], &mut out[..28]).is_err());
    assert!(aes128_key_wrap(&kek, &[0u8; 16], &mut out[..23]).is_err());
    assert!(aes128_key_unwrap(&kek, &[0u8; 16], &mut out[..8]).is_err());
    assert!(aes128_key_unwrap(&kek, &[0u8; 25], &mut out[..17]).is_err());
}

#[test]
fn the_hmac_eapol_mic_is_the_truncated_hmac() {
    let kck = [0x3cu8; 16];
    let frame = b"an EAPOL-Key frame with its MIC zeroed";
    let mut padded = [0u8; 20];
    padded[..16].copy_from_slice(&kck);
    let full = crate::mac::hmac_sha1(&padded, frame);
    assert_eq!(eapol_mic_hmac_sha1(&kck, &[frame]), full[..16]);
    assert_eq!(
        eapol_mic_hmac_sha1(&kck, &[&frame[..7], &frame[7..30], &frame[30..]]),
        full[..16]
    );
}

#[test]
fn a_salt_longer_than_the_block_is_hashed_down_as_rfc_2104_keys_it() {
    // RFC 4231 test case 6: HMAC-SHA256 under a 131-byte key.
    let key = [0xaau8; 131];
    let mut prk = [0u8; 32];
    hkdf_sha256_extract(
        &key,
        &[b"Test Using Larger Than Block-Size Key - Hash Key First"],
        &mut prk,
    );
    assert_eq!(
        prk,
        [
            0x60, 0xe4, 0x31, 0x59, 0x1e, 0xe0, 0xb6, 0x7f, 0x0d, 0x8a, 0x26, 0xaa, 0xcb, 0xf5,
            0xb7, 0x7f, 0x8e, 0x0b, 0xc6, 0x21, 0x37, 0x28, 0xc5, 0x14, 0x05, 0x46, 0x04, 0x0f,
            0x0e, 0xe3, 0x7f, 0x54,
        ]
    );
}

#[test]
fn a_fixed_length_kdf_is_the_slice_kdf() {
    let mut by_slice = [0u8; 48];
    kdf_sha256(b"key", b"label", b"context", &mut by_slice).unwrap();
    let mut by_array = [0u8; 48];
    kdf_sha256_into(b"key", b"label", b"context", &mut by_array);
    assert_eq!(
        by_array, by_slice,
        "L is part of every block, so both use 384"
    );
}
