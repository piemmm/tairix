//! The shares the service has mounted: whose each is, which login session it
//! ends with, which process asked for it, and which connection serves it.
//!
//! A mount is found by its offer, the name the kernel gave it and the caller
//! names it by. Every process a mount is tied to — the anchor of the login
//! session it ends with, and the process that asked for it until nothing more
//! is owed it — is counted, so it is watched once however many mounts need it:
//! every mount of a session is withdrawn when it ends, and every offer an
//! asker never attached abandoned when the asker does.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::netattach::{OfferId, OFFER_KEY_LEN};
use tairix_abi::netshare_ipc::{MountEntry, MountState, MOUNTS_MAX, SHARE_NAME_BYTES};
use tairix_abi::ProcId;
use tairix_collections::HashMap;
use tairix_crypto::Sha256Stream;
use tairix_hash::BuildFastHash;
use tairix_inline::{ArrayString, ArrayVec};

use crate::host::ConnId;

/// Separates a volume's key from every other use of the same digest.
const KEY_LABEL: &[u8] = b"tairix smbfs volume key\0";

/// The key a server's share is offered under: the same for the same share of
/// the same server, so a share keeps one volume identity across mounts, and
/// different for a server answering with another GUID. A share's name is
/// folded as SMB matches it, ASCII case aside.
#[must_use]
pub fn volume_key(server_guid: &[u8; 16], share: &str) -> [u8; OFFER_KEY_LEN] {
    let mut digest = Sha256Stream::new();
    digest.update(KEY_LABEL);
    digest.update(server_guid);
    for byte in share.bytes() {
        digest.update(&[byte.to_ascii_lowercase()]);
    }
    let mut key = [0; OFFER_KEY_LEN];
    key.copy_from_slice(&digest.finalize()[..OFFER_KEY_LEN]);
    key
}

/// No room could be had for a record.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NoRoom;

/// One mounted share.
#[derive(Debug)]
pub struct Mount {
    /// Its offer.
    pub offer: OfferId,
    /// The principal it is for.
    pub uid: u32,
    /// The login session it ends with.
    pub session: ProcId,
    /// The process that asked for it, until its end shows whether it attached
    /// the offer.
    pub asker: Option<ProcId>,
    /// The connection that serves it.
    pub conn: ConnId,
    /// The volume key it was offered under.
    pub key: [u8; OFFER_KEY_LEN],
    /// The host as the caller named it.
    pub host: String,
    /// The share.
    pub share: ArrayString<SHARE_NAME_BYTES>,
    /// Whether it is served read-only.
    pub read_only: bool,
}

impl Mount {
    /// The entry a listing of its owner's mounts shows, its connection
    /// standing as `state`.
    #[must_use]
    pub fn entry(&self, state: MountState) -> MountEntry<'_> {
        MountEntry {
            offer: self.offer,
            host: &self.host,
            share: &self.share,
            read_only: self.read_only,
            state,
        }
    }
}

/// Processes a mount is tied to: at most its session's anchor and its asker,
/// so a push into one never overflows.
pub type Anchors = ArrayVec<ProcId, 2>;

/// The offers tied to one process, once for each tie: a mount whose asker is
/// its own session is there twice.
type Ties = Vec<OfferId>;

/// Every mount, and the processes they are tied to.
pub struct Mounts {
    by_offer: HashMap<u64, Mount, BuildFastHash>,
    /// Each mount's offer under its principal and key, which name one mount.
    by_key: HashMap<(u32, [u8; OFFER_KEY_LEN]), u64, BuildFastHash>,
    /// The offers tied to each process, so its end finds them without walking
    /// every other mount.
    anchors: HashMap<ProcId, Ties, BuildFastHash>,
}

impl Default for Mounts {
    fn default() -> Self {
        Self::new()
    }
}

