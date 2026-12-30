//! One task's device-resource grants, and where each stands among them.

use tairix_abi::hwtree::{HwResource, HwResourceKind};
use tairix_abi::{Errno, ProcId, PROC_ID_LEN};
use tairix_collections::{OrderedMap, OrderedSet};

use super::mint_handle;

/// One device-resource grant and where its authority comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Grant {
    pub(super) resource: HwResource,
    /// The hardware-tree node whose device the authority reaches, or `None`
    /// for authority no device's removal ends: a region or endpoint its
    /// holder made, or one delegated from such.
    pub(super) origin: Option<u32>,
    /// The process instance that delegated it, or `None` for a grant the
    /// kernel minted its holder: a region or endpoint it made, or its node's.
    pub(super) grantor: Option<ProcId>,
    /// The origin left the tree. A revoked grant authorises nothing; it stays
    /// only until the holder's standing mappings and bindings of it are torn
    /// down, so a revocation can tell which to tear down.
    pub(super) revoked: bool,
}

impl Grant {
    /// The resource, while the grant still authorises it.
    pub(super) fn live(&self) -> Option<&HwResource> {
        (!self.revoked).then_some(&self.resource)
    }

    /// What the grant charged its holder's address space: a DMA context's
    /// tables.
    pub(super) fn charge(&self) -> u64 {
        self.resource.dma_context().map_or(0, |(_, _, bytes)| bytes)
    }

    /// The shared region the grant names, if it names one.
    fn region(&self) -> Option<u64> {
        match self.resource.kind() {
            Some(HwResourceKind::Shared) => Some(self.resource.base()),
            _ => None,
        }
    }
}

/// Where a grant stands among its holder's: the kind and base of what it names,
/// who delegated it, and its handle.
type Place = (u16, u64, Option<ProcId>, u64);

/// The first place of kind `kind`, and the last.
const fn whole(kind: u16) -> (Place, Place) {
    ((kind, 0, None, 0), (kind, u64::MAX, LAST_GRANTOR, u64::MAX))
}

/// The first place and the last of the grants of `kind` at `base`, whoever
/// delegated them.
const fn named(kind: HwResourceKind, base: u64) -> (Place, Place) {
    let kind = kind as u16;
    ((kind, base, None, 0), (kind, base, LAST_GRANTOR, u64::MAX))
}

const LAST_GRANTOR: Option<ProcId> = Some(ProcId::from_raw([u8::MAX; PROC_ID_LEN]));

/// The kinds that name one thing by its id, which any process may hold any
/// number of. They stand together.
const ID_KINDS: [u16; 2] = [
    HwResourceKind::Endpoint as u16,
    HwResourceKind::Shared as u16,
];
const _: () = assert!(ID_KINDS[0] > 0 && ID_KINDS[0] + 1 == ID_KINDS[1]);

/// The grants of every other kind: a device's windows, lines and duties.
const BESIDE_IDS: [(Place, Place); 2] = [
    (whole(0).0, whole(ID_KINDS[0] - 1).1),
    (whole(ID_KINDS[1] + 1).0, whole(u16::MAX).1),
];

/// Where the grants that may cover `wanted` stand, as [`HwResource::covers`]
/// pairs kinds: a region is covered by the same region alone, and an endpoint
/// by itself or a request line to it.
fn covering(wanted: &HwResource) -> [Option<(Place, Place)>; 2] {
    match wanted.kind() {
        Some(kind @ HwResourceKind::Shared) => [Some(named(kind, wanted.base())), None],
        Some(kind @ HwResourceKind::Endpoint) => [
            Some(named(kind, wanted.base())),
            Some(named(HwResourceKind::LinkRequest, wanted.base())),
        ],
        _ => BESIDE_IDS.map(Some),
    }
}

/// Every grant of a table by where it stands, and each delegated region's by
/// who delegated it.
#[derive(Default)]
struct Index {
    places: OrderedSet<Place>,
    delegated: OrderedSet<(ProcId, u64)>,
}

impl Index {
    fn place(grant: &Grant, handle: u64) -> Place {
        let kind = grant.resource.kind().map_or(u16::MAX, |kind| kind as u16);
        (kind, grant.resource.base(), grant.grantor, handle)
    }

    /// The process that delegated the region `grant` names, if one did.
    fn delegator(grant: &Grant) -> Option<ProcId> {
        grant.region().and(grant.grantor)
    }

    /// Make room for `grant`.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when it cannot be had.
    fn try_reserve(&mut self, grant: &Grant) -> Result<(), Errno> {
        let mut had = self.places.try_reserve(1);
        if Self::delegator(grant).is_some() {
            had = had.and_then(|()| self.delegated.try_reserve(1));
        }
        had.map_err(|_| Errno::OutOfMemory)
    }

