//! Entity columns live in their own region files, decoupled from terrain chunk saves.

use std::{io, path::PathBuf, sync::Arc};

use wincode::{SchemaRead, SchemaWrite};

use steel_utils::{ChunkPos, version::DATA_VERSION};

use crate::chunk_saver::{
    ColumnStorage, PersistentEntity, column_region::PreparedColumn, region_file::run_blocking_io,
    write_queue::WriteQueue,
};
use crate::save::SaveDurability;

/// Magic bytes for entity region files: "STLE" (Steel Entities).
const ENTITY_REGION_MAGIC: [u8; 4] = *b"STLE";

/// Entity region format version, independent from the terrain chunk format.
///
/// Also increment this when a chunk format change discards old chunks, because
/// their saved entities would join the ones spawned in the regenerated chunk.
/// v2: Discarded columns saved for chunks older than chunk format v27.
/// v3: 8-byte region table entries; discarded columns for chunks older than chunk format v28.
/// v4: Recorded MC `data_version`, keyed `PersistentEntity` base fields into `nbt_data`,
///     and discarded columns for chunks older than chunk format v29.
const ENTITY_FORMAT_VERSION: u16 = 4;

/// All saved root entities belonging to one chunk column.
#[derive(Debug, Clone, SchemaWrite, SchemaRead)]
struct PersistentEntityColumn {
    data_version: i32,
    entities: Vec<PersistentEntity>,
}

