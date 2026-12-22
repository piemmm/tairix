//! SAE's group arithmetic over group 19, NIST P-256 (802.11-2020 §12.4): the
//! password element by hunting-and-pecking or by hash-to-element, the commit,
//! the shared secret, the KCK/PMK/PMKID, and the confirm.
//!
//! The protocol around it — frames, tokens, retransmission, the state machine
//! — is `lib/wlan`'s. This module draws no randomness: the hunting-and-pecking
//! stub and the commit's `rand` and `mask` are the caller's draws.
//!
//! # Side channels
//!
//! Hunting-and-pecking runs every one of its rounds whatever round finds the
//! element, tests each candidate with constant-time point decompression, and
//! keeps what it found by masked selection, never by branch — the timing and
//! cache classes the Dragonblood attacks used. After the find, the remaining
//! rounds hash the caller's random stub instead of the password. The confirm
//! is compared in constant time. Hash-to-element has no loop to leak through.

use crypto_bigint::U256;
use hmac::Mac;
use p256::elliptic_curve::array::Array;
use p256::elliptic_curve::consts::U48;
use p256::elliptic_curve::ops::Reduce;
use p256::elliptic_curve::point::{AffineCoordinates, DecompressPoint};
use p256::elliptic_curve::subtle::{
    Choice, ConditionallySelectable, ConstantTimeEq, ConstantTimeLess,
};
use p256::elliptic_curve::{Field, PrimeField};
use p256::hash2curve::MapToCurve;
use p256::{AffinePoint, FieldBytes, NistP256, ProjectivePoint, Scalar};
use sha2::Sha256;
use zeroize::Zeroize;

use hmac::Hmac;
use p256::elliptic_curve::Curve;
use tairix_abi::wlan::PMKID_LEN;

use crate::ieee80211::{hkdf_sha256_expand, hkdf_sha256_extract, kdf_sha256_into, PMK_LEN};
use crate::mac::{hmac_keyed, hmac_sha256_parts};

/// The finite cyclic group this module implements: IANA group 19.
pub const SAE_GROUP: u16 = 19;

/// Length, in bytes, of a scalar: big-endian, zero-padded.
pub const SAE_SCALAR_LEN: usize = 32;

/// Length, in bytes, of an element: its affine `x` then `y`, each big-endian.
pub const SAE_ELEMENT_LEN: usize = 64;

/// Length, in bytes, of the KCK SAE derives.
pub const SAE_KCK_LEN: usize = 32;

/// Length, in bytes, of a confirm.
pub const SAE_CONFIRM_LEN: usize = 32;

/// Hunting-and-pecking rounds run whatever round finds the element
/// (802.11-2020 §12.4.4.2.2, `k`): the probability no element is found in
/// them is below 2⁻⁴⁰.
pub const SAE_HUNT_ROUNDS: u8 = 40;

/// The round a search that has still found nothing gives up after, counted
/// from the first of the [`SAE_HUNT_ROUNDS`] every search runs.
const HUNT_ROUND_LIMIT: u8 = 200;

/// The field prime `p`, big-endian.
const PRIME: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
];

/// `r − 1`, `r` the group order: what hash-to-element reduces modulo.
const ORDER_LESS_ONE: U256 = NistP256::ORDER.as_ref().wrapping_sub(&U256::ONE);

/// A hash-to-element `pwd-value`: one and a half times the prime's length
/// (802.11-2020 §12.4.4.2.3).
const H2E_VALUE_LEN: usize = 48;

/// An SAE computation refused: an empty password, a stub that does not match
/// it, an out-of-range draw, a peer value that is not a valid scalar or
/// element, or a derived secret at the identity. Opaque by design: each is a
/// refused input, and the protocol layer knows which call it made.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct SaeError(());

impl core::fmt::Display for SaeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SAE computation refused")
    }
}

