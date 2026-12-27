//! The kernel random output reserve, composed into `KernelState`.
//!
//! TAIRiX has exactly one kernel cryptographic random subsystem. The
//! `random_get` syscall (`abi-v1` syscall 8) serves bytes from a bounded
//! reserve of CSPRNG **output** — `tairix_rng::OutputReserve` — refilled on
//! demand and never weakened to a low-quality fallback.
//! This module is the thin seam that lets `KernelState` *hold* that reserve
//! without naming a concrete entropy source, and that maps a reserve failure
//! onto the stable random ABI errno.
//!
//! # Why a trait object
//!
//! [`OutputReserve<E, N>`] is generic over its entropy source `E` and buffer
//! size `N`, but the syscall handler must not be: it reads the reserve through
//! one borrow held in `KernelState`. [`RandomReserve`] is the object-safe view
//! it depends on, over the unseeded reserve the kernel boots with
//! ([`NullEntropy`]) and the seeded one that replaces it ([`seeded_reserve`]).
//!
//! # Fail closed
//!
//! Until the reserve is seeded it is **not ready**: a draw returns
//! [`ReserveError::NotReady`], which the handler maps to
//! [`Errno::EntropyNotReady`] (before the kernel RNG is
//! initialised a non-blocking request fails closed rather than returning
//! weak randomness). A draw never substitutes predictable bytes.

use alloc::boxed::Box;
use alloc::sync::Arc;

use tairix_abi::Errno;
use tairix_arch_api::SchedulerArch;
use tairix_kernel_irq::IrqDispatchObserver;
use tairix_rng::{
    BootSeedSource, EntropyError, EntropySource, InterruptEntropyPool, InterruptPoolSource,
    JitterSource, MixedPair, OutputReserve, ReserveError, TimeSource, MAX_BOOT_SEED_LEN,
};
use tairix_sync::{RwLock, SpinLock};
use zeroize::Zeroize;

/// Object-safe view of the kernel's CSPRNG output reserve.
///
/// One method: draw `out.len()` cryptographically secure bytes, choosing the
/// fallible (`non_blocking`) or blocking reserve path. It exists so
/// `KernelState` can hold the reserve as a `Box<dyn RandomReserve + Send +
/// Sync>` while the concrete entropy source `E` stays an implementation
/// detail of whatever seeds it (the platform entropy
/// seam is the only architecture-aware part). The blanket impl below is the
/// single bridge to [`OutputReserve`]; there is no second drawing path.
pub trait RandomReserve {
    /// Fill `out` with cryptographically secure random bytes.
    ///
    /// A seeded reserve serves from its `ChaCha12` stage, so generation itself
    /// never waits on the entropy source and never fails. `non_blocking`
    /// chooses only what the reserve does when its periodic
    /// fold-fresh-entropy-into-the-key step has come due and the source is
    /// momentarily dry: the fallible [`OutputReserve::fill`] defers the fold
    /// to the next request and serves now, while
    /// [`OutputReserve::fill_blocking`] waits for the entropy first. Either
    /// way the bytes served are cipher output under a DRBG-derived key.
    ///
    /// # Errors
    ///
    /// [`ReserveError::NotReady`] before the reserve is seeded; `out` is left
    /// untouched.
    fn draw(&mut self, out: &mut [u8], non_blocking: bool) -> Result<(), ReserveError>;
}

impl<E, const N: usize> RandomReserve for OutputReserve<E, N>
where
    E: EntropySource + Send + Sync,
{
    fn draw(&mut self, out: &mut [u8], non_blocking: bool) -> Result<(), ReserveError> {
        if non_blocking {
            self.fill(out)
        } else {
            self.fill_blocking(out)
        }
    }
}

/// The unseeded boot entropy source.
///
/// `KernelState` boots with an [`OutputReserve`] parameterised over this
/// source so a reserve always exists, but it is **never seeded from it**:
/// every draw reports [`EntropyError::Unavailable`], so the reserve stays
/// [`ReserveError::NotReady`] and `random_get` fails closed with
/// [`Errno::EntropyNotReady`] until the boot path replaces it with a seeded one
/// ([`seeded_reserve`]).
#[derive(Debug, Default, Clone, Copy)]
pub struct NullEntropy;

impl EntropySource for NullEntropy {
    fn fill(&mut self, _out: &mut [u8]) -> Result<(), EntropyError> {
        Err(EntropyError::Unavailable)
    }
}

