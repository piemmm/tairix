//! Which network and access point to join, and when a better one of the
//! same network is worth roaming to.
//!
//! Every candidate is a BSS of a network with a profile whose security
//! negotiates with the radio and the profile's credential. Among them:
//!
//! 1. a secured network beats an open one whatever either is heard at, so a
//!    spoofed open network, however loud, never outbids a remembered secured
//!    one;
//! 2. then one heard above [`JOIN_FLOOR_DBM`] beats one below it — a link
//!    that weak is a last resort;
//! 3. then the stronger security: SAE, then a PSK;
//! 4. then the better [`score`]: the signal, with 5 and 6 GHz given
//!    [`BAND_BONUS_DB`] over the congested 2.4 GHz band;
//! 5. then the lower BSSID, so the choice is deterministic.

use core::cmp::Ordering;

use tairix_abi::wlan::{Akm, AkmSet, Band, NetworkKey, SecurityFamily};

use crate::bss::Bss;
use crate::profile::Profile;
use crate::rsn::{negotiate, LocalCaps, Negotiated, Refusal};
use crate::MacAddress;

/// Below this signal a candidate is chosen only when none is above it.
pub const JOIN_FLOOR_DBM: i8 = -80;

/// The advantage a 5 or 6 GHz BSS is given over a 2.4 GHz one.
pub const BAND_BONUS_DB: i16 = 10;

/// Below this signal the station looks for a better BSS of its network.
pub const ROAM_LOW_DBM: i8 = -72;

/// Above this it stops looking.
pub const ROAM_HIGH_DBM: i8 = -65;

/// How much better, in [`score`], a BSS must be to roam to it.
pub const ROAM_MARGIN_DB: i16 = 8;

/// A BSS's signal with its band's advantage.
#[must_use]
pub fn score(signal_dbm: i8, band: Band) -> i16 {
    let bonus = match band {
        Band::Ghz2_4 => 0,
        Band::Ghz5 | Band::Ghz6 => BAND_BONUS_DB,
    };
    i16::from(signal_dbm) + bonus
}

/// How strong a join's security is: what rules 1 and 3 rank.
#[must_use]
pub fn tier(negotiated: Option<&Negotiated>) -> u8 {
    match negotiated.map(|negotiated| negotiated.akm) {
        None => 0,
        Some(Akm::Psk | Akm::PskSha256) => 1,
        Some(Akm::Sae) => 2,
    }
}

/// How strong a join's security is, in each way a link can be weakened: its
/// AKM, whether its management frames are protected, and its pairwise key.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Strength {
    tier: u8,
    protected_management: bool,
    key_len: usize,
}

impl Strength {
    /// The strength of a join negotiated to `negotiated`, [`None`] for an
    /// open one.
    #[must_use]
    pub fn of(negotiated: Option<&Negotiated>) -> Self {
        Self {
            tier: tier(negotiated),
            protected_management: negotiated.is_some_and(|n| n.group_mgmt.is_some()),
            key_len: negotiated.map_or(0, |n| n.pairwise.key_len()),
        }
    }

    /// Whether it is weaker than `other` in no way.
    #[must_use]
    pub fn at_least(self, other: Self) -> bool {
        self.tier >= other.tier
            && self.protected_management >= other.protected_management
            && self.key_len >= other.key_len
    }
}

/// What the radio can join a network of `profile` with: its abilities less
/// the AKMs the profile's credential cannot serve.
#[must_use]
pub fn caps_for(radio: &LocalCaps, profile: &Profile) -> LocalCaps {
    let mut akms = AkmSet::EMPTY;
    for akm in Akm::ALL {
        let served = match akm {
            Akm::Psk | Akm::PskSha256 => profile.can_psk(),
            Akm::Sae => profile.can_sae(),
        };
        if served && radio.akms.contains(akm) {
            akms = akms.with(akm);
        }
    }
    LocalCaps { akms, ..*radio }
}

/// Why a BSS cannot be joined with a profile.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Unjoinable {
    /// Its security is not the profile's family, or one this system never
    /// joins.
    Family,
    /// Its security does not negotiate.
    Refused(Refusal),
}

