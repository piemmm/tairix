use alloc::vec;
use alloc::vec::Vec;

use super::*;

#[test]
fn small_workgroups_share_a_batch_and_large_ones_take_whole_batches() {
    let packed = |size| Packing::of(size, false).map(|p| (p.groups, p.batches));
    assert_eq!(packed(1), Some((16, 1)));
    assert_eq!(packed(8), Some((2, 1)));
    assert_eq!(packed(12), Some((1, 1)));
    assert_eq!(packed(16), Some((1, 1)));
    assert_eq!(packed(17), Some((1, 2)));
    assert_eq!(packed(256), Some((1, 16)));
    assert_eq!(packed(0), None);
    assert_eq!(packed(257), None);
}

#[test]
fn workgroups_kept_apart_take_whole_batches_whatever_their_size() {
    for size in 1..=MAX_WORKGROUP_INVOCATIONS {
        let apart = Packing::of(size, true).expect("packed");
        assert_eq!((apart.groups, apart.batches), (1, size.div_ceil(LANES)));
        assert_eq!(apart.batches(3), 3 * u64::from(size.div_ceil(LANES)));
        // The rest never share one.
        let shared = Packing::of(size, false).expect("packed");
        assert_eq!(apart == shared, shared.groups == 1, "{size}");
    }
    assert_eq!(Packing::of(5, true).map(Packing::config), Some(0x105));
}

#[test]
fn a_part_supergroup_takes_only_the_batches_its_lanes_fill() {
    let batches = |size, workgroups| Packing::of(size, false).map(|p| p.batches(workgroups));
    assert_eq!(batches(12, 5), Some(5));
    assert_eq!(batches(8, 5), Some(3));
    assert_eq!(batches(1, 17), Some(2));
    assert_eq!(batches(5, 7), Some(3));
    assert_eq!(batches(20, 3), Some(6));
    assert_eq!(batches(1, 0), Some(0));
}

#[test]
fn the_configuration_word_states_sixteen_workgroups_and_256_invocations_as_zero() {
    let config = |size| Packing::of(size, false).map(Packing::config);
    assert_eq!(config(8), Some(0x208));
    assert_eq!(config(1), Some(0x001));
    assert_eq!(config(256), Some(0xf100));
    assert_eq!(config(48), Some(0x2130));
}

#[test]
fn the_most_a_job_holds_is_exactly_what_its_batch_limit_allows() {
    for size in 1..=MAX_WORKGROUP_INVOCATIONS {
        let Some(packing) = Packing::of(size, false) else {
            panic!("{size} invocations packed");
        };
        for limit in [MAX_JOB_BATCHES, 1, 7, 100] {
            let most = packing.most(limit, None);
            if most > 0 {
                assert!(packing.batches(most) <= limit, "{size} in {limit}");
            }
            assert!(packing.batches(most + 1) > limit, "{size} in {limit}");
        }
    }
}

/// Workgroup memory gives a job the slots its budget fills, never fewer than
/// the core holds workgroups at once, and a job no more workgroups than
/// slots.
#[test]
fn a_job_of_workgroups_taking_memory_holds_no_more_than_its_slots() {
    let packed = |size| Packing::of(size, false).expect("packed");
    let (one, two, wide) = (packed(1), packed(2), packed(64));
    assert_eq!(one.slots(0), None, "no memory, no slots");
    assert_eq!(one.slots(4), Some(WORKGROUP_MEMORY_BYTES / 4));
    assert_eq!(wide.slots(1024), Some(1024));
    // Sixteen supergroups held, of sixteen workgroups and of eight, past
    // what the budget fills; of one, short of it.
    assert_eq!(one.slots(16 << 10), Some(256));
    assert_eq!(two.slots(16 << 10), Some(128));
    assert_eq!(wide.slots(16 << 10), Some(64));
    assert_eq!(wide.most(MAX_JOB_BATCHES, Some(64)), 64);
    assert_eq!(wide.most(8, Some(64)), 2, "the batch limit binds first");
    assert_eq!(one.most(4, None), 64);
}

fn slabs(counts: [u32; 3], most: u64) -> Vec<Slab> {
    Slabs::new(counts, most).map_or_else(Vec::new, Iterator::collect)
}

#[test]
fn a_grid_a_job_holds_is_one_slab() {
    assert_eq!(
        slabs([3, 4, 5], 60),
        [Slab {
            counts: [3, 4, 5],
            first: [0, 0, 0],
        }]
    );
}