/// The reserve type `KernelState` boots with: a default-capacity reserve over
/// the unseeded [`NullEntropy`] source.
pub type BootReserve = OutputReserve<NullEntropy>;

/// Adapts an Arch HAL platform-entropy handle into an [`EntropySource`] so it
/// can seed (and, for forward secrecy, reseed) the kernel CSPRNG output
/// reserve.
///
/// The wrapped `&'static dyn PlatformEntropy` is the per-port hardware-RNG
/// handle (x86 `RDSEED`/`RDRAND`, ARMv8.5 `RNDR`, …). It is **not** trusted
/// alone: the boot path XOR-mixes it with an independent [`ArchTicks`]-driven
/// timing-jitter source through [`KernelEntropy`] before it ever seeds the
/// reserve (the charter forbids a single trusted source). A port whose
/// hardware source produces no bytes contributes the XOR identity and the mix
/// falls back to whatever the other sources supply; only if *every* source is
/// unavailable does the seed fail closed and the reserve stay unseeded —
/// never weakened to predictable bytes.
pub struct ArchEntropy {
    /// `None` when the port has no source, or declares one it cannot use yet.
    source: Option<&'static dyn tairix_arch_api::PlatformEntropy>,
}

impl ArchEntropy {
    /// Wrap the port's platform-entropy handle as an entropy source.
    ///
    /// A handle whose declared profile does not provide hardware entropy is
    /// dropped rather than drawn from: a `Pending` source may fault when
    /// touched, and contributes nothing either way. Its absence withholds
    /// only this source — never the others the mix seeds from.
    #[must_use]
    pub fn new(source: Option<&'static dyn tairix_arch_api::PlatformEntropy>) -> Self {
        Self {
            source: source.filter(|port| port.profile().provides_hardware_entropy()),
        }
    }
}

impl EntropySource for ArchEntropy {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyError> {
        // The handle's `try_fill` already retries a momentarily-underfull
        // hardware source a bounded number of times and fails closed; there
        // is no extra retry or fallback here (no weakening).
        self.source.ok_or(EntropyError::Unavailable)?.try_fill(out)
    }
}

/// The sources able to contribute to the initial seed, as the seed audit
/// names them, or `None` when none can.
///
/// The interrupt pool is not named: it holds nothing until interrupts have
/// flowed, so it never contributes to the initial seed.
#[must_use]
pub(crate) fn seed_sources(hardware: bool, jitter: bool, boot_seed: bool) -> Option<&'static str> {
    match (hardware, jitter, boot_seed) {
        (true, true, true) => Some("hardware+jitter+bootseed"),
        (true, true, false) => Some("hardware+jitter"),
        (true, false, true) => Some("hardware+bootseed"),
        (true, false, false) => Some("hardware"),
        (false, true, true) => Some("jitter+bootseed"),
        (false, true, false) => Some("jitter"),
        (false, false, true) => Some("bootseed"),
        (false, false, false) => None,
    }
}

/// A [`TimeSource`] over the Arch HAL's monotonic high-resolution counter
/// ([`SchedulerArch::ticks_now`] — x86 `RDTSC`, aarch64 `CNTPCT_EL0`, riscv64
/// `time`), driving the kernel's CPU-timing-jitter entropy source
/// ([`tairix_rng::JitterSource`]).
///
/// Holds an [`Arc`] of the arch handle (which lives for the whole kernel) so
/// the jitter source — owned by the reseeding reserve — can read the counter
/// on every seed and reseed. Architecture-neutral: the target-specific counter
/// read stays behind the HAL.
pub struct ArchTicks<A: SchedulerArch> {
    arch: Arc<A>,
}

impl<A: SchedulerArch> ArchTicks<A> {
    /// Build a time source over the shared arch handle.
    #[must_use]
    pub fn new(arch: Arc<A>) -> Self {
        Self { arch }
    }
}

impl<A: SchedulerArch> TimeSource for ArchTicks<A> {
    fn now(&mut self) -> u64 {
        self.arch.ticks_now()
    }
}

/// The one shared interrupt-arrival-timing entropy pool.
///
/// Fed a high-resolution timestamp on every interrupt dispatch by
/// [`IrqEntropyObserver`] (installed on the kernel `IrqTable`), and drained on
/// each CSPRNG reseed by the [`InterruptPoolSource`] half of
/// [`KernelEntropy`]. A `static` so the interrupt-context observer and the
/// reseeding reserve reference the exact same pool without a lock; all its
/// state is atomic (see [`InterruptEntropyPool`]).
pub static IRQ_ENTROPY_POOL: InterruptEntropyPool = InterruptEntropyPool::new();

