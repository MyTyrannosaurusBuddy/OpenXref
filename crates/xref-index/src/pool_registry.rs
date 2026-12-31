//! Bounded process-local retained-generation reader pool registry with an
//! explicit in-memory default-generation compare-and-swap (#185 / #34).
//!
//! Scope is library-only: this module never reads or writes CURRENT, never
//! publishes or activates a generation on disk, never attaches to the public
//! HTTP router or a watcher, and never deletes generations/packs. Every
//! loaded generation is a real [`SearcherPool`] opened with the existing #57
//! required reader lease; no mock pool is involved. External `Arc` holders
//! keep their own pool and reader lease alive independently of registry
//! residency.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use thiserror::Error;

use crate::search::{validate_generation_id, SearcherPool};

/// Default resident generation limit (fits A and B; C is capacity-rejected).
pub const DEFAULT_MAX_RESIDENT_GENERATIONS: usize = 2;
/// Hard upper bound for resident generations in one registry.
pub const HARD_MAX_RESIDENT_GENERATIONS: usize = 4;
/// Default read-only SQLite connections (workers) per resident pool.
pub const DEFAULT_WORKERS_PER_GENERATION: usize = 1;
/// Hard upper bound for workers per resident pool.
pub const HARD_MAX_WORKERS_PER_GENERATION: usize = 4;
/// Hard upper bound for registry-owned resident SQLite connections
/// (`max_resident_generations * workers_per_generation`).
pub const HARD_MAX_TOTAL_SQLITE_CONNECTIONS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetainedPoolRegistryOptions {
    pub max_resident_generations: usize,
    pub workers_per_generation: usize,
}

impl Default for RetainedPoolRegistryOptions {
    fn default() -> Self {
        Self {
            max_resident_generations: DEFAULT_MAX_RESIDENT_GENERATIONS,
            workers_per_generation: DEFAULT_WORKERS_PER_GENERATION,
        }
    }
}

impl RetainedPoolRegistryOptions {
    pub fn max_total_sqlite_connections(self) -> usize {
        self.max_resident_generations
            .saturating_mul(self.workers_per_generation)
    }
}

#[derive(Debug, Error)]
pub enum PoolRegistryError {
    #[error("invalid retained pool registry options: {reason}")]
    InvalidOptions { reason: String },
    #[error("invalid generation pin {generation:?}: {reason}")]
    InvalidGeneration { generation: String, reason: String },
    #[error("default generation is not initialized")]
    NoDefaultGeneration,
    #[error("registry default is already initialized to '{current}'")]
    AlreadyInitialized { current: String },
    #[error("generation '{generation}' is already being loaded concurrently (typed busy)")]
    LoadInProgress { generation: String },
    #[error(
        "resident generation capacity exceeded for '{generation}': resident={resident_generations}, loading={loading_generations}, max_resident={max_resident_generations}, workers_per_generation={workers_per_generation}, max_total_sqlite_connections={max_total_sqlite_connections}"
    )]
    CapacityExceeded {
        generation: String,
        resident_generations: usize,
        loading_generations: usize,
        max_resident_generations: usize,
        workers_per_generation: usize,
        max_total_sqlite_connections: usize,
    },
    #[error("expected default generation mismatch: expected '{expected}', current {actual:?}")]
    ExpectedDefaultMismatch {
        expected: String,
        actual: Option<String>,
    },
    #[error("generation '{generation}' failed to load: {source:#}")]
    LoadFailed {
        generation: String,
        #[source]
        source: anyhow::Error,
    },
    #[error("cannot release resident generation '{generation}' while it is the registry default")]
    CannotReleaseDefault { generation: String },
    #[error(
        "cannot release resident generation '{generation}': {strong_references} strong reference(s) still exist; drop external Arc/PooledSearcher holders first"
    )]
    PoolStillReferenced {
        generation: String,
        strong_references: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResidentPoolStatus {
    pub generation: String,
    pub is_default: bool,
    pub workers: usize,
    pub available_connections: usize,
    /// Strong references to the shared pool `Arc` (registry plus any external
    /// holders such as `PooledSearcher` or an explicit retained reader clone).
    pub strong_references: usize,
    pub has_reader_lease: bool,
}

/// Auditable registry resource gauges and cumulative counters. Gauges
/// (`default_generation`, resident/loading sets, connection counts) are
/// unchanged by a failed operation; failure counters increment for audit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolRegistryStatus {
    pub default_generation: Option<String>,
    pub resident_pools: Vec<ResidentPoolStatus>,
    pub loading_generations: Vec<String>,
    pub max_resident_generations: usize,
    pub workers_per_generation: usize,
    pub max_total_sqlite_connections: usize,
    /// Connections owned by currently resident registry pools.
    pub total_sqlite_connections: usize,
    /// Connections owned by resident pools plus in-flight load reservations.
    pub reserved_sqlite_connections: usize,
    pub load_attempts_total: u64,
    pub load_successes_total: u64,
    pub load_failures_total: u64,
    pub load_discarded_total: u64,
    pub load_in_progress_rejections_total: u64,
    pub capacity_rejections_total: u64,
    pub expected_mismatch_rejections_total: u64,
    pub switch_committed_total: u64,
    pub switch_noop_total: u64,
    pub releases_total: u64,
    /// Release attempts refused because external Arc/PooledSearcher holders
    /// still own the resident pool's connections and #57 reader lease.
    pub release_still_referenced_rejections_total: u64,
    /// Cumulative wall-clock microseconds spent in cold `SearcherPool` loads
    /// (validation + required reader lease + read-only connection pool open).
    pub cold_load_duration_micros_total: u64,
    pub cold_load_duration_micros_max: u64,
}

#[derive(Clone)]
pub struct DefaultSwitchReport {
    pub previous_generation: String,
    pub new_generation: String,
    pub noop: bool,
    pub target_loaded_cold: bool,
    pub target_reused_resident: bool,
    pub resident_generations: usize,
    pub total_sqlite_connections: usize,
    pub pool: Arc<SearcherPool>,
}

#[derive(Default)]
struct RegistryMetrics {
    load_attempts_total: u64,
    load_successes_total: u64,
    load_failures_total: u64,
    load_discarded_total: u64,
    load_in_progress_rejections_total: u64,
    capacity_rejections_total: u64,
    expected_mismatch_rejections_total: u64,
    switch_committed_total: u64,
    switch_noop_total: u64,
    releases_total: u64,
    release_still_referenced_rejections_total: u64,
    cold_load_duration_micros_total: u64,
    cold_load_duration_micros_max: u64,
}

#[derive(Default)]
struct RegistryState {
    default_generation: Option<String>,
    resident: BTreeMap<String, Arc<SearcherPool>>,
    /// generation -> unique in-flight load reservation id. A generation can
    /// only have one reservation at a time; the id lets a stale cleanup guard
    /// never remove a successor reservation (ABA-safe).
    loading: BTreeMap<String, u64>,
    next_load_id: u64,
    metrics: RegistryMetrics,
}

/// Bounded process-local registry of retained-generation reader pools plus one
/// explicit in-memory default generation pointer. Constructed with one fixed
/// index root; no operation accepts a different root or falls back to CURRENT.
pub struct RetainedPoolRegistry {
    index_dir: PathBuf,
    options: RetainedPoolRegistryOptions,
    state: Mutex<RegistryState>,
}

/// Drop guard for one in-flight cold-load slot. Normal completion disarms the
/// guard while holding the registry lock (after removing only its own
/// reservation id); this guard only acts on panic unwinding, where it clears
/// its own in-flight reservation so a panicking loader cannot permanently leak
/// capacity. It never removes a successor reservation with the same generation
/// (unique reservation id) and never touches the default pointer, resident
/// pools, or any external reader lease.
struct LoadingSlot<'a> {
    registry: &'a RetainedPoolRegistry,
    generation: String,
    reservation_id: u64,
    armed: bool,
}

impl<'a> LoadingSlot<'a> {
    fn new(registry: &'a RetainedPoolRegistry, generation: &str, reservation_id: u64) -> Self {
        Self {
            registry,
            generation: generation.to_string(),
            reservation_id,
            armed: true,
        }
    }

    /// Consume this reservation id under the registry lock and disarm the
    /// guard. Because the guard is disarmed before the lock is released, a
    /// later successor reservation for the same generation can never be
    /// removed by this guard's Drop.
    fn finish_locked(&mut self, state: &mut RegistryState) {
        if state.loading.get(&self.generation) == Some(&self.reservation_id) {
            state.loading.remove(&self.generation);
            self.armed = false;
        }
    }
}

impl Drop for LoadingSlot<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut state = self.registry.lock_state();
        if state.loading.get(&self.generation) == Some(&self.reservation_id) {
            state.loading.remove(&self.generation);
            if std::thread::panicking() {
                state.metrics.load_failures_total += 1;
            }
        }
    }
}