    /// File `grant`, whose room was made.
    fn insert(&mut self, grant: &Grant, handle: u64) {
        let mut filed = self.places.try_insert(Self::place(grant, handle));
        if let Some(delegator) = Self::delegator(grant) {
            filed = filed.and(self.delegated.try_insert((delegator, handle)));
        }
        debug_assert!(filed.is_ok(), "a grant was filed with no room made for it");
    }

    fn remove(&mut self, grant: &Grant, handle: u64) {
        self.places.remove(&Self::place(grant, handle));
        if let Some(delegator) = Self::delegator(grant) {
            self.delegated.remove(&(delegator, handle));
        }
    }
}

/// One task's device-resource grants: the handles it may pass to
/// `mmio_map`, each naming exactly one granted [`HwResource`].
///
/// Handles are minted per task, monotonically from `1` (handle `0` is the
/// reserved invalid value and is never issued), and are never reused
/// within a task's lifetime — so a stale handle from a reclaimed grant
/// can never alias a later one. The whole record is dropped when the task
/// is withdrawn, so a reused process id starts from an empty grant set and
/// cannot inherit a dead task's windows (fail closed).
///
/// A process may hold any number of regions and endpoints, and be handed any
/// number by others, while one lock guards every process's table: so what a
/// mint, a delegation or a call asks of them is found by name, never by a walk
/// past the rest.
#[derive(Default)]
pub(super) struct TaskGrants {
    /// The next handle value to issue. Starts at `1`; only ever increases,
    /// so handles are unique for the task's whole lifetime.
    next_handle: u64,
    /// The grant behind each issued handle.
    by_handle: OrderedMap<u64, Grant>,
    index: Index,
    /// The region a drawing sandbox was handed at spawn, if this task is one.
    pub(super) spawn_share: Option<SpawnShare>,
    /// How many grants the table held after it was last swept of released
    /// regions.
    swept: usize,
}

/// The grant a drawing sandbox was handed at spawn: what `share_map` maps,
/// once.
#[derive(Clone, Copy)]
pub(super) struct SpawnShare {
    pub(super) handle: u64,
    pub(super) grantor: ProcId,
    pub(super) claimed: bool,
}

impl TaskGrants {
    /// Leave no handle to mint under.
    #[cfg(test)]
    pub(super) fn spend_handles(&mut self) {
        self.next_handle = u64::MAX;
    }

    /// Grant `handle`, revoked or not.
    pub(super) fn get(&self, handle: u64) -> Option<&Grant> {
        self.by_handle.get(&handle)
    }

