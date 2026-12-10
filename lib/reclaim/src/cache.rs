//! The one bounded, classified, pressure-governed cache
//! (`plans/SMARTRAM.md` sections 5 and 7).
//!
//! Every reclaimable cache in TAIRiX owes the same obligations: it is
//! classified through the [`classification gate`](crate::CacheCandidate::classify)
//! before it holds a single byte, it is bounded by a
//! [`CacheBudget`] derived from its backing rather than a hand-picked
//! ceiling, it shrinks to the [`shrink_target`] its class and the live
//! [`PressureGauge`] band dictate, it charges every entry to a
//! [`CacheAccounting`] ledger with checked arithmetic, it invalidates
//! precisely on a generation change, it wipes anything that was not
//! public before releasing it, and it fails closed — poisoning itself
//! and serving uncached — the moment its books stop balancing.
//!
//! [`ReclaimCache`] is that obligation, implemented once. A consumer
//! supplies only what is genuinely its own: the key it looks up by, the
//! value it retains, the generation that invalidates the lot, and how
//! to build a value on a miss.
//!
//! # Generations
//!
//! A *generation* is whatever the consumer decides invalidates every
//! entry at once — the active display scale combined with the active
//! theme, a mount generation, a policy epoch.
//! [`get_or_build`](ReclaimCache::get_or_build) drops the whole cache
//! the moment the generation differs from the one the entries were
//! built at, so a stale entry cannot be served: this is the
//! [`InvalidationSource::GenerationToken`](crate::InvalidationSource::GenerationToken)
//! contract, not a best-effort sweep.
//!
//! # Never required for correctness
//!
//! A reclaimable cache is an accelerator. Every refusal path here — a
//! poisoned cache, a band that forbids growth, a value larger than the
//! whole budget, a ledger that would overflow — still hands the caller
//! the value it asked for, as [`Served::Uncached`]. The caller never
//! has to decide what to do when caching is unavailable, and no path
//! renders twice.
//!
//! # Hot path
//!
//! A hit is one generation comparison, one gauge sample, one hash probe, and
//! one three-link splice — expected constant time, never a linear scan of the
//! entries and never the O(log n) a recency index keyed by a tick would cost.
//! Eviction takes the entry at the cold end of that same order, so a forced
//! shrink visits only what it actually releases.

use alloc::sync::Arc;
use core::borrow::Borrow;
use core::hash::{BuildHasher, Hash};
use core::ops::Deref;

use tairix_collections::LruMap;
use tairix_log::Sink;

use crate::audit::{log_cache_poisoned, log_cache_refused};
use crate::ledger::CacheLedger;
use crate::model::{
    AccountingError, CacheAccounting, CacheBudget, CacheCandidate, CachePolicy, ReclaimClass,
    ReclaimOwner, Sensitivity,
};
use crate::pressure::{shrink_target, PressureGauge};

/// What a cached value costs and how it is destroyed.
///
/// Implemented by the value type a consumer retains. Both methods are
/// obligations, not conveniences: a cache cannot bound what it cannot
/// measure, and it cannot honour the zero-on-release rule for
/// non-public data without a way to overwrite the bytes.
pub trait CachedBytes {
    /// Bytes of heap payload this value retains, excluding the cache's
    /// own per-entry bookkeeping (which the cache charges separately
    /// from its declared
    /// [`entry_metadata_bytes`](crate::CacheCandidate::entry_metadata_bytes)).
    ///
    /// Must be stable for the lifetime of the value: the cache charges
    /// this figure on admission and discharges the same figure on
    /// release, so a value that silently changes size unbalances the
    /// ledger and poisons the cache.
    fn payload_bytes(&self) -> usize;

    /// Overwrite every retained byte, so nothing readable survives in
    /// the freed allocation.
    ///
    /// Called before release for any cache whose declared
    /// [`Sensitivity`] is not [`Sensitivity::Public`]. A value that
    /// genuinely holds nothing worth overwriting still implements this
    /// — with the truthful minimum, not an empty body kept for the
    /// signature's sake.
    fn wipe(&mut self);
}

/// The outcome of a [`get_or_build`](ReclaimCache::get_or_build).
///
/// Both variants carry a usable value, so a caller dereferences the
/// result and never branches on whether caching happened.
#[derive(Debug)]
pub enum Served<'a, V> {
    /// Retained by the cache; the next lookup at this generation is a
    /// hit.
    Cached(&'a V),
    /// Built for this caller alone and not retained, because the cache
    /// could not admit it (pressure forbids growth, the value exceeds
    /// the whole budget, or the cache is poisoned). Correct, just not
    /// accelerated.
    Uncached(V),
}

/// What a serving lookup found once the cache was readied for it.
enum Prepared {
    /// The cache serves nothing: poisoned, or refused its classification.
    Uncached,
    /// The key is retained.
    Hit,
    /// The key is absent, and an admission would be under this policy.
    Miss(CachePolicy),
}

impl<V> Deref for Served<'_, V> {
    type Target = V;

    fn deref(&self) -> &V {
        match self {
            Self::Cached(value) => value,
            Self::Uncached(value) => value,
        }
    }
}

impl<V> Served<'_, V> {
    /// Whether the value was served from (or admitted to) the cache.
    #[must_use]
    pub const fn is_cached(&self) -> bool {
        matches!(self, Self::Cached(_))
    }
}

/// Why a cache stopped admitting entries and drained itself.
///
/// Both causes are internal-defect conditions, never ordinary
/// operation: an honest cache never reaches them, and one that does
/// serves uncached for the rest of its life rather than trusting books
/// it knows are wrong.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum PoisonCause {
    /// A charge would have overflowed the byte ledger.
    LedgerOverflow,
    /// A discharge would have underflowed the byte ledger: more was
    /// removed than was ever charged.
    LedgerUnderflow,
    /// The entry index and the byte ledger disagreed about what the
    /// cache holds.
    IndexDivergence,
}

impl PoisonCause {
    /// The fixed audit `cause` label.
    const fn label(self) -> &'static str {
        match self {
            Self::LedgerOverflow => "ledger_overflow",
            Self::LedgerUnderflow => "ledger_underflow",
            Self::IndexDivergence => "index_divergence",
        }
    }

    /// The cause a failed ledger mutation implies.
    const fn of(error: AccountingError) -> Self {
        match error {
            AccountingError::Overflow => Self::LedgerOverflow,
            AccountingError::Underflow => Self::LedgerUnderflow,
        }
    }
}

/// One retained value plus the bookkeeping the cache needs to release
/// it again exactly as it charged it.
struct Entry<V> {
    value: V,
    /// The payload figure charged on admission, discharged verbatim on
    /// release so the ledger balances even if the value's own
    /// measurement were to drift.
    charged_payload: usize,
}

/// A bounded, classified, generation-invalidated, pressure-governed LRU
/// cache. See the [module docs](self).
///
/// `K` identifies an entry within a generation, `V` is the retained
/// value, `E` is the generation token whose change empties the cache, and `S`
/// is how the keys are hashed.
///
/// `S` has no default and is named at the construction site, because whether
/// the keys are attacker-influenced is a property of the consumer and not of
/// the cache: a cache keyed by a window id the compositor assigned may use the
/// fast unkeyed hash, while one keyed by anything a remote or unprivileged
/// party chooses must use the keyed one.
pub struct ReclaimCache<K, V, E, S> {
    /// Fixed label naming this cache in audit records.
    label: &'static str,
    /// The declared owner and class, kept so the cache can describe itself
    /// to a diagnostics registry. Both are `None` exactly when the
    /// candidate declared none, which is also what poisons the cache.
    owner: Option<ReclaimOwner>,
    declared_class: Option<ReclaimClass>,
    budget: CacheBudget,
    /// The live band the shrink target and admission are decided
    /// against, sampled at the head of every operation — never a mode
    /// frozen at construction.
    pressure: &'static (dyn PressureGauge + 'static),
    sink: &'static (dyn Sink + Sync),
    accounting: Arc<CacheAccounting>,
    /// The classified admission policy; `None` when classification
    /// refused, which poisons the cache from birth.
    policy: Option<CachePolicy>,
    /// Per-entry bookkeeping bytes, charged on top of every payload.
    entry_metadata_bytes: usize,
    /// The cache admits nothing further and holds nothing: a
    /// classification refusal or a detected ledger/index defect. Every
    /// lookup then builds and serves uncached (fail closed).
    poisoned: bool,
    /// The generation the retained entries were built at.
    generation: Option<E>,
    /// The retained entries, with the recency order eviction takes maintained
    /// alongside them.
    entries: LruMap<K, Entry<V>, S>,
}