fn validate_generation_pin(generation: &str) -> Result<(), PoolRegistryError> {
    let invalid = |reason: &str| PoolRegistryError::InvalidGeneration {
        generation: generation.to_string(),
        reason: reason.to_string(),
    };
    if generation.is_empty() {
        return Err(invalid("generation must be non-empty"));
    }
    if generation.trim() != generation
        || generation
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(invalid(
            "generation must not contain whitespace or control characters (no trimming is performed)",
        ));
    }
    if generation == "CURRENT" {
        return Err(invalid(
            "reserved name CURRENT is not an explicit generation pin",
        ));
    }
    validate_generation_id(generation)
        .map_err(|_| invalid("expected one safe relative path component"))?;
    Ok(())
}

fn validate_options(options: RetainedPoolRegistryOptions) -> Result<(), PoolRegistryError> {
    if options.max_resident_generations == 0
        || options.max_resident_generations > HARD_MAX_RESIDENT_GENERATIONS
    {
        return Err(PoolRegistryError::InvalidOptions {
            reason: format!(
                "max_resident_generations must be 1..={HARD_MAX_RESIDENT_GENERATIONS}; got {}",
                options.max_resident_generations
            ),
        });
    }
    if options.workers_per_generation == 0
        || options.workers_per_generation > HARD_MAX_WORKERS_PER_GENERATION
    {
        return Err(PoolRegistryError::InvalidOptions {
            reason: format!(
                "workers_per_generation must be 1..={HARD_MAX_WORKERS_PER_GENERATION}; got {}",
                options.workers_per_generation
            ),
        });
    }
    let total = options.max_total_sqlite_connections();
    if total > HARD_MAX_TOTAL_SQLITE_CONNECTIONS {
        return Err(PoolRegistryError::InvalidOptions {
            reason: format!(
                "max_resident_generations * workers_per_generation ({total}) exceeds hard total SQLite connection limit {HARD_MAX_TOTAL_SQLITE_CONNECTIONS}"
            ),
        });
    }
    Ok(())
}

impl RetainedPoolRegistry {
    /// Create an empty registry fixed to one existing index root. No CURRENT
    /// read occurs and no directory is created.
    pub fn new(
        index_dir: impl Into<PathBuf>,
        options: RetainedPoolRegistryOptions,
    ) -> Result<Self, PoolRegistryError> {
        validate_options(options)?;
        let index_dir = index_dir.into();
        let meta =
            std::fs::metadata(&index_dir).map_err(|error| PoolRegistryError::InvalidOptions {
                reason: format!(
                    "index root is missing or unreadable ({}): {error}",
                    index_dir.display()
                ),
            })?;
        if !meta.is_dir() {
            return Err(PoolRegistryError::InvalidOptions {
                reason: format!("index root is not a directory: {}", index_dir.display()),
            });
        }
        Ok(Self {
            index_dir,
            options,
            state: Mutex::new(RegistryState::default()),
        })
    }

    pub fn with_default_options(index_dir: impl Into<PathBuf>) -> Result<Self, PoolRegistryError> {
        Self::new(index_dir, RetainedPoolRegistryOptions::default())
    }

    pub fn index_dir(&self) -> &Path {
        &self.index_dir
    }