impl Mounts {
    /// No mounts.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            by_offer: HashMap::with_hasher(BuildFastHash::new()),
            by_key: HashMap::with_hasher(BuildFastHash::new()),
            anchors: HashMap::with_hasher(BuildFastHash::new()),
        }
    }

    /// Whether `uid` holds a mount offered under `key`.
    #[must_use]
    pub fn holds(&self, uid: u32, key: &[u8; OFFER_KEY_LEN]) -> bool {
        self.by_key.contains_key(&(uid, *key))
    }

    /// Record `mount`, answering the processes it is the first to be tied
    /// to: those that must now be watched.
    ///
    /// # Errors
    ///
    /// [`NoRoom`] when no room can be had for it, and for an offer already
    /// recorded, which the kernel never names twice.
    pub fn add(&mut self, mount: Mount) -> Result<Anchors, NoRoom> {
        let id = mount.offer;
        let offer = id.get();
        let key = (mount.uid, mount.key);
        let ties = tied(&mount);
        let room = ties.iter().all(|anchor| {
            self.anchors
                .get_mut(anchor)
                .is_none_or(|tied| tied.try_reserve(ties.len()).is_ok())
        });
        if !room
            || self.by_offer.contains_key(&offer)
            || self.by_offer.try_reserve(1).is_err()
            || self.by_key.try_reserve(1).is_err()
            || self.anchors.try_reserve(2).is_err()
        {
            return Err(NoRoom);
        }
        if self.by_offer.try_insert(offer, mount).is_err() {
            return Err(NoRoom);
        }
        if self.by_key.try_insert(key, offer).is_err() {
            self.by_offer.remove(&offer);
            return Err(NoRoom);
        }
        let mut fresh = Anchors::new();
        for (done, &anchor) in ties.iter().enumerate() {
            let held = if let Some(tied) = self.anchors.get_mut(&anchor) {
                // Room for this mount's ties was reserved above.
                tied.push(id);
                true
            } else {
                let mut offers = Ties::new();
                let inserted = offers.try_reserve(ties.len()).is_ok() && {
                    offers.push(id);
                    self.anchors.try_insert(anchor, offers).is_ok()
                };
                if inserted {
                    let _ = fresh.try_push(anchor);
                }
                inserted
            };
            if !held {
                // Room was checked and reserved above, so this is only ever a
                // refusal kept whole: what this call tied is let go again.
                for &anchor in &ties[..done] {
                    self.release(anchor, id);
                }
                self.by_offer.remove(&offer);
                self.by_key.remove(&key);
                return Err(NoRoom);
            }
        }
        Ok(fresh)
    }

    /// The mount `offer` names, when `uid` made it.
    #[must_use]
    pub fn owned(&self, uid: u32, offer: OfferId) -> Option<&Mount> {
        self.by_offer
            .get(&offer.get())
            .filter(|mount| mount.uid == uid)
    }

    /// Take the mount `offer` names out, with the processes it was the last
    /// to be tied to: those no longer to be watched.
    pub fn remove(&mut self, offer: OfferId) -> Option<(Mount, Anchors)> {
        let mount = self.by_offer.remove(&offer.get())?;
        self.by_key.remove(&(mount.uid, mount.key));
        let unneeded = self.untie(&mount);
        Some((mount, unneeded))
    }

    /// Stop tying the mount `offer` names to the process that asked for it,
    /// once its offer is proven attached: the process, if this was the last
    /// thing it was watched for.
    pub fn asked(&mut self, offer: OfferId) -> Option<ProcId> {
        let asker = self.by_offer.get_mut(&offer.get())?.asker.take()?;
        self.release(asker, offer).then_some(asker)
    }

    /// Let go every tie `mount` holds, answering the processes no longer
    /// needed.
    fn untie(&mut self, mount: &Mount) -> Anchors {
        let mut unneeded = Anchors::new();
        for anchor in tied(mount) {
            if self.release(anchor, mount.offer) {
                let _ = unneeded.try_push(anchor);
            }
        }
        unneeded
    }

    /// Let go one tie of `offer` to `anchor`, answering whether it was the
    /// last of the process's.
    fn release(&mut self, anchor: ProcId, offer: OfferId) -> bool {
        let Some(tied) = self.anchors.get_mut(&anchor) else {
            return false;
        };
        if let Some(at) = tied.iter().position(|&held| held == offer) {
            tied.swap_remove(at);
        }
        if !tied.is_empty() {
            return false;
        }
        self.anchors.remove(&anchor);
        true
    }

    /// The offers of the mounts tied to the process `anchor` that `pick`
    /// chooses, each once, found among its ties alone: a principal's most at a
    /// time, so a full answer may leave more.
    pub fn picked(
        &self,
        anchor: ProcId,
        pick: impl Fn(&Mount) -> bool,
    ) -> ArrayVec<OfferId, MOUNTS_MAX> {
        let mut picked = ArrayVec::new();
        let ties = self.anchors.get(&anchor).map_or(&[][..], Vec::as_slice);
        for &offer in ties {
            let chosen =
                !picked.contains(&offer) && self.by_offer.get(&offer.get()).is_some_and(&pick);
            if chosen && picked.try_push(offer).is_err() {
                break;
            }
        }
        picked
    }

    /// The entries of `uid`'s mounts, in offer order, each connection
    /// standing as `state` says.
    ///
    /// # Errors
    ///
    /// [`NoRoom`] when no room can be had for them.
    pub fn entries(
        &self,
        uid: u32,
        state: impl Fn(&Mount) -> MountState,
    ) -> Result<Vec<MountEntry<'_>>, NoRoom> {
        let mut entries = Vec::new();
        for mount in self.by_offer.values().filter(|mount| mount.uid == uid) {
            entries.try_reserve(1).map_err(|_| NoRoom)?;
            entries.push(mount.entry(state(mount)));
        }
        entries.sort_unstable_by_key(|entry| entry.offer);
        Ok(entries)
    }

    /// The mount `offer` names.
    #[must_use]
    pub fn get(&self, offer: OfferId) -> Option<&Mount> {
        self.by_offer.get(&offer.get())
    }

    /// Whether any mount is tied to the process `anchor`.
    #[cfg(test)]
    #[must_use]
    pub fn watches(&self, anchor: ProcId) -> bool {
        self.anchors.contains_key(&anchor)
    }
}