#[test]
fn a_grid_too_large_is_cut_into_planes_along_z() {
    let cut = slabs([3, 4, 5], 25);
    let firsts: Vec<_> = cut.iter().map(|slab| slab.first).collect();
    let counts: Vec<_> = cut.iter().map(|slab| slab.counts).collect();
    assert_eq!(firsts, [[0, 0, 0], [0, 0, 2], [0, 0, 4]]);
    assert_eq!(counts, [[3, 4, 2], [3, 4, 2], [3, 4, 1]]);
}

#[test]
fn a_plane_too_large_is_cut_into_rows_along_y() {
    let cut = slabs([3, 5, 2], 7);
    let firsts: Vec<_> = cut.iter().map(|slab| slab.first).collect();
    assert_eq!(
        firsts,
        [
            [0, 0, 0],
            [0, 2, 0],
            [0, 4, 0],
            [0, 0, 1],
            [0, 2, 1],
            [0, 4, 1]
        ]
    );
    assert!(cut
        .iter()
        .all(|slab| slab.counts[0] == 3 && slab.counts[2] == 1));
    let rows: Vec<_> = cut.iter().map(|slab| slab.counts[1]).collect();
    assert_eq!(rows, [2, 2, 1, 2, 2, 1]);
}

#[test]
fn a_row_too_long_is_cut_into_runs_along_x() {
    let cut = slabs([7, 2, 1], 3);
    let firsts: Vec<_> = cut.iter().map(|slab| slab.first).collect();
    let counts: Vec<_> = cut.iter().map(|slab| slab.counts).collect();
    assert_eq!(
        firsts,
        [
            [0, 0, 0],
            [3, 0, 0],
            [6, 0, 0],
            [0, 1, 0],
            [3, 1, 0],
            [6, 1, 0]
        ]
    );
    assert_eq!(
        counts,
        [
            [3, 1, 1],
            [3, 1, 1],
            [1, 1, 1],
            [3, 1, 1],
            [3, 1, 1],
            [1, 1, 1]
        ]
    );
}

#[test]
fn no_grid_of_no_workgroups_nor_jobs_of_none_is_cut() {
    assert!(Slabs::new([0, 1, 1], 10).is_none());
    assert!(Slabs::new([1, 0, 1], 10).is_none());
    assert!(Slabs::new([1, 1, 0], 10).is_none());
    assert!(Slabs::new([1, 1, 1], 0).is_none());
    assert!(Slabs::new([u32::MAX; 3], MAX_JOB_BATCHES).is_some());
    assert!(Slabs::new([u32::MAX; 3], 1).is_some());
}

/// Every workgroup lands in one slab, and a workgroup's place in its slab
/// as the compiler numbers it — `x + X * (y + Y * z)` over the slab's ids,
/// `X` and `Y` the grid's counts — is below the job's most and its own: the
/// workgroup memory slot no other of the job takes.
#[test]
fn every_workgroup_lands_in_exactly_one_slab_and_a_slot_of_its_own() {
    for (x, y, z) in
        (1..=4).flat_map(|x| (1..=5).flat_map(move |y| (1..=5).map(move |z| (x, y, z))))
    {
        let all = u64::from(x * y * z);
        for most in 1..=all + 1 {
            let mut seen = vec![0u8; (x * y * z) as usize];
            for slab in slabs([x, y, z], most) {
                let [kx, ky, kz] = slab.counts;
                assert!(u64::from(kx * ky * kz) <= most);
                let mut taken = vec![false; usize::try_from(most).expect("small")];
                for (dz, dy, dx) in (0..kz)
                    .flat_map(|dz| (0..ky).flat_map(move |dy| (0..kx).map(move |dx| (dz, dy, dx))))
                {
                    let [wx, wy, wz] = [slab.first[0] + dx, slab.first[1] + dy, slab.first[2] + dz];
                    seen[((wz * y + wy) * x + wx) as usize] += 1;
                    let place = (dx + x * (dy + y * dz)) as usize;
                    assert!(
                        place < taken.len() && !core::mem::replace(&mut taken[place], true),
                        "{x}x{y}x{z} in {most}: {slab:?} places {dx},{dy},{dz} at {place}"
                    );
                }
            }
            assert!(seen.iter().all(|&n| n == 1), "{x}x{y}x{z} in {most}");
        }
    }
}
