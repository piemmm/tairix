//! The grant table held to a plain list of the same grants, and what each
//! question looks at held to what it asks of.

extern crate std;

use core::cell::Cell;
use std::vec::Vec;

use tairix_abi::hwlink::{LinkDuty, LinkRequest, LinkRole};
use tairix_abi::ShareTerms;
use tairix_fuzzseed::Prng;

use super::*;

/// The processes that delegate here.
const GRANTORS: [Option<ProcId>; 3] = [
    None,
    Some(ProcId::from_raw([1; PROC_ID_LEN])),
    Some(ProcId::from_raw([2; PROC_ID_LEN])),
];

/// One of a few ids each naming a node, a region, and an endpoint a request
/// line may name too.
fn some_id(rng: &mut Prng) -> u32 {
    u32::try_from(rng.below(4)).unwrap()
}

fn endpoint(id: u32) -> u64 {
    LinkRole::Dma.endpoints().endpoint(id)
}

/// One of a few resources of every kind a process is granted, many covering
/// others.
fn resource(rng: &mut Prng) -> HwResource {
    let id = some_id(rng);
    let at = u64::from(id);
    match rng.below(9) {
        0 | 1 => HwResource::shared_on(at, ShareTerms::ALL[rng.below(3)]),
        2 => HwResource::endpoint(endpoint(id)),
        3 => HwResource::request(&LinkRequest::new(endpoint(id), 0, &[], b"tx").unwrap()),
        4 => HwResource::duty(&LinkDuty::new(endpoint(id), None).unwrap()),
        5 => HwResource::mmio(0x1000 * at, 0x1000 << rng.below(2)),
        6 => HwResource::bus_window(0x1000 * at, 0x3000, 0),
        7 => HwResource::irq(at, 1 + rng.below(2) as u64),
        _ => HwResource::port(at, 1 + rng.below(2) as u64),
    }
}

/// What a table and a plain list of its grants are asked alike.
#[derive(Default)]
struct Pair {
    table: TaskGrants,
    plain: Vec<(u64, Grant)>,
}

impl Pair {
    fn mint(&mut self, grant: Grant) {
        let handle = self.table.mint(grant).unwrap();
        let repeat = self.plain.iter_mut().find(|(_, held)| {
            held.grantor == grant.grantor && held.live() == Some(&grant.resource)
        });
        match repeat {
            Some((held_at, held)) => {
                assert_eq!(handle, *held_at, "a repeat is the grant held");
                if grant.origin.is_none() {
                    held.origin = None;
                }
            }
            None => self.plain.push((handle, grant)),
        }
    }

    /// Whether `taken` of the live grants are those `wanted` takes, in any
    /// order.
    fn alike<'a>(&self, taken: impl Iterator<Item = &'a Grant>, wanted: impl Fn(&Grant) -> bool) {
        let mut taken: Vec<_> = taken.copied().map(shown).collect();
        let live = self.plain.iter().filter(|(_, grant)| !grant.revoked);
        let mut plain: Vec<_> = live
            .filter(|(_, grant)| wanted(grant))
            .map(|&(_, grant)| shown(grant))
            .collect();
        taken.sort_unstable();
        plain.sort_unstable();
        assert_eq!(taken, plain);
    }

    fn agree(&self, asked: &HwResource) {
        let held: Vec<_> = self
            .table
            .since(0)
            .map(|(at, &grant)| (at, grant))
            .collect();
        assert!(held == self.plain, "the same grants in the same order");
        let named = self.table.index.places.len();
        assert_eq!(named, held.len(), "each stands in one place");
        let delegated = held
            .iter()
            .filter(|(_, grant)| Index::delegator(grant).is_some());
        assert_eq!(self.table.index.delegated.len(), delegated.count());
        self.alike(self.table.covering(asked), |held| {
            held.resource.covers(asked)
        });
        let kind = asked.kind().unwrap();
        self.alike(self.table.of_kind(kind), |held| {
            held.resource.kind() == Some(kind)
        });
        let region = asked.base();
        self.alike(self.table.of_region(region), |held| {
            held.region() == Some(region)
        });
        let id = |kind| matches!(kind, HwResourceKind::Shared | HwResourceKind::Endpoint);
        self.alike(self.table.beside_ids(), |held| {
            held.resource.kind().is_some_and(|kind| !id(kind))
        });
    }
}

/// A grant as something to sort.
fn shown(grant: Grant) -> ([u8; HwResource::WIRE_LEN], Option<u32>, Option<ProcId>) {
    (grant.resource.to_le_bytes(), grant.origin, grant.grantor)
}

