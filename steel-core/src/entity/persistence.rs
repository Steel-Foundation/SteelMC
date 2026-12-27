//! Entity columns live in their own region files, decoupled from terrain chunk saves.

use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use rustc_hash::{FxHashMap, FxHashSet};
use wincode::{SchemaRead, SchemaWrite};

use steel_utils::{ChunkPos, locks::SyncMutex};

use crate::chunk_saver::{ColumnStorage, PersistentEntity, region_file::run_blocking_io};
use crate::save::SaveDurability;

/// Magic bytes for entity region files: "STLE" (Steel Entities).
const ENTITY_REGION_MAGIC: [u8; 4] = *b"STLE";

/// Entity region format version, independent from the terrain chunk format.
///
/// Also increment this when a chunk format change discards old chunks, because
/// their saved entities would join the ones spawned in the regenerated chunk.
/// v2: Discarded columns saved for chunks older than chunk format v27.
/// v3: 8-byte region table entries; discarded columns for chunks older than chunk format v28.
const ENTITY_FORMAT_VERSION: u16 = 3;

/// Upper bound on cached empty entity columns to prevent unbounded growth on long-lived worlds.
const MAX_EMPTY_CHUNK_CACHE: usize = 65_536;

/// All saved root entities belonging to one chunk column.
#[derive(Debug, Clone, SchemaWrite, SchemaRead)]
struct PersistentEntityColumn {
    entities: Vec<PersistentEntity>,
}

struct PendingWrite {
    seq: u64,
    column: Arc<PersistentEntityColumn>,
}

#[derive(Default)]
struct PendingEntityWrites {
    next_seq: u64,
    writes: FxHashMap<ChunkPos, PendingWrite>,
    empty_chunks: FxHashSet<ChunkPos>,
    /// Transient in-flight disk reads; invalidated per-chunk by `queue_save` so unrelated
    /// chunk saves never cause false-conflict disk re-reads.
    active_reads: Vec<(ChunkPos, Arc<AtomicBool>)>,
}

struct ActiveReadGuard<'a> {
    state: &'a SyncMutex<PendingEntityWrites>,
    invalidated: Arc<AtomicBool>,
    disarmed: bool,
}

impl ActiveReadGuard<'_> {
    /// Removes this active-read entry while the caller already holds `state`, avoiding a
    /// lock-drop-relock TOCTOU gap between deregistration and checking `writes`/`invalidated`.
    fn disarm_locked(&mut self, state: &mut PendingEntityWrites) {
        self.disarmed = true;
        if let Some(index) = state
            .active_reads
            .iter()
            .position(|(_, flag)| Arc::ptr_eq(flag, &self.invalidated))
        {
            state.active_reads.swap_remove(index);
        }
    }
}

impl Drop for ActiveReadGuard<'_> {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let mut state = self.state.lock();
        if let Some(index) = state
            .active_reads
            .iter()
            .position(|(_, flag)| Arc::ptr_eq(flag, &self.invalidated))
        {
            state.active_reads.swap_remove(index);
        }
    }
}

struct EntityColumnStorageInner {
    backend: ColumnStorage,
    state: SyncMutex<PendingEntityWrites>,
}

/// Persistent backend for runtime entity columns with read-your-own-writes
/// buffering while async saves are in flight.
pub struct EntityColumnStorage {
    inner: Arc<EntityColumnStorageInner>,
}

impl EntityColumnStorage {
    /// Opens an entity store backed by region files under `base_path`.
    #[must_use]
    pub fn disk(base_path: impl Into<PathBuf>) -> Self {
        Self {
            inner: Arc::new(EntityColumnStorageInner {
                backend: ColumnStorage::disk(base_path, ENTITY_REGION_MAGIC, ENTITY_FORMAT_VERSION),
                state: SyncMutex::new(PendingEntityWrites::default()),
            }),
        }
    }

    /// Creates an in-memory entity store.
    #[must_use]
    pub fn ram_only() -> Self {
        Self {
            inner: Arc::new(EntityColumnStorageInner {
                backend: ColumnStorage::ram_only(),
                state: SyncMutex::new(PendingEntityWrites::default()),
            }),
        }
    }

    /// Returns whether this store keeps all data in memory.
    #[must_use]
    pub fn is_ram_only(&self) -> bool {
        self.inner.backend.is_ram_only()
    }

    /// Returns a column immediately if it is satisfied by an in-flight write,
    /// the empty-chunk cache, or an in-memory backend; otherwise returns `Ok(None)`
    /// to signal that a disk read is needed.
    pub fn try_load_cached_or_ram(
        &self,
        pos: ChunkPos,
    ) -> io::Result<Option<Vec<PersistentEntity>>> {
        if let Some(cached) = self.inner.load_from_cache(pos) {
            return Ok(Some(cached));
        }
        if self.inner.backend.is_ram_only() {
            return self.inner.load_from_backend_sync(pos).map(Some);
        }
        Ok(None)
    }

