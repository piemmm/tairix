//! SAE over group 19 against IEEE 802.11-2020 Annex J.10: the
//! hunting-and-pecking commit, the KCK, PMK and PMKID from the peer's commit,
//! and hash-to-element's `PT`→`PWE`.

use super::{
    commit, confirm, derive_keys, shared_secret, Commit, PeerCommit, Pt, Pwe, SAE_ELEMENT_LEN,
    SAE_SCALAR_LEN,
};
use crate::test_hex::hex;
use p256::elliptic_curve::point::AffineCoordinates as _;

const ADDR1: [u8; 6] = [0x4d, 0x3f, 0x2f, 0xff, 0xe3, 0x87];
const ADDR2: [u8; 6] = [0xa5, 0xd8, 0xaa, 0x95, 0x8e, 0x3c];
const SSID: &[u8] = b"byteme";
const PASSWORD: &[u8] = b"mekmitasdigoat";
const IDENTIFIER: &[u8] = b"psk4internet";

const LOCAL_RAND: &str = "992465fd3daa3c60aa6565b7f62a2a7f2e12dd12f198faf4fbed89d7ff1ace94";
const LOCAL_MASK: &str = "9507a90f777a044d6a0830b91ea3d5dd70bece44e1acffb86983b5e1bf9fb322";

/// The commit's body after its two-octet group: scalar then element.
const LOCAL_COMMIT: &str = "2e2c0f0db52440ad146d967114ce005ce1eab0aa2c2e5c2871b774f6c2575c65\
                            d5ad9e00829707aa36ba8b859738fc961d08243505f47c035376d7ac4bc8d7b9\
                            5083bf43827d0fc31ed778dd3671fd21a46d1091d64b6f9a1e1272621325dbe1";
const PEER_COMMIT: &str = "591b96f3397fb945100848e7b550543b6720d88337ee93fc49fd6df7e08b5223\
                           e71b9bb048d3873f20556953a96c91536fd8ee6ca9b4a68a148b056a909be03e\
                           83ae208f60f8ef5537858074db06687032399862999b511e0a1552a5fea317c2";

const KCK: &str = "1e733f6d9bd53256287304338831b09a39406d121017073a5c30db36f36cb81a";
const PMK: &str = "4e4dfab1a2dd8ac1a91790f953faaa452ae5c6873ab75b63605ba663f8a7fe59";
const PMKID: &str = "8747a600eea3f9f22475df58ca1e5498";

const ADDR1B: [u8; 6] = [0x00, 0x09, 0x5b, 0x66, 0xec, 0x1e];
const ADDR2B: [u8; 6] = [0x00, 0x0b, 0x6b, 0xd9, 0x02, 0x46];
const PWE_X: &str = "c93049b9e64000f848201649e999f2b5c22dea69b5632c9df4d633b8aa1f6c1e";
const PWE_Y: &str = "73634e94b53d82e7383a8d258199d9dc1a5ee8269d060382ccbf33e614ff59a0";

fn compact(text: &str) -> std::string::String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn split(text: &str) -> ([u8; SAE_SCALAR_LEN], [u8; SAE_ELEMENT_LEN]) {
    let bytes = hex::<96>(&compact(text));
    let mut scalar = [0u8; SAE_SCALAR_LEN];
    let mut element = [0u8; SAE_ELEMENT_LEN];
    scalar.copy_from_slice(&bytes[..32]);
    element.copy_from_slice(&bytes[32..]);
    (scalar, element)
}

extern crate std;

fn hunted() -> Pwe {
    let stub = [0x5au8; 14];
    Pwe::hunt_and_peck(&ADDR1, &ADDR2, PASSWORD, &stub).unwrap()
}

#[test]
fn hunting_and_pecking_commit_matches_annex_j() {
    let (_, local) = commit(&hunted(), &hex::<32>(LOCAL_RAND), &hex::<32>(LOCAL_MASK)).unwrap();
    let (scalar, element) = split(LOCAL_COMMIT);
    assert_eq!(local, Commit { scalar, element });
}

