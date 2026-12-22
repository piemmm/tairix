use tairix_abi::wlan::{Akm, Cipher};
use tairix_crypto::ieee80211::{aes128_key_wrap, eapol_mic_hmac_sha1, prf_sha1};
use tairix_crypto::mac::aes128_cmac;

use super::{derive_ptk, descriptor_version, mic, unwrap_key_data};
use crate::MacAddress;

const AA: MacAddress = MacAddress::new([0x02, 1, 1, 1, 1, 1]);
const SPA: MacAddress = MacAddress::new([0x02, 0, 0, 0, 0, 2]);

#[test]
fn the_ptk_is_the_prf_over_the_ordered_context() {
    let pmk = [0x42u8; 32];
    let anonce = [0x10u8; 32];
    let snonce = [0x20u8; 32];
    let ptk = derive_ptk(Akm::Psk, Cipher::Ccmp128, &pmk, &AA, &SPA, &anonce, &snonce).unwrap();
    let mut context = [0u8; 76];
    context[..6].copy_from_slice(SPA.as_octets());
    context[6..12].copy_from_slice(AA.as_octets());
    context[12..44].copy_from_slice(&anonce);
    context[44..].copy_from_slice(&snonce);
    let mut expected = [0u8; 48];
    prf_sha1(&pmk, b"Pairwise key expansion", &context, &mut expected).unwrap();
    assert_eq!(ptk.kck(), &expected[..16]);
    assert_eq!(ptk.kek(), &expected[16..32]);
    assert_eq!(ptk.tk(), &expected[32..]);
    let swapped = derive_ptk(Akm::Psk, Cipher::Ccmp128, &pmk, &SPA, &AA, &snonce, &anonce).unwrap();
    assert_eq!(swapped.tk(), ptk.tk(), "both ends derive one PTK");
}

#[test]
fn a_256_bit_cipher_takes_a_longer_tk_and_sha256_akms_the_kdf() {
    let pmk = [7u8; 32];
    let ptk = derive_ptk(
        Akm::Sae,
        Cipher::Gcmp256,
        &pmk,
        &AA,
        &SPA,
        &[1; 32],
        &[2; 32],
    )
    .unwrap();
    assert_eq!(ptk.tk().len(), 32);
    let psk = derive_ptk(
        Akm::Psk,
        Cipher::Gcmp256,
        &pmk,
        &AA,
        &SPA,
        &[1; 32],
        &[2; 32],
    )
    .unwrap();
    assert_ne!(psk.kck(), ptk.kck(), "PRF-SHA1 and the SHA-256 KDF differ");
}

#[test]
fn each_akm_has_its_descriptor_version_and_mic() {
    assert_eq!(descriptor_version(Akm::Psk), 2);
    assert_eq!(descriptor_version(Akm::PskSha256), 3);
    assert_eq!(descriptor_version(Akm::Sae), 0);
    let kck = [9u8; 16];
    assert_eq!(
        mic(Akm::Psk, &kck, &[b"fr", b"ame"]),
        eapol_mic_hmac_sha1(&kck, &[b"frame"])
    );
    assert_eq!(
        mic(Akm::Sae, &kck, &[b"fr", b"ame"]),
        aes128_cmac(&kck, b"frame")
    );
    assert_eq!(
        mic(Akm::PskSha256, &kck, &[b"frame"]),
        aes128_cmac(&kck, b"frame")
    );
}

#[test]
fn wrapped_key_data_unwraps_and_a_forgery_is_refused() {
    let kek = [0x5au8; 16];
    let plain: alloc::vec::Vec<u8> = (0..24).collect();
    let mut wrapped = [0u8; 32];
    aes128_key_wrap(&kek, &plain, &mut wrapped).unwrap();
    assert_eq!(&unwrap_key_data(&kek, &wrapped).unwrap()[..], &plain[..]);
    wrapped[3] ^= 1;
    assert!(unwrap_key_data(&kek, &wrapped).is_err());
    assert!(unwrap_key_data(&kek, &[0; 4]).is_err());
}