/// The [`IrqDispatchObserver`] that feeds interrupt-arrival timing into
/// [`IRQ_ENTROPY_POOL`].
///
/// On each interrupt dispatch it reads the Arch HAL monotonic high-resolution
/// counter ([`SchedulerArch::ticks_now`]) and records it. The
/// physically-unpredictable low bits of successive interrupts' arrival timing
/// are an independent entropy input, mixed with the hardware RNG and the CPU
/// jitter source (never trusted alone). Recording is wait-free (one counter
/// read plus one atomic store), so the interrupt hot path pays only that.
pub struct IrqEntropyObserver<A: SchedulerArch> {
    arch: Arc<A>,
    pool: &'static InterruptEntropyPool,
}

impl<A: SchedulerArch> IrqEntropyObserver<A> {
    /// Build the observer over the shared arch handle and the pool it feeds
    /// (the kernel passes [`IRQ_ENTROPY_POOL`], the same pool the reseeding
    /// reserve drains).
    #[must_use]
    pub fn new(arch: Arc<A>, pool: &'static InterruptEntropyPool) -> Self {
        Self { arch, pool }
    }
}

impl<A: SchedulerArch + Send + Sync> IrqDispatchObserver for IrqEntropyObserver<A> {
    fn on_irq(&self, _line: u32) {
        // Only the arrival *timing* is sampled (not the line), so the pool's
        // repetition-count health test genuinely measures the timing source's
        // variance. Wait-free: a counter read and one atomic store.
        self.pool.record(self.arch.ticks_now());
    }
}

/// The kernel's entropy: the platform hardware RNG XOR-mixed with an
/// independent CPU-timing-jitter source, the asynchronous
/// interrupt-arrival-timing pool ([`IRQ_ENTROPY_POOL`]), *and* the
/// firmware-provided boot seed ([`BootSeedSource`]), so no source is trusted
/// alone. XOR is entropy-preserving for independent inputs, so a backdoored,
/// stuck, or observable source cannot lower the seed's quality below what the
/// others contribute, and vice versa. The interrupt pool contributes nothing
/// at boot (it fails closed until interrupts have flowed) and folds in fresh
/// timing on every reseed for forward secrecy; the boot seed is a one-shot
/// contribution consumed at the initial seed and wiped, so it is the source
/// of last resort that lets the reserve seed on an emulated/virtualised
/// machine whose CPU offers neither a hardware RNG nor usable timing jitter.
pub type KernelEntropy<A> = EntropyMix<'static, ArchTicks<A>>;

/// [`KernelEntropy`] over the timing clock `T` and an interrupt pool.
type EntropyMix<'p, T> = MixedPair<
    MixedPair<MixedPair<ArchEntropy, JitterSource<T>>, InterruptPoolSource<'p>>,
    BootSeedSource,
>;

/// Write-once latch holding the firmware/bootloader boot seed until the
/// CSPRNG is seeded from it.
///
/// The architecture boot path captures the seed it discovered — the device
/// tree's `/chosen/rng-seed` on an FDT platform — through
/// [`capture_boot_entropy_seed`], and [`seeded_reserve`] takes it as the
/// one-shot [`BootSeedSource`] the reserve seeds from, wiping the latch. Only
/// *reading* the seed from the platform's boot data is per-architecture.
struct BootSeedLatch(SpinLock<LatchedSeed>);

/// What a [`BootSeedLatch`] holds.
struct LatchedSeed {
    bytes: [u8; MAX_BOOT_SEED_LEN],
    /// Valid length of `bytes`; `0` means no seed is held.
    len: usize,
    /// Set once the seed has been moved into the reserve, so a late or
    /// duplicate capture cannot resurrect consumed material.
    taken: bool,
}

impl BootSeedLatch {
    const fn new() -> Self {
        Self(SpinLock::new(LatchedSeed {
            bytes: [0; MAX_BOOT_SEED_LEN],
            len: 0,
            taken: false,
        }))
    }

