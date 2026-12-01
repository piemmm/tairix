//! Pure, host-tested validation and ordering of the CPU list a boot
//! path discovers from its platform source (device-tree `/cpus`, ACPI
//! MADT), producing the dense-`CpuId` → hardware-affinity map the arch
//! handle is built over.
//!
//! Dense ids are positional: entry `0` is the boot CPU, entries
//! `1..n` are the secondaries in discovery order. The kernel core, the
//! scheduler, and the per-CPU storages all index by these dense ids, so
//! the list must be **valid before anything is sized from it** — this
//! module is where a malformed inventory fails closed to a single-CPU
//! boot instead of poisoning every per-CPU table downstream.

use alloc::vec::Vec;

/// Failure to construct a dense CPU topology from firmware discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuTopologyError {
    /// Temporary storage for validation or the result could not be allocated.
    AllocationFailed,
    /// The discovered count cannot be represented by the kernel's CPU id.
    TooManyCpus,
}

fn reserve<T>(slots: &mut Vec<T>, count: usize) -> Result<(), CpuTopologyError> {
    slots
        .try_reserve_exact(count)
        .map_err(|_| CpuTopologyError::AllocationFailed)
}

fn boot_only<T>(boot_affinity: T) -> Result<Vec<T>, CpuTopologyError> {
    let mut ordered = Vec::new();
    reserve(&mut ordered, 1)?;
    ordered.push(boot_affinity);
    Ok(ordered)
}

/// Validate the discovered CPU affinity list and order it with the
/// running boot CPU first, returning the dense-id → affinity map.
///
/// * The boot CPU (identified by `boot_affinity`, the value the running
///   core reads from its own identity register) is moved to dense id
///   `0`; the remaining CPUs keep their discovery order.
/// * A list that cannot be trusted fails closed to just the boot CPU:
///   an empty discovery, a duplicate affinity (two CPUs cannot share
///   one), or a list that does not contain the running core at all (a
///   tree describing some *other* machine must not size this one's
///   bring-up).
pub fn order_cpus<T: Copy + Ord>(
    discovered: &[T],
    boot_affinity: T,
) -> Result<Vec<T>, CpuTopologyError> {
    if u32::try_from(discovered.len()).is_err() {
        return Err(CpuTopologyError::TooManyCpus);
    }
    if discovered.is_empty() {
        return boot_only(boot_affinity);
    }
    let Some(boot_index) = discovered.iter().position(|&a| a == boot_affinity) else {
        return boot_only(boot_affinity);
    };
    let mut sorted = Vec::new();
    reserve(&mut sorted, discovered.len())?;
    sorted.extend_from_slice(discovered);
    sorted.sort_unstable();
    if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
        return boot_only(boot_affinity);
    }
    let mut ordered = Vec::new();
    reserve(&mut ordered, discovered.len())?;
    ordered.push(boot_affinity);
    ordered.extend(
        discovered
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != boot_index)
            .map(|(_, &a)| a),
    );
    Ok(ordered)
}

/// A per-CPU table of `count` default slots, kept for the kernel's life:
/// the backing every per-CPU slice a port publishes is sized from the
/// discovered CPUs with. `None` when the heap cannot give it.
#[must_use]
pub fn per_cpu_slots<T: Default + 'static>(count: usize) -> Option<&'static [T]> {
    let mut slots = Vec::new();
    slots.try_reserve_exact(count).ok()?;
    slots.resize_with(count, T::default);
    Some(tairix_kernel_core::forever(slots.into_boxed_slice()))
}

/// Publish one-shots for `cpu_count` CPUs, kept for the kernel's life, to
/// `port`.
///
/// # Errors
///
/// No memory for them, or `port`'s published already: set once per boot.
pub fn publish_one_shots(
    port: &tairix_arch_api::wakeup::PortOneShots,
    cpu_count: u32,
) -> Result<(), &'static str> {
    let slots = usize::try_from(cpu_count.max(1))
        .ok()
        .and_then(per_cpu_slots)
        .ok_or("no memory for the per-CPU timers")?;
    port.register(slots)
        .map(drop)
        .map_err(|_| "the per-CPU timers were registered already")
}

/// A per-CPU table of `count` all-zero `T`, kept for the kernel's life and
/// zeroed in place in the heap, never built on the stack: what a table of
/// whole secondary kernel stacks needs, whose slots the boot stack could not
/// hold. `None` when the heap cannot give it.
///
/// # Safety
///
/// All-zero bytes must be a valid `T`.
#[must_use]
pub unsafe fn zeroed_per_cpu_slots<T: 'static>(count: usize) -> Option<&'static [T]> {
    // Reserving as `Vec<T>` makes the slots' alignment a property of the
    // allocation itself rather than of a byte-pointer cast.
    let mut slots: Vec<T> = Vec::new();
    slots.try_reserve_exact(count).ok()?;
    let spare = slots.spare_capacity_mut();
    let spare_bytes = core::mem::size_of_val(spare);
    // SAFETY: the pointer and length describe exactly `slots`' own
    // uninitialised capacity, which the reservation made at least `count`
    // slots long, and the caller vouches all-zero bytes are a valid `T`, so
    // zeroing it initialises every slot `set_len` exposes.
    unsafe {
        core::ptr::write_bytes(spare.as_mut_ptr().cast::<u8>(), 0, spare_bytes);
        slots.set_len(count);
    }
    Some(tairix_kernel_core::forever(slots.into_boxed_slice()))
}