    pub fn options(&self) -> RetainedPoolRegistryOptions {
        self.options
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, RegistryState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Explicit one-time initialization of the in-memory default generation.
    /// The target is fully validated and its required #57 reader lease is
    /// acquired before the default pointer is published; any failure leaves
    /// the registry uninitialized.
    pub fn initialize_default(
        &self,
        generation: &str,
    ) -> Result<Arc<SearcherPool>, PoolRegistryError> {
        validate_generation_pin(generation)?;
        let reservation_id = {
            let mut state = self.lock_state();
            if let Some(current) = &state.default_generation {
                return Err(PoolRegistryError::AlreadyInitialized {
                    current: current.clone(),
                });
            }
            if let Some(existing) = state.resident.get(generation).map(Arc::clone) {
                // Adopt an explicitly pinned resident pool without reloading.
                state.default_generation = Some(generation.to_string());
                return Ok(existing);
            }
            if state.loading.contains_key(generation) {
                state.metrics.load_in_progress_rejections_total += 1;
                return Err(PoolRegistryError::LoadInProgress {
                    generation: generation.to_string(),
                });
            }
            self.reserve_load_slot_locked(&mut state, generation)?
        };
        let mut loading_slot = LoadingSlot::new(self, generation, reservation_id);
        let (pool, duration_micros) = self.load_pool(generation);
        let mut state = self.lock_state();
        let pool = match pool {
            Ok(pool) => pool,
            Err(source) => {
                loading_slot.finish_locked(&mut state);
                self.record_load_failure(&mut state, duration_micros);
                return Err(PoolRegistryError::LoadFailed {
                    generation: generation.to_string(),
                    source,
                });
            }
        };
        if let Some(current) = state.default_generation.clone() {
            // Keep the loading reservation/capacity occupied until the losing
            // pool's real connections and #57 lease are dropped.
            drop(state);
            drop(pool);
            let mut state = self.lock_state();
            loading_slot.finish_locked(&mut state);
            self.record_load_success(&mut state, duration_micros);
            state.metrics.load_discarded_total += 1;
            return Err(PoolRegistryError::AlreadyInitialized { current });
        }
        loading_slot.finish_locked(&mut state);
        self.record_load_success(&mut state, duration_micros);
        state
            .resident
            .insert(generation.to_string(), Arc::clone(&pool));
        state.default_generation = Some(generation.to_string());
        Ok(pool)
    }

    /// Explicitly pin and retain a generation pool without touching the
    /// default pointer. A resident generation is reused (`Arc::clone`); a new
    /// generation undergoes a bounded cold load outside the registry lock and
    /// is rejected with typed capacity/busy/load errors on failure. The
    /// returned `Arc<SearcherPool>` keeps the pool and its #57 reader lease
    /// alive for as long as any caller-held clone lives.
    pub fn pin_generation(&self, generation: &str) -> Result<Arc<SearcherPool>, PoolRegistryError> {
        validate_generation_pin(generation)?;
        let reservation_id = {
            let mut state = self.lock_state();
            if let Some(pool) = state.resident.get(generation) {
                return Ok(Arc::clone(pool));
            }
            if state.loading.contains_key(generation) {
                state.metrics.load_in_progress_rejections_total += 1;
                return Err(PoolRegistryError::LoadInProgress {
                    generation: generation.to_string(),
                });
            }
            self.reserve_load_slot_locked(&mut state, generation)?
        };
        let mut loading_slot = LoadingSlot::new(self, generation, reservation_id);
        let (pool, duration_micros) = self.load_pool(generation);
        let mut state = self.lock_state();
        let pool = match pool {
            Ok(pool) => pool,
            Err(source) => {
                loading_slot.finish_locked(&mut state);
                self.record_load_failure(&mut state, duration_micros);
                drop(state);
                #[cfg(test)]
                test_hooks::maybe_pause_after_cleanup(&self.index_dir, generation);
                return Err(PoolRegistryError::LoadFailed {
                    generation: generation.to_string(),
                    source,
                });
            }
        };
        if let Some(current) = state.resident.get(generation).map(Arc::clone) {
            // Defensive: duplicate insertion cannot normally happen because
            // `loading` reserves the generation. Keep the reservation
            // occupied until the duplicate pool is actually dropped.
            drop(state);
            drop(pool);
            let mut state = self.lock_state();
            loading_slot.finish_locked(&mut state);
            self.record_load_success(&mut state, duration_micros);
            state.metrics.load_discarded_total += 1;
            return Ok(current);
        }
        loading_slot.finish_locked(&mut state);
        self.record_load_success(&mut state, duration_micros);
        state
            .resident
            .insert(generation.to_string(), Arc::clone(&pool));
        Ok(pool)
    }

    /// Return a resident generation pool without loading anything.
    pub fn get_resident(
        &self,
        generation: &str,
    ) -> Result<Option<Arc<SearcherPool>>, PoolRegistryError> {
        validate_generation_pin(generation)?;
        let state = self.lock_state();
        Ok(state.resident.get(generation).map(Arc::clone))
    }

    pub fn default_generation(&self) -> Option<String> {
        self.lock_state().default_generation.clone()
    }

    pub fn default_pool(&self) -> Result<Arc<SearcherPool>, PoolRegistryError> {
        let state = self.lock_state();
        let generation = state
            .default_generation
            .as_ref()
            .ok_or(PoolRegistryError::NoDefaultGeneration)?;
        let pool = state
            .resident
            .get(generation)
            .ok_or(PoolRegistryError::NoDefaultGeneration)?;
        Ok(Arc::clone(pool))
    }

    /// Explicit in-memory default-generation CAS:
    /// - only succeeds when the current in-memory default exactly equals
    ///   `expected`;
    /// - a target already resident is reused without reload/lease churn;
    /// - a cold target is fully validated and its required reader lease is
    ///   acquired outside the registry lock, then the current default is
    ///   re-checked under the lock before atomically publishing the new
    ///   default. Failure never changes the old default pointer or resident
    ///   gauges, and a raced load is discarded/releases its own lease.
    pub fn switch_default(
        &self,
        expected: &str,
        target: &str,
    ) -> Result<DefaultSwitchReport, PoolRegistryError> {
        validate_generation_pin(expected)?;
        validate_generation_pin(target)?;
        let reservation_id = {
            let mut state = self.lock_state();
            let actual = state.default_generation.clone();
            if actual.as_deref() != Some(expected) {
                state.metrics.expected_mismatch_rejections_total += 1;
                return Err(PoolRegistryError::ExpectedDefaultMismatch {
                    expected: expected.to_string(),
                    actual,
                });
            }
            if target == expected {
                let pool = state
                    .resident
                    .get(target)
                    .map(Arc::clone)
                    .ok_or(PoolRegistryError::NoDefaultGeneration)?;
                state.metrics.switch_noop_total += 1;
                return Ok(DefaultSwitchReport {
                    previous_generation: expected.to_string(),
                    new_generation: target.to_string(),
                    noop: true,
                    target_loaded_cold: false,
                    target_reused_resident: true,
                    resident_generations: state.resident.len(),
                    total_sqlite_connections: state.resident.len()
                        * self.options.workers_per_generation,
                    pool,
                });
            }
            if let Some(pool) = state.resident.get(target).map(Arc::clone) {
                state.default_generation = Some(target.to_string());
                state.metrics.switch_committed_total += 1;
                return Ok(DefaultSwitchReport {
                    previous_generation: expected.to_string(),
                    new_generation: target.to_string(),
                    noop: false,
                    target_loaded_cold: false,
                    target_reused_resident: true,
                    resident_generations: state.resident.len(),
                    total_sqlite_connections: state.resident.len()
                        * self.options.workers_per_generation,
                    pool,
                });
            }
            if state.loading.contains_key(target) {
                state.metrics.load_in_progress_rejections_total += 1;
                return Err(PoolRegistryError::LoadInProgress {
                    generation: target.to_string(),
                });
            }
            self.reserve_load_slot_locked(&mut state, target)?
        };
        let mut loading_slot = LoadingSlot::new(self, target, reservation_id);
        let (pool, duration_micros) = self.load_pool(target);
        let mut state = self.lock_state();
        let pool = match pool {
            Ok(pool) => pool,
            Err(source) => {
                loading_slot.finish_locked(&mut state);
                self.record_load_failure(&mut state, duration_micros);
                return Err(PoolRegistryError::LoadFailed {
                    generation: target.to_string(),
                    source,
                });
            }
        };
        let actual = state.default_generation.clone();
        if actual.as_deref() != Some(expected) {
            // Keep the loading reservation occupied until the unpublished
            // target pool's real connections and lease are fully dropped.
            drop(state);
            drop(pool);
            let mut state = self.lock_state();
            loading_slot.finish_locked(&mut state);
            self.record_load_success(&mut state, duration_micros);
            state.metrics.expected_mismatch_rejections_total += 1;
            state.metrics.load_discarded_total += 1;
            return Err(PoolRegistryError::ExpectedDefaultMismatch {
                expected: expected.to_string(),
                actual,
            });
        }
        loading_slot.finish_locked(&mut state);
        self.record_load_success(&mut state, duration_micros);
        state.resident.insert(target.to_string(), Arc::clone(&pool));
        state.default_generation = Some(target.to_string());
        state.metrics.switch_committed_total += 1;
        Ok(DefaultSwitchReport {
            previous_generation: expected.to_string(),
            new_generation: target.to_string(),
            noop: false,
            target_loaded_cold: true,
            target_reused_resident: false,
            resident_generations: state.resident.len(),
            total_sqlite_connections: state.resident.len() * self.options.workers_per_generation,
            pool,
        })
    }

    /// Release the registry's own strong reference to a non-default resident
    /// pool only when no external `Arc<SearcherPool>`/`PooledSearcher` holder
    /// remains. The ownership check and teardown are one registry-locked
    /// critical section: remove the map's `Arc`, consume it with atomic
    /// `Arc::try_unwrap` (a raced Weak upgrade or external strong holder makes
    /// `try_unwrap` fail and restores the map entry unchanged), then drop the
    /// owned `SearcherPool` (real SQLite connections + #57 lease) before
    /// releasing the registry lock/capacity slot. Therefore no Weak upgrade can
    /// resurrect a released pool and no concurrent cold load can observe the
    /// freed capacity before the old connections/lease are actually closed.
    /// No disk generation/pack/pointer deletion occurs.
    pub fn release_resident(&self, generation: &str) -> Result<bool, PoolRegistryError> {
        validate_generation_pin(generation)?;
        let mut state = self.lock_state();
        if state.default_generation.as_deref() == Some(generation) {
            return Err(PoolRegistryError::CannotReleaseDefault {
                generation: generation.to_string(),
            });
        }
        if state.loading.contains_key(generation) {
            state.metrics.load_in_progress_rejections_total += 1;
            return Err(PoolRegistryError::LoadInProgress {
                generation: generation.to_string(),
            });
        }
        let Some(pool_arc) = state.resident.remove(generation) else {
            return Ok(false);
        };
        #[cfg(test)]
        test_hooks::maybe_pause_before_try_unwrap(&self.index_dir, generation);
        match Arc::try_unwrap(pool_arc) {
            Ok(pool) => {
                #[cfg(test)]
                test_hooks::maybe_pause_before_release_drop(&self.index_dir, generation);
                // Drop the real pool/SQLite connections/lease while still
                // holding the registry lock so capacity cannot be reused early.
                drop(pool);
                state.metrics.releases_total += 1;
                Ok(true)
            }
            Err(restored) => {
                // `restored` still carries the map-side strong reference until
                // it is reinserted below, so this is registry + external count.
                let strong_references = Arc::strong_count(&restored);
                state.resident.insert(generation.to_string(), restored);
                state.metrics.release_still_referenced_rejections_total += 1;
                Err(PoolRegistryError::PoolStillReferenced {
                    generation: generation.to_string(),
                    strong_references,
                })
            }
        }
    }

    /// Snapshot of resource gauges and audit counters. Samples resident
    /// connection counts and strong-reference gauges under the registry lock
    /// without creating temporary `Arc` clones, so `status()` cannot perturb a
    /// concurrent `release_resident` external-reference check. Pool idle-lock
    /// operations never call back into the registry.
    pub fn status(&self) -> PoolRegistryStatus {
        let state = self.lock_state();
        let workers = self.options.workers_per_generation;
        let resident_pools = state
            .resident
            .iter()
            .map(|(generation, pool)| ResidentPoolStatus {
                generation: generation.clone(),
                is_default: state.default_generation.as_deref() == Some(generation.as_str()),
                // Configured per-generation SQLite connection capacity, not
                // `SearcherPool::workers()` (which reports only idle entries).
                workers,
                available_connections: pool.available_connections(),
                strong_references: Arc::strong_count(pool),
                has_reader_lease: pool.has_reader_lease(),
            })
            .collect::<Vec<_>>();
        let loading_generations: Vec<String> = state.loading.keys().cloned().collect();
        let total_sqlite_connections = resident_pools.len() * workers;
        let reserved_sqlite_connections =
            (resident_pools.len() + loading_generations.len()) * workers;
        PoolRegistryStatus {
            default_generation: state.default_generation.clone(),
            resident_pools,
            loading_generations,
            max_resident_generations: self.options.max_resident_generations,
            workers_per_generation: workers,
            max_total_sqlite_connections: self.options.max_total_sqlite_connections(),
            total_sqlite_connections,
            reserved_sqlite_connections,
            load_attempts_total: state.metrics.load_attempts_total,
            load_successes_total: state.metrics.load_successes_total,
            load_failures_total: state.metrics.load_failures_total,
            load_discarded_total: state.metrics.load_discarded_total,
            load_in_progress_rejections_total: state.metrics.load_in_progress_rejections_total,
            capacity_rejections_total: state.metrics.capacity_rejections_total,
            expected_mismatch_rejections_total: state.metrics.expected_mismatch_rejections_total,
            switch_committed_total: state.metrics.switch_committed_total,
            switch_noop_total: state.metrics.switch_noop_total,
            releases_total: state.metrics.releases_total,
            release_still_referenced_rejections_total: state
                .metrics
                .release_still_referenced_rejections_total,
            cold_load_duration_micros_total: state.metrics.cold_load_duration_micros_total,
            cold_load_duration_micros_max: state.metrics.cold_load_duration_micros_max,
        }
    }

    fn record_load_failure(&self, state: &mut RegistryState, duration_micros: u64) {
        state.metrics.load_failures_total += 1;
        state.metrics.cold_load_duration_micros_total = state
            .metrics
            .cold_load_duration_micros_total
            .saturating_add(duration_micros);
        state.metrics.cold_load_duration_micros_max = state
            .metrics
            .cold_load_duration_micros_max
            .max(duration_micros);
    }

    fn record_load_success(&self, state: &mut RegistryState, duration_micros: u64) {
        state.metrics.load_successes_total += 1;
        state.metrics.cold_load_duration_micros_total = state
            .metrics
            .cold_load_duration_micros_total
            .saturating_add(duration_micros);
        state.metrics.cold_load_duration_micros_max = state
            .metrics
            .cold_load_duration_micros_max
            .max(duration_micros);
    }

    fn reserve_load_slot_locked(
        &self,
        state: &mut RegistryState,
        generation: &str,
    ) -> Result<u64, PoolRegistryError> {
        let resident = state.resident.len();
        let loading = state.loading.len();
        if resident + loading >= self.options.max_resident_generations {
            state.metrics.capacity_rejections_total += 1;
            return Err(PoolRegistryError::CapacityExceeded {
                generation: generation.to_string(),
                resident_generations: resident,
                loading_generations: loading,
                max_resident_generations: self.options.max_resident_generations,
                workers_per_generation: self.options.workers_per_generation,
                max_total_sqlite_connections: self.options.max_total_sqlite_connections(),
            });
        }
        state.next_load_id = state.next_load_id.wrapping_add(1);
        let reservation_id = state.next_load_id;
        state.loading.insert(generation.to_string(), reservation_id);
        state.metrics.load_attempts_total += 1;
        Ok(reservation_id)
    }

    fn load_pool(&self, generation: &str) -> (anyhow::Result<Arc<SearcherPool>>, u64) {
        #[cfg(test)]
        {
            test_hooks::maybe_pause_load(&self.index_dir, generation);
            test_hooks::maybe_panic_load(&self.index_dir, generation);
        }
        let started = Instant::now();
        let result = SearcherPool::open_generation_with_required_lease(
            &self.index_dir,
            generation,
            self.options.workers_per_generation,
        );
        let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        (result, micros)
    }
}

#[cfg(test)]
mod test_hooks {
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{self, Receiver, SyncSender};
    use std::sync::{Mutex, OnceLock};