/// The processes `mount` is tied to: its session's anchor, and while it has
/// one, its asker.
fn tied(mount: &Mount) -> Anchors {
    let mut ties = Anchors::new();
    for anchor in core::iter::once(mount.session).chain(mount.asker) {
        let _ = ties.try_push(anchor);
    }
    ties
}

#[cfg(test)]
mod tests {
    use super::*;

    use tairix_collections::SlotMap;

    fn process(byte: u8) -> ProcId {
        ProcId::from_raw([byte; 16])
    }

    fn asked(offer: u64, uid: u32, session: u8, asker: u8, share: &str) -> Mount {
        Mount {
            asker: Some(process(asker)),
            ..mount(offer, uid, session, share)
        }
    }

    fn mount(offer: u64, uid: u32, session: u8, share: &str) -> Mount {
        Mount {
            offer: OfferId::new(offer).expect("not zero"),
            uid,
            session: process(session),
            asker: None,
            conn: SlotMap::<ConnId, ()>::new()
                .try_insert(())
                .expect("an empty table takes one"),
            key: volume_key(b"tairix test peer", share),
            host: String::from("nas.example"),
            share: ArrayString::try_from(share).expect("fits"),
            read_only: false,
        }
    }

    #[test]
    fn a_share_s_key_follows_its_server_and_its_name_folded() {
        let key = volume_key(b"tairix test peer", "Media");
        assert_eq!(key, volume_key(b"tairix test peer", "MEDIA"));
        assert_ne!(key, volume_key(b"tairix test peer", "Music"));
        assert_ne!(key, volume_key(b"another server!!", "Media"));
    }

    fn anchors(bytes: &[u8]) -> Anchors {
        let mut anchors = Anchors::new();
        for &byte in bytes {
            anchors.try_push(process(byte)).expect("two at most");
        }
        anchors
    }

    #[test]
    fn a_session_is_watched_from_its_first_mount_to_its_last() {
        let mut mounts = Mounts::new();
        assert_eq!(mounts.add(mount(1, 1000, 1, "a")), Ok(anchors(&[1])));
        assert_eq!(mounts.add(mount(2, 1000, 1, "b")), Ok(anchors(&[])));
        assert_eq!(mounts.add(mount(3, 1001, 2, "a")), Ok(anchors(&[2])));
        assert_eq!(
            mounts.add(mount(3, 1001, 2, "c")),
            Err(NoRoom),
            "an offer twice"
        );
        assert!(mounts.watches(process(1)));
        let first = OfferId::new(1).expect("not zero");
        assert!(mounts.owned(1001, first).is_none(), "another's mount");
        assert!(mounts.owned(1000, first).is_some());
        assert_eq!(
            mounts.remove(first).map(|(_, last)| last),
            Some(anchors(&[]))
        );
        assert!(mounts.watches(process(1)));
        let second = OfferId::new(2).expect("not zero");
        assert_eq!(
            mounts.remove(second).map(|(_, last)| last),
            Some(anchors(&[1]))
        );
        assert!(!mounts.watches(process(1)));
        assert!(mounts.remove(second).is_none());
    }