/// The 12 bytes `MAX(a, b) ‖ MIN(a, b)` both elements are keyed by. Addresses
/// are public, so the ordering may branch.
fn ordered_addresses(addr_a: [u8; 6], addr_b: [u8; 6]) -> [u8; 12] {
    let (high, low) = if addr_a > addr_b {
        (addr_a, addr_b)
    } else {
        (addr_b, addr_a)
    };
    let mut out = [0u8; 12];
    out[..6].copy_from_slice(&high);
    out[6..].copy_from_slice(&low);
    out
}

/// Whether the big-endian `value` is below the big-endian `bound`, in
/// constant time.
fn ct_below(value: &[u8; 32], bound: &[u8; 32]) -> Choice {
    let mut below = Choice::from(0);
    let mut equal = Choice::from(1);
    for (a, b) in value.iter().zip(bound.iter()) {
        below |= equal & a.ct_lt(b);
        equal &= a.ct_eq(b);
    }
    below
}

/// The password element for one pair of addresses, wiped when dropped.
pub struct Pwe(ProjectivePoint);

impl Pwe {
    /// The element by hunting-and-pecking (802.11-2020 §12.4.4.2.2).
    ///
    /// `stub` is a fresh random string exactly as long as `password`, hashed in
    /// the password's place by every round after the find.
    ///
    /// # Errors
    ///
    /// [`SaeError`] for an empty password, a stub of another length, or the
    /// negligible case no round found an element.
    pub fn hunt_and_peck(
        addr_a: &[u8; 6],
        addr_b: &[u8; 6],
        password: &[u8],
        stub: &[u8],
    ) -> Result<Self, SaeError> {
        if password.is_empty() || stub.len() != password.len() {
            return Err(SaeError(()));
        }
        let keyed = hmac_keyed::<Sha256>(&ordered_addresses(*addr_a, *addr_b));
        let mut found = Choice::from(0);
        let mut x = FieldBytes::default();
        let mut seed_odd = Choice::from(0);
        let mut counter: u8 = 1;
        while counter <= SAE_HUNT_ROUNDS || !bool::from(found) {
            if counter > HUNT_ROUND_LIMIT {
                return Err(SaeError(()));
            }
            let mut seed = hunt_seed(&keyed, password, stub, found, counter);
            let mut value = [0u8; 32];
            kdf_sha256_into(&seed, b"SAE Hunting and Pecking", &PRIME, &mut value);
            let mut candidate = FieldBytes::from(value);
            let on_curve = AffinePoint::decompress(&candidate, Choice::from(0)).is_some();
            let take = ct_below(&value, &PRIME) & on_curve & !found;
            x.conditional_assign(&candidate, take);
            seed_odd.conditional_assign(&Choice::from(seed[31] & 1), take);
            found |= take;
            seed.zeroize();
            value.zeroize();
            candidate.as_mut_slice().zeroize();
            counter = counter.wrapping_add(1);
        }
        let point = Option::<AffinePoint>::from(AffinePoint::decompress(&x, seed_odd));
        x.zeroize();
        point.map(|point| Self(point.into())).ok_or(SaeError(()))
    }
}