/// Align the discovered per-CPU spin-table release addresses with the
/// dense-id order [`order_cpus`] produced, returning one release-word
/// address per dense id (`0` = the tree declared none for that CPU —
/// including the boot CPU, which is never released).
///
/// `declared` carries `(affinity, release_addr)` pairs in discovery
/// order; each ordered affinity takes its declared address, and an
/// affinity with no declared pair (or a duplicate — first declaration
/// wins, matching the duplicate-free dense map) takes `0`, so a start
/// request for it fails closed rather than writing an invented word.
pub fn align_release_addrs(
    ordered: &[u64],
    declared: &[(u64, u64)],
) -> Result<Vec<u64>, CpuTopologyError> {
    let mut aligned = Vec::new();
    reserve(&mut aligned, ordered.len())?;
    aligned.extend(ordered.iter().map(|&affinity| {
        declared
            .iter()
            .find(|&&(a, _)| a == affinity)
            .map_or(0, |&(_, addr)| addr)
    }));
    Ok(aligned)
}

#[cfg(test)]
mod tests {
    use super::{align_release_addrs, order_cpus, publish_one_shots, zeroed_per_cpu_slots};

    #[test]
    fn boot_core_is_moved_to_dense_id_zero_preserving_the_rest() {
        assert_eq!(order_cpus(&[0, 1, 2, 3], 0).unwrap(), &[0, 1, 2, 3]);
        assert_eq!(order_cpus(&[2, 1, 0, 3], 0).unwrap(), &[0, 2, 1, 3]);
    }

    #[test]
    fn a_list_missing_the_running_core_fails_closed_to_single_cpu() {
        assert_eq!(order_cpus(&[1, 2, 3], 0).unwrap(), &[0]);
    }

    #[test]
    fn an_empty_discovery_fails_closed_to_single_cpu() {
        assert_eq!(order_cpus(&[], 7).unwrap(), &[7]);
    }

    #[test]
    fn a_duplicate_affinity_fails_closed_to_single_cpu() {
        assert_eq!(order_cpus(&[0, 1, 1, 3], 0).unwrap(), &[0]);
    }

    #[test]
    fn sequential_affinities_survive_intact() {
        // A tree listing cpu@0..cpu@3 with Aff0 = 0..3 and the boot
        // core is affinity 0 — the common case is a straight pass-through.
        assert_eq!(order_cpus(&[0, 1, 2, 3], 0).unwrap(), &[0, 1, 2, 3]);
    }

    #[test]
    fn release_addrs_follow_the_dense_order() {
        // A spin-table shape: no release word for the boot CPU, one per
        // secondary, aligned to the dense ids whatever the tree order.
        let ordered = order_cpus(&[2, 1, 0, 3], 0).unwrap();
        assert_eq!(ordered, &[0, 2, 1, 3]);
        let declared = [(1, 0xe0), (2, 0xe8), (3, 0xf0)];
        assert_eq!(
            align_release_addrs(&ordered, &declared).unwrap(),
            &[0, 0xe8, 0xe0, 0xf0]
        );
    }

    #[test]
    fn an_undeclared_affinity_gets_no_release_word() {
        // CPU 2 declared no `cpu-release-addr`: its slot is 0 so a start
        // request for it fails closed.
        assert_eq!(
            align_release_addrs(&[0, 1, 2], &[(1, 0xe0)]).unwrap(),
            &[0, 0xe0, 0]
        );
        // No declarations at all: every slot is 0.
        assert_eq!(align_release_addrs(&[0, 1], &[]).unwrap(), &[0, 0]);
    }

    #[test]
    fn a_duplicate_declaration_takes_the_first() {
        assert_eq!(
            align_release_addrs(&[0, 1], &[(1, 0xe0), (1, 0xf0)]).unwrap(),
            &[0, 0xe0]
        );
    }

    #[test]
    fn one_shots_are_published_once_one_a_cpu() {
        fn disarmed(_: Option<u64>) {}
        let port = tairix_arch_api::wakeup::PortOneShots::new(disarmed);
        assert_eq!(publish_one_shots(&port, 3), Ok(()));
        assert_eq!(port.start(2, 1), Ok(()), "the last CPU's");
        assert_eq!(
            port.start(3, 1),
            Err(tairix_arch_api::wakeup::NoOneShot(3)),
            "none past them"
        );
        assert!(publish_one_shots(&port, 3).is_err(), "set once");
        let lone = tairix_arch_api::wakeup::PortOneShots::new(disarmed);
        assert_eq!(
            publish_one_shots(&lone, 0),
            Ok(()),
            "the boot CPU's at least"
        );
        assert_eq!(lone.start(0, 1), Ok(()));
    }

    /// A slot over-aligned as a secondary's stack slot is, and larger than
    /// its alignment.
    #[repr(C, align(64))]
    struct Slot([u64; 9]);

    #[test]
    fn zeroed_slots_are_as_many_as_asked_all_zero_and_aligned_as_their_type() {
        // SAFETY: all-zero bytes are a valid `Slot`, an array of integers.
        let slots = unsafe { zeroed_per_cpu_slots::<Slot>(3) }.expect("the heap gives them");
        assert_eq!(slots.len(), 3);
        assert!(slots.iter().all(|slot| slot.0 == [0; 9]));
        assert!(slots
            .as_ptr()
            .addr()
            .is_multiple_of(core::mem::align_of::<Slot>()));
        // SAFETY: as above.
        assert_eq!(
            unsafe { zeroed_per_cpu_slots::<Slot>(0) }.map(<[Slot]>::len),
            Some(0)
        );
    }
}