    /// Loads one entity column synchronously.
    pub fn load_column_sync(&self, pos: ChunkPos) -> io::Result<Vec<PersistentEntity>> {
        self.inner.load_column_sync(pos)
    }

    /// Loads one entity column asynchronously.
    pub async fn load_column(&self, pos: ChunkPos) -> io::Result<Vec<PersistentEntity>> {
        if let Some(cached) = self.inner.load_from_cache(pos) {
            return Ok(cached);
        }
        if self.inner.backend.is_ram_only() {
            return self.inner.load_from_backend_sync(pos);
        }

        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.load_column_sync(pos)).await
    }

    /// Buffers a column snapshot synchronously for read-your-own-writes and
    /// returns the write sequence number to flush.
    ///
    /// Returns `None` when saving an empty column that is already known empty
    /// with no in-flight write to supersede.
    #[must_use]
    pub fn queue_save(&self, pos: ChunkPos, entities: Vec<PersistentEntity>) -> Option<u64> {
        let mut state = self.inner.state.lock();
        if entities.is_empty()
            && !state.writes.contains_key(&pos)
            && (state.empty_chunks.contains(&pos) || self.inner.backend.is_column_known_absent(pos))
        {
            return None;
        }

        let seq = state.next_seq;
        state.next_seq += 1;

        if entities.is_empty() {
            if state.empty_chunks.len() < MAX_EMPTY_CHUNK_CACHE {
                state.empty_chunks.insert(pos);
            }
        } else {
            state.empty_chunks.remove(&pos);
        }

        for (read_pos, invalidated) in &state.active_reads {
            if *read_pos == pos {
                invalidated.store(true, Ordering::Release);
            }
        }

        state.writes.insert(
            pos,
            PendingWrite {
                seq,
                column: Arc::new(PersistentEntityColumn { entities }),
            },
        );
        Some(seq)
    }

    /// Flushes a queued write synchronously if it has not been superseded.
    pub fn flush_queued_write_sync(&self, pos: ChunkPos, expected_seq: u64) -> io::Result<()> {
        self.inner.flush_queued_write_sync(pos, expected_seq)
    }

    /// Flushes a queued write if it has not been superseded.
    pub async fn flush_queued_write(&self, pos: ChunkPos, expected_seq: u64) -> io::Result<()> {
        if self.inner.backend.is_ram_only() {
            return self.inner.flush_queued_write_sync(pos, expected_seq);
        }

        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.flush_queued_write_sync(pos, expected_seq)).await
    }

    /// Queues and immediately flushes one entity column.
    pub async fn save_column_now(
        &self,
        pos: ChunkPos,
        entities: Vec<PersistentEntity>,
    ) -> io::Result<()> {
        let Some(seq) = self.queue_save(pos, entities) else {
            return Ok(());
        };
        self.flush_queued_write(pos, seq).await
    }

    /// Writes all queued entity columns, syncing region files for [`SaveDurability::Synced`].
    ///
    /// Handles stay open. All columns and regions are attempted even if one fails.
    pub async fn flush_all(&self, durability: SaveDurability) -> io::Result<()> {
        let write_result = self.flush_pending_writes().await;
        let sync_result = self.inner.backend.flush_all(durability).await;
        write_result.and(sync_result)
    }

    /// Flushes all queued entity writes and closes all open region files.
    ///
    /// All columns and handles are processed even if one fails.
    pub async fn close_all(&self) -> io::Result<()> {
        let write_result = self.flush_pending_writes().await;
        let close_result = self.inner.backend.close_all().await;
        write_result.and(close_result)
    }

    async fn flush_pending_writes(&self) -> io::Result<()> {
        let pending: Vec<ChunkPos> = {
            let state = self.inner.state.lock();
            state.writes.keys().copied().collect()
        };

        if pending.is_empty() {
            return Ok(());
        }

        if self.inner.backend.is_ram_only() {
            let mut first_error = None;
            for pos in pending {
                if let Err(error) = self.inner.flush_latest_write_sync(pos)
                    && first_error.is_none()
                {
                    first_error = Some(error);
                }
            }
            return first_error.map_or(Ok(()), Err);
        }

        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || {
            let mut first_error = None;
            for pos in pending {
                if let Err(error) = inner.flush_latest_write_sync(pos)
                    && first_error.is_none()
                {
                    first_error = Some(error);
                }
            }
            first_error.map_or(Ok(()), Err)
        })
        .await
    }
}