/// Whatever is minted, taken out or revoked, the table answers as a list
/// searched from end to end does.
#[test]
fn the_table_answers_as_a_plain_list_of_its_grants_does() {
    const SEEDS: u64 = if cfg!(miri) { 1 } else { 60 };
    const STEPS: u32 = if cfg!(miri) { 80 } else { 400 };
    for seed in 0..SEEDS {
        let mut rng = Prng::new(seed);
        let mut pair = Pair::default();
        for _ in 0..STEPS {
            let id = some_id(&mut rng);
            match rng.below(12) {
                0..=6 => {
                    let origin = (rng.below(3) == 0).then(|| some_id(&mut rng));
                    let grantor = GRANTORS[rng.below(GRANTORS.len())];
                    let grant = Grant {
                        resource: resource(&mut rng),
                        origin,
                        grantor,
                        revoked: false,
                    };
                    pair.mint(grant);
                }
                7 if !pair.plain.is_empty() => {
                    let (handle, grant) = pair.plain.remove(rng.below(pair.plain.len()));
                    assert!(pair.table.remove(handle) == Some(grant));
                    assert!(pair.table.remove(handle).is_none(), "once");
                }
                8 => {
                    let revoked = pair.table.revoke(|origin| origin == id);
                    let mut plain = 0;
                    for (_, grant) in &mut pair.plain {
                        if grant.origin == Some(id) && !grant.revoked {
                            grant.revoked = true;
                            plain += 1;
                        }
                    }
                    assert_eq!(revoked, plain);
                }
                9 => {
                    let doomed = |held: u64| held == endpoint(id);
                    let before = pair.plain.len();
                    pair.plain.retain(|(_, grant)| {
                        grant.resource.kind() != Some(HwResourceKind::Endpoint)
                            || !doomed(grant.resource.base())
                    });
                    let went = before - pair.plain.len();
                    assert_eq!(pair.table.drop_endpoints(doomed), went);
                }
                10 => {
                    let live = |region: u64| region != u64::from(id);
                    let before = pair.plain.len();
                    pair.plain
                        .retain(|(_, grant)| grant.region().is_none_or(live));
                    let went = before - pair.plain.len();
                    assert_eq!(pair.table.drop_released(live), went);
                    assert!(!pair.table.wants_sweep(), "just swept");
                }
                _ => {
                    let went = pair.table.retain(|grant| !grant.revoked);
                    let before = pair.plain.len();
                    pair.plain.retain(|(_, grant)| !grant.revoked);
                    assert_eq!(went, before - pair.plain.len());
                }
            }
            pair.agree(&resource(&mut rng));
        }
    }
}

/// How many regions a crowded table holds: more than twice a delegator's bound.
const CROWD: usize = if cfg!(miri) { 200 } else { 1000 };

/// A holder of a crowd of regions, half of them delegated by one process.
fn crowded() -> TaskGrants {
    let mut table = TaskGrants::default();
    for id in 0..CROWD {
        let grant = Grant {
            resource: HwResource::shared(id as u64),
            origin: None,
            grantor: GRANTORS[id % 2],
            revoked: false,
        };
        table.mint(grant).unwrap();
    }
    table
}

/// What a mint, a delegation or a call asks of a region is answered by the
/// grants of that region, however many others are held: every process waits for
/// the lock they are looked at under.
#[test]
fn a_question_of_one_region_looks_at_no_other() {
    let table = crowded();
    for wanted in [HwResource::shared(100), HwResource::endpoint(100)] {
        let looked_at = table.standing(covering(&wanted).into_iter().flatten());
        let held = usize::from(wanted.kind() == Some(HwResourceKind::Shared));
        assert_eq!(looked_at.count(), held);
    }
    assert_eq!(table.beside_ids().count(), 0);
    assert_eq!(table.of_kind(HwResourceKind::Irq).count(), 0);
}

/// A process at its bound with a recipient is refused by looking at as many of
/// the regions it delegated as the bound allows, and one that is not, at its own
/// alone; those released are given up as they are met.
#[test]
fn room_for_a_delegation_is_found_among_its_delegators_own() {
    let mut table = crowded();
    let looks = Cell::new(0);
    let live = |region: u64| {
        looks.set(looks.get() + 1);
        region != 1
    };
    let [_, Some(many), Some(few)] = GRANTORS else {
        unreachable!("two of the three delegate");
    };
    let wanted = HwResource::shared(5000);
    assert_eq!(
        table.make_room(many, &wanted, live),
        Err(Errno::LimitExceeded)
    );
    assert_eq!(looks.take(), tairix_abi::SHM_GRANT_TO_MAX + 1);
    assert_eq!(table.len(), CROWD - 1, "the released one went");
    assert_eq!(table.make_room(few, &wanted, live), Ok(()));
    assert_eq!(looks.take(), 0);
    let held = HwResource::shared(3);
    assert_eq!(table.make_room(many, &held, live), Ok(()), "a repeat");
    assert_eq!(looks.take(), 0);
}

/// A grant the heap has no room for is filed nowhere, whichever of the places
/// it stands in the heap refuses, however many are held.
#[test]
fn a_grant_the_heap_refuses_changes_nothing() {
    let mut table = TaskGrants::default();
    for held in 0..CROWD {
        let id = held as u64;
        let grant = Grant {
            resource: HwResource::shared(id),
            origin: None,
            grantor: GRANTORS[1],
            revoked: false,
        };
        let minted = crate::test_alloc::past_each_refusal(&Err(Errno::OutOfMemory), || {
            let filed = (table.index.places.len(), table.index.delegated.len());
            assert_eq!((table.len(), filed), (held, (held, held)));
            table.mint(grant)
        });
        assert_eq!(minted, Ok(id + 1));
    }
}