#[test]
fn the_peer_commit_yields_annex_j_keys_and_confirms_agree() {
    let pwe = hunted();
    let (secret, local) = commit(&pwe, &hex::<32>(LOCAL_RAND), &hex::<32>(LOCAL_MASK)).unwrap();
    let (peer_scalar, peer_element) = split(PEER_COMMIT);
    let peer = PeerCommit::validate(&peer_scalar, &peer_element).unwrap();
    let k = shared_secret(&secret, &pwe, &peer).unwrap();
    let keys = derive_keys(&k, &local, &peer, &[]).unwrap();
    assert_eq!(*keys.kck(), hex::<32>(KCK));
    assert_eq!(*keys.pmk(), hex::<32>(PMK));
    assert_eq!(*keys.pmkid(), hex::<16>(PMKID));

    let ours = confirm(
        keys.kck(),
        1,
        &local.scalar,
        &local.element,
        &peer_scalar,
        &peer_element,
    );
    let theirs = confirm(
        keys.kck(),
        1,
        &peer_scalar,
        &peer_element,
        &local.scalar,
        &local.element,
    );
    assert_ne!(ours, theirs, "each side's confirm is its own");
}

#[test]
fn hash_to_element_pt_gives_annex_j_pwe() {
    let pt = Pt::derive(SSID, PASSWORD, Some(IDENTIFIER)).unwrap();
    let pwe = pt.pwe(&ADDR1B, &ADDR2B).unwrap();
    let affine = pwe.0.to_affine();
    assert_eq!(<[u8; 32]>::from(affine.x()), hex::<32>(PWE_X));
    assert_eq!(<[u8; 32]>::from(affine.y()), hex::<32>(PWE_Y));
    let swapped = pt.pwe(&ADDR2B, &ADDR1B).unwrap();
    assert_eq!(swapped.0.to_affine(), affine);
}

#[test]
fn two_sides_of_one_exchange_agree() {
    let a = [0x02u8, 0x11, 0x22, 0x33, 0x44, 0x55];
    let b = [0x02u8, 0x66, 0x77, 0x88, 0x99, 0xaa];
    let pt = Pt::derive(b"home", b"correct horse battery staple", None).unwrap();
    let pwe_a = pt.pwe(&a, &b).unwrap();
    let pwe_b = pt.pwe(&b, &a).unwrap();
    let (secret_a, commit_a) = commit(&pwe_a, &[0x21; 32], &[0x43; 32]).unwrap();
    let (secret_b, commit_b) = commit(&pwe_b, &[0x65; 32], &[0x07; 32]).unwrap();
    let peer_b = PeerCommit::validate(&commit_b.scalar, &commit_b.element).unwrap();
    let peer_a = PeerCommit::validate(&commit_a.scalar, &commit_a.element).unwrap();
    let k_a = shared_secret(&secret_a, &pwe_a, &peer_b).unwrap();
    let k_b = shared_secret(&secret_b, &pwe_b, &peer_a).unwrap();
    let keys_a = derive_keys(
        &k_a,
        &commit_a,
        &PeerCommit::validate(&commit_b.scalar, &commit_b.element).unwrap(),
        &[],
    )
    .unwrap();
    let keys_b = derive_keys(
        &k_b,
        &commit_b,
        &PeerCommit::validate(&commit_a.scalar, &commit_a.element).unwrap(),
        &[],
    )
    .unwrap();
    assert_eq!(keys_a.pmk(), keys_b.pmk());
    assert_eq!(keys_a.kck(), keys_b.kck());
    assert_eq!(keys_a.pmkid(), keys_b.pmkid());
    let sent = confirm(
        keys_a.kck(),
        1,
        &commit_a.scalar,
        &commit_a.element,
        &commit_b.scalar,
        &commit_b.element,
    );
    let expected_by_b = confirm(
        keys_b.kck(),
        1,
        &commit_a.scalar,
        &commit_a.element,
        &commit_b.scalar,
        &commit_b.element,
    );
    assert_eq!(expected_by_b, sent);
}

#[test]
fn a_wrong_password_derives_another_pmk() {
    let a = [0x02u8, 0x11, 0x22, 0x33, 0x44, 0x55];
    let b = [0x02u8, 0x66, 0x77, 0x88, 0x99, 0xaa];
    let right = Pt::derive(b"home", b"right", None)
        .unwrap()
        .pwe(&a, &b)
        .unwrap();
    let wrong = Pt::derive(b"home", b"wrong", None)
        .unwrap()
        .pwe(&b, &a)
        .unwrap();
    let (secret_a, commit_a) = commit(&right, &[0x21; 32], &[0x43; 32]).unwrap();
    let (secret_b, commit_b) = commit(&wrong, &[0x65; 32], &[0x07; 32]).unwrap();
    let k_a = shared_secret(
        &secret_a,
        &right,
        &PeerCommit::validate(&commit_b.scalar, &commit_b.element).unwrap(),
    )
    .unwrap();
    let k_b = shared_secret(
        &secret_b,
        &wrong,
        &PeerCommit::validate(&commit_a.scalar, &commit_a.element).unwrap(),
    )
    .unwrap();
    let keys_a = derive_keys(
        &k_a,
        &commit_a,
        &PeerCommit::validate(&commit_b.scalar, &commit_b.element).unwrap(),
        &[],
    )
    .unwrap();
    let keys_b = derive_keys(
        &k_b,
        &commit_b,
        &PeerCommit::validate(&commit_a.scalar, &commit_a.element).unwrap(),
        &[],
    )
    .unwrap();
    assert_ne!(keys_a.pmk(), keys_b.pmk());
}