impl EntityColumnStorageInner {
    fn load_from_cache(&self, pos: ChunkPos) -> Option<Vec<PersistentEntity>> {
        let state = self.state.lock();
        if let Some(pending) = state.writes.get(&pos) {
            return Some(pending.column.entities.clone());
        }
        if state.empty_chunks.contains(&pos) || self.backend.is_column_known_absent(pos) {
            return Some(Vec::new());
        }
        None
    }

    fn load_column_sync(&self, pos: ChunkPos) -> io::Result<Vec<PersistentEntity>> {
        if let Some(cached) = self.load_from_cache(pos) {
            return Ok(cached);
        }
        self.load_from_backend_sync(pos)
    }

    fn load_from_backend_sync(&self, pos: ChunkPos) -> io::Result<Vec<PersistentEntity>> {
        loop {
            let invalidated = {
                let mut state = self.state.lock();
                if let Some(pending) = state.writes.get(&pos) {
                    return Ok(pending.column.entities.clone());
                }
                if state.empty_chunks.contains(&pos) || self.backend.is_column_known_absent(pos) {
                    return Ok(Vec::new());
                }
                let flag = Arc::new(AtomicBool::new(false));
                state.active_reads.push((pos, Arc::clone(&flag)));
                flag
            };
            let mut guard = ActiveReadGuard {
                state: &self.state,
                invalidated: Arc::clone(&invalidated),
                disarmed: false,
            };

            let loaded = match self.backend.load_column_sync(pos)? {
                Some(data) => decode_column(&data)?.entities,
                None => Vec::new(),
            };

            // Disarm and inspect pending writes / invalidation inside the same critical section
            // so a concurrent `queue_save` + `flush` cannot slip between deregistration and check.
            let mut state = self.state.lock();
            guard.disarm_locked(&mut state);
            if let Some(pending) = state.writes.get(&pos) {
                return Ok(pending.column.entities.clone());
            }
            if invalidated.load(Ordering::Acquire) {
                continue;
            }
            if loaded.is_empty() && state.empty_chunks.len() < MAX_EMPTY_CHUNK_CACHE {
                state.empty_chunks.insert(pos);
            }
            return Ok(loaded);
        }
    }

    fn flush_queued_write_sync(&self, pos: ChunkPos, expected_seq: u64) -> io::Result<()> {
        self.flush_write_sync(pos, Some(expected_seq))
    }

    fn flush_latest_write_sync(&self, pos: ChunkPos) -> io::Result<()> {
        self.flush_write_sync(pos, None)
    }

    fn flush_write_sync(&self, pos: ChunkPos, expected_seq: Option<u64>) -> io::Result<()> {
        self.backend.with_region_write_sync(pos, |handle| {
            let (seq, column) = {
                let state = self.state.lock();
                match state.writes.get(&pos) {
                    Some(pending) if expected_seq.is_none_or(|seq| pending.seq == seq) => {
                        (pending.seq, Arc::clone(&pending.column))
                    }
                    _ => return Ok(()),
                }
            };

            if column.entities.is_empty() {
                handle.delete_column()?;
            } else {
                let encoded = encode_column(&column)?;
                handle.save_column(&encoded)?;
            }

            let mut state = self.state.lock();
            if state
                .writes
                .get(&pos)
                .is_some_and(|pending| pending.seq == seq)
            {
                state.writes.remove(&pos);
            }
            Ok(())
        })
    }
}

fn encode_column(column: &PersistentEntityColumn) -> io::Result<Vec<u8>> {
    wincode::serialize(column)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))
}