impl<K, V, E, S> core::fmt::Debug for ReclaimCache<K, V, E, S>
where
    K: Eq + Hash,
    V: CachedBytes,
    E: PartialEq + Clone,
    S: BuildHasher,
{
    /// A summary, not a dump: which cache this is, how much it is
    /// holding, and whether it has failed closed.
    ///
    /// The omitted fields are omitted on purpose. The retained entries,
    /// their keys, and the generation are or derive from *user data* — a
    /// rendered cursor, a glyph, a decoded record — and printing them
    /// would spill that into a log or a test failure message; the
    /// classification, budget, gauge, and sink are fixed at construction
    /// and say nothing about the cache's live state. What a reader
    /// actually needs is here, and the byte ledger behind
    /// [`accounting`](ReclaimCache::accounting) carries the rest.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ReclaimCache")
            .field("label", &self.label)
            .field("entries", &self.entries.len())
            .field("charged_bytes", &self.charged_bytes())
            .field("poisoned", &self.poisoned)
            .finish_non_exhaustive()
    }
}

impl<K, V, E, S> ReclaimCache<K, V, E, S>
where
    K: Eq + Hash,
    V: CachedBytes,
    E: PartialEq + Clone,
    S: BuildHasher,
{
    /// Build a cache from a declared [`CacheCandidate`], bounded by
    /// `budget` and governed by `pressure`.
    ///
    /// The candidate passes the classification gate here: a refusal is
    /// audited and poisons the cache from birth, so its consumer keeps
    /// working — building every value on demand — rather than holding
    /// unclassified memory.
    #[must_use]
    pub fn new(
        label: &'static str,
        candidate: CacheCandidate,
        budget: CacheBudget,
        pressure: &'static (dyn PressureGauge + 'static),
        sink: &'static (dyn Sink + Sync),
        hasher: S,
    ) -> Self {
        let owner = candidate.owner;
        let declared_class = candidate.class;
        let entry_metadata_bytes = candidate.entry_metadata_bytes;
        let policy = match candidate.classify() {
            Ok(policy) => Some(policy),
            Err(refusal) => {
                log_cache_refused(sink, label, owner, refusal);
                None
            }
        };
        Self {
            label,
            owner,
            declared_class,
            budget,
            pressure,
            sink,
            accounting: Arc::new(CacheAccounting::new()),
            poisoned: policy.is_none(),
            entry_metadata_bytes,
            policy,
            generation: None,
            entries: LruMap::with_hasher(hasher),
        }
    }

    /// This cache's byte ledger and event counters.
    #[must_use]
    pub fn accounting(&self) -> &CacheAccounting {
        &self.accounting
    }

    /// A shared handle to this cache's ledger, for registration with a
    /// diagnostics registry. Observation-only: the holder gets
    /// lock-free reads of the same counters this cache keeps.
    #[must_use]
    pub fn accounting_shared(&self) -> Arc<CacheAccounting> {
        Arc::clone(&self.accounting)
    }

    /// This cache described for a diagnostics registry: its label, owner,
    /// and class, plus a shared handle to the counters above.
    ///
    /// `None` when the candidate declared no owner or no class. Such a
    /// cache is poisoned from birth and retains nothing, so there is no
    /// footprint to attribute and a row for it would say only that a
    /// misdeclared cache exists — which its classification refusal already
    /// said, in the audit log, with the reason.
    #[must_use]
    pub fn ledger(&self) -> Option<CacheLedger> {
        Some(CacheLedger::new(
            self.label,
            self.owner?,
            self.declared_class?,
            self.accounting_shared(),
        ))
    }

    /// Whether the cache has disabled itself and serves everything
    /// uncached.
    #[must_use]
    pub const fn poisoned(&self) -> bool {
        self.poisoned
    }

    /// Entries currently retained.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Bytes currently charged for this cache, payload plus per-entry
    /// bookkeeping.
    #[must_use]
    pub fn charged_bytes(&self) -> usize {
        match self.policy {
            Some(policy) => self.accounting.class_bytes(policy.class()),
            None => 0,
        }
    }

    /// The generation the retained entries were built at, or `None`
    /// before the first build.
    #[must_use]
    pub const fn generation(&self) -> Option<&E> {
        self.generation.as_ref()
    }

    /// Borrow the retained value for `key` at `generation` without
    /// building it, touching recency, or sampling pressure.
    ///
    /// This is for a caller that must hold *several* entries borrowed at
    /// the same time, which the exclusive borrow
    /// [`get_or_build`](Self::get_or_build) needs cannot express: the
    /// compositor resolves one source row per overlapping window before
    /// it walks the columns of a scanline, so every covering window's
    /// furniture is read at once.
    ///
    /// Recency is not a casualty of the untouched read. Such a caller
    /// first ensures residency through
    /// [`get_or_build`](Self::get_or_build) for every key it is about to
    /// read, in the same operation, so each entry is touched exactly
    /// once per pass and the least-recently-*composited* window is still
    /// the one eviction takes.
    ///
    /// Returns `None` for an absent key, a poisoned cache, or a
    /// generation that differs from the retained one: a stale entry is
    /// never served, and the caller falls back to building the value
    /// itself exactly as it would for a cache that refused it.
    #[must_use]
    pub fn peek<Q>(&self, generation: &E, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if self.poisoned || self.generation.as_ref() != Some(generation) {
            return None;
        }
        self.entries.peek(key).map(|entry| &entry.value)
    }

    /// Serve `key` at `generation`, building it once if it is absent.
    ///
    /// A generation different from the retained one empties the cache
    /// first — precise invalidation, not a stale read. Within the
    /// generation a present key is returned without calling `build`.
    ///
    /// `build` returning `None` (a degenerate input the consumer cannot
    /// render) retains nothing and yields `None`, so the next call
    /// retries rather than the failure being remembered. A cache that detects
    /// its own bookkeeping to be inconsistent while admitting the value
    /// poisons itself and yields `None` the same way.
    pub fn get_or_build<F>(&mut self, generation: &E, key: K, build: F) -> Option<Served<'_, V>>
    where
        F: FnOnce() -> Option<V>,
    {
        match self.prepare(generation, &key) {
            Prepared::Uncached => build().map(Served::Uncached),
            Prepared::Hit => self.serve_hit(&key),
            Prepared::Miss(policy) => {
                let value = build()?;
                self.admit(policy, key, value)
            }
        }
    }

    /// [`get_or_build`](Self::get_or_build) for a caller holding `key` only in
    /// a borrowed form: `own` makes the key the entry is admitted under, and is
    /// called only on a miss, so a hit builds no key at all. A key `own` cannot
    /// make — the heap refused what it owns — leaves the value unretained, as
    /// any other refusal does.
    pub fn get_or_build_borrowed<Q, O, F>(
        &mut self,
        generation: &E,
        key: &Q,
        own: O,
        build: F,
    ) -> Option<Served<'_, V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
        O: FnOnce() -> Option<K>,
        F: FnOnce() -> Option<V>,
    {
        match self.prepare(generation, key) {
            Prepared::Uncached => build().map(Served::Uncached),
            Prepared::Hit => self.serve_hit(key),
            Prepared::Miss(policy) => {
                let value = build()?;
                let Some(owned) = own() else {
                    self.accounting.record_refusal(policy.class());
                    return Some(Served::Uncached(value));
                };
                self.admit(policy, owned, value)
            }
        }
    }

    /// Hold `key` at `generation`, building it only where the cache would
    /// keep it, and answer whether it is held.
    ///
    /// For a value worth nothing unless retained — a consumer that reads only
    /// what the cache holds — whose `payload_bytes` are known before it is
    /// built: a miss the band would refuse is counted as refused without
    /// calling `build`, rather than built and dropped.
    pub fn hold_or_build<F>(
        &mut self,
        generation: &E,
        key: K,
        payload_bytes: usize,
        build: F,
    ) -> bool
    where
        F: FnOnce() -> Option<V>,
    {
        let policy = match self.prepare(generation, &key) {
            Prepared::Uncached => return false,
            Prepared::Hit => return self.serve_hit(&key).is_some(),
            Prepared::Miss(policy) => policy,
        };
        let cost = payload_bytes.saturating_add(self.entry_metadata_bytes);
        if !self
            .pressure
            .growth_allowance()
            .permits(policy.class(), self.budget, cost)
        {
            self.accounting.record_refusal(policy.class());
            return false;
        }
        let Some(value) = build() else {
            return false;
        };
        match self.admit(policy, key, value) {
            Some(Served::Cached(_)) => true,
            Some(Served::Uncached(value)) => {
                self.discard(value);
                false
            }
            None => false,
        }
    }

    /// Ready a serving lookup of `key` at `generation`: enter the generation,
    /// enforce the band, and count the hit or the miss.
    fn prepare<Q>(&mut self, generation: &E, key: &Q) -> Prepared
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if self.poisoned {
            return Prepared::Uncached;
        }
        self.enter_generation(generation);
        self.enforce_pressure();
        let Some(policy) = self.policy else {
            return Prepared::Uncached;
        };
        if self.entries.contains_key(key) {
            self.accounting.record_hit(policy.class());
            Prepared::Hit
        } else {
            self.accounting.record_miss(policy.class());
            Prepared::Miss(policy)
        }
    }

    /// The retained value for a key [`Self::prepare`] found. The lookup is the
    /// use the recency order tracks, so this is the one accessor that
    /// refreshes it.
    fn serve_hit<Q>(&mut self, key: &Q) -> Option<Served<'_, V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.entries
            .get(key)
            .map(|entry| Served::Cached(&entry.value))
    }

    /// Look `key` up at `generation`, counting the hit or the miss and
    /// refreshing a hit's recency, without building, admitting, or enforcing
    /// the pressure band.
    ///
    /// For a consumer that decides, entry by entry, which retained values a
    /// pass will reuse, and then reads them later in the same pass: a lookup
    /// that enforced the band could evict an entry an earlier lookup had
    /// already promised to the pass. Such a consumer enforces the band once,
    /// before the pass ([`enforce_pressure`](Self::enforce_pressure)), and
    /// looks up through this. A generation different from the retained one
    /// empties the cache first, as every lookup does.
    pub fn find<Q>(&mut self, generation: &E, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if self.poisoned {
            return None;
        }
        self.enter_generation(generation);
        let policy = self.policy?;
        if self.entries.contains_key(key) {
            self.accounting.record_hit(policy.class());
            return self.entries.get(key).map(|entry| &entry.value);
        }
        self.accounting.record_miss(policy.class());
        None
    }

    /// Retain `value` under `key` at `generation`, replacing whatever was
    /// held for it, and record no hit or miss because no lookup happened.
    ///
    /// For a value the cache cannot build on demand because it exists only
    /// as the by-product of an operation the cache cannot drive: a
    /// compositor's frosted backdrop is the blur its own composite pass has
    /// just written into the frame buffer, reproducible only by composing
    /// that frame again. Such a consumer looks the key up — with
    /// [`find`](Self::find) where a pass must not have the band enforced under
    /// it, otherwise [`get_or_build`](Self::get_or_build) — and offers the
    /// finished value here afterwards, so one lookup is counted once however
    /// the consumer had to satisfy it.
    ///
    /// Admission is otherwise identical to a built value's: a generation
    /// change empties the cache first, the pressure band is enforced, and a
    /// budget or growth refusal drops the value, leaving the consumer to
    /// produce it again next time. The cache owns what it was handed, so a
    /// value it will not keep is wiped as an evicted one would be.
    pub fn retain(&mut self, generation: &E, key: K, value: V) {
        let policy = self.policy.filter(|_| !self.poisoned);
        let Some(policy) = policy else {
            self.discard(value);
            return;
        };
        self.enter_generation(generation);
        self.enforce_pressure();
        if let Some(Served::Uncached(value)) = self.admit(policy, key, value) {
            self.discard(value);
        }
    }

    /// [`retain`](Self::retain), handing back what it lets go rather than
    /// wiping it: the value itself when the cache will not keep it, and every
    /// entry evicted to make room for it, to `evicted`.
    ///
    /// For a consumer that must go on drawing what it is handed however small
    /// the budget, such as text still on screen: what it is handed is outside
    /// the cache's charge, and it wipes it when it lets go. A generation change
    /// and the pressure band's shrink still wipe what they drop, since what
    /// they release is not to be kept at all.
    ///
    /// # Errors
    ///
    /// The value, when the cache will not keep it.
    pub fn retain_handing_back(
        &mut self,
        generation: &E,
        key: K,
        value: V,
        mut evicted: impl FnMut(K, V),
    ) -> Result<(), V> {
        let policy = self.policy.filter(|_| !self.poisoned);
        let Some(policy) = policy else {
            return Err(value);
        };
        self.enter_generation(generation);
        self.enforce_pressure();
        // `None` is a cache that poisoned itself with the value already taken.
        match self.admit_keeping(policy, key, value, 0, Some(&mut evicted)) {
            Some(Served::Uncached(value)) => Err(value),
            Some(Served::Cached(_)) | None => Ok(()),
        }
    }

    /// [`retain`](Self::retain), never at the cost of the entry `beside` holds:
    /// a value the cache could make room for only by evicting it is refused
    /// instead, and answers whether it was kept.
    ///
    /// For a value derived from a retained one and drawn with it — an icon's
    /// cast shadow beside its picture. Admitting it in place of its source
    /// would cost the source's rebuild on its very next use, which then evicts
    /// the derived value, and the pair would trade places every use.
    ///
    /// A `beside` the cache no longer holds refuses the value too: it is worth
    /// nothing without what it was derived from.
    pub fn retain_beside<Q>(&mut self, generation: &E, key: K, value: V, beside: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let policy = self.policy.filter(|_| !self.poisoned);
        let Some(policy) = policy else {
            self.discard(value);
            return false;
        };
        self.enter_generation(generation);
        self.enforce_pressure();
        // Touched, so the eviction admission may run reaches it last.
        let kept = self.entries.get(beside).map(|entry| {
            entry
                .charged_payload
                .saturating_add(self.entry_metadata_bytes)
        });
        let Some(kept) = kept else {
            self.accounting.record_refusal(policy.class());
            self.discard(value);
            return false;
        };
        match self.admit_keeping(policy, key, value, kept, None) {
            Some(Served::Cached(_)) => true,
            Some(Served::Uncached(value)) => {
                self.discard(value);
                false
            }
            None => false,
        }
    }

    /// Drop a value the cache was handed but will not keep, wiping it unless
    /// it is known to be public: a cache that never classified has no
    /// sensitivity to go by, so it wipes.
    fn discard(&self, mut value: V) {
        if self
            .policy
            .is_none_or(|policy| wipes_on_release(policy.sensitivity()))
        {
            value.wipe();
        }
    }

    /// Rebuild the value `key` holds **in place**, keeping its allocation,
    /// reporting whether it now holds the wanted one.
    ///
    /// For a consumer whose next value would occupy a buffer the same size as
    /// the one already retained. Building it and offering it to
    /// [`retain`](Self::retain) is correct but frees the old payload and
    /// allocates an identical one, which for a screen-sized payload is a
    /// megabyte-scale round trip through the allocator on every call — and on a
    /// frame path, a page's worth of map, unmap and cross-CPU TLB shootdown per
    /// kilobyte of it. Mutating in place keeps both the allocation and the
    /// ledger.
    ///
    /// `rebuild` **must leave `payload_bytes()` unchanged**; that is what lets
    /// the charge stand as it is. A rebuild that resizes the payload is treated
    /// exactly as one that refused, because the alternative is a ledger that
    /// silently drifts from what it charged.
    ///
    /// A `false` from `rebuild`, a resized payload, an absent key, a poisoned
    /// cache, or a generation that differs all invalidate the entry and answer
    /// `false`: the caller then builds the value itself, and a value that is
    /// neither the old one nor the wanted one is never left to be served.
    ///
    /// Counts no lookup and does not touch recency — the caller has already
    /// counted the lookup that told it to come here.
    pub fn renew<F>(&mut self, generation: &E, key: &K, rebuild: F) -> bool
    where
        F: FnOnce(&mut V) -> bool,
    {
        if self.poisoned || self.generation.as_ref() != Some(generation) {
            return false;
        }
        let Some(entry) = self.entries.peek_mut(key) else {
            return false;
        };
        let charged = entry.charged_payload;
        let kept = rebuild(&mut entry.value) && entry.value.payload_bytes() == charged;
        if !kept {
            self.invalidate(key);
        }
        kept
    }

    /// Drop everything retained at a different generation and adopt this
    /// one, so no lookup or admission can mix two generations' values.
    fn enter_generation(&mut self, generation: &E) {
        if self.generation.as_ref() == Some(generation) {
            return;
        }
        let dropped = !self.entries.is_empty();
        self.invalidate_all();
        self.generation = Some(generation.clone());
        if dropped {
            self.accounting.record_invalidation();
        }
    }

    /// Release the entry for `key` if it is retained, wiping it where
    /// the declared sensitivity requires.
    ///
    /// Precise invalidation for a consumer whose source of truth
    /// changed for exactly one key (an asset replaced, a pinned
    /// application removed) — never a whole-cache purge for a
    /// single-entry change.
    pub fn invalidate(&mut self, key: &K) {
        if self.release(key).is_some() {
            self.accounting.record_invalidation();
        }
    }

    /// Whether `entries` values whose payloads total `payload_bytes` would
    /// together fit this cache at the live pressure band, if it held nothing
    /// else.
    ///
    /// The question a consumer asks while *choosing* which entries to keep,
    /// releasing the ones it does not choose: what is charged now is the last
    /// choice's consequence, not a constraint on this one, and admission would
    /// evict to make room anyway (see [`retain`](Self::retain)). Asking instead
    /// whether one more fits alongside everything retained is what lets a
    /// working set larger than the budget rebuild all of itself every pass,
    /// paying the build *and* the eviction for nothing — so a consumer whose
    /// candidates outrun its budget bounds the set here and spends it where it
    /// counts.
    ///
    /// A poisoned or unclassified cache holds nothing.
    #[must_use]
    pub fn holds(&self, entries: usize, payload_bytes: usize) -> bool {
        if self.poisoned {
            return false;
        }
        let Some(policy) = self.policy else {
            return false;
        };
        let overhead = entries.saturating_mul(self.entry_metadata_bytes);
        let ceiling = shrink_target(self.pressure.sample(), policy.class(), self.budget);
        payload_bytes.saturating_add(overhead) <= ceiling
    }

    /// Apply the band's forced shrink now, returning the bytes
    /// released.
    ///
    /// Called on its own when a consumer learns the band changed
    /// (rather than waiting for its next lookup to notice), and
    /// internally at the head of every lookup. A band whose target is
    /// already met releases nothing and counts nothing.
    pub fn enforce_pressure(&mut self) -> usize {
        let Some(policy) = self.policy else {
            return 0;
        };
        let band = self.pressure.sample();
        let ceiling = shrink_target(band, policy.class(), self.budget);
        let before = self.charged_bytes();
        if before <= ceiling {
            return 0;
        }
        self.evict_to(ceiling, None);
        let released = before.saturating_sub(self.charged_bytes());
        if released > 0 {
            self.accounting.record_pressure_shrink(policy.class());
        }
        released
    }

    /// Hold the cache to `budget` from now on — the output its pixels are
    /// drawn for changed size — releasing at once, oldest first, whatever
    /// the new budget's target under the live band no longer admits.
    /// Answers the bytes released.
    pub fn rebudget(&mut self, budget: CacheBudget) -> usize {
        self.budget = budget;
        let Some(policy) = self.policy else {
            return 0;
        };
        let ceiling = shrink_target(self.pressure.sample(), policy.class(), self.budget);
        let before = self.charged_bytes();
        self.evict_to(ceiling, None);
        before.saturating_sub(self.charged_bytes())
    }

    /// Release everything the cache holds because its owner is going
    /// away — a session ending, a seat revoked, a consumer shutting
    /// down.
    ///
    /// Every value is wiped where the declared sensitivity requires, so
    /// a torn-down owner leaves no readable rendered user data behind
    /// in reusable heap.
    pub fn teardown(&mut self) {
        let had_entries = !self.entries.is_empty();
        self.invalidate_all();
        if let Some(policy) = self.policy {
            if had_entries {
                self.accounting.record_teardown(policy.class());
            }
        }
    }

    /// Admit `value` under `key`, or hand it back unretained when the
    /// live policy refuses it.
    ///
    /// A value already held for `key` is released first, so the newest one
    /// is what is retained and the old one's bytes are discharged rather
    /// than left charged against an entry nothing can reach.
    ///
    /// `None` reports that the cache detected its own bookkeeping to be
    /// inconsistent and poisoned itself with the value already taken. Nothing
    /// reachable produces it — the reservation below is what makes the
    /// insertion that follows infallible — and the caller treats it exactly as
    /// a build that yielded nothing.
    fn admit(&mut self, policy: CachePolicy, key: K, value: V) -> Option<Served<'_, V>> {
        self.admit_keeping(policy, key, value, 0, None)
    }

    /// [`admit`](Self::admit), evicting no further than leaves `kept` bytes
    /// charged: the most recently used entry, at that cost, survives. What it
    /// evicts goes to `evicted` where one is given, unwiped, and is wiped
    /// otherwise.
    fn admit_keeping(
        &mut self,
        policy: CachePolicy,
        key: K,
        value: V,
        kept: usize,
        evicted: Option<&mut dyn FnMut(K, V)>,
    ) -> Option<Served<'_, V>> {
        let _ = self.release(&key);
        let payload = value.payload_bytes();
        let cost = payload.saturating_add(self.entry_metadata_bytes);

        // One reading for the whole admission: the ceiling this class may
        // hold at the band it folds to, and the reserve headroom that same
        // reading leaves. Sampling twice would fold two readings and could
        // decide the two halves against different bands.
        let mut allowance = self.pressure.growth_allowance();
        let ceiling = shrink_target(allowance.band(), policy.class(), self.budget);
        if !allowance.take(policy.class(), self.budget, cost) {
            self.accounting.record_refusal(policy.class());
            return Some(Served::Uncached(value));
        }

        if kept.saturating_add(cost) > ceiling {
            // No eviction leaves it room, so none is made for it.
            self.accounting.record_refusal(policy.class());
            return Some(Served::Uncached(value));
        }
        if self.charged_bytes().saturating_add(cost) > ceiling {
            // Evict to the shrink watermark, or to the band's ceiling where
            // that is the tighter of the two.
            let watermark = if ceiling < self.budget.low() {
                ceiling
            } else {
                self.budget.low()
            };
            self.evict_to(watermark.saturating_sub(cost).max(kept), evicted);
        }
        if self.charged_bytes().saturating_add(cost) > ceiling {
            self.accounting.record_refusal(policy.class());
            return Some(Served::Uncached(value));
        }

        // Room for the entry before the ledger is touched and before the value
        // moves, so a refusal hands it straight back with nothing charged and
        // the insertion below cannot fail.
        if self.entries.try_reserve(1).is_err() {
            self.accounting.record_refusal(policy.class());
            return Some(Served::Uncached(value));
        }

        if let Err(error) =
            self.accounting
                .charge(policy.class(), payload, self.entry_metadata_bytes)
        {
            self.poison(PoisonCause::of(error));
            return Some(Served::Uncached(value));
        }

        let entry = Entry {
            value,
            charged_payload: payload,
        };
        if self.entries.try_insert(key, entry).is_err() {
            self.discharge(policy, payload);
            self.poison(PoisonCause::IndexDivergence);
            return None;
        }
        if self.entries.peek_mru().is_none() {
            self.poison(PoisonCause::IndexDivergence);
            return None;
        }
        self.entries
            .peek_mru()
            .map(|(_, admitted)| Served::Cached(&admitted.value))
    }

    /// Evict oldest-first until the charged total is at or below
    /// `ceiling`, handing each entry to `evicted` unwiped where one is given.
    fn evict_to(&mut self, ceiling: usize, mut evicted: Option<&mut dyn FnMut(K, V)>) {
        while self.charged_bytes() > ceiling {
            let Some(policy) = self.policy else {
                return;
            };
            let Some((key, entry)) = self.entries.pop_lru() else {
                // Bytes remain charged with no entry left to release:
                // the ledger and the index disagree.
                if self.charged_bytes() > 0 {
                    self.poison(PoisonCause::IndexDivergence);
                }
                return;
            };
            match evicted.as_mut() {
                Some(evicted) => {
                    self.discharge(policy, entry.charged_payload);
                    evicted(key, entry.value);
                }
                None => self.wipe_and_discharge(policy, entry),
            }
            self.accounting.record_eviction();
            if self.poisoned {
                return;
            }
        }
    }

    /// Remove one entry, discharging exactly what it was charged and
    /// wiping it where the declared sensitivity requires.
    fn release(&mut self, key: &K) -> Option<()> {
        let policy = self.policy?;
        let entry = self.entries.remove(key)?;
        self.wipe_and_discharge(policy, entry);
        Some(())
    }

    /// Wipe a released entry where its sensitivity requires and give the
    /// ledger back exactly what admission charged.
    fn wipe_and_discharge(&mut self, policy: CachePolicy, mut entry: Entry<V>) {
        if wipes_on_release(policy.sensitivity()) {
            entry.value.wipe();
        }
        self.discharge(policy, entry.charged_payload);
    }

    /// Give the ledger back one entry's charge.
    fn discharge(&mut self, policy: CachePolicy, payload: usize) {
        if let Err(error) =
            self.accounting
                .discharge(policy.class(), payload, self.entry_metadata_bytes)
        {
            self.poison(PoisonCause::of(error));
        }
    }

    /// Drop every entry, wiping where required, without counting an
    /// eviction or an invalidation per entry.
    fn invalidate_all(&mut self) {
        let wipe = self
            .policy
            .is_some_and(|policy| wipes_on_release(policy.sensitivity()));
        while let Some((_, mut entry)) = self.entries.pop_lru() {
            if wipe {
                entry.value.wipe();
            }
        }
        self.entries.clear();
        self.accounting.zero_ledger();
    }

    /// Disable the cache for the rest of its life: drain it, zero the
    /// ledger, audit the defect once, and serve everything uncached.
    fn poison(&mut self, cause: PoisonCause) {
        if self.poisoned {
            return;
        }
        self.poisoned = true;
        if let Some(policy) = self.policy {
            self.accounting.record_failure(policy.class());
        }
        self.invalidate_all();
        log_cache_poisoned(
            self.sink,
            self.label,
            self.policy.map(CachePolicy::owner),
            cause.label(),
        );
    }
}

