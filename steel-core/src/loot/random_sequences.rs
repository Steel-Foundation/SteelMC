//! Named vanilla random streams, shared and saved at Steel's domain boundary.

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicI32};
use std::{
    collections::BTreeMap,
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use steel_utils::{
    Identifier,
    locks::{AsyncMutex, SyncMutex, SyncRwLock},
    random::{RandomSource, xoroshiro::Xoroshiro},
    saved_data::names as saved_data_names,
};

use super::{LootError, LootResult};
use crate::server::worlds::WorldMap;

#[derive(Deserialize, Serialize)]
struct PersistentSequence {
    source: [i64; 2],
}

#[derive(Deserialize, Serialize)]
#[serde(default)]
struct PersistentRandomSequences {
    salt: i32,
    include_world_seed: bool,
    include_sequence_id: bool,
    sequences: BTreeMap<String, PersistentSequence>,
}

impl Default for PersistentRandomSequences {
    fn default() -> Self {
        Self {
            salt: 0,
            include_world_seed: true,
            include_sequence_id: true,
            sequences: BTreeMap::new(),
        }
    }
}

/// Saved vanilla Xoroshiro streams for one domain, using its default world's seed.
pub(crate) struct RandomSequences {
    seed: i64,
    salt: AtomicI32,
    include_world_seed: AtomicBool,
    include_sequence_id: AtomicBool,
    sequences: SyncRwLock<FxHashMap<Identifier, Arc<SyncMutex<RandomSource>>>>,
    revision: AtomicU64,
    saved_revision: AtomicU64,
}

impl RandomSequences {
    #[cfg(test)]
    pub(crate) fn new_for_test(seed: i64) -> Self {
        Self::from_persistent(seed, PersistentRandomSequences::default())
            .expect("empty sequence data is valid")
    }

    fn from_persistent(seed: i64, persistent: PersistentRandomSequences) -> io::Result<Self> {
        let mut sequences = FxHashMap::default();
        for (key, sequence) in persistent.sequences {
            let key = key
                .parse::<Identifier>()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            let random = Xoroshiro::from_state(sequence.source.map(i64::cast_unsigned));
            sequences.insert(
                key,
                Arc::new(SyncMutex::new(RandomSource::Xoroshiro(random))),
            );
        }
        Ok(Self {
            seed,
            salt: AtomicI32::new(persistent.salt),
            include_world_seed: AtomicBool::new(persistent.include_world_seed),
            include_sequence_id: AtomicBool::new(persistent.include_sequence_id),
            sequences: SyncRwLock::new(sequences),
            revision: AtomicU64::new(0),
            saved_revision: AtomicU64::new(0),
        })
    }

    fn create_sequence(&self, key: &Identifier) -> RandomSource {
        let seed = (if self.include_world_seed.load(Ordering::Relaxed) {
            self.seed
        } else {
            0
        }) ^ i64::from(self.salt.load(Ordering::Relaxed));
        let random = if self.include_sequence_id.load(Ordering::Relaxed) {
            let digest = md5::compute(key.to_string());
            let mut lo = [0; 8];
            let mut hi = [0; 8];
            lo.copy_from_slice(&digest.0[..8]);
            hi.copy_from_slice(&digest.0[8..]);
            Xoroshiro::from_seed_with_hash(
                seed as u64,
                [u64::from_be_bytes(lo), u64::from_be_bytes(hi)],
            )
        } else {
            Xoroshiro::from_seed(seed as u64)
        };
        RandomSource::Xoroshiro(random)
    }

    fn create_sequence_with(
        &self,
        key: &Identifier,
        salt: i32,
        include_world_seed: bool,
        include_sequence_id: bool,
    ) -> RandomSource {
        let seed = (if include_world_seed { self.seed } else { 0 }) ^ i64::from(salt);
        let random = if include_sequence_id {
            let digest = md5::compute(key.to_string());
            let mut lo = [0; 8];
            let mut hi = [0; 8];
            lo.copy_from_slice(&digest.0[..8]);
            hi.copy_from_slice(&digest.0[8..]);
            Xoroshiro::from_seed_with_hash(
                seed as u64,
                [u64::from_be_bytes(lo), u64::from_be_bytes(hi)],
            )
        } else {
            Xoroshiro::from_seed(seed as u64)
        };
        RandomSource::Xoroshiro(random)
    }

    pub(crate) fn set_seed_defaults(
        &self,
        salt: i32,
        include_world_seed: bool,
        include_sequence_id: bool,
    ) {
        self.salt.store(salt, Ordering::Relaxed);
        self.include_world_seed
            .store(include_world_seed, Ordering::Relaxed);
        self.include_sequence_id
            .store(include_sequence_id, Ordering::Relaxed);
        self.revision.fetch_add(1, Ordering::Release);
    }

    /// Returns the existing sequence stream or initializes and registers a new one.
    fn get_or_create_sequence(&self, key: &Identifier) -> Arc<SyncMutex<RandomSource>> {
        if let Some(existing) = self.sequences.read().get(key) {
            return Arc::clone(existing);
        }
        Arc::clone(
            self.sequences
                .write()
                .entry(key.clone())
                .or_insert_with(|| Arc::new(SyncMutex::new(self.create_sequence(key)))),
        )
    }

    pub(crate) fn with_random<T>(
        &self,
        key: &Identifier,
        use_random: impl FnOnce(&mut RandomSource) -> LootResult<T>,
    ) -> LootResult<T> {
        let existing = self.sequences.read().get(key).cloned();
        let source = existing.unwrap_or_else(|| {
            Arc::clone(
                self.sequences
                    .write()
                    .entry(key.clone())
                    .or_insert_with(|| Arc::new(SyncMutex::new(self.create_sequence(key)))),
            )
        });
        // Handwritten tables may re-enter loot generation. Never wait on a stream
        // already borrowed by that call (or another domain world worker).
        // TODO: Coordinate shared-sequence access across world workers without
        // turning contention into failed gameplay operations or zero signals.
        let Some(mut random) = source.try_lock() else {
            return Err(LootError::RandomUnavailable(
                "named sequence is already in use",
            ));
        };
        let result = use_random(&mut random);
        self.revision.fetch_add(1, Ordering::Release);
        result
    }

    /// Executes a closure against a named sequence stream and marks sequences dirty.
    pub(crate) fn with_sequence<T>(
        &self,
        key: &Identifier,
        use_random: impl FnOnce(&mut RandomSource) -> T,
    ) -> T {
        let source = self.get_or_create_sequence(key);
        let mut random = source.lock();
        let result = use_random(&mut random);
        self.revision.fetch_add(1, Ordering::Release);
        result
    }

    fn pending_save(&self) -> io::Result<Option<(u64, PersistentRandomSequences)>> {
        // Capture the revision before reading any stream. A concurrent draw must
        // stay dirty even when it occurs between snapshotting different streams.
        let revision = self.revision.load(Ordering::Acquire);
        if revision == self.saved_revision.load(Ordering::Acquire) {
            return Ok(None);
        }
        let sources: Vec<_> = self
            .sequences
            .read()
            .iter()
            .map(|(key, source)| (key.to_string(), Arc::clone(source)))
            .collect();
        let mut sequences = BTreeMap::new();
        for (key, source) in sources {
            let random = source.lock();
            let RandomSource::Xoroshiro(random) = &*random else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("named sequence {key} was replaced with a non-Xoroshiro source"),
                ));
            };
            sequences.insert(
                key,
                PersistentSequence {
                    source: random.state().map(u64::cast_signed),
                },
            );
        }
        Ok(Some((
            revision,
            PersistentRandomSequences {
                salt: self.salt.load(Ordering::Relaxed),
                include_world_seed: self.include_world_seed.load(Ordering::Relaxed),
                include_sequence_id: self.include_sequence_id.load(Ordering::Relaxed),
                sequences,
            },
        )))
    }

    /// Returns all currently instantiated sequence identifiers for command suggestions.
    pub(crate) fn sequence_keys(&self) -> Vec<Identifier> {
        self.sequences.read().keys().cloned().collect()
    }

    /// Resets a single sequence using the current global defaults.
    pub(crate) fn reset(&self, key: &Identifier) {
        let source = self.create_sequence(key);
        self.sequences
            .write()
            .insert(key.clone(), Arc::new(SyncMutex::new(source)));
        self.revision.fetch_add(1, Ordering::Release);
    }

    /// Resets a single sequence with explicit seed parameters (without changing global defaults).
    pub(crate) fn reset_with(
        &self,
        key: &Identifier,
        salt: i32,
        include_world_seed: bool,
        include_sequence_id: bool,
    ) {
        let source = self.create_sequence_with(key, salt, include_world_seed, include_sequence_id);
        self.sequences
            .write()
            .insert(key.clone(), Arc::new(SyncMutex::new(source)));
        self.revision.fetch_add(1, Ordering::Release);
    }

    /// Clears all sequences (used by `/random reset *`).
    pub(crate) fn reset_all(&self) -> usize {
        let mut sequences = self.sequences.write();
        let count = sequences.len();
        sequences.clear();
        self.revision.fetch_add(1, Ordering::Release);
        count
    }
}