    struct Pause {
        index_dir: PathBuf,
        generation: String,
        entered_tx: SyncSender<()>,
        release_rx: Mutex<Receiver<()>>,
    }

    fn slot() -> &'static Mutex<Option<Pause>> {
        static PAUSE: OnceLock<Mutex<Option<Pause>>> = OnceLock::new();
        PAUSE.get_or_init(|| Mutex::new(None))
    }

    /// Arm a one-shot pause for a single generation load. Returns the
    /// entered-wait receiver and the release sender for real-pool concurrency
    /// tests (no mocked pool).
    pub(crate) fn arm_load_pause(
        index_dir: &Path,
        generation: &str,
    ) -> (Receiver<()>, SyncSender<()>) {
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        *slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Pause {
            index_dir: index_dir.to_path_buf(),
            generation: generation.to_string(),
            entered_tx,
            release_rx: Mutex::new(release_rx),
        });
        (entered_rx, release_tx)
    }

    pub(crate) fn maybe_pause_load(index_dir: &Path, generation: &str) {
        let pause = {
            let mut guard = slot()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard
                .as_ref()
                .is_some_and(|pause| pause.index_dir == index_dir && pause.generation == generation)
            {
                guard.take()
            } else {
                None
            }
        };
        if let Some(pause) = pause {
            let _ = pause.entered_tx.send(());
            let receiver = pause.release_rx.lock().unwrap();
            let _ = receiver.recv();
        }
    }

    fn panic_slot() -> &'static Mutex<Option<(PathBuf, String)>> {
        static PANIC: OnceLock<Mutex<Option<(PathBuf, String)>>> = OnceLock::new();
        PANIC.get_or_init(|| Mutex::new(None))
    }

    /// Arm a one-shot panic inside the real load path for one index root and
    /// generation. Used only to verify the LoadingSlot drop guard on unwind.
    pub(crate) fn arm_load_panic(index_dir: &Path, generation: &str) {
        *panic_slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some((index_dir.to_path_buf(), generation.to_string()));
    }

    pub(crate) fn maybe_panic_load(index_dir: &Path, generation: &str) {
        let armed = {
            let mut guard = panic_slot()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard
                .as_ref()
                .is_some_and(|(dir, gen)| dir == index_dir && gen == generation)
            {
                guard.take();
                true
            } else {
                false
            }
        };
        if armed {
            panic!("injected test-only panic during load of generation '{generation}'");
        }
    }

    fn release_before_try_slot() -> &'static Mutex<Option<Pause>> {
        static RELEASE_BEFORE_TRY: OnceLock<Mutex<Option<Pause>>> = OnceLock::new();
        RELEASE_BEFORE_TRY.get_or_init(|| Mutex::new(None))
    }

    fn release_before_drop_slot() -> &'static Mutex<Option<Pause>> {
        static RELEASE_BEFORE_DROP: OnceLock<Mutex<Option<Pause>>> = OnceLock::new();
        RELEASE_BEFORE_DROP.get_or_init(|| Mutex::new(None))
    }

    fn arm_pause_slot(
        slot: &'static Mutex<Option<Pause>>,
        index_dir: &Path,
        generation: &str,
    ) -> (Receiver<()>, SyncSender<()>) {
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Pause {
            index_dir: index_dir.to_path_buf(),
            generation: generation.to_string(),
            entered_tx,
            release_rx: Mutex::new(release_rx),
        });
        (entered_rx, release_tx)
    }

    fn maybe_pause_slot(slot: &'static Mutex<Option<Pause>>, index_dir: &Path, generation: &str) {
        let pause = {
            let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard
                .as_ref()
                .is_some_and(|pause| pause.index_dir == index_dir && pause.generation == generation)
            {
                guard.take()
            } else {
                None
            }
        };
        if let Some(pause) = pause {
            let _ = pause.entered_tx.send(());
            let receiver = pause.release_rx.lock().unwrap();
            let _ = receiver.recv();
        }
    }

    /// Pause release_resident after removing the registry map Arc and before
    /// the atomic Arc::try_unwrap, while the registry lock is held.
    pub(crate) fn arm_release_before_try_pause(
        index_dir: &Path,
        generation: &str,
    ) -> (Receiver<()>, SyncSender<()>) {
        arm_pause_slot(release_before_try_slot(), index_dir, generation)
    }

    pub(crate) fn maybe_pause_before_try_unwrap(index_dir: &Path, generation: &str) {
        maybe_pause_slot(release_before_try_slot(), index_dir, generation);
    }

    /// Pause release_resident after successful Arc::try_unwrap and before
    /// dropping the real pool/SQLite/lease, while the registry lock is held.
    pub(crate) fn arm_release_before_drop_pause(
        index_dir: &Path,
        generation: &str,
    ) -> (Receiver<()>, SyncSender<()>) {
        arm_pause_slot(release_before_drop_slot(), index_dir, generation)
    }

    pub(crate) fn maybe_pause_before_release_drop(index_dir: &Path, generation: &str) {
        maybe_pause_slot(release_before_drop_slot(), index_dir, generation);
    }

    fn cleanup_slot() -> &'static Mutex<Option<Pause>> {
        static CLEANUP: OnceLock<Mutex<Option<Pause>>> = OnceLock::new();
        CLEANUP.get_or_init(|| Mutex::new(None))
    }

    /// Arm a one-shot pause immediately after a failed pin cleanup releases
    /// the registry lock and disarms its LoadingSlot. Used to deterministically
    /// interleave a successor reservation on the same generation (ABA guard).
    pub(crate) fn arm_cleanup_pause(
        index_dir: &Path,
        generation: &str,
    ) -> (Receiver<()>, SyncSender<()>) {
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        *cleanup_slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Pause {
            index_dir: index_dir.to_path_buf(),
            generation: generation.to_string(),
            entered_tx,
            release_rx: Mutex::new(release_rx),
        });
        (entered_rx, release_tx)
    }

    pub(crate) fn maybe_pause_after_cleanup(index_dir: &Path, generation: &str) {
        let pause = {
            let mut guard = cleanup_slot()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard
                .as_ref()
                .is_some_and(|pause| pause.index_dir == index_dir && pause.generation == generation)
            {
                guard.take()
            } else {
                None
            }
        };
        if let Some(pause) = pause {
            let _ = pause.entered_tx.send(());
            let receiver = pause.release_rx.lock().unwrap();
            let _ = receiver.recv();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::{build_index, IndexOptions};
    use std::time::Duration;

    fn write(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn build_fixture() -> (tempfile::TempDir, tempfile::TempDir, String, String, String) {
        let root = tempfile::tempdir().unwrap();
        let index = tempfile::tempdir().unwrap();
        write(root.path(), "src/a.c", "int a(void) { return 1; }\n");
        build_index(&IndexOptions::new(root.path(), index.path())).unwrap();
        let gen_a = std::fs::read_to_string(index.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        write(root.path(), "src/a.c", "int a(void) { return 2; }\n");
        build_index(&IndexOptions::new(root.path(), index.path())).unwrap();
        let gen_b = std::fs::read_to_string(index.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        write(root.path(), "src/a.c", "int a(void) { return 3; }\n");
        build_index(&IndexOptions::new(root.path(), index.path())).unwrap();
        let gen_c = std::fs::read_to_string(index.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        (root, index, gen_a, gen_b, gen_c)
    }

    fn pause_test_serial() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lease_files(index: &Path, generation: &str) -> Vec<std::path::PathBuf> {
        let dir = index.join(".reader-leases").join(generation);
        match std::fs::read_dir(dir) {
            Ok(entries) => {
                let mut files: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
                files.sort();
                files
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("read lease dir for {generation}: {error}"),
        }
    }

    fn assert_status_gauges(
        status: &PoolRegistryStatus,
        default: Option<&str>,
        resident: &[&str],
        loading: &[&str],
        workers: usize,
    ) {
        assert_eq!(status.default_generation.as_deref(), default);
        let mut resident_ids: Vec<&str> = status
            .resident_pools
            .iter()
            .map(|pool| pool.generation.as_str())
            .collect();
        resident_ids.sort_unstable();
        let mut expected_resident = resident.to_vec();
        expected_resident.sort_unstable();
        assert_eq!(resident_ids, expected_resident);
        let loading_ids: Vec<&str> = status
            .loading_generations
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(loading_ids, loading);
        assert_eq!(status.workers_per_generation, workers);
        assert_eq!(status.total_sqlite_connections, resident.len() * workers);
        assert_eq!(
            status.reserved_sqlite_connections,
            (resident.len() + loading.len()) * workers
        );
        assert!(status.total_sqlite_connections <= status.max_total_sqlite_connections);
        assert!(status.reserved_sqlite_connections <= status.max_total_sqlite_connections);
    }

    fn expect_error<T>(result: Result<T, PoolRegistryError>, context: &str) -> PoolRegistryError {
        match result {
            Ok(_) => panic!("{context}"),
            Err(error) => error,
        }
    }

    #[test]
    fn options_validation_enforces_explicit_hard_bounds() {
        let (_root, index, _a, _b, _c) = build_fixture();
        for (max, workers) in [(0, 1), (5, 1), (1, 0), (1, 5), (4, 4), (3, 3)] {
            let error = expect_error(
                RetainedPoolRegistry::new(
                    index.path(),
                    RetainedPoolRegistryOptions {
                        max_resident_generations: max,
                        workers_per_generation: workers,
                    },
                ),
                "invalid options must be rejected",
            );
            assert!(
                matches!(error, PoolRegistryError::InvalidOptions { .. }),
                "{error}"
            );
        }
        let valid = RetainedPoolRegistry::new(
            index.path(),
            RetainedPoolRegistryOptions {
                max_resident_generations: 4,
                workers_per_generation: 2,
            },
        )
        .unwrap();
        assert_eq!(valid.options().max_total_sqlite_connections(), 8);
        let missing = index.path().join("does-not-exist");
        let error = expect_error(
            RetainedPoolRegistry::with_default_options(&missing),
            "missing index root rejected",
        );
        assert!(
            matches!(error, PoolRegistryError::InvalidOptions { .. }),
            "{error}"
        );
        assert!(!missing.exists());
    }

    #[test]
    fn concurrent_same_generation_load_is_typed_busy_and_reserves_capacity() {
        let _serial = pause_test_serial();
        let (_root, index, gen_a, gen_b, gen_c) = build_fixture();
        let registry = Arc::new(RetainedPoolRegistry::with_default_options(index.path()).unwrap());
        let _pool_a = registry.initialize_default(&gen_a).unwrap();
        let (entered_rx, release_tx) = test_hooks::arm_load_pause(index.path(), &gen_b);
        let worker_registry = Arc::clone(&registry);
        let gen_b_for_thread = gen_b.clone();
        let worker = std::thread::spawn(move || worker_registry.pin_generation(&gen_b_for_thread));
        entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("worker must enter paused real load");
        let busy = match registry.pin_generation(&gen_b) {
            Ok(_) => panic!("concurrent same-generation load must be typed busy"),
            Err(error) => error,
        };
        assert!(
            matches!(busy, PoolRegistryError::LoadInProgress { .. }),
            "{busy}"
        );
        let switch_busy = match registry.switch_default(&gen_a, &gen_b) {
            Ok(_) => panic!("switch target currently loading must be typed busy"),
            Err(error) => error,
        };
        assert!(
            matches!(switch_busy, PoolRegistryError::LoadInProgress { .. }),
            "{switch_busy}"
        );
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_a),
            &[gen_a.as_str()],
            &[gen_b.as_str()],
            1,
        );
        assert_eq!(status.load_in_progress_rejections_total, 2);
        let capacity = match registry.pin_generation(&gen_c) {
            Ok(_) => panic!("loading reservation must count against capacity"),
            Err(error) => error,
        };
        assert!(
            matches!(capacity, PoolRegistryError::CapacityExceeded { .. }),
            "{capacity}"
        );
        assert_eq!(registry.status().capacity_rejections_total, 1);
        assert!(registry.get_resident(&gen_c).unwrap().is_none());
        release_tx.send(()).unwrap();
        let pool_b = worker.join().unwrap().unwrap();
        assert_eq!(pool_b.snapshot_id(), gen_b);
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_a),
            &[gen_a.as_str(), gen_b.as_str()],
            &[],
            1,
        );
        assert_eq!(status.load_attempts_total, 2);
        assert_eq!(status.load_successes_total, 2);
        assert_eq!(status.load_in_progress_rejections_total, 2);
        assert_eq!(status.capacity_rejections_total, 1);
    }

    #[test]
    fn failed_initialize_and_unsafe_pins_leave_empty_registry_unchanged() {
        let (_root, index, gen_a, _gen_b, _gen_c) = build_fixture();
        let registry = RetainedPoolRegistry::with_default_options(index.path()).unwrap();
        for bad in [
            "", " ", " A", "A ", "A B", "A\t", "A\n", "CURRENT", ".", "..", "../A", "a/b", "a\\b",
            "C:drive",
        ] {
            let error = expect_error(registry.pin_generation(bad), "unsafe pin must be rejected");
            assert!(
                matches!(error, PoolRegistryError::InvalidGeneration { .. }),
                "{bad:?}: {error}"
            );
        }
        for bad in ["", "CURRENT", "../A"] {
            let error = expect_error(
                registry.initialize_default(bad),
                "unsafe default pin must be rejected",
            );
            assert!(
                matches!(error, PoolRegistryError::InvalidGeneration { .. }),
                "{bad:?}: {error}"
            );
        }
        assert!(lease_files(index.path(), &gen_a).is_empty());
        let status = registry.status();
        assert_status_gauges(&status, None, &[], &[], 1);
        assert_eq!(status.load_attempts_total, 0);
        assert_eq!(status.load_failures_total, 0);

        let missing = expect_error(
            registry.initialize_default("gen-does-not-exist"),
            "missing generation must fail",
        );
        assert!(matches!(missing, PoolRegistryError::LoadFailed { .. }));
        let status = registry.status();
        assert_status_gauges(&status, None, &[], &[], 1);
        assert_eq!(status.load_attempts_total, 1);
        assert_eq!(status.load_successes_total, 0);
        assert_eq!(status.load_failures_total, 1);
        assert_eq!(status.load_discarded_total, 0);
        assert!(lease_files(index.path(), "gen-does-not-exist").is_empty());
        assert!(matches!(
            registry.default_pool(),
            Err(PoolRegistryError::NoDefaultGeneration)
        ));

        let pool_a = registry.initialize_default(&gen_a).unwrap();
        assert_eq!(pool_a.snapshot_id(), gen_a);
        assert!(pool_a.has_reader_lease());
        assert_eq!(lease_files(index.path(), &gen_a).len(), 1);
        let error = expect_error(
            registry.initialize_default(&gen_a),
            "second initialization must be rejected",
        );
        assert!(
            matches!(error, PoolRegistryError::AlreadyInitialized { .. }),
            "{error}"
        );
        let status = registry.status();
        assert_status_gauges(&status, Some(&gen_a), &[gen_a.as_str()], &[], 1);
        assert_eq!(status.load_attempts_total, 2);
        assert_eq!(status.load_successes_total, 1);
        assert_eq!(status.load_failures_total, 1);
        assert_eq!(status.load_discarded_total, 0);
    }

    #[test]
    fn initialization_race_discards_losing_pool_and_keeps_first_default() {
        let _serial = pause_test_serial();
        let (_root, index, gen_a, gen_b, _gen_c) = build_fixture();
        let registry = Arc::new(RetainedPoolRegistry::with_default_options(index.path()).unwrap());
        let (entered_rx, release_tx) = test_hooks::arm_load_pause(index.path(), &gen_b);
        let worker_registry = Arc::clone(&registry);
        let gen_b_for_thread = gen_b.clone();
        let worker =
            std::thread::spawn(move || worker_registry.initialize_default(&gen_b_for_thread));
        entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("worker must enter paused real load");
        let pool_a = registry.initialize_default(&gen_a).unwrap();
        assert_eq!(pool_a.snapshot_id(), gen_a);
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_a),
            &[gen_a.as_str()],
            &[gen_b.as_str()],
            1,
        );
        release_tx.send(()).unwrap();
        let error = match worker.join().unwrap() {
            Ok(_) => panic!("losing initializer must not publish a second default"),
            Err(error) => error,
        };
        assert!(
            matches!(&error, PoolRegistryError::AlreadyInitialized { current } if current == &gen_a),
            "{error}"
        );
        let status = registry.status();
        assert_status_gauges(&status, Some(&gen_a), &[gen_a.as_str()], &[], 1);
        assert_eq!(status.load_attempts_total, 2);
        assert_eq!(status.load_successes_total, 2);
        assert_eq!(status.load_failures_total, 0);
        assert_eq!(status.load_discarded_total, 1);
        assert_eq!(lease_files(index.path(), &gen_a).len(), 1);
        assert!(lease_files(index.path(), &gen_b).is_empty());
        assert!(registry.get_resident(&gen_b).unwrap().is_none());
    }

    #[test]
    fn cold_switch_expected_race_discards_unpublished_target_and_keeps_newer_default() {
        let _serial = pause_test_serial();
        let (_root, index, gen_a, gen_b, gen_c) = build_fixture();
        let registry = Arc::new(
            RetainedPoolRegistry::new(
                index.path(),
                RetainedPoolRegistryOptions {
                    max_resident_generations: 3,
                    workers_per_generation: 1,
                },
            )
            .unwrap(),
        );
        let _pool_a = registry.initialize_default(&gen_a).unwrap();
        let (entered_rx, release_tx) = test_hooks::arm_load_pause(index.path(), &gen_b);
        let worker_registry = Arc::clone(&registry);
        let gen_a_for_thread = gen_a.clone();
        let gen_b_for_thread = gen_b.clone();
        let worker = std::thread::spawn(move || {
            worker_registry.switch_default(&gen_a_for_thread, &gen_b_for_thread)
        });
        entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("worker must enter paused real load");
        let committed_c = registry.switch_default(&gen_a, &gen_c).unwrap();
        assert_eq!(committed_c.previous_generation, gen_a);
        assert_eq!(committed_c.new_generation, gen_c);
        assert!(committed_c.target_loaded_cold);
        assert!(!committed_c.target_reused_resident);
        assert_eq!(committed_c.pool.snapshot_id(), gen_c);
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_c),
            &[gen_a.as_str(), gen_c.as_str()],
            &[gen_b.as_str()],
            1,
        );
        assert_eq!(status.reserved_sqlite_connections, 3);
        assert!(status.reserved_sqlite_connections <= status.max_total_sqlite_connections);
        release_tx.send(()).unwrap();
        let error = match worker.join().unwrap() {
            Ok(_) => panic!("raced switch target must not override the newer default"),
            Err(error) => error,
        };
        assert!(
            matches!(
                &error,
                PoolRegistryError::ExpectedDefaultMismatch { expected, actual }
                    if expected == &gen_a && actual.as_deref() == Some(gen_c.as_str())
            ),
            "{error}"
        );
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_c),
            &[gen_a.as_str(), gen_c.as_str()],
            &[],
            1,
        );
        assert_eq!(status.load_attempts_total, 3);
        assert_eq!(status.load_successes_total, 3);
        assert_eq!(status.load_failures_total, 0);
        assert_eq!(status.load_discarded_total, 1);
        assert_eq!(status.expected_mismatch_rejections_total, 1);
        assert_eq!(status.switch_committed_total, 1);
        assert!(lease_files(index.path(), &gen_b).is_empty());
        assert!(registry.get_resident(&gen_b).unwrap().is_none());
        assert_eq!(
            registry.default_generation().as_deref(),
            Some(gen_c.as_str())
        );
    }

    #[test]
    fn initialize_default_adopts_existing_pin_without_reloading() {
        let (_root, index, gen_a, _gen_b, _gen_c) = build_fixture();
        let registry = RetainedPoolRegistry::with_default_options(index.path()).unwrap();
        let pinned = registry.pin_generation(&gen_a).unwrap();
        assert_eq!(lease_files(index.path(), &gen_a).len(), 1);
        assert_eq!(registry.default_generation(), None);
        let initialized = registry.initialize_default(&gen_a).unwrap();
        assert!(Arc::ptr_eq(&pinned, &initialized));
        let status = registry.status();
        assert_status_gauges(&status, Some(&gen_a), &[gen_a.as_str()], &[], 1);
        assert_eq!(status.load_attempts_total, 1);
        assert_eq!(status.load_successes_total, 1);
        assert_eq!(lease_files(index.path(), &gen_a).len(), 1);
    }

    #[test]
    fn load_panic_clears_loading_slot_and_does_not_leak_capacity() {
        let _serial = pause_test_serial();
        let (_root, index, gen_a, gen_b, _gen_c) = build_fixture();
        let registry = Arc::new(RetainedPoolRegistry::with_default_options(index.path()).unwrap());
        let pool_a = registry.initialize_default(&gen_a).unwrap();
        assert_eq!(lease_files(index.path(), &gen_a).len(), 1);

        test_hooks::arm_load_panic(index.path(), &gen_b);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            registry.switch_default(&gen_a, &gen_b)
        }));
        assert!(panicked.is_err(), "armed load panic must unwind");
        let status = registry.status();
        assert_status_gauges(&status, Some(&gen_a), &[gen_a.as_str()], &[], 1);
        assert_eq!(status.load_attempts_total, 2);
        assert_eq!(status.load_successes_total, 1);
        assert_eq!(status.load_failures_total, 1);
        assert_eq!(status.load_discarded_total, 0);
        assert_eq!(status.switch_committed_total, 0);
        assert_eq!(status.expected_mismatch_rejections_total, 0);
        assert_eq!(status.capacity_rejections_total, 0);
        assert!(registry.get_resident(&gen_b).unwrap().is_none());
        assert!(lease_files(index.path(), &gen_b).is_empty());
        assert!(Arc::ptr_eq(&registry.default_pool().unwrap(), &pool_a));

        // Capacity was not consumed by the unwound in-flight load: B can now
        // load and A->B can commit normally, still within the default 2 slots.
        let pool_b = registry.pin_generation(&gen_b).unwrap();
        assert_eq!(pool_b.snapshot_id(), gen_b);
        assert_eq!(lease_files(index.path(), &gen_b).len(), 1);
        let report = registry.switch_default(&gen_a, &gen_b).unwrap();
        assert_eq!(report.new_generation, gen_b);
        assert!(report.target_reused_resident);
        assert!(Arc::ptr_eq(&report.pool, &pool_b));
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_b),
            &[gen_a.as_str(), gen_b.as_str()],
            &[],
            1,
        );
        assert_eq!(status.load_attempts_total, 3);
        assert_eq!(status.load_successes_total, 2);
        assert_eq!(status.load_failures_total, 1);
        assert_eq!(status.switch_committed_total, 1);
        assert_eq!(status.reserved_sqlite_connections, 2);

        // The same guard also protects initialize_default on an empty
        // registry: panic clears loading and leaves the default uninitialized.
        let registry = Arc::new(RetainedPoolRegistry::with_default_options(index.path()).unwrap());
        test_hooks::arm_load_panic(index.path(), &gen_a);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            registry.initialize_default(&gen_a)
        }));
        assert!(panicked.is_err(), "armed initialize panic must unwind");
        let status = registry.status();
        assert_status_gauges(&status, None, &[], &[], 1);
        assert_eq!(status.load_attempts_total, 1);
        assert_eq!(status.load_successes_total, 0);
        assert_eq!(status.load_failures_total, 1);
        assert_eq!(status.reserved_sqlite_connections, 0);
        assert!(registry.default_generation().is_none());
        assert!(registry.get_resident(&gen_a).unwrap().is_none());

        // Fresh registry now initializes A cleanly (a separate lease on A is
        // valid alongside the first registry's A lease in this process).
        let initialized = registry.initialize_default(&gen_a).unwrap();
        assert_eq!(initialized.snapshot_id(), gen_a);
        assert!(initialized.has_reader_lease());
        let status = registry.status();
        assert_status_gauges(&status, Some(&gen_a), &[gen_a.as_str()], &[], 1);
        assert_eq!(status.load_attempts_total, 2);
        assert_eq!(status.load_successes_total, 1);
        assert_eq!(status.load_failures_total, 1);
        assert_eq!(status.load_discarded_total, 0);
    }

    #[test]
    fn pin_reuse_release_and_external_reference_status_are_exact() {
        let (_root, index, gen_a, gen_b, gen_c) = build_fixture();
        let registry = RetainedPoolRegistry::with_default_options(index.path()).unwrap();
        let pool_a = registry.initialize_default(&gen_a).unwrap();
        assert_eq!(lease_files(index.path(), &gen_a).len(), 1);

        // Only the registry map holds A after dropping the returned Arc, so
        // status must not count its own temporary sampling Arc.
        drop(pool_a);
        let status = registry.status();
        let resident_a = status
            .resident_pools
            .iter()
            .find(|pool| pool.generation == gen_a)
            .unwrap();
        assert_eq!(resident_a.strong_references, 1);
        assert!(resident_a.has_reader_lease);
        assert_eq!(resident_a.available_connections, 1);
        assert_eq!(resident_a.workers, 1);

        let external_b = registry.pin_generation(&gen_b).unwrap();
        assert_eq!(lease_files(index.path(), &gen_b).len(), 1);
        let reused_b = registry.pin_generation(&gen_b).unwrap();
        assert!(Arc::ptr_eq(&external_b, &reused_b));
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_a),
            &[gen_a.as_str(), gen_b.as_str()],
            &[],
            1,
        );
        let resident_b = status
            .resident_pools
            .iter()
            .find(|pool| pool.generation == gen_b)
            .unwrap();
        assert_eq!(resident_b.strong_references, 3);
        assert!(!resident_b.is_default);
        assert_eq!(status.load_attempts_total, 2);
        assert_eq!(status.load_successes_total, 2);

        let error = registry
            .release_resident(&gen_a)
            .expect_err("default generation cannot be released");
        assert!(
            matches!(error, PoolRegistryError::CannotReleaseDefault { .. }),
            "{error}"
        );
        assert!(!registry.release_resident(&gen_c).unwrap());
        assert_eq!(registry.status().releases_total, 0);

        // External Arc holders keep B's real connections and lease counted in
        // the bounded capacity ledger: release fails closed while they exist.
        let error = registry
            .release_resident(&gen_b)
            .expect_err("external Arc holders must block release");
        assert!(
            matches!(
                &error,
                PoolRegistryError::PoolStillReferenced {
                    generation,
                    strong_references: 3,
                } if generation == &gen_b
            ),
            "{error}"
        );
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_a),
            &[gen_a.as_str(), gen_b.as_str()],
            &[],
            1,
        );
        assert_eq!(status.release_still_referenced_rejections_total, 1);
        assert_eq!(status.releases_total, 0);
        assert!(registry.get_resident(&gen_b).unwrap().is_some());
        assert_eq!(lease_files(index.path(), &gen_b).len(), 1);
        let held = external_b
            .acquire()
            .expect("external pool still has connection");
        assert_eq!(held.snapshot_id(), gen_b);
        drop(held);
        drop(reused_b);
        let error = registry
            .release_resident(&gen_b)
            .expect_err("remaining external Arc must still block release");
        assert!(
            matches!(
                &error,
                PoolRegistryError::PoolStillReferenced {
                    generation,
                    strong_references: 2,
                } if generation == &gen_b
            ),
            "{error}"
        );
        assert_eq!(lease_files(index.path(), &gen_b).len(), 1);
        drop(external_b);
        // The registry map still owns the pool (and its lease) even after the
        // last external holder drops, so it remains counted and readable.
        assert_eq!(lease_files(index.path(), &gen_b).len(), 1);
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_a),
            &[gen_a.as_str(), gen_b.as_str()],
            &[],
            1,
        );
        assert_eq!(status.release_still_referenced_rejections_total, 2);
        let resident_b = status
            .resident_pools
            .iter()
            .find(|pool| pool.generation == gen_b)
            .unwrap();
        assert_eq!(resident_b.strong_references, 1);
        assert!(registry.release_resident(&gen_b).unwrap());
        assert_eq!(registry.status().releases_total, 1);
        assert!(!registry.release_resident(&gen_b).unwrap());
        assert!(registry.get_resident(&gen_b).unwrap().is_none());
        assert!(lease_files(index.path(), &gen_b).is_empty());
        let status = registry.status();
        assert_status_gauges(&status, Some(&gen_a), &[gen_a.as_str()], &[], 1);
        assert_eq!(status.load_attempts_total, 2);

        // Re-pinning after explicit release is a fresh cold load (new pool
        // and lease), never an implicit fallback to the default.
        let reloaded_b = registry.pin_generation(&gen_b).unwrap();
        assert_eq!(reloaded_b.snapshot_id(), gen_b);
        assert!(reloaded_b.has_reader_lease());
        assert_eq!(lease_files(index.path(), &gen_b).len(), 1);
        let status = registry.status();
        assert_eq!(status.load_attempts_total, 3);
        assert_eq!(status.load_successes_total, 3);
        drop(reloaded_b);
        drop(registry);
        assert!(lease_files(index.path(), &gen_a).is_empty());
        assert!(lease_files(index.path(), &gen_b).is_empty());
    }

    #[test]
    fn stale_loading_guard_does_not_remove_successor_reservation_aba() {
        let _serial = pause_test_serial();
        let (_root, index, gen_a, _gen_b, gen_c) = build_fixture();
        let registry = Arc::new(RetainedPoolRegistry::with_default_options(index.path()).unwrap());
        let _pool_a = registry.initialize_default(&gen_a).unwrap();
        let missing = "gen-missing";

        // First operation fails normally and pauses after its state cleanup
        // (LoadingSlot already disarmed) before returning.
        let (cleanup_entered, cleanup_release) =
            test_hooks::arm_cleanup_pause(index.path(), missing);
        let first_registry = Arc::clone(&registry);
        let first = std::thread::spawn(move || first_registry.pin_generation(missing));
        cleanup_entered
            .recv_timeout(Duration::from_secs(10))
            .expect("first failure reached post-cleanup pause");

        // Successor reserves the same generation and pauses inside the real
        // load path. The old operation's guard has not dropped yet.
        let (load_entered, load_release) = test_hooks::arm_load_pause(index.path(), missing);
        let second_registry = Arc::clone(&registry);
        let second = std::thread::spawn(move || second_registry.pin_generation(missing));
        load_entered
            .recv_timeout(Duration::from_secs(10))
            .expect("successor entered paused real load");
        let status = registry.status();
        assert_status_gauges(&status, Some(&gen_a), &[gen_a.as_str()], &[missing], 1);

        // Let the old failing operation return and drop its disarmed guard.
        // It must not remove the successor's reservation.
        cleanup_release.send(()).unwrap();
        let first_error = expect_error(first.join().unwrap(), "first missing load must fail");
        assert!(matches!(first_error, PoolRegistryError::LoadFailed { .. }));
        let status = registry.status();
        assert_status_gauges(&status, Some(&gen_a), &[gen_a.as_str()], &[missing], 1);
        let busy = expect_error(
            registry.pin_generation(missing),
            "successor reservation must remain typed busy",
        );
        assert!(
            matches!(busy, PoolRegistryError::LoadInProgress { .. }),
            "{busy}"
        );
        let capacity = expect_error(
            registry.pin_generation(&gen_c),
            "successor reservation must still count against capacity",
        );
        assert!(
            matches!(
                capacity,
                PoolRegistryError::CapacityExceeded {
                    resident_generations: 1,
                    loading_generations: 1,
                    ..
                }
            ),
            "{capacity}"
        );

        load_release.send(()).unwrap();
        let second_error = expect_error(second.join().unwrap(), "successor missing load must fail");
        assert!(matches!(second_error, PoolRegistryError::LoadFailed { .. }));
        let status = registry.status();
        assert_status_gauges(&status, Some(&gen_a), &[gen_a.as_str()], &[], 1);
        assert_eq!(status.load_attempts_total, 3);
        assert_eq!(status.load_successes_total, 1);
        assert_eq!(status.load_failures_total, 2);
        assert_eq!(status.load_discarded_total, 0);
        assert_eq!(status.load_in_progress_rejections_total, 1);
        assert_eq!(status.capacity_rejections_total, 1);
        assert_eq!(lease_files(index.path(), &gen_a).len(), 1);
        assert!(lease_files(index.path(), missing).is_empty());
        let pool_c = registry.pin_generation(&gen_c).unwrap();
        assert_eq!(pool_c.snapshot_id(), gen_c);
    }

    #[test]
    fn release_resident_weak_upgrade_before_try_unwrap_restores_map_entry() {
        let _serial = pause_test_serial();
        let (_root, index, gen_a, gen_b, gen_c) = build_fixture();
        let registry = Arc::new(
            RetainedPoolRegistry::new(
                index.path(),
                RetainedPoolRegistryOptions {
                    max_resident_generations: 2,
                    workers_per_generation: 4,
                },
            )
            .unwrap(),
        );
        let pool_a = registry.initialize_default(&gen_a).unwrap();
        let report_b = registry.switch_default(&gen_a, &gen_b).unwrap();
        assert!(report_b.target_loaded_cold);
        assert_eq!(pool_a.available_connections(), 4);
        assert_eq!(report_b.pool.available_connections(), 4);
        let weak_a = Arc::downgrade(&pool_a);
        drop(pool_a);

        let (entered_rx, release_tx) =
            test_hooks::arm_release_before_try_pause(index.path(), &gen_a);
        let release_registry = Arc::clone(&registry);
        let gen_a_for_thread = gen_a.clone();
        let release_thread =
            std::thread::spawn(move || release_registry.release_resident(&gen_a_for_thread));
        entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("release must reach pre-try_unwrap pause");
        // Weak::upgrade wins before Arc::try_unwrap: it creates a real
        // external strong holder while the registry lock is held.
        let upgraded = weak_a
            .upgrade()
            .expect("Weak upgrade must win before try_unwrap");
        assert_eq!(upgraded.snapshot_id(), gen_a);
        release_tx.send(()).unwrap();
        let error = release_thread
            .join()
            .unwrap()
            .expect_err("raced Weak must block release");
        assert!(
            matches!(
                &error,
                PoolRegistryError::PoolStillReferenced {
                    generation,
                    strong_references: 2,
                } if generation == &gen_a
            ),
            "{error}"
        );
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_b),
            &[gen_a.as_str(), gen_b.as_str()],
            &[],
            4,
        );
        assert_eq!(status.total_sqlite_connections, 8);
        assert_eq!(status.releases_total, 0);
        assert_eq!(status.release_still_referenced_rejections_total, 1);
        assert!(registry.get_resident(&gen_a).unwrap().is_some());
        assert_eq!(lease_files(index.path(), &gen_a).len(), 1);
        assert_eq!(lease_files(index.path(), &gen_b).len(), 1);
        // A+B already own the full hard cap (2 * 4 = 8); the upgraded Weak
        // holder blocks release and C admission stays capacity-rejected.
        let capacity_error = expect_error(
            registry.pin_generation(&gen_c),
            "C must be rejected while A+B are live",
        );
        assert!(
            matches!(capacity_error, PoolRegistryError::CapacityExceeded { .. }),
            "{capacity_error}"
        );
        assert!(lease_files(index.path(), &gen_c).is_empty());

        // Dropping the upgraded strong holder allows atomic release; Weak can
        // never resurrect the pool after try_unwrap succeeds, and C can use the
        // freed 4-connection slot while staying under the hard cap.
        drop(upgraded);
        assert!(registry.release_resident(&gen_a).unwrap());
        assert!(weak_a.upgrade().is_none());
        assert!(lease_files(index.path(), &gen_a).is_empty());
        let status = registry.status();
        assert_status_gauges(&status, Some(&gen_b), &[gen_b.as_str()], &[], 4);
        assert_eq!(status.total_sqlite_connections, 4);
        assert_eq!(status.releases_total, 1);
        assert_eq!(lease_files(index.path(), &gen_b).len(), 1);
        let pool_c = registry.pin_generation(&gen_c).unwrap();
        assert_eq!(pool_c.snapshot_id(), gen_c);
        assert_eq!(pool_c.available_connections(), 4);
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_b),
            &[gen_b.as_str(), gen_c.as_str()],
            &[],
            4,
        );
        assert_eq!(status.total_sqlite_connections, 8);
        assert_eq!(lease_files(index.path(), &gen_c).len(), 1);
    }

    #[test]
    fn release_resident_drop_window_invalidates_weak_and_blocks_admission() {
        let _serial = pause_test_serial();
        let (_root, index, gen_a, gen_b, gen_c) = build_fixture();
        let registry = Arc::new(RetainedPoolRegistry::with_default_options(index.path()).unwrap());
        let pool_a = registry.initialize_default(&gen_a).unwrap();
        let _report_b = registry.switch_default(&gen_a, &gen_b).unwrap();
        let weak_a = Arc::downgrade(&pool_a);
        drop(pool_a);

        let (entered_rx, release_tx) =
            test_hooks::arm_release_before_drop_pause(index.path(), &gen_a);
        let release_registry = Arc::clone(&registry);
        let gen_a_for_thread = gen_a.clone();
        let release_thread =
            std::thread::spawn(move || release_registry.release_resident(&gen_a_for_thread));
        entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("release must reach pre-drop pause");
        // Arc::try_unwrap already succeeded; old Weak can no longer upgrade.
        assert!(weak_a.upgrade().is_none());
        // C admission (and same-generation re-pin) must not observe the freed
        // capacity until the real SQLite/lease drop completes.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let pin_registry = Arc::clone(&registry);
        let gen_c_for_thread = gen_c.clone();
        let pin_thread = std::thread::spawn(move || {
            let result = pin_registry.pin_generation(&gen_c_for_thread);
            let _ = done_tx.send(result.is_ok());
            result
        });
        assert!(
            done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "cold admission must stay blocked while release drop is in progress"
        );
        release_tx.send(()).unwrap();
        assert!(release_thread.join().unwrap().unwrap());
        let pool_c = pin_thread
            .join()
            .unwrap()
            .expect("C admission succeeds after release drop completes");
        assert_eq!(pool_c.snapshot_id(), gen_c);
        assert!(lease_files(index.path(), &gen_a).is_empty());
        assert_eq!(lease_files(index.path(), &gen_c).len(), 1);
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_b),
            &[gen_b.as_str(), gen_c.as_str()],
            &[],
            1,
        );
        assert_eq!(status.releases_total, 1);
        assert_eq!(status.release_still_referenced_rejections_total, 0);

        // Same-generation admission during release is also blocked until the
        // old pool is fully torn down; after release it cold-loads a fresh A
        // within capacity (B + new A <= 2) and the old Weak still cannot
        // resurrect the old pool.
        drop(pool_c);
        assert!(registry.release_resident(&gen_c).unwrap());
        let new_a_before_release = registry.pin_generation(&gen_a).unwrap();
        let weak_new_a = Arc::downgrade(&new_a_before_release);
        drop(new_a_before_release);
        let (entered_rx, release_tx) =
            test_hooks::arm_release_before_drop_pause(index.path(), &gen_a);
        let release_registry = Arc::clone(&registry);
        let gen_a_for_thread = gen_a.clone();
        let release_thread =
            std::thread::spawn(move || release_registry.release_resident(&gen_a_for_thread));
        entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("second release must reach pre-drop pause");
        assert!(weak_new_a.upgrade().is_none());
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let pin_registry = Arc::clone(&registry);
        let gen_a_for_thread = gen_a.clone();
        let pin_thread = std::thread::spawn(move || {
            let result = pin_registry.pin_generation(&gen_a_for_thread);
            let snapshot = result
                .as_ref()
                .ok()
                .map(|pool| pool.snapshot_id().to_string());
            let _ = done_tx.send((result.is_ok(), snapshot));
            result
        });
        assert!(
            done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "same-generation admission must stay blocked while release drop is in progress"
        );
        release_tx.send(()).unwrap();
        assert!(release_thread.join().unwrap().unwrap());
        let new_a = pin_thread
            .join()
            .unwrap()
            .expect("same-generation pin succeeds after release drop completes");
        assert_eq!(new_a.snapshot_id(), gen_a);
        assert_eq!(lease_files(index.path(), &gen_a).len(), 1);
        assert!(weak_a.upgrade().is_none());
        assert!(weak_new_a.upgrade().is_none());
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&gen_b),
            &[gen_a.as_str(), gen_b.as_str()],
            &[],
            1,
        );
        assert_eq!(status.releases_total, 3);
    }
}