/// Whether releasing an entry of this sensitivity must overwrite it
/// first.
///
/// Public entries reveal nothing beyond public system state, so the
/// memset is pure cost and is skipped; everything else — a user's
/// rendered data, system data, or anything derived from a secret — is
/// overwritten before the allocation can be reused.
/// [`Sensitivity::CredentialOrKey`] never reaches a live cache (the
/// classification gate refuses it), and is listed so adding a
/// sensitivity forces a decision here rather than silently defaulting.
const fn wipes_on_release(sensitivity: Sensitivity) -> bool {
    match sensitivity {
        Sensitivity::Public => false,
        Sensitivity::UserData
        | Sensitivity::SystemData
        | Sensitivity::SecretDerived
        | Sensitivity::CredentialOrKey => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use tairix_hash::BuildFastHash;

    extern crate std;

    use crate::model::{InvalidationSource, RebuildCost, ReclaimClass, ReclaimOwner, ReclaimRule};
    use crate::pressure::{PressureBand, ReportedPressure};
    use alloc::boxed::Box;
    use alloc::rc::Rc;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::cell::Cell;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use tairix_log::{Event, Sink};

    /// Counts audit records. `Sync`, because the cache holds its sink
    /// as `&'static (dyn Sink + Sync)`.
    struct CountingSink {
        records: AtomicUsize,
    }

    impl CountingSink {
        const fn new() -> Self {
            Self {
                records: AtomicUsize::new(0),
            }
        }

        fn count(&self) -> usize {
            self.records.load(Ordering::Relaxed)
        }
    }

    impl Sink for CountingSink {
        fn write_event(&self, _event: &Event<'_>) {
            self.records.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A retained buffer with a declared size, so a test can drive the
    /// budget precisely.
    #[derive(Debug, Eq, PartialEq)]
    struct Block {
        bytes: Vec<u8>,
    }

    impl Block {
        fn of(len: usize, fill: u8) -> Self {
            Self {
                bytes: vec![fill; len],
            }
        }
    }

    impl CachedBytes for Block {
        fn payload_bytes(&self) -> usize {
            self.bytes.len()
        }

        fn wipe(&mut self) {
            self.bytes.fill(0);
        }
    }

    /// A value that counts its own wipes, so a test can see what the cache did
    /// to a value it dropped.
    struct Witness {
        len: usize,
        wipes: Rc<Cell<usize>>,
    }

    impl CachedBytes for Witness {
        fn payload_bytes(&self) -> usize {
            self.len
        }

        fn wipe(&mut self) {
            self.wipes.set(self.wipes.get() + 1);
        }
    }

    const METADATA: usize = 32;

    fn candidate(sensitivity: Sensitivity) -> CacheCandidate {
        CacheCandidate {
            class: Some(ReclaimClass::DisposableUi),
            owner: Some(ReclaimOwner::DesktopSession { seat: 1 }),
            rebuild_cost: RebuildCost::Expensive,
            sensitivity: Some(sensitivity),
            invalidation: Some(InvalidationSource::GenerationToken),
            rule: Some(ReclaimRule::Drop),
            entry_metadata_bytes: METADATA,
        }
    }

    fn leak_gauge(band: PressureBand) -> &'static ReportedPressure {
        let gauge: &'static ReportedPressure = Box::leak(Box::new(ReportedPressure::unknown()));
        gauge.report(band);
        gauge
    }

    fn leak_sink() -> &'static CountingSink {
        Box::leak(Box::new(CountingSink::new()))
    }

    /// A cache with a 4 KiB hard budget at the given band.
    fn cache(
        band: PressureBand,
        sensitivity: Sensitivity,
    ) -> (
        ReclaimCache<u32, Block, u64, BuildFastHash>,
        &'static ReportedPressure,
        &'static CountingSink,
    ) {
        cache_of(band, candidate(sensitivity))
    }

    fn cache_of<V: CachedBytes>(
        band: PressureBand,
        candidate: CacheCandidate,
    ) -> (
        ReclaimCache<u32, V, u64, BuildFastHash>,
        &'static ReportedPressure,
        &'static CountingSink,
    ) {
        let gauge = leak_gauge(band);
        let sink = leak_sink();
        let cache = ReclaimCache::new(
            "test.cache",
            candidate,
            CacheBudget::from_backing(64 * 1024),
            gauge,
            sink,
            BuildFastHash::new(),
        );
        (cache, gauge, sink)
    }

    /// The point of `renew`: the retained buffer is rewritten where it lies, so
    /// the charge is untouched and no allocator round trip happens at all.
    #[test]
    fn a_renewal_rewrites_the_payload_in_place_and_charges_nothing_new() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        cache.retain(&1, 7, Block::of(100, 0xAA));
        let charged = cache.charged_bytes();
        assert_eq!(charged, 100 + METADATA);
        assert!(cache.renew(&1, &7, |block| {
            block.bytes.fill(0xBB);
            true
        }));
        assert_eq!(
            cache.charged_bytes(),
            charged,
            "an in-place rebuild is free"
        );
        assert_eq!(
            cache.peek(&1, &7).map(|block| block.bytes[0]),
            Some(0xBB),
            "the renewed pixels are what a later read serves"
        );
    }

    /// A rebuild that resizes the payload would leave the ledger charging a
    /// figure it no longer holds, so it is refused exactly as a failure is.
    #[test]
    fn a_renewal_that_resizes_the_payload_is_refused_and_drops_the_entry() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        cache.retain(&1, 7, Block::of(100, 0xAA));
        assert!(!cache.renew(&1, &7, |block| {
            block.bytes.truncate(50);
            true
        }));
        assert!(
            cache.peek(&1, &7).is_none(),
            "a resized value is not served"
        );
        assert_eq!(cache.charged_bytes(), 0, "and its charge is given back");
    }

    /// A consumer that cannot turn the retained value into the wanted one says
    /// so, and the stale value must not survive to be served.
    #[test]
    fn a_refused_renewal_drops_the_entry() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        cache.retain(&1, 7, Block::of(100, 0xAA));
        assert!(!cache.renew(&1, &7, |_| false));
        assert!(cache.peek(&1, &7).is_none());
        assert_eq!(cache.charged_bytes(), 0);
    }

    /// Renewing what is not there, or what belongs to a superseded generation,
    /// answers `false` so the caller builds instead — never a stale mutation.
    #[test]
    fn a_renewal_of_an_absent_or_stale_entry_is_refused() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        assert!(!cache.renew(&1, &7, |_| true), "nothing retained");
        cache.retain(&1, 7, Block::of(100, 0xAA));
        assert!(
            !cache.renew(&2, &7, |_| true),
            "another generation's entry is not this one's"
        );
    }

    #[test]
    fn a_hit_is_served_without_rebuilding() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        let first = cache
            .get_or_build(&1, 7, || Some(Block::of(64, 0xAA)))
            .expect("built");
        assert!(first.is_cached());
        let second = cache
            .get_or_build(&1, 7, || panic!("must not rebuild a cached entry"))
            .expect("cached");
        assert!(second.is_cached());
        assert_eq!(cache.accounting().hits(), 1);
        assert_eq!(cache.accounting().misses(), 1);
    }

    /// A borrowed lookup builds its owned key only on a miss: a hit is served
    /// from the borrowed form alone.
    #[test]
    fn a_borrowed_lookup_builds_its_owned_key_only_on_a_miss() {
        let mut cache: ReclaimCache<alloc::string::String, Block, u64, BuildFastHash> =
            ReclaimCache::new(
                "test.cache",
                candidate(Sensitivity::UserData),
                CacheBudget::from_backing(64 * 1024),
                leak_gauge(PressureBand::Normal),
                leak_sink(),
                BuildFastHash::new(),
            );
        let mut owned = 0;
        let built = cache
            .get_or_build_borrowed(
                &1,
                "icon",
                || {
                    owned += 1;
                    Some(alloc::string::String::from("icon"))
                },
                || Some(Block::of(64, 0xAA)),
            )
            .expect("built");
        assert!(built.is_cached());
        let served = cache
            .get_or_build_borrowed(
                &1,
                "icon",
                || panic!("a hit builds no key"),
                || panic!("nor rebuilds the entry"),
            )
            .expect("cached");
        assert!(served.is_cached());
        assert_eq!(owned, 1);
        assert_eq!(cache.peek(&1, "icon"), Some(&Block::of(64, 0xAA)));
        assert_eq!(cache.accounting().hits(), 1);
        assert_eq!(cache.accounting().misses(), 1);
    }

    /// A key the heap would not give leaves the value unretained and the
    /// refusal counted, exactly as a budget refusal does.
    #[test]
    fn a_key_that_cannot_be_made_retains_nothing() {
        let mut cache: ReclaimCache<alloc::string::String, Block, u64, BuildFastHash> =
            ReclaimCache::new(
                "test.cache",
                candidate(Sensitivity::UserData),
                CacheBudget::from_backing(64 * 1024),
                leak_gauge(PressureBand::Normal),
                leak_sink(),
                BuildFastHash::new(),
            );
        let served = cache
            .get_or_build_borrowed(&1, "icon", || None, || Some(Block::of(64, 0xAA)))
            .expect("the value is still served");
        assert!(!served.is_cached());
        assert!(cache.is_empty());
        assert_eq!(cache.accounting().refusals(), 1);
    }

    #[test]
    fn peek_borrows_a_resident_entry_without_building_or_counting_it() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        let _ = cache.get_or_build(&1, 7, || Some(Block::of(64, 0xAA)));
        let hits = cache.accounting().hits();
        let misses = cache.accounting().misses();
        assert_eq!(cache.peek(&1, &7), Some(&Block::of(64, 0xAA)));
        assert_eq!(cache.peek(&1, &8), None, "an absent key builds nothing");
        assert_eq!(cache.accounting().hits(), hits);
        assert_eq!(cache.accounting().misses(), misses);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn peek_refuses_a_generation_the_entries_were_not_built_at() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        let _ = cache.get_or_build(&1, 7, || Some(Block::of(64, 0xAA)));
        assert_eq!(cache.peek(&2, &7), None, "a stale entry is never served");
        assert_eq!(cache.len(), 1, "refusing to peek must not evict");
    }

    #[test]
    fn peek_leaves_recency_alone_so_eviction_still_follows_the_builds() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        for key in 0..3u32 {
            let _ = cache.get_or_build(&1, key, || Some(Block::of(1024, 0xFF)));
        }
        assert_eq!(cache.len(), 3);
        for _ in 0..8 {
            assert!(cache.peek(&1, &0).is_some());
        }
        let _ = cache.get_or_build(&1, 3, || Some(Block::of(1024, 0xFF)));
        assert_eq!(
            cache.peek(&1, &0),
            None,
            "peeking must not refresh recency, so the first build is still the first out"
        );
        assert!(cache.peek(&1, &3).is_some());
    }

    #[test]
    fn a_hit_refreshes_recency_so_eviction_takes_what_nothing_asked_for() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        for key in 0..3u32 {
            let _ = cache.get_or_build(&1, key, || Some(Block::of(1024, 0xFF)));
        }
        assert_eq!(cache.len(), 3);
        let _ = cache.get_or_build(&1, 0, || panic!("must not rebuild a cached entry"));
        let _ = cache.get_or_build(&1, 3, || Some(Block::of(1024, 0xFF)));
        assert!(
            cache.peek(&1, &0).is_some(),
            "the entry a lookup served is not the first one out"
        );
        assert_eq!(
            cache.peek(&1, &1),
            None,
            "the one nothing has asked for since is"
        );
    }

    #[test]
    fn find_counts_the_lookup_and_refreshes_a_hit_without_building() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        for key in 0..3u32 {
            cache.retain(&1, key, Block::of(1024, 0xFF));
        }
        assert_eq!(cache.find(&1, &0), Some(&Block::of(1024, 0xFF)));
        assert_eq!(
            cache.find(&1, &9),
            None,
            "an absent key is a miss, never a build"
        );
        assert_eq!(cache.accounting().hits(), 1);
        assert_eq!(cache.accounting().misses(), 1);
        cache.retain(&1, 3, Block::of(1024, 0xFF));
        assert!(
            cache.peek(&1, &0).is_some(),
            "the entry found is not the first one out"
        );
        assert_eq!(cache.peek(&1, &1), None, "the one nothing found since is");
    }

    /// The reason `find` exists: a pass decides entry by entry what it will
    /// reuse, so a lookup must never evict an entry an earlier one promised.
    #[test]
    fn find_never_evicts_however_far_the_band_has_tightened() {
        let (mut cache, gauge, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        for key in 0..3u32 {
            cache.retain(&1, key, Block::of(1024, 0xFF));
        }
        gauge.report(PressureBand::Mild);
        for key in 0..3u32 {
            assert!(
                cache.find(&1, &key).is_some(),
                "found {key} under mild pressure"
            );
        }
        assert_eq!(cache.len(), 3, "a lookup took nothing");
        assert!(
            cache.enforce_pressure() > 0,
            "enforcing the band is what takes it"
        );
        assert!(cache.is_empty());
    }

    #[test]
    fn find_at_another_generation_drops_the_entries_built_at_the_old_one() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        cache.retain(&1, 7, Block::of(64, 0xAA));
        assert_eq!(cache.find(&2, &7), None);
        assert!(cache.is_empty(), "a superseded generation is never served");
    }

    #[test]
    fn retain_admits_a_value_the_caller_built_and_counts_no_lookup() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        cache.retain(&1, 7, Block::of(64, 0xAA));
        assert_eq!(cache.peek(&1, &7), Some(&Block::of(64, 0xAA)));
        assert_eq!(cache.accounting().hits(), 0);
        assert_eq!(cache.accounting().misses(), 0);
        assert_eq!(cache.charged_bytes(), 64 + METADATA);
    }

    #[test]
    fn retain_replaces_what_a_key_held_and_discharges_it() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        cache.retain(&1, 7, Block::of(100, 1));
        cache.retain(&1, 7, Block::of(200, 2));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.peek(&1, &7), Some(&Block::of(200, 2)));
        assert_eq!(cache.charged_bytes(), 200 + METADATA);
    }

    #[test]
    fn a_retained_value_is_served_and_counted_by_the_next_lookup() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        cache.retain(&1, 7, Block::of(64, 0xAA));
        let served = cache.get_or_build(&1, 7, || None).expect("retained");
        assert!(served.is_cached());
        assert_eq!(cache.accounting().hits(), 1);
        assert_eq!(cache.accounting().misses(), 0);
    }

    #[test]
    fn a_lookup_that_cannot_build_counts_the_miss_and_retains_nothing() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        assert!(cache.get_or_build(&1, 7, || None).is_none());
        assert_eq!(cache.accounting().misses(), 1);
        assert_eq!(cache.len(), 0);
    }

    /// A cache holding, oldest first, a filler of `filler` bytes and the
    /// entry `7` of `kept` bytes, the most recently used.
    fn filled(filler: usize, kept: usize) -> ReclaimCache<u32, Block, u64, BuildFastHash> {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        cache.retain(&1, 1, Block::of(filler - METADATA, 1));
        cache.retain(&1, 7, Block::of(kept - METADATA, 7));
        assert_eq!(cache.len(), 2);
        cache
    }

    /// A value admitted beside an entry evicts no further than leaves that
    /// entry standing, where an ordinary admission evicting to the low
    /// watermark would have taken it too.
    #[test]
    fn retain_beside_keeps_the_entry_it_is_beside() {
        let budget = CacheBudget::from_backing(64 * 1024);
        let (low, ceiling) = (budget.low(), budget.hard());
        let shadow = (ceiling - low) / 2;
        let (filler, kept) = (ceiling - low, low);

        let mut plain = filled(filler, kept);
        plain.retain(&1, 9, Block::of(shadow - METADATA, 9));
        assert!(
            plain.peek(&1, &7).is_none(),
            "an ordinary admission takes it"
        );

        let mut beside = filled(filler, kept);
        assert!(beside.retain_beside(&1, 9, Block::of(shadow - METADATA, 9), &7));
        assert!(beside.peek(&1, &7).is_some(), "the entry stands");
        assert!(beside.peek(&1, &9).is_some(), "beside the value");
        assert!(
            beside.peek(&1, &1).is_none(),
            "the older filler went instead"
        );
        assert!(beside.charged_bytes() <= ceiling);
    }

    /// A value the cache could hold only by evicting the entry it is beside is
    /// refused, and one beside an entry the cache does not hold is too.
    #[test]
    fn retain_beside_refuses_rather_than_displace_its_entry() {
        let budget = CacheBudget::from_backing(64 * 1024);
        let (low, ceiling) = (budget.low(), budget.hard());
        let shadow = ceiling - low + METADATA;

        let mut plain = filled(ceiling - low, low);
        plain.retain(&1, 9, Block::of(shadow - METADATA, 9));
        assert!(plain.peek(&1, &9).is_some() && plain.peek(&1, &7).is_none());

        let mut beside = filled(ceiling - low, low);
        let refusals = beside.accounting().refusals();
        assert!(!beside.retain_beside(&1, 9, Block::of(shadow - METADATA, 9), &7));
        assert!(beside.peek(&1, &7).is_some(), "the entry stands");
        assert!(beside.peek(&1, &1).is_some(), "nothing was evicted for it");
        assert!(beside.peek(&1, &9).is_none());
        assert_eq!(beside.accounting().refusals(), refusals + 1);

        assert!(!beside.retain_beside(&1, 10, Block::of(16, 1), &404));
        assert!(beside.peek(&1, &10).is_none(), "nothing to stand beside");
    }

    /// A value no eviction could make room for is refused before any is made,
    /// rather than emptying the cache and being refused after.
    #[test]
    fn a_value_too_large_to_ever_fit_evicts_nothing() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        cache.retain(&1, 1, Block::of(64, 1));
        cache.retain(&1, 7, Block::of(1 << 20, 9));
        assert!(
            cache.peek(&1, &1).is_some(),
            "the entry it could not displace"
        );
        assert_eq!(cache.accounting().evictions(), 0);
        assert_eq!(cache.accounting().refusals(), 1);
    }

    #[test]
    fn retain_drops_a_value_larger_than_the_whole_budget() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        cache.retain(&1, 7, Block::of(1 << 20, 9));
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.accounting().refusals(), 1);
        assert_eq!(cache.accounting().hits(), 0);
        assert_eq!(cache.accounting().misses(), 0);
    }

    /// A value `retain` declines is the cache's to drop, so it is wiped like an
    /// evicted one — over budget, refused by the band, or offered to a cache
    /// that never classified — and a public one is not.
    #[test]
    fn a_value_retain_declines_is_wiped_before_it_is_dropped() {
        let wipes = Rc::new(Cell::new(0));
        let witness = |len| Witness {
            len,
            wipes: Rc::clone(&wipes),
        };

        let (mut cache, _, _) = cache_of(PressureBand::Normal, candidate(Sensitivity::UserData));
        cache.retain(&1, 7, witness(1 << 20));
        assert_eq!(cache.len(), 0);
        assert_eq!(wipes.get(), 1, "an over-budget value is wiped");

        let (mut cache, _, _) = cache_of(PressureBand::Critical, candidate(Sensitivity::UserData));
        cache.retain(&1, 7, witness(16));
        assert_eq!(cache.len(), 0);
        assert_eq!(wipes.get(), 2, "a value the band refuses is wiped");

        let mut refused = candidate(Sensitivity::UserData);
        refused.sensitivity = Some(Sensitivity::CredentialOrKey);
        let (mut cache, _, _) = cache_of(PressureBand::Normal, refused);
        assert!(cache.poisoned());
        cache.retain(&1, 7, witness(16));
        assert_eq!(wipes.get(), 3, "an unclassified cache wipes what it drops");

        let (mut cache, _, _) = cache_of(PressureBand::Normal, candidate(Sensitivity::Public));
        cache.retain(&1, 7, witness(1 << 20));
        assert_eq!(wipes.get(), 3, "a public value is dropped unwiped");
    }

    /// What a hand-back admission lets go is its caller's, unwiped and no
    /// longer charged: the entries evicted for it, and the value itself when
    /// it is refused.
    #[test]
    fn a_hand_back_admission_hands_back_what_it_lets_go_unwiped() {
        let wipes = Rc::new(Cell::new(0));
        let witness = |len| Witness {
            len,
            wipes: Rc::clone(&wipes),
        };
        let (mut cache, _, _) = cache_of(PressureBand::Normal, candidate(Sensitivity::UserData));
        let mut key = 0;
        while cache.charged_bytes() + 512 + METADATA <= cache.budget.hard() {
            assert!(cache
                .retain_handing_back(&1, key, witness(512), |_, _| {})
                .is_ok());
            key += 1;
        }
        let charged = cache.charged_bytes();
        let mut handed = Vec::new();
        assert!(cache
            .retain_handing_back(&1, key, witness(512), |key, value| handed
                .push((key, value)))
            .is_ok());
        assert!(!handed.is_empty(), "room was made by evicting");
        assert_eq!(handed[0].0, 0, "oldest first");
        assert!(handed.iter().all(|(key, _)| cache.peek(&1, key).is_none()));
        assert!(cache.peek(&1, &key).is_some(), "and the new value kept");
        assert!(cache.charged_bytes() < charged);
        assert_eq!(wipes.get(), 0, "nothing handed back is wiped");

        let refused = cache.retain_handing_back(&1, 999, witness(1 << 20), |_, _| {});
        assert!(matches!(refused, Err(Witness { len, .. }) if len == 1 << 20));
        assert_eq!(wipes.get(), 0, "a refused value comes back unwiped");
    }

    #[test]
    fn retain_at_another_generation_drops_the_entries_built_at_the_old_one() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        cache.retain(&1, 7, Block::of(64, 1));
        cache.retain(&2, 8, Block::of(64, 2));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.peek(&2, &8), Some(&Block::of(64, 2)));
        assert_eq!(cache.accounting().invalidations(), 1);
    }

    #[test]
    fn a_generation_change_drops_every_entry() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        let _ = cache.get_or_build(&1, 7, || Some(Block::of(64, 1)));
        let _ = cache.get_or_build(&1, 8, || Some(Block::of(64, 2)));
        assert_eq!(cache.len(), 2);
        let _ = cache.get_or_build(&2, 9, || Some(Block::of(64, 3)));
        assert_eq!(cache.len(), 1, "the older generation must not survive");
        assert_eq!(cache.accounting().invalidations(), 1);
    }

    #[test]
    fn the_ledger_balances_across_admit_and_release() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        let _ = cache.get_or_build(&1, 7, || Some(Block::of(100, 1)));
        assert_eq!(cache.charged_bytes(), 100 + METADATA);
        cache.invalidate(&7);
        assert_eq!(cache.charged_bytes(), 0);
        assert_eq!(cache.len(), 0);
    }

    /// A cache held to a smaller budget gives the excess back at once, oldest
    /// first; one held to a larger budget keeps everything and admits more.
    #[test]
    fn a_rebudget_releases_what_the_new_budget_no_longer_admits() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        for key in 0..3u32 {
            let _ = cache.get_or_build(&1, key, || Some(Block::of(1024, 0xFF)));
        }
        let held = cache.charged_bytes();
        let smaller = CacheBudget::from_backing(32 * 1024);
        let released = cache.rebudget(smaller);
        assert!(cache.charged_bytes() <= smaller.hard());
        assert_eq!(released, held - cache.charged_bytes());
        assert!(
            cache
                .get_or_build(&1, 2, || panic!("the newest entry stays"))
                .is_some(),
            "eviction took the oldest first"
        );

        assert_eq!(cache.rebudget(CacheBudget::from_backing(256 * 1024)), 0);
        assert!(cache.holds(1, 8 * 1024), "the larger budget admits more");
    }

    #[test]
    fn the_budget_bounds_the_cache_and_evicts_the_oldest_first() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        let hard = CacheBudget::from_backing(64 * 1024).hard();
        // Each entry costs 1 KiB + metadata; the 4 KiB hard limit
        // therefore admits three before the fourth forces a shrink.
        for key in 0..8u32 {
            let _ = cache.get_or_build(&1, key, || Some(Block::of(1024, 0xFF)));
        }
        assert!(cache.charged_bytes() <= hard, "budget must bound the cache");
        assert!(cache.accounting().evictions() > 0);
        // The oldest keys went first: the most recent admission is
        // still resident.
        assert!(cache
            .get_or_build(&1, 7, || panic!("newest entry must still be cached"))
            .is_some());
    }

    #[test]
    fn a_value_larger_than_the_whole_budget_is_served_uncached() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        let served = cache
            .get_or_build(&1, 7, || Some(Block::of(1 << 20, 9)))
            .expect("built");
        assert!(!served.is_cached(), "an oversized value is never retained");
        assert_eq!(served.payload_bytes(), 1 << 20, "still usable");
        drop(served);
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.accounting().refusals(), 1);
    }

    #[test]
    fn mild_pressure_drops_a_disposable_ui_cache_and_refuses_growth() {
        let (mut cache, gauge, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        let _ = cache.get_or_build(&1, 7, || Some(Block::of(256, 1)));
        assert_eq!(cache.len(), 1);

        gauge.report(PressureBand::Mild);
        assert!(cache.enforce_pressure() > 0, "mild pressure must release");
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.charged_bytes(), 0);
        assert_eq!(cache.accounting().pressure_shrinks(), 1);

        let served = cache
            .get_or_build(&1, 8, || Some(Block::of(256, 2)))
            .expect("built");
        assert!(!served.is_cached(), "no growth under pressure");
    }

    #[test]
    fn holds_weighs_a_whole_set_against_the_ceiling_and_ignores_what_is_charged() {
        // A 64 KiB backing gives a 4 KiB ceiling, and every entry is charged
        // its own bookkeeping on top of its payload.
        let (mut cache, gauge, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        let ceiling = 64 * 1024 / 16;
        assert!(cache.holds(1, ceiling - METADATA));
        assert!(!cache.holds(1, ceiling - METADATA + 1));
        assert!(
            !cache.holds(2, ceiling - METADATA),
            "the second entry's bookkeeping is charged too"
        );

        // What is retained now is the last choice's consequence, so it must not
        // narrow this one: a consumer choosing afresh releases what it drops.
        cache.retain(&1, 7, Block::of(ceiling - METADATA, 0xAA));
        assert_eq!(cache.charged_bytes(), ceiling);
        assert!(
            cache.holds(1, ceiling - METADATA),
            "a full cache still holds"
        );

        // The live band is the ceiling, not the budget as declared.
        gauge.report(PressureBand::Critical);
        assert!(!cache.holds(1, ceiling - METADATA));
    }

    #[test]
    fn an_unknown_band_admits_nothing() {
        let gauge: &'static ReportedPressure = Box::leak(Box::new(ReportedPressure::unknown()));
        let sink = leak_sink();
        let mut cache: ReclaimCache<u32, Block, u64, BuildFastHash> = ReclaimCache::new(
            "test.cache",
            candidate(Sensitivity::UserData),
            CacheBudget::from_backing(64 * 1024),
            gauge,
            sink,
            BuildFastHash::new(),
        );
        let served = cache
            .get_or_build(&1, 7, || Some(Block::of(16, 1)))
            .expect("built");
        assert!(!served.is_cached());
    }

    #[test]
    fn a_refused_classification_poisons_the_cache_and_audits_once() {
        let gauge = leak_gauge(PressureBand::Normal);
        let sink = leak_sink();
        let mut refused = candidate(Sensitivity::UserData);
        refused.sensitivity = Some(Sensitivity::CredentialOrKey);
        let mut cache: ReclaimCache<u32, Block, u64, BuildFastHash> = ReclaimCache::new(
            "test.cache",
            refused,
            CacheBudget::from_backing(64 * 1024),
            gauge,
            sink,
            BuildFastHash::new(),
        );
        assert!(cache.poisoned());
        assert_eq!(sink.count(), 1);
        let served = cache
            .get_or_build(&1, 7, || Some(Block::of(16, 1)))
            .expect("still built");
        assert!(!served.is_cached());
        assert_eq!(sink.count(), 1, "the refusal is audited once");
    }

    #[test]
    fn a_failed_build_is_not_remembered() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        assert!(cache.get_or_build(&1, 7, || None).is_none());
        assert_eq!(cache.len(), 0);
        assert!(cache
            .get_or_build(&1, 7, || Some(Block::of(16, 1)))
            .is_some());
    }

    #[test]
    fn teardown_wipes_non_public_entries() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        let _ = cache.get_or_build(&1, 7, || Some(Block::of(64, 0xAB)));
        cache.teardown();
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.charged_bytes(), 0);
        assert_eq!(cache.accounting().teardowns(), 1);
    }

    #[test]
    fn debug_reports_bookkeeping_without_requiring_the_value_to_be_debug() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::UserData);
        let _ = cache.get_or_build(&1, 7, || Some(Block::of(64, 0xAB)));
        // `Block` does not implement `Debug`, and that absence is the point:
        // a consumer's cached value never has to be `Debug` for the cache
        // itself to report its own bookkeeping.
        let rendered = std::format!("{cache:?}");
        assert!(rendered.contains("ReclaimCache"));
        assert!(rendered.contains("entries: 1"));
    }

    #[test]
    fn hold_or_build_builds_a_miss_once_and_holds_it() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::Public);
        let builds = Cell::new(0);
        let block = || {
            builds.set(builds.get() + 1);
            Some(Block::of(64, 1))
        };
        assert!(cache.hold_or_build(&1, 7, 64, block));
        assert!(cache.hold_or_build(&1, 7, 64, block));
        assert_eq!(builds.get(), 1);
        assert_eq!(
            (cache.accounting().misses(), cache.accounting().hits()),
            (1, 1)
        );
        assert_eq!(cache.charged_bytes(), 64 + METADATA);
    }

    #[test]
    fn hold_or_build_never_builds_a_miss_the_band_refuses() {
        let (mut cache, _, _) = cache(PressureBand::Mild, Sensitivity::Public);
        let built = Cell::new(0);
        assert!(!cache.hold_or_build(&1, 7, 64, || {
            built.set(1);
            Some(Block::of(64, 1))
        }));
        assert_eq!(built.get(), 0);
        assert_eq!(
            (cache.accounting().misses(), cache.accounting().refusals()),
            (1, 1),
            "counted as get_or_build's refusal is"
        );
        assert!(cache.is_empty());
    }

    #[test]
    fn hold_or_build_never_builds_a_value_beyond_the_budget() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::Public);
        let built = Cell::new(0);
        assert!(!cache.hold_or_build(&1, 7, 8 * 1024, || {
            built.set(1);
            Some(Block::of(8 * 1024, 1))
        }));
        assert_eq!(built.get(), 0);
        assert_eq!(cache.accounting().refusals(), 1);
    }

    /// A key held when the band moved is shrunk away by the lookup, not served
    /// and then rebuilt.
    #[test]
    fn hold_or_build_answers_a_held_key_under_the_band_now_in_force() {
        let (mut cache, gauge, _) = cache(PressureBand::Normal, Sensitivity::Public);
        assert!(cache.hold_or_build(&1, 7, 64, || Some(Block::of(64, 1))));
        gauge.report(PressureBand::Mild);
        let built = Cell::new(0);
        assert!(!cache.hold_or_build(&1, 7, 64, || {
            built.set(1);
            Some(Block::of(64, 1))
        }));
        assert_eq!(built.get(), 0);
        assert!(cache.is_empty());
    }

    #[test]
    fn hold_or_build_holds_nothing_for_a_failed_build() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::Public);
        assert!(!cache.hold_or_build(&1, 7, 64, || None));
        assert!(cache.is_empty());
        assert_eq!(cache.accounting().refusals(), 0);
    }

    /// A value larger than its declared size passes the pre-check and is then
    /// refused by admission; it is wiped as any value the cache lets go of.
    #[test]
    fn hold_or_build_wipes_a_built_value_admission_refuses() {
        let (mut cache, _, _) =
            cache_of::<Witness>(PressureBand::Normal, candidate(Sensitivity::UserData));
        let wipes = Rc::new(Cell::new(0));
        assert!(!cache.hold_or_build(&1, 7, 64, || {
            Some(Witness {
                len: 8 * 1024,
                wipes: Rc::clone(&wipes),
            })
        }));
        assert_eq!(wipes.get(), 1);
        assert!(cache.is_empty());
    }

    #[test]
    fn hold_or_build_on_a_poisoned_cache_builds_nothing() {
        let (mut cache, _, _) = cache(PressureBand::Normal, Sensitivity::Public);
        cache.poison(PoisonCause::LedgerUnderflow);
        let built = Cell::new(0);
        assert!(!cache.hold_or_build(&1, 7, 64, || {
            built.set(1);
            Some(Block::of(64, 1))
        }));
        assert_eq!(built.get(), 0);
    }
}