    /// Every grant minted since `handle`, it included, in handle order.
    pub(super) fn since(&self, handle: u64) -> impl Iterator<Item = (u64, &Grant)> + '_ {
        let grants = self.by_handle.range(handle..);
        grants.map(|(&handle, grant)| (handle, grant))
    }

    pub(super) fn len(&self) -> usize {
        self.by_handle.len()
    }

    /// Mint `grant`, or answer its delegator's live grant of exactly its
    /// resource where there is one: delegation conveys a *set* of authority, so
    /// no donor grows a recipient's table by repeating itself. A repeat matches
    /// on the live resource exactly, never on coverage, and a revoked grant never
    /// absorbs a fresh one.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the entry cannot be allocated, and
    /// [`Errno::OutOfRange`] once the handles are spent; nothing changes either
    /// way.
    pub(super) fn mint(&mut self, grant: Grant) -> Result<u64, Errno> {
        if let Some(handle) = self.repeat_of(grant.grantor, &grant.resource) {
            // Held twice, it lasts as long as its longest-lived source; two
            // node origins keep the first, over-revoking rather than under.
            if grant.origin.is_none() {
                if let Some(held) = self.by_handle.get_mut(&handle) {
                    held.origin = None;
                }
            }
            return Ok(handle);
        }
        self.index.try_reserve(&grant)?;
        let handle = mint_handle(&mut self.next_handle, &mut self.by_handle, grant)?;
        self.index.insert(&grant, handle);
        Ok(handle)
    }

    /// `grantor`'s live grant of exactly `resource`.
    fn repeat_of(&self, grantor: Option<ProcId>, resource: &HwResource) -> Option<u64> {
        let (kind, base) = (resource.kind()? as u16, resource.base());
        let places = (kind, base, grantor, 0)..=(kind, base, grantor, u64::MAX);
        self.index
            .places
            .range(places)
            .map(|&(.., handle)| handle)
            .find(|&handle| {
                self.get(handle)
                    .is_some_and(|held| held.live() == Some(resource))
            })
    }

    /// Take grant `handle` out, revoked or not.
    pub(super) fn remove(&mut self, handle: u64) -> Option<Grant> {
        let grant = self.by_handle.remove(&handle)?;
        self.index.remove(&grant, handle);
        Some(grant)
    }

    /// Keep only the grants `keep` accepts, answering how many went.
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&Grant) -> bool) -> usize {
        let before = self.by_handle.len();
        let index = &mut self.index;
        self.by_handle.retain(|&handle, grant| {
            let kept = keep(grant);
            if !kept {
                index.remove(grant, handle);
            }
            kept
        });
        before - self.by_handle.len()
    }

    /// Revoke every live grant whose origin `gone` names, answering how many it
    /// did.
    pub(super) fn revoke(&mut self, gone: impl Fn(u32) -> bool) -> usize {
        let mut revoked = 0;
        for grant in self.by_handle.values_mut() {
            if !grant.revoked && grant.origin.is_some_and(&gone) {
                grant.revoked = true;
                revoked += 1;
            }
        }
        revoked
    }

    /// The live grants standing in `places`.
    fn standing<'a>(
        &'a self,
        places: impl IntoIterator<Item = (Place, Place), IntoIter: 'a>,
    ) -> impl Iterator<Item = &'a Grant> + 'a {
        places
            .into_iter()
            .flat_map(|(first, last)| self.index.places.range(first..=last))
            .filter_map(|&(.., handle)| self.get(handle))
            .filter(|grant| !grant.revoked)
    }

    /// The live grants covering `wanted` ([`HwResource::covers`]).
    pub(super) fn covering<'a>(
        &'a self,
        wanted: &'a HwResource,
    ) -> impl Iterator<Item = &'a Grant> + 'a {
        self.standing(covering(wanted).into_iter().flatten())
            .filter(|grant| grant.resource.covers(wanted))
    }

    /// The live grants of shared region `region`, on whatever terms.
    pub(super) fn of_region(&self, region: u64) -> impl Iterator<Item = &Grant> + '_ {
        self.standing([named(HwResourceKind::Shared, region)])
    }

    /// The live grants of `kind`.
    pub(super) fn of_kind(&self, kind: HwResourceKind) -> impl Iterator<Item = &Grant> + '_ {
        self.standing([whole(kind as u16)])
    }

    /// The live grants of a device's windows, lines and duties: all but regions
    /// and endpoints.
    pub(super) fn beside_ids(&self) -> impl Iterator<Item = &Grant> + '_ {
        self.standing(BESIDE_IDS)
    }

    /// Drop the grant of every endpoint `doomed` names, answering how many went.
    pub(super) fn drop_endpoints(&mut self, doomed: impl Fn(u64) -> bool) -> usize {
        let (mut next, last) = whole(HwResourceKind::Endpoint as u16);
        let mut dropped = 0;
        while let Some(&place) = self.index.places.range(next..=last).next() {
            let (kind, base, grantor, handle) = place;
            if doomed(base) && self.remove(handle).is_some() {
                dropped += 1;
            }
            next = (kind, base, grantor, handle.saturating_add(1));
        }
        dropped
    }

    /// Whether the table has doubled since it was last swept of the grants of
    /// released regions.
    pub(super) fn wants_sweep(&self) -> bool {
        self.by_handle.len() > self.swept.saturating_mul(2)
    }

    /// Drop every grant of a shared region `region_live` reports released,
    /// returning how many went.
    pub(super) fn drop_released(&mut self, region_live: impl Fn(u64) -> bool) -> usize {
        let released = self.retain(|grant| grant.region().is_none_or(&region_live));
        self.swept = self.by_handle.len();
        released
    }

    /// Make room for one more region `grantor` delegates here, giving up those
    /// it delegated that `region_live` reports released, or refuse it at
    /// [`tairix_abi::SHM_GRANT_TO_MAX`]. A repeat of a grant held needs none.
    ///
    /// # Errors
    ///
    /// [`Errno::LimitExceeded`] at the bound, found by looking at no more live
    /// grants than it allows.
    pub(super) fn make_room(
        &mut self,
        grantor: ProcId,
        wanted: &HwResource,
        region_live: impl Fn(u64) -> bool,
    ) -> Result<(), Errno> {
        if self.repeat_of(Some(grantor), wanted).is_some() {
            return Ok(());
        }
        let (mut held, mut next) = (0, 0);
        while held < tairix_abi::SHM_GRANT_TO_MAX {
            let theirs = (grantor, next)..=(grantor, u64::MAX);
            let Some(&(_, handle)) = self.index.delegated.range(theirs).next() else {
                return Ok(());
            };
            if self
                .get(handle)
                .and_then(Grant::region)
                .is_some_and(&region_live)
            {
                held += 1;
            } else {
                self.remove(handle);
            }
            next = handle.saturating_add(1);
        }
        Err(Errno::LimitExceeded)
    }
}

#[cfg(test)]
#[path = "grants_tests.rs"]
mod tests;