    #[test]
    fn an_asker_is_watched_until_each_offer_it_asked_for_is_settled() {
        let mut mounts = Mounts::new();
        assert_eq!(mounts.add(asked(1, 1000, 1, 9, "a")), Ok(anchors(&[1, 9])));
        assert_eq!(mounts.add(asked(2, 1000, 1, 9, "b")), Ok(anchors(&[])));
        let (first, second) = (
            OfferId::new(1).expect("not zero"),
            OfferId::new(2).expect("not zero"),
        );
        assert_eq!(mounts.asked(first), None, "still asked for the second");
        assert_eq!(mounts.asked(first), None, "settled once");
        assert!(mounts.watches(process(9)));
        assert_eq!(mounts.asked(second), Some(process(9)));
        assert!(!mounts.watches(process(9)));
        assert!(mounts.watches(process(1)), "the session still holds them");
        assert_eq!(
            mounts.remove(second).map(|(_, last)| last),
            Some(anchors(&[]))
        );
        assert_eq!(
            mounts.remove(first).map(|(_, last)| last),
            Some(anchors(&[1]))
        );
        assert_eq!(mounts.asked(first), None, "a mount gone asks nothing");
    }

    #[test]
    fn an_asker_that_is_its_own_session_is_tied_twice_and_watched_once() {
        let mut mounts = Mounts::new();
        assert_eq!(mounts.add(asked(1, 1000, 5, 5, "a")), Ok(anchors(&[5])));
        assert_eq!(
            &*mounts.picked(process(5), |_| true),
            &[OfferId::new(1).expect("not zero")],
            "picked once, tied twice"
        );
        let first = OfferId::new(1).expect("not zero");
        assert_eq!(mounts.asked(first), None, "the session holds it on");
        assert!(mounts.watches(process(5)));
        assert_eq!(
            mounts.remove(first).map(|(_, last)| last),
            Some(anchors(&[5]))
        );
        assert!(!mounts.watches(process(5)));
    }

    #[test]
    fn a_mount_unwatched_on_its_removal_lets_go_its_asker_too() {
        let mut mounts = Mounts::new();
        assert_eq!(mounts.add(asked(1, 1000, 1, 9, "a")), Ok(anchors(&[1, 9])));
        let first = OfferId::new(1).expect("not zero");
        assert_eq!(
            mounts.remove(first).map(|(_, last)| last),
            Some(anchors(&[1, 9]))
        );
        assert!(!mounts.watches(process(1)) && !mounts.watches(process(9)));
    }

    /// A process's end looks only at the mounts tied to it, however many
    /// others there are.
    #[test]
    fn a_pick_looks_only_at_the_mounts_tied_to_its_process() {
        let mut mounts = Mounts::new();
        for offer in 1..=20 {
            let share = alloc::format!("s{offer}");
            assert!(mounts.add(mount(offer, 1000, 1, &share)).is_ok());
        }
        assert!(mounts.add(asked(21, 1001, 2, 9, "mine")).is_ok());
        let looked = core::cell::Cell::new(0);
        let picked = mounts.picked(process(9), |_| {
            looked.set(looked.get() + 1);
            true
        });
        assert_eq!(&*picked, &[OfferId::new(21).expect("not zero")]);
        assert_eq!(looked.get(), 1, "none of the twenty others looked at");
    }

    #[test]
    fn a_principal_lists_only_its_own_mounts_in_offer_order() {
        let mut mounts = Mounts::new();
        for (offer, uid, share) in [(9, 1000, "z"), (4, 1001, "y"), (2, 1000, "x")] {
            assert!(mounts.add(mount(offer, uid, 1, share)).is_ok());
        }
        let entries = mounts
            .entries(1000, |mount| {
                if mount.offer.get() == 9 {
                    MountState::Lost
                } else {
                    MountState::Serving
                }
            })
            .expect("room");
        let shares: Vec<(&str, MountState)> = entries
            .iter()
            .map(|entry| (entry.share, entry.state))
            .collect();
        assert_eq!(
            shares,
            [("x", MountState::Serving), ("z", MountState::Lost)],
            "each as its connection stands"
        );
        assert!(mounts.holds(1000, &volume_key(b"tairix test peer", "X")));
        assert!(!mounts.holds(1001, &volume_key(b"tairix test peer", "x")));
        let theirs = mounts.picked(process(1), |mount| mount.uid == 1001);
        assert_eq!(&*theirs, &[OfferId::new(4).expect("not zero")]);
        assert!(
            mounts.picked(process(2), |_| true).is_empty(),
            "nothing tied to it"
        );
    }
}