impl Drop for Pwe {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// `pwd-seed = HMAC-SHA256(MAX ‖ MIN, base ‖ counter)`, `keyed` the HMAC
/// keyed by the addresses, with `base` the password until `found` and the
/// stub after, selected byte by byte so the choice never branches.
fn hunt_seed(
    keyed: &Hmac<Sha256>,
    password: &[u8],
    stub: &[u8],
    found: Choice,
    counter: u8,
) -> [u8; 32] {
    let mut mac = keyed.clone();
    let mut chunk = [0u8; 64];
    for (pass, decoy) in password.chunks(chunk.len()).zip(stub.chunks(chunk.len())) {
        for ((slot, p), d) in chunk.iter_mut().zip(pass).zip(decoy) {
            *slot = u8::conditional_select(p, d, found);
        }
        mac.update(&chunk[..pass.len()]);
    }
    chunk.zeroize();
    mac.update(&[counter]);
    mac.finalize().into_bytes().into()
}

/// Hash-to-element's password-derived point `PT` for one network, password
/// and identifier (802.11-2020 §12.4.4.2.3), wiped when dropped. It depends on
/// neither address, so one is derived per network and reused for every
/// association.
pub struct Pt(AffinePoint);

impl Pt {
    /// Derive `PT` from the network's `ssid`, the `password` and the optional
    /// password `identifier`.
    ///
    /// # Errors
    ///
    /// [`SaeError`] for an empty password or an SSID longer than 32 octets.
    pub fn derive(
        ssid: &[u8],
        password: &[u8],
        identifier: Option<&[u8]>,
    ) -> Result<Self, SaeError> {
        if password.is_empty() || ssid.len() > 32 {
            return Err(SaeError(()));
        }
        let mut seed = [0u8; 32];
        match identifier {
            Some(identifier) => hkdf_sha256_extract(ssid, &[password, identifier], &mut seed),
            None => hkdf_sha256_extract(ssid, &[password], &mut seed),
        }
        let first = map_value(&seed, b"SAE Hash to Element u1 P1");
        let second = map_value(&seed, b"SAE Hash to Element u2 P2");
        seed.zeroize();
        let (mut first, mut second) = (first?, second?);
        let mut pt = (first + second).to_affine();
        first.zeroize();
        second.zeroize();
        if bool::from(pt.is_identity()) {
            pt.zeroize();
            return Err(SaeError(()));
        }
        Ok(Self(pt))
    }