    /// Hold `bytes`, up to [`MAX_BOOT_SEED_LEN`] of them, unless a seed was
    /// captured before.
    fn capture(&self, bytes: &[u8]) {
        let mut latched = self.0.lock();
        if latched.taken || latched.len != 0 || bytes.is_empty() {
            return;
        }
        let n = bytes.len().min(MAX_BOOT_SEED_LEN);
        latched.bytes[..n].copy_from_slice(&bytes[..n]);
        latched.len = n;
    }

    /// The seed as a one-shot source, wiped from the latch, or an empty
    /// source, which contributes nothing, where none is held.
    fn take(&self) -> BootSeedSource {
        let mut latched = self.0.lock();
        if latched.len == 0 {
            return BootSeedSource::empty();
        }
        let source = BootSeedSource::new(&latched.bytes[..latched.len]);
        latched.bytes.zeroize();
        latched.len = 0;
        latched.taken = true;
        source
    }
}

/// The boot's one seed latch, captured into early by the port and taken from
/// when the reserve is seeded.
static BOOT_SEED: BootSeedLatch = BootSeedLatch::new();

/// Capture up to [`MAX_BOOT_SEED_LEN`] bytes of firmware-provided boot-seed
/// material for the kernel CSPRNG seed.
///
/// Called by the architecture boot path with the bytes it read from the
/// platform's boot data (e.g. the FDT `/chosen/rng-seed`). Write-once: an
/// empty slice, a second capture, or a capture after the seed was consumed is
/// ignored, so no path can overwrite or resurrect the seed. The bytes are
/// *input material* only — [`seed_entropy_reserve`](crate::init) XOR-mixes
/// them with every other source and the DRBG conditions the result before any
/// caller sees output; they are never trusted alone.
pub fn capture_boot_entropy_seed(bytes: &[u8]) {
    BOOT_SEED.capture(bytes);
}

/// The reserve type the kernel installs once seeded, over the mixed
/// [`KernelEntropy`] source, default-capacity like [`BootReserve`] so both
/// share the one `Box<dyn RandomReserve>` field type.
pub type SeededReserve<A> = OutputReserve<KernelEntropy<A>>;

/// A reserve seeded as the kernel's is, from `arch`'s platform source, its
/// counter's timing jitter, interrupt-arrival timing and the loader's
/// one-shot seed, mixed so none is trusted alone: the reserve and the sources
/// that contributed, or why it could not be seeded (`no_source`,
/// `draw_failed`).
///
/// # Errors
///
/// The stable cause the boot records when no source could contribute or every
/// bounded draw failed.
pub fn seeded_reserve<A: crate::KernelArch + 'static>(
    arch: &Arc<A>,
) -> Result<(SeededReserve<A>, &'static str), &'static str> {
    seeded_from(
        ArchEntropy::new(arch.platform_entropy()),
        ArchTicks::new(Arc::clone(arch)),
        &IRQ_ENTROPY_POOL,
        BOOT_SEED.take(),
    )
}

/// [`seeded_reserve`] over these sources, `clock`'s timing jitter among them.
fn seeded_from<T: TimeSource>(
    mut hardware: ArchEntropy,
    clock: T,
    interrupts: &InterruptEntropyPool,
    boot_seed: BootSeedSource,
) -> Result<(OutputReserve<EntropyMix<'_, T>>, &'static str), &'static str> {
    let mut jitter = JitterSource::new(clock);
    // Drawn from before it is named: a port may hold an instruction this CPU
    // lacks, and an emulated counter fails the jitter's health tests.
    let sources = seed_sources(
        answers(&mut hardware),
        answers(&mut jitter),
        boot_seed.has_seed(),
    );
    // The interrupt pool contributes nothing until interrupts have flowed,
    // but folds fresh timing into every reseed.
    let mixed = MixedPair::new(
        MixedPair::new(
            MixedPair::new(hardware, jitter),
            InterruptPoolSource::new(interrupts),
        ),
        boot_seed,
    );
    let mut reserve = OutputReserve::new();
    match reserve.seed(mixed) {
        Ok(()) => Ok((reserve, sources.unwrap_or("unattributed"))),
        Err(_) if sources.is_some() => Err("draw_failed"),
        Err(_) => Err("no_source"),
    }
}

/// Whether `source` yields bytes on this machine.
fn answers(source: &mut impl EntropySource) -> bool {
    source.fill(&mut [0u8; 8]).is_ok()
}