/// Loads and saves one shared sequence collection per domain.
pub(crate) struct DomainRandomSequences {
    domains: BTreeMap<String, Arc<RandomSequences>>,
    save_lock: AsyncMutex<()>,
}

impl DomainRandomSequences {
    pub(crate) async fn load(worlds: &WorldMap) -> io::Result<Self> {
        let mut domains = BTreeMap::new();
        for domain in worlds.domain_names() {
            let world = worlds.default_world(domain).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("domain {domain} has no default world"),
                )
            })?;
            let persistent = world
                .saved_data
                .load_or_default(saved_data_names::RANDOM_SEQUENCES)
                .await?;
            let seed = world.level_data.read().seed();
            let sequences = Arc::new(RandomSequences::from_persistent(seed, persistent)?);
            for world in worlds.values().filter(|world| world.domain() == domain) {
                *world.random_sequences.write() = Some(Arc::clone(&sequences));
            }
            domains.insert(domain.to_owned(), sequences);
        }
        Ok(Self {
            domains,
            save_lock: AsyncMutex::new(()),
        })
    }

    pub(crate) async fn save(&self, worlds: &WorldMap) -> io::Result<usize> {
        let _save_guard = self.save_lock.lock().await;
        let mut saved = 0;
        for (domain, sequences) in &self.domains {
            let Some((revision, persistent)) = sequences.pending_save()? else {
                continue;
            };
            let world = worlds.default_world(domain).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("domain {domain} has no default world"),
                )
            })?;
            world
                .saved_data
                .save(saved_data_names::RANDOM_SEQUENCES, &persistent)
                .await?;
            sequences
                .saved_revision
                .fetch_max(revision, Ordering::Release);
            saved += 1;
        }
        Ok(saved)
    }
}

#[cfg(test)]
#[path = "random_sequences_tests.rs"]
mod tests;