    /// The password element for `addr_a` and `addr_b`:
    /// `PWE = (H(0³², MAX ‖ MIN) mod (r − 1) + 1)·PT`.
    ///
    /// # Errors
    ///
    /// [`SaeError`] only for the impossible identity product, kept as a
    /// refusal rather than an assumption.
    pub fn pwe(&self, addr_a: &[u8; 6], addr_b: &[u8; 6]) -> Result<Pwe, SaeError> {
        let addresses = ordered_addresses(*addr_a, *addr_b);
        let mut val = [0u8; 32];
        hkdf_sha256_extract(&[0u8; 32], &[&addresses], &mut val);
        let mut reduced = U256::from_be_slice(&val);
        if reduced >= ORDER_LESS_ONE {
            reduced = reduced.wrapping_sub(&ORDER_LESS_ONE);
        }
        let reduced = reduced.wrapping_add(&U256::ONE);
        let scalar = scalar_from(&be_bytes(&reduced)).ok_or(SaeError(()))?;
        let pwe = ProjectivePoint::from(self.0) * scalar;
        if bool::from(pwe.to_affine().is_identity()) {
            return Err(SaeError(()));
        }
        Ok(Pwe(pwe))
    }
}

impl Drop for Pt {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// `SSWU(HKDF-Expand(seed, info, 48) mod p)`.
fn map_value(seed: &[u8; 32], info: &[u8]) -> Result<ProjectivePoint, SaeError> {
    let mut value = [0u8; H2E_VALUE_LEN];
    hkdf_sha256_expand(seed, info, &mut value).map_err(|_| SaeError(()))?;
    let mut wide = Array::<u8, U48>::from(value);
    value.zeroize();
    let mut element =
        <<NistP256 as MapToCurve>::FieldElement as Reduce<Array<u8, U48>>>::reduce(&wide);
    wide.as_mut_slice().zeroize();
    let point = NistP256::map_to_curve(element);
    element.zeroize();
    Ok(point)
}

/// The two values a commit leaves secret: `rand`, needed again for the shared
/// secret. Wiped when dropped.
pub struct CommitSecret(Scalar);

impl Drop for CommitSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// The public half of a commit: the scalar and the element sent to the peer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Commit {
    /// `(rand + mask) mod r`, big-endian.
    pub scalar: [u8; SAE_SCALAR_LEN],
    /// `inverse(mask·PWE)`, affine `x ‖ y`.
    pub element: [u8; SAE_ELEMENT_LEN],
}

fn scalar_from(bytes: &[u8; 32]) -> Option<Scalar> {
    let mut repr = FieldBytes::from(*bytes);
    let scalar = Option::<Scalar>::from(Scalar::from_repr(repr));
    repr.as_mut_slice().zeroize();
    scalar
}

fn above_one(scalar: &Scalar) -> bool {
    !bool::from(scalar.is_zero()) && *scalar != Scalar::ONE
}

fn encode_element(point: &AffinePoint) -> [u8; SAE_ELEMENT_LEN] {
    let mut out = [0u8; SAE_ELEMENT_LEN];
    out[..32].copy_from_slice(&point.x());
    out[32..].copy_from_slice(&point.y());
    out
}

/// Build the commit for `pwe` from the caller's draws `rand` and `mask`.
///
/// # Errors
///
/// [`SaeError`] when either draw is not a scalar above one, or their sum is
/// not: the caller draws again (802.11-2020 §12.4.5.3).
pub fn commit(
    pwe: &Pwe,
    rand: &[u8; SAE_SCALAR_LEN],
    mask: &[u8; SAE_SCALAR_LEN],
) -> Result<(CommitSecret, Commit), SaeError> {
    let (Some(rand), Some(mut mask)) = (scalar_from(rand), scalar_from(mask)) else {
        return Err(SaeError(()));
    };
    let secret = CommitSecret(rand);
    let sum = secret.0 + mask;
    if !above_one(&secret.0) || !above_one(&mask) || !above_one(&sum) {
        mask.zeroize();
        return Err(SaeError(()));
    }
    let element = (-(pwe.0 * mask)).to_affine();
    mask.zeroize();
    let commit = Commit {
        scalar: sum.to_repr().into(),
        element: encode_element(&element),
    };
    Ok((secret, commit))
}

/// A peer's commit, validated.
#[derive(Copy, Clone, Debug)]
pub struct PeerCommit {
    scalar: Scalar,
    element: AffinePoint,
}

impl PeerCommit {
    /// Validate a peer's `scalar` and `element`: the scalar strictly between
    /// one and `r`, the element on the curve (802.11-2020 §12.4.5.4).
    ///
    /// # Errors
    ///
    /// [`SaeError`] for either value out of range.
    pub fn validate(
        scalar: &[u8; SAE_SCALAR_LEN],
        element: &[u8; SAE_ELEMENT_LEN],
    ) -> Result<Self, SaeError> {
        let scalar = scalar_from(scalar).filter(above_one).ok_or(SaeError(()))?;
        let x = FieldBytes::from(<[u8; 32]>::try_from(&element[..32]).map_err(|_| SaeError(()))?);
        let y = FieldBytes::from(<[u8; 32]>::try_from(&element[32..]).map_err(|_| SaeError(()))?);
        let element = Option::<AffinePoint>::from(AffinePoint::from_coordinates(&x, &y))
            .ok_or(SaeError(()))?;
        Ok(Self { scalar, element })
    }
}

/// The shared secret `k`, wiped when dropped.
pub struct SharedSecret([u8; 32]);

impl Drop for SharedSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// `k = F(rand·(peer_scalar·PWE + peer_element))` (802.11-2020 §12.4.5.4).
///
/// # Errors
///
/// [`SaeError`] when the product is the identity: a peer whose values were
/// chosen to force it.
pub fn shared_secret(
    secret: &CommitSecret,
    pwe: &Pwe,
    peer: &PeerCommit,
) -> Result<SharedSecret, SaeError> {
    let mut point = ((pwe.0 * peer.scalar) + ProjectivePoint::from(peer.element)) * secret.0;
    let mut affine = point.to_affine();
    point.zeroize();
    let secret = (!bool::from(affine.is_identity())).then(|| SharedSecret(affine.x().into()));
    affine.zeroize();
    secret.ok_or(SaeError(()))
}

/// The keys an SAE exchange yields, wiped when dropped.
pub struct SaeKeys {
    kck: [u8; SAE_KCK_LEN],
    pmk: [u8; PMK_LEN],
    pmkid: [u8; PMKID_LEN],
}

impl SaeKeys {
    /// The key the confirms are computed under.
    #[must_use]
    pub const fn kck(&self) -> &[u8; SAE_KCK_LEN] {
        &self.kck
    }