/// An unseeded reserve for a host test that builds spawn services it never
/// draws a canary through.
#[cfg(test)]
pub(crate) fn leaked_unseeded_reserve() -> &'static RwLock<Box<dyn RandomReserve + Send + Sync>> {
    crate::forever(Box::new(RwLock::new(
        Box::new(BootReserve::new()) as Box<dyn RandomReserve + Send + Sync>
    )))
}

/// A stack-canary seed for one process: eight bytes of the reserve's output,
/// drawn without waiting, or `None` while it cannot serve — a spawn refuses
/// then rather than run under a value anyone could know.
#[must_use]
pub fn draw_canary(rng: &RwLock<Box<dyn RandomReserve + Send + Sync>>) -> Option<u64> {
    let mut bytes = [0u8; 8];
    rng.write().draw(&mut bytes, true).ok()?;
    Some(u64::from_le_bytes(bytes))
}

/// Map a reserve failure onto the stable random ABI errno.
///
/// Both the pre-seed [`ReserveError::NotReady`] and a reseed-time
/// [`ReserveError::Entropy`] shortage collapse onto
/// [`Errno::EntropyNotReady`]: the caller learns "no cryptographically secure
/// bytes are available right now" and fails closed or retries, exactly as the
/// `random_get` contract promises (`lib/abi`'s `random` module). The handler
/// never distinguishes the two as a randomness oracle. [`ReserveError`] is
/// `#[non_exhaustive]`, so any future variant also fails closed to the same
/// errno rather than leaking through.
#[must_use]
pub fn reserve_errno(_err: ReserveError) -> Errno {
    // Every reserve failure — the pre-seed `NotReady`, a transient reseed
    // `Entropy` shortage, or any future `#[non_exhaustive]` variant — means
    // "no cryptographically secure bytes right now" and collapses onto one
    // errno, so the cause is never an oracle.
    Errno::EntropyNotReady
}

#[cfg(test)]
mod tests {
    use super::{draw_canary, reserve_errno, BootReserve, NullEntropy, RandomReserve};
    use crate::test_entropy::SeededEntropy;
    use alloc::boxed::Box;
    use tairix_abi::Errno;
    use tairix_fuzzseed::Prng;
    use tairix_rng::{EntropyError, EntropySource, OutputReserve, ReserveError};
    use tairix_sync::RwLock;

    /// A process's canary is the seeded reserve's own output, fresh at every
    /// draw, and there is none while the reserve is unseeded. Regression:
    /// every process ran under one compiled-in canary anyone could read.
    #[test]
    fn a_canary_is_drawn_fresh_from_a_seeded_reserve_and_never_without_one() {
        let mut reserve = OutputReserve::<SeededEntropy>::new();
        reserve
            .seed(SeededEntropy::new(11))
            .expect("the deterministic source seeds");
        let seeded = RwLock::new(Box::new(reserve) as Box<dyn RandomReserve + Send + Sync>);
        let (first, second) = (draw_canary(&seeded), draw_canary(&seeded));
        assert!(first.is_some() && first != second, "{first:?} {second:?}");
        let unseeded =
            RwLock::new(Box::new(BootReserve::new()) as Box<dyn RandomReserve + Send + Sync>);
        assert_eq!(draw_canary(&unseeded), None);
    }

    #[test]
    fn boot_reserve_is_unseeded_and_draws_not_ready() {
        let mut reserve = BootReserve::new();
        assert!(!reserve.is_ready());
        let mut out = [0u8; 8];
        assert_eq!(reserve.draw(&mut out, true), Err(ReserveError::NotReady));
        // The fail-closed draw leaves the buffer untouched.
        assert_eq!(out, [0u8; 8]);
    }

    #[test]
    fn null_entropy_is_always_unavailable() {
        let mut out = [0u8; 4];
        assert_eq!(NullEntropy.fill(&mut out), Err(EntropyError::Unavailable));
    }

    #[test]
    fn seeded_reserve_draws_through_the_object_safe_seam() {
        let mut reserve = OutputReserve::<SeededEntropy, 64>::new();
        reserve
            .seed(SeededEntropy::new(7))
            .expect("the deterministic source seeds");
        let mut out = [0u8; 16];
        RandomReserve::draw(&mut reserve, &mut out, true).expect("a seeded reserve serves");
        assert_ne!(out, [0u8; 16], "must produce non-zero output");
    }