fn decode_column(data: &[u8]) -> io::Result<PersistentEntityColumn> {
    wincode::deserialize_exact(data)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::{
        env,
        path::PathBuf,
        process,
        sync::atomic::{AtomicU64, Ordering},
    };

    use tokio::fs;

    use steel_utils::{ChunkPos, Identifier};

    use super::EntityColumnStorage;
    use crate::chunk_saver::PersistentEntity;

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn test_directory(name: &str) -> PathBuf {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        env::temp_dir().join(format!(
            "steel-entity-storage-{name}-{}-{sequence}",
            process::id()
        ))
    }

    fn sample_entity(uuid_byte: u8, x: f64) -> PersistentEntity {
        PersistentEntity {
            entity_type: Identifier::vanilla_static("pig"),
            uuid: [uuid_byte; 16],
            pos: [x, 64.0, 0.5],
            motion: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0],
            fall_distance: 0.0,
            remaining_fire_ticks: 0,
            ticks_frozen: 0,
            is_in_powder_snow: false,
            was_in_powder_snow: false,
            has_visual_fire: false,
            on_ground: true,
            no_gravity: false,
            invulnerable: false,
            air_supply: 300,
            portal_cooldown: 0,
            custom_name_nbt: Vec::new(),
            custom_name_visible: false,
            silent: false,
            glowing: false,
            tags: Vec::new(),
            custom_data_nbt: Vec::new(),
            nbt_data: Vec::new(),
            passengers: Vec::new(),
        }
    }

    #[tokio::test]
    async fn columns_round_trip_and_clear_when_saved_empty() {
        let directory = test_directory("roundtrip");
        let pos = ChunkPos::new(-2, 5);
        let storage = EntityColumnStorage::disk(&directory);

        storage
            .save_column_now(pos, vec![sample_entity(7, -24.5)])
            .await
            .expect("entity column should save");
        storage.close_all().await.expect("store should close");

        let reopened = EntityColumnStorage::disk(&directory);
        let loaded = reopened
            .load_column(pos)
            .await
            .expect("entity column should load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].uuid, [7; 16]);

        reopened
            .save_column_now(pos, Vec::new())
            .await
            .expect("clearing entity column should succeed");
        // Second empty save should be skipped by the empty-chunk cache.
        assert!(reopened.queue_save(pos, Vec::new()).is_none());
        reopened.close_all().await.expect("store should close");

        let reopened_again = EntityColumnStorage::disk(&directory);
        assert!(
            reopened_again
                .inner
                .backend
                .load_column_sync(pos)
                .expect("raw column lookup should succeed")
                .is_none(),
            "saving an empty column should delete the region entry"
        );
        assert!(
            reopened_again
                .load_column(pos)
                .await
                .expect("empty column load should succeed")
                .is_empty()
        );

        let _ = fs::remove_dir_all(&directory).await;
    }

    #[tokio::test]
    async fn read_your_own_writes_and_superseded_flush_order() {
        let directory = test_directory("ryow");
        let pos = ChunkPos::new(1, 3);
        let storage = EntityColumnStorage::disk(&directory);

        let seq1 = storage
            .queue_save(pos, vec![sample_entity(1, 16.5)])
            .expect("first save should queue");
        let cached1 = storage
            .try_load_cached_or_ram(pos)
            .expect("cache lookup should succeed")
            .expect("pending write should satisfy load immediately");
        assert_eq!(cached1.len(), 1);
        assert_eq!(cached1[0].uuid, [1; 16]);

        let seq2 = storage
            .queue_save(pos, vec![sample_entity(2, 17.5)])
            .expect("second save should queue");
        assert!(seq2 > seq1);

        // Flushing seq2 first and seq1 afterwards must leave seq2 on disk.
        storage
            .flush_queued_write(pos, seq2)
            .await
            .expect("seq2 flush should succeed");
        storage
            .flush_queued_write(pos, seq1)
            .await
            .expect("stale seq1 flush should be ignored");
        storage.close_all().await.expect("store should close");

        let reopened = EntityColumnStorage::disk(&directory);
        let loaded = reopened
            .load_column(pos)
            .await
            .expect("entity column should load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].uuid, [2; 16]);

        let _ = fs::remove_dir_all(&directory).await;
    }

    #[tokio::test]
    async fn missing_region_cache_short_circuits_siblings_and_clears_on_create() {
        let directory = test_directory("missing-region-cache");
        let storage = EntityColumnStorage::disk(&directory);
        let first = ChunkPos::new(4, 5);
        let sibling = ChunkPos::new(6, 7);

        // Before the first probe, sibling isn't cached yet.
        assert!(
            storage
                .try_load_cached_or_ram(sibling)
                .expect("cache lookup should succeed")
                .is_none()
        );

        // Probing `first` observes NotFound and caches the missing region for all siblings.
        assert!(
            storage
                .load_column(first)
                .await
                .expect("missing column load should succeed")
                .is_empty()
        );
        assert_eq!(
            storage
                .try_load_cached_or_ram(sibling)
                .expect("sibling should short-circuit via missing-region cache")
                .expect("sibling should resolve without blocking IO")
                .len(),
            0
        );
        assert!(
            storage.queue_save(sibling, Vec::new()).is_none(),
            "empty save into a known-missing region should be skipped"
        );

        // Saving an entity into `sibling` must clear its absent status while `first` remains
        // known absent via the open region header table.
        storage
            .save_column_now(sibling, vec![sample_entity(9, 100.5)])
            .await
            .expect("saving entity should create region and clear missing cache");
        assert!(
            !storage.inner.backend.is_column_known_absent(sibling),
            "saved column must not be reported absent"
        );
        assert!(
            storage.inner.backend.is_column_known_absent(first),
            "empty sibling in open region should remain known absent via header table"
        );
        assert!(
            storage.queue_save(first, Vec::new()).is_none(),
            "empty save for absent sibling in open region should be skipped"
        );
        let loaded = storage
            .load_column(sibling)
            .await
            .expect("saved entity column should load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].uuid, [9; 16]);

        storage.close_all().await.expect("store should close");
        let _ = fs::remove_dir_all(&directory).await;
    }
}