    /// The PMK the 4-way handshake starts from.
    #[must_use]
    pub const fn pmk(&self) -> &[u8; PMK_LEN] {
        &self.pmk
    }

    /// The PMKID that names the PMK in a later association.
    #[must_use]
    pub const fn pmkid(&self) -> &[u8; PMKID_LEN] {
        &self.pmkid
    }
}

impl Drop for SaeKeys {
    fn drop(&mut self) {
        self.kck.zeroize();
        self.pmk.zeroize();
    }
}

/// Derive the KCK, PMK and PMKID (802.11-2020 §12.4.5.4):
/// `keyseed = H(salt, k)`, `KCK ‖ PMK = KDF-512(keyseed, "SAE KCK and PMK",
/// (scalar + peer_scalar) mod r)`, `PMKID` the sum's first 128 bits.
///
/// `salt` is the rejected-groups list a hash-to-element exchange carried,
/// ordered by address; empty means none, the standard's 32 zero octets, which
/// HMAC's keying makes of an empty key.
///
/// # Errors
///
/// [`SaeError`] when the commit's scalar is not a scalar.
pub fn derive_keys(
    k: &SharedSecret,
    own: &Commit,
    peer: &PeerCommit,
    salt: &[u8],
) -> Result<SaeKeys, SaeError> {
    let own = scalar_from(&own.scalar).ok_or(SaeError(()))?;
    let context: [u8; 32] = (own + peer.scalar).to_repr().into();
    let mut keyseed = [0u8; 32];
    hkdf_sha256_extract(salt, &[&k.0], &mut keyseed);
    let mut both = [0u8; SAE_KCK_LEN + PMK_LEN];
    kdf_sha256_into(&keyseed, b"SAE KCK and PMK", &context, &mut both);
    keyseed.zeroize();
    let mut keys = SaeKeys {
        kck: [0; SAE_KCK_LEN],
        pmk: [0; PMK_LEN],
        pmkid: [0; PMKID_LEN],
    };
    keys.kck.copy_from_slice(&both[..SAE_KCK_LEN]);
    keys.pmk.copy_from_slice(&both[SAE_KCK_LEN..]);
    keys.pmkid.copy_from_slice(&context[..PMKID_LEN]);
    both.zeroize();
    Ok(keys)
}

/// `CN(KCK, send_confirm, scalar_a, element_a, scalar_b, element_b)`: the
/// confirm, with `a` the sender's commit and `b` the receiver's
/// (802.11-2020 §12.4.5.5).
#[must_use]
pub fn confirm(
    kck: &[u8; SAE_KCK_LEN],
    send_confirm: u16,
    scalar_a: &[u8; SAE_SCALAR_LEN],
    element_a: &[u8; SAE_ELEMENT_LEN],
    scalar_b: &[u8; SAE_SCALAR_LEN],
    element_b: &[u8; SAE_ELEMENT_LEN],
) -> [u8; SAE_CONFIRM_LEN] {
    hmac_sha256_parts(
        kck,
        &[
            &send_confirm.to_le_bytes(),
            scalar_a,
            element_a,
            scalar_b,
            element_b,
        ],
    )
}

fn be_bytes(value: &U256) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(value.to_be_bytes().as_ref());
    out
}

#[cfg(test)]
#[path = "sae_tests.rs"]
mod tests;