    #[test]
    fn reserve_errors_map_to_entropy_not_ready() {
        assert_eq!(
            reserve_errno(ReserveError::NotReady),
            Errno::EntropyNotReady
        );
        assert_eq!(
            reserve_errno(ReserveError::Entropy(EntropyError::Reseeding)),
            Errno::EntropyNotReady
        );
        assert_eq!(
            reserve_errno(ReserveError::Entropy(EntropyError::Unavailable)),
            Errno::EntropyNotReady
        );
    }

    /// A stub Arch HAL platform-entropy handle for the `ArchEntropy` tests:
    /// either fills with a deterministic non-zero pattern or fails closed.
    struct StubPort {
        fills: bool,
    }

    impl tairix_arch_api::PlatformEntropy for StubPort {
        fn profile(&self) -> tairix_arch_api::EntropyProfile {
            tairix_arch_api::EntropyProfile {
                hardware_rng: tairix_arch_api::EntropySupport::Supported,
            }
        }
    }

    impl tairix_rng::HardwareRng for StubPort {
        fn try_fill(&self, out: &mut [u8]) -> Result<(), EntropyError> {
            if self.fills {
                // Deterministic non-zero pattern via a wrapping `u8` counter
                // (no `usize`-to-`u8` cast); not real entropy, just enough for
                // the DRBG to seed and produce distinct output in the test.
                let mut acc: u8 = 7;
                for b in out.iter_mut() {
                    *b = acc;
                    acc = acc.wrapping_mul(31).wrapping_add(13);
                }
                Ok(())
            } else {
                Err(EntropyError::Unavailable)
            }
        }
    }

    static FILLING_PORT: StubPort = StubPort { fills: true };
    static DEAD_PORT: StubPort = StubPort { fills: false };

    /// A port whose source exists in the ISA but cannot be used yet, as
    /// riscv64's `Zkr` is until its M-mode delegation lands. Touching it is a
    /// test failure, standing in for the fault a real one would take.
    struct PendingPort;

    impl tairix_arch_api::PlatformEntropy for PendingPort {
        fn profile(&self) -> tairix_arch_api::EntropyProfile {
            tairix_arch_api::EntropyProfile {
                hardware_rng: tairix_arch_api::EntropySupport::Pending("not yet delegated"),
            }
        }
    }

    impl tairix_rng::HardwareRng for PendingPort {
        fn try_fill(&self, _out: &mut [u8]) -> Result<(), EntropyError> {
            panic!("a source declared unusable was drawn from");
        }
    }

    static PENDING_PORT: PendingPort = PendingPort;

    /// A seed as a boot loader hands one over.
    const LOADER_SEED: [u8; 32] = [0x5A; 32];

    #[test]
    fn a_port_with_no_usable_source_contributes_nothing_and_is_never_drawn() {
        use super::ArchEntropy;
        let mut out = [0u8; 8];
        let mut absent = ArchEntropy::new(None);
        assert_eq!(absent.fill(&mut out), Err(EntropyError::Unavailable));
        let mut pending = ArchEntropy::new(Some(&PENDING_PORT));
        assert_eq!(pending.fill(&mut out), Err(EntropyError::Unavailable));
    }

    /// The reserve is seeded wherever a source answers, whichever it is, and
    /// the record names those that did, on a port that holds no generator,
    /// may not use its own yet, or runs on a CPU without the instruction it
    /// would use. Regression: the last was named as a source, so a seed from
    /// the firmware alone read as one a generator had joined.
    #[test]
    fn a_seed_is_recorded_as_from_the_sources_that_answered() {
        use super::{seeded_from, ArchEntropy};
        use tairix_rng::{BootSeedSource, InterruptEntropyPool};

        type Port = Option<&'static dyn tairix_arch_api::PlatformEntropy>;
        type Recorded = Result<&'static str, &'static str>;
        // One machine alone has a clock that varies: its draws hash once a
        // sample, over a minute interpreted.
        let machines: [(Port, bool, &[u8], Recorded); 8] = [
            (None, false, &[], Err("no_source")),
            (Some(&PENDING_PORT), false, &[], Err("no_source")),
            (Some(&DEAD_PORT), false, &[], Err("no_source")),
            (Some(&FILLING_PORT), false, &[], Ok("hardware")),
            (None, true, &[], Ok("jitter")),
            (None, false, &LOADER_SEED, Ok("bootseed")),
            (Some(&DEAD_PORT), false, &LOADER_SEED, Ok("bootseed")),
            (
                Some(&FILLING_PORT),
                false,
                &LOADER_SEED,
                Ok("hardware+bootseed"),
            ),
        ];
        let pool = InterruptEntropyPool::new();
        for (port, varies, boot_seed, recorded) in machines {
            let seeded = seeded_from(
                ArchEntropy::new(port),
                clock(varies),
                &pool,
                BootSeedSource::new(boot_seed),
            );
            let sources = seeded.map(|(mut reserve, sources)| {
                let mut out = [0u8; 16];
                reserve
                    .draw(&mut out, true)
                    .expect("a seeded reserve serves");
                assert_ne!(out, [0u8; 16]);
                sources
            });
            assert_eq!(sources, recorded);
        }
    }