/// What joining `bss` with `profile` would be negotiated to: [`None`] for an
/// open network.
///
/// # Errors
///
/// [`Unjoinable`] for a BSS this profile cannot join.
pub fn admit(
    bss: &Bss,
    profile: &Profile,
    radio: &LocalCaps,
) -> Result<Option<Negotiated>, Unjoinable> {
    if bss.security.family() != Some(profile.network().family) {
        return Err(Unjoinable::Family);
    }
    match (profile.network().family, &bss.rsn) {
        (SecurityFamily::Open, None) => Ok(None),
        (SecurityFamily::Personal, Some(rsn)) => {
            let caps = caps_for(radio, profile);
            let by_psk = LocalCaps {
                akms: caps.akms.without(Akm::Sae),
                ..caps
            };
            // A raw PSK keys a network that takes one; SAE has it only as a
            // password where none is taken.
            profile
                .spells_raw_psk()
                .then(|| negotiate(rsn, bss.rsnxe.as_deref(), bss.h2e_only, &by_psk).ok())
                .flatten()
                .map_or_else(
                    || negotiate(rsn, bss.rsnxe.as_deref(), bss.h2e_only, &caps),
                    Ok,
                )
                .map(Some)
                .map_err(Unjoinable::Refused)
        }
        _ => Err(Unjoinable::Family),
    }
}

/// A BSS chosen to join.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Choice<'a> {
    /// The BSS.
    pub bss: &'a Bss,
    /// Its network.
    pub network: NetworkKey,
    /// What the join is negotiated to; [`None`] for an open network.
    pub negotiated: Option<Negotiated>,
}

impl Choice<'_> {
    fn rank(&self) -> (bool, bool, u8, i16) {
        let tier = tier(self.negotiated.as_ref());
        (
            tier > 0,
            self.bss.signal_dbm >= JOIN_FLOOR_DBM,
            tier,
            score(self.bss.signal_dbm, self.bss.channel.band()),
        )
    }

    /// Whether it ranks above `other`.
    fn beats(&self, other: &Self) -> bool {
        match self.rank().cmp(&other.rank()) {
            Ordering::Greater => true,
            Ordering::Less => false,
            Ordering::Equal => self.bss.bssid.as_octets() < other.bss.bssid.as_octets(),
        }
    }
}

/// The best BSS in `bsses` to join: of a network `profile_of` answers a
/// profile for, admitted, and `usable`.
pub fn choose<'a, 'p>(
    bsses: &'a [Bss],
    profile_of: impl Fn(&NetworkKey) -> Option<&'p Profile>,
    radio: &LocalCaps,
    usable: impl Fn(&Bss) -> bool,
) -> Option<Choice<'a>> {
    let mut best: Option<Choice<'a>> = None;
    for bss in bsses.iter().filter(|bss| usable(bss)) {
        let Some(network) = bss.network() else {
            continue;
        };
        let Some(profile) = profile_of(&network) else {
            continue;
        };
        let Ok(negotiated) = admit(bss, profile, radio) else {
            continue;
        };
        let candidate = Choice {
            bss,
            network,
            negotiated,
        };
        if best.as_ref().is_none_or(|best| candidate.beats(best)) {
            best = Some(candidate);
        }
    }
    best
}

/// The BSS of the joined network in `bsses` worth roaming to from
/// `current`, heard now at `signal_dbm` and joined at `strength`: the best
/// one weaker in no way whose [`score`] is [`ROAM_MARGIN_DB`] better.
#[must_use]
pub fn roam_target<'a>(
    bsses: &'a [Bss],
    profile: &Profile,
    radio: &LocalCaps,
    current: (&MacAddress, i8, Band),
    strength: Strength,
    usable: impl Fn(&Bss) -> bool,
) -> Option<Choice<'a>> {
    let (bssid, signal_dbm, band) = current;
    let network = *profile.network();
    let strong_enough = |bss: &Bss| {
        admit(bss, profile, radio)
            .is_ok_and(|negotiated| Strength::of(negotiated.as_ref()).at_least(strength))
    };
    let best = choose(
        bsses,
        |key| (*key == network).then_some(profile),
        radio,
        |bss| bss.bssid != *bssid && usable(bss) && strong_enough(bss),
    )?;
    let better = score(best.bss.signal_dbm, best.bss.channel.band())
        >= score(signal_dbm, band) + ROAM_MARGIN_DB;
    better.then_some(best)
}

#[cfg(test)]
#[path = "select_tests.rs"]
mod tests;