struct EntityColumnStorageInner {
    backend: ColumnStorage,
    queue: WriteQueue<PersistentEntityColumn>,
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
        let base_path = base_path.into();
        let location = base_path.display().to_string();
        Self::new(
            ColumnStorage::disk(base_path, ENTITY_REGION_MAGIC, ENTITY_FORMAT_VERSION),
            location,
        )
    }

    /// Creates an in-memory entity store.
    #[must_use]
    pub fn ram_only() -> Self {
        Self::new(ColumnStorage::ram_only(), "memory".to_owned())
    }

    fn new(backend: ColumnStorage, location: String) -> Self {
        Self {
            inner: Arc::new(EntityColumnStorageInner {
                backend,
                queue: WriteQueue::new("entity column", location),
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

    /// Queues a column snapshot. Loads see it at once; [`Self::write_queued_sync`] stores it.
    ///
    /// Returns `false` without queuing anything if the column is empty and already known to
    /// be stored as empty.
    #[must_use]
    pub fn queue_save(&self, pos: ChunkPos, entities: Vec<PersistentEntity>) -> bool {
        // The queue is checked before the file: a copy leaves it only after it is written.
        if entities.is_empty()
            && !self.inner.queue.contains(pos)
            && self.inner.backend.is_column_absent_cached(pos)
        {
            return false;
        }
        self.inner.queue.push(
            pos,
            PersistentEntityColumn {
                data_version: DATA_VERSION,
                entities,
            },
        );
        true
    }

    /// Writes the queued copy of a column, if there is one. A failed write stays queued.
    pub fn write_queued_sync(&self, pos: ChunkPos) -> io::Result<()> {
        self.inner.write_queued_sync(pos)
    }

    /// Takes the columns whose last write failed, at most once every few seconds. The caller
    /// must write each of them again.
    #[must_use]
    pub fn take_due_retries(&self) -> Vec<ChunkPos> {
        self.inner.queue.take_due_retries()
    }

    /// Returns how many entity column snapshots are queued or in flight waiting to finish writing.
    #[must_use]
    pub fn queued_saves_len(&self) -> usize {
        self.inner.queue.len()
    }

    #[cfg(test)]
    pub(crate) fn make_retries_due(&self) {
        self.inner.queue.make_retries_due();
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
        if self.inner.backend.is_ram_only() {
            return self.inner.write_all_queued_sync();
        }
        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.write_all_queued_sync()).await
    }
}

impl EntityColumnStorageInner {
    fn load_from_cache(&self, pos: ChunkPos) -> Option<Vec<PersistentEntity>> {
        if let Some((_, column)) = self.queue.get(pos) {
            return Some(column.entities.clone());
        }
        if self.backend.is_column_absent_cached(pos) {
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
        match self.backend.load_column_sync(pos)? {
            Some(data) => Ok(decode_column(&data)?.entities),
            None => Ok(Vec::new()),
        }
    }

    fn write_all_queued_sync(&self) -> io::Result<()> {
        self.queue.write_all(|pos| self.write_queued_sync(pos))
    }

    fn write_queued_sync(&self, pos: ChunkPos) -> io::Result<()> {
        self.queue.write(pos, |seq, column| {
            let prepared = self.prepare_column(column)?;
            self.write_prepared_column(pos, seq, prepared.as_ref())
        })
    }

    /// Encodes a column for writing, or returns `None` if it is empty and should be deleted.
    fn prepare_column(
        &self,
        column: &PersistentEntityColumn,
    ) -> io::Result<Option<PreparedColumn>> {
        if column.entities.is_empty() {
            return Ok(None);
        }
        self.backend
            .prepare_column(encode_column(column)?)
            .map(Some)
    }

    fn write_prepared_column(
        &self,
        pos: ChunkPos,
        seq: u64,
        prepared: Option<&PreparedColumn>,
    ) -> io::Result<()> {
        self.backend.with_region_write_sync(pos, |handle| {
            self.queue.commit(pos, seq, || match prepared {
                Some(prepared) => handle.save_prepared_column(prepared),
                None => handle.delete_column(),
            })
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
        env, fs,
        path::PathBuf,
        process,
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };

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
            nbt_data: Vec::new(),
            passengers: Vec::new(),
        }
    }

    #[tokio::test]
    async fn columns_round_trip_and_clear_when_saved_empty() {
        let directory = test_directory("roundtrip");
        let pos = ChunkPos::new(-2, 5);
        let storage = EntityColumnStorage::disk(&directory);

        assert!(storage.queue_save(pos, vec![sample_entity(7, -24.5)]));
        storage
            .write_queued_sync(pos)
            .expect("entity column should save");
        storage.close_all().await.expect("store should close");

        let reopened = EntityColumnStorage::disk(&directory);
        let loaded = reopened
            .load_column(pos)
            .await
            .expect("entity column should load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].uuid, [7; 16]);

        assert!(reopened.queue_save(pos, Vec::new()));
        reopened
            .write_queued_sync(pos)
            .expect("clearing entity column should succeed");
        // Second empty save should be skipped by the empty-chunk cache.
        assert!(!reopened.queue_save(pos, Vec::new()));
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

        fs::remove_dir_all(directory).expect("test directory should be removable");
    }

    #[test]
    fn an_older_column_is_never_written_after_a_newer_one() {
        let directory = test_directory("ryow");
        let pos = ChunkPos::new(1, 3);
        let storage = EntityColumnStorage::disk(&directory);
        let inner = &storage.inner;
        let loaded_uuid = |storage: &EntityColumnStorage| {
            let column = storage.load_column_sync(pos).expect("column should load");
            assert_eq!(column.len(), 1);
            column[0].uuid
        };

        assert!(storage.queue_save(pos, vec![sample_entity(1, 16.5)]));
        assert_eq!(loaded_uuid(&storage), [1; 16]);
        let (old_seq, old) = inner.queue.get(pos).expect("queued column");
        let old = inner.prepare_column(&old).expect("encode");

        assert!(storage.queue_save(pos, vec![sample_entity(2, 17.5)]));
        storage.write_queued_sync(pos).expect("write newest column");
        inner
            .write_prepared_column(pos, old_seq, old.as_ref())
            .expect("a replaced column should be skipped");

        assert!(!inner.queue.contains(pos));
        assert_eq!(loaded_uuid(&EntityColumnStorage::disk(&directory)), [2; 16]);
        fs::remove_dir_all(directory).expect("test directory should be removable");
    }

    #[test]
    fn ram_only_loads_do_not_deadlock_with_writes() {
        const ROUNDS: usize = 20_000;
        const TIMEOUT: Duration = Duration::from_secs(30);

        let storage = Arc::new(EntityColumnStorage::ram_only());
        let (done, finished) = mpsc::channel();
        let writer = Arc::clone(&storage);
        let writer_done = done.clone();
        // Not joined: a deadlock must fail the test instead of hanging it.
        thread::spawn(move || {
            let pos = ChunkPos::new(0, 0);
            for _ in 0..ROUNDS {
                assert!(writer.queue_save(pos, vec![sample_entity(1, 0.5)]));
                writer.write_queued_sync(pos).expect("write");
            }
            writer_done.send(()).expect("test should be waiting");
        });
        thread::spawn(move || {
            let absent = ChunkPos::new(5, 5);
            for _ in 0..ROUNDS {
                assert!(storage.load_column_sync(absent).expect("load").is_empty());
                assert!(!storage.queue_save(absent, Vec::new()));
            }
            done.send(()).expect("test should be waiting");
        });
        for _ in 0..2 {
            finished
                .recv_timeout(TIMEOUT)
                .expect("loads and writes should both finish");
        }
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
            !storage.queue_save(sibling, Vec::new()),
            "empty save into a known-missing region should be skipped"
        );

        // Saving an entity into `sibling` must clear its absent status while `first` remains
        // known absent via the open region header table.
        assert!(storage.queue_save(sibling, vec![sample_entity(9, 100.5)]));
        storage
            .write_queued_sync(sibling)
            .expect("saving entity should create region and clear missing cache");
        assert!(
            !storage.inner.backend.is_column_absent_cached(sibling),
            "saved column must not be reported absent"
        );
        assert!(
            storage.inner.backend.is_column_absent_cached(first),
            "empty sibling in open region should remain known absent via header table"
        );
        assert!(
            !storage.queue_save(first, Vec::new()),
            "empty save for absent sibling in open region should be skipped"
        );
        let loaded = storage
            .load_column(sibling)
            .await
            .expect("saved entity column should load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].uuid, [9; 16]);

        storage.close_all().await.expect("store should close");
        fs::remove_dir_all(directory).expect("test directory should be removable");
    }
}