    /// A machine whose loader's one-shot seed is spent reseeds from interrupt
    /// timing alone, and only once enough of it has arrived.
    #[test]
    fn interrupt_timing_alone_reseeds_a_machine_with_no_other_source() {
        use super::{seeded_from, ArchEntropy};
        use tairix_rng::{BootSeedSource, InterruptEntropyPool};

        let pool = InterruptEntropyPool::new();
        let (mut reserve, _) = seeded_from(
            ArchEntropy::new(None),
            clock(false),
            &pool,
            BootSeedSource::new(&LOADER_SEED),
        )
        .expect("the loader's seed seeds");
        assert!(reserve.reseed().is_err());
        let mut arrivals = Prng::new(0x1357_9BDF);
        for _ in 0..128 {
            pool.record(arrivals.next_u64());
        }
        assert_eq!(reserve.reseed(), Ok(()));
    }

    #[test]
    fn the_seed_audit_names_exactly_the_sources_that_can_contribute() {
        use super::seed_sources;
        for hardware in [false, true] {
            for jitter in [false, true] {
                for boot_seed in [false, true] {
                    let named = seed_sources(hardware, jitter, boot_seed);
                    if !(hardware || jitter || boot_seed) {
                        assert_eq!(named, None);
                        continue;
                    }
                    let named = named.expect("a contributing source is named");
                    let parts: alloc::vec::Vec<&str> = named.split('+').collect();
                    assert_eq!(parts.contains(&"hardware"), hardware);
                    assert_eq!(parts.contains(&"jitter"), jitter);
                    assert_eq!(parts.contains(&"bootseed"), boot_seed);
                }
            }
        }
    }

    #[test]
    fn arch_entropy_forwards_to_the_platform_handle() {
        use super::ArchEntropy;
        let mut src = ArchEntropy::new(Some(&FILLING_PORT));
        let mut out = [0u8; 32];
        src.fill(&mut out).expect("the filling stub supplies bytes");
        assert_ne!(out, [0u8; 32]);

        let mut dead = ArchEntropy::new(Some(&DEAD_PORT));
        assert_eq!(dead.fill(&mut out), Err(EntropyError::Unavailable));
    }

    /// A clock whose steps vary as a high-resolution counter's do, or are all
    /// one, as an emulated counter's are, which fails the jitter's health
    /// tests.
    fn clock(varies: bool) -> impl FnMut() -> u64 {
        let mut stream = Prng::new(0xC0FF_EE00);
        let mut now: u64 = 0;
        move || {
            let step = if varies { stream.next_u64() >> 40 } else { 0 };
            now = now.wrapping_add(step | 1);
            now
        }
    }

    /// The first seed captured is the one handed over, once, and leaves
    /// nothing behind; no later capture replaces it, before or after.
    #[test]
    fn a_boot_seed_is_captured_once_taken_once_and_wiped() {
        use super::BootSeedLatch;
        use tairix_rng::{BootSeedSource, MAX_BOOT_SEED_LEN};

        fn expanded(mut source: BootSeedSource) -> Result<[u8; 32], EntropyError> {
            let mut out = [0u8; 32];
            source.fill(&mut out).map(|()| out)
        }

        let latch = BootSeedLatch::new();
        assert!(!latch.take().has_seed());
        latch.capture(&[]);
        latch.capture(&LOADER_SEED);
        latch.capture(&[0x22; 32]);
        let taken = expanded(latch.take());
        assert!(taken.is_ok());
        assert_eq!(taken, expanded(BootSeedSource::new(&LOADER_SEED)));
        assert_eq!(latch.0.lock().bytes, [0; MAX_BOOT_SEED_LEN]);
        latch.capture(&[0x33; 32]);
        assert!(!latch.take().has_seed());
    }
}
