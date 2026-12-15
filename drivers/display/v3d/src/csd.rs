//! The compute shader dispatcher's arithmetic: how a program's workgroups are
//! packed into the batches of sixteen lanes a job counts, the workgroup
//! memory a job's workgroups take a slot of each, and how a dispatch too
//! large for one job runs as several, each a slab of its grid. Read from
//! Mesa's V3D drivers (MIT) and the GPL-2.0+ `v3d` driver's register header.

use crate::program::{Threads, LANES, MAX_WORKGROUP_INVOCATIONS};

/// The most workgroups a job runs along an axis: its counts are 16 bits, and
/// one of zero would be read as 65536.
pub const MAX_WORKGROUP_COUNT: u32 = 0xffff;

/// The most batches one job runs: its count is held less one in 32 bits.
pub const MAX_JOB_BATCHES: u64 = 1 << 32;

/// The supergroups the core holds at once.
pub const RESIDENT_SUPERGROUPS: u32 = 16;

/// The workgroup memory a pipeline's slots fill, unless the core holds more
/// workgroups at once: so many slots that a job's fixed cost, an interrupt
/// and a restart, is a small part of its work for workgroups of a KiB or
/// less, and a larger workgroup does more work each.
pub const WORKGROUP_MEMORY_BYTES: u32 = 1 << 20;

/// [`program_config`]'s flag: float operations propagate NaNs, as IEEE has
/// them.
pub const PROPAGATES_NANS: u32 = 1 << 2;
/// [`program_config`]'s flag: the program's first thread switch ends it.
pub const SINGLE_SEGMENT: u32 = 1 << 1;
/// [`program_config`]'s flag: the program runs as four threads, not two.
pub const FOUR_THREADS: u32 = 1 << 0;

/// The job configuration word stating `count` workgroups along an axis, their
/// ids counted from zero.
#[must_use]
pub const fn count_config(count: u32) -> u32 {
    count << 16
}

/// The job configuration word stating the program at `code`, eight-byte
/// aligned, which the flags of how it runs sit beside.
#[must_use]
pub const fn program_config(code: u32, threads: Threads, single_segment: bool) -> u32 {
    let single = if single_segment { SINGLE_SEGMENT } else { 0 };
    let four = match threads {
        Threads::Two => 0,
        Threads::Four => FOUR_THREADS,
    };
    code | PROPAGATES_NANS | single | four
}

/// How workgroups of one size are packed into batches, a supergroup at a
/// time: workgroups smaller than a batch share one, larger ones take whole
/// batches of their own.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Packing {
    size: u32,
    groups: u32,
    batches: u32,
}

impl Packing {
    /// Workgroups of `size` invocations packed, where they are from one to
    /// [`MAX_WORKGROUP_INVOCATIONS`].
    #[must_use]
    pub const fn of(size: u32) -> Option<Self> {
        if size == 0 || size > MAX_WORKGROUP_INVOCATIONS {
            return None;
        }
        let (groups, batches) = if size < LANES {
            (LANES / size, 1)
        } else {
            (1, size.div_ceil(LANES))
        };
        Some(Self {
            size,
            groups,
            batches,
        })
    }

    /// The invocations of each workgroup.
    #[must_use]
    pub const fn size(self) -> u32 {
        self.size
    }

    /// The workgroups a supergroup holds.
    #[must_use]
    pub const fn groups(self) -> u32 {
        self.groups
    }

    /// The batches `workgroups` of them take: whole supergroups, then the
    /// lanes of the part one left.
    #[must_use]
    pub const fn batches(self, workgroups: u64) -> u64 {
        let groups = self.groups as u64;
        let whole = workgroups / groups * self.batches as u64;
        whole + (workgroups % groups * self.size as u64).div_ceil(LANES as u64)
    }

    /// The workgroup memory slots a job is given where each workgroup takes
    /// `bytes`, none where it takes none: what [`WORKGROUP_MEMORY_BYTES`]
    /// holds, never fewer than the core holds workgroups at once. A job holds
    /// no more workgroups than slots, each in the slot of its place in the
    /// job's slab: the payload numbers a workgroup only by its place in its
    /// supergroup, which supergroups held at once share.
    #[must_use]
    pub const fn slots(self, bytes: u32) -> Option<u32> {
        if bytes == 0 {
            return None;
        }
        let resident = RESIDENT_SUPERGROUPS * self.groups;
        let filled = WORKGROUP_MEMORY_BYTES / bytes;
        Some(if filled > resident { filled } else { resident })
    }

    /// The most workgroups one job of at most `limit` batches and `slots` of
    /// workgroup memory holds.
    #[must_use]
    pub fn most(self, limit: u64, slots: Option<u32>) -> u64 {
        let batched = u64::from(self.groups) * (limit / u64::from(self.batches));
        slots.map_or(batched, |slots| batched.min(u64::from(slots)))
    }

    /// The job configuration word stating it: the workgroups a supergroup
    /// holds, sixteen as zero, its batches less one, and the workgroup's
    /// size, 256 as zero.
    #[must_use]
    pub const fn config(self) -> u32 {
        (self.groups & 0xf) << 8 | (self.batches - 1) << 12 | (self.size & 0xff)
    }
}

/// One job of a dispatch: its workgroups along each axis, and the ids of its
/// first.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Slab {
    /// Its workgroups along x, y and z.
    pub counts: [u32; 3],
    /// Its first workgroup's x, y and z.
    pub first: [u32; 3],
}

/// A dispatch's grid cut into slabs of at most a job's workgroups: the whole
/// grid where it fits, else whole planes of it along z, else whole rows along
/// y, else runs of a row along x.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Slabs {
    counts: [u32; 3],
    step: [u32; 3],
    next: Option<[u32; 3]>,
}

impl Slabs {
    /// The slabs of a grid of `counts` holding at most `most` workgroups
    /// each, or `None` for a grid of none or jobs of none.
    #[must_use]
    pub fn new(counts: [u32; 3], most: u64) -> Option<Self> {
        let [x, y, z] = counts.map(u64::from);
        if x == 0 || y == 0 || z == 0 || most == 0 {
            return None;
        }
        let plane = x * y;
        let step = if plane.saturating_mul(z) <= most {
            [x, y, z]
        } else if plane <= most {
            [x, y, most / plane]
        } else if x <= most {
            [x, most / x, 1]
        } else {
            [most, 1, 1]
        };
        Some(Self {
            counts,
            // Each step is at most its axis's count, which is a `u32`.
            step: step.map(|n| u32::try_from(n).unwrap_or(u32::MAX)),
            next: Some([0; 3]),
        })
    }
}

impl Iterator for Slabs {
    type Item = Slab;

    fn next(&mut self) -> Option<Slab> {
        let first = self.next.take()?;
        let mut counts = self.step;
        for ((count, &all), &at) in counts.iter_mut().zip(&self.counts).zip(&first) {
            *count = (*count).min(all - at);
        }
        let mut next = first;
        for ((at, &step), &all) in next.iter_mut().zip(&self.step).zip(&self.counts) {
            let moved = at.saturating_add(step);
            if moved < all {
                *at = moved;
                self.next = Some(next);
                break;
            }
            *at = 0;
        }
        Some(Slab { counts, first })
    }
}

#[cfg(test)]
#[path = "csd_tests.rs"]
mod tests;