#[test]
fn hunting_and_pecking_refuses_an_empty_password_or_a_mismatched_stub() {
    assert!(Pwe::hunt_and_peck(&ADDR1, &ADDR2, b"", b"").is_err());
    assert!(Pwe::hunt_and_peck(&ADDR1, &ADDR2, PASSWORD, b"short").is_err());
}

#[test]
fn hunting_and_pecking_ignores_the_stub_and_the_address_order() {
    let a = Pwe::hunt_and_peck(&ADDR1, &ADDR2, PASSWORD, &[0u8; 14]).unwrap();
    let b = Pwe::hunt_and_peck(&ADDR2, &ADDR1, PASSWORD, &[0xffu8; 14]).unwrap();
    assert_eq!(a.0.to_affine(), b.0.to_affine());
}

#[test]
fn hash_to_element_refuses_an_empty_password_or_a_long_ssid() {
    assert!(Pt::derive(b"net", b"", None).is_err());
    assert!(Pt::derive(&[b'x'; 33], b"pw", None).is_err());
}

#[test]
fn commit_refuses_draws_that_are_not_scalars_above_one() {
    let pwe = hunted();
    let mut one = [0u8; 32];
    one[31] = 1;
    assert!(commit(&pwe, &one, &[0x43; 32]).is_err());
    assert!(commit(&pwe, &[0x21; 32], &[0u8; 32]).is_err());
    assert!(commit(&pwe, &[0xff; 32], &[0x43; 32]).is_err());
}

#[test]
fn peer_validation_refuses_out_of_range_scalars_and_off_curve_elements() {
    let (scalar, element) = split(PEER_COMMIT);
    let mut one = [0u8; 32];
    one[31] = 1;
    assert!(PeerCommit::validate(&one, &element).is_err());
    assert!(PeerCommit::validate(&[0u8; 32], &element).is_err());
    assert!(PeerCommit::validate(&[0xff; 32], &element).is_err());
    let mut off_curve = element;
    off_curve[63] ^= 1;
    assert!(PeerCommit::validate(&scalar, &off_curve).is_err());
    assert!(PeerCommit::validate(&scalar, &[0u8; 64]).is_err());
    assert!(PeerCommit::validate(&scalar, &element).is_ok());
}

#[test]
fn a_reflected_element_forcing_the_identity_is_refused() {
    let pwe = hunted();
    let (secret, local) = commit(&pwe, &hex::<32>(LOCAL_RAND), &hex::<32>(LOCAL_MASK)).unwrap();
    // scalar·PWE + element = identity when element = −scalar·PWE.
    let peer_scalar = local.scalar;
    let s = super::scalar_from(&peer_scalar).unwrap();
    let forced = super::encode_element(&(-(pwe.0 * s)).to_affine());
    let peer = PeerCommit::validate(&peer_scalar, &forced).unwrap();
    assert!(shared_secret(&secret, &pwe, &peer).is_err());
}

#[test]
fn a_salt_changes_the_keys() {
    let pwe = hunted();
    let (secret, local) = commit(&pwe, &hex::<32>(LOCAL_RAND), &hex::<32>(LOCAL_MASK)).unwrap();
    let (peer_scalar, peer_element) = split(PEER_COMMIT);
    let peer = PeerCommit::validate(&peer_scalar, &peer_element).unwrap();
    let k = shared_secret(&secret, &pwe, &peer).unwrap();
    let plain = derive_keys(&k, &local, &peer, &[]).unwrap();
    let zeroed = derive_keys(&k, &local, &peer, &[0; 32]).unwrap();
    assert_eq!(
        plain.pmk(),
        zeroed.pmk(),
        "no salt is the standard's 32 zero octets"
    );
    let salted = derive_keys(&k, &local, &peer, &[0x14, 0x00]).unwrap();
    assert_ne!(plain.pmk(), salted.pmk());
    assert_eq!(plain.pmkid(), salted.pmkid());
}
