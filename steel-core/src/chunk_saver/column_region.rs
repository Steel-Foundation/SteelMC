//! Per-region sector-indexed storage for 32×32 chunk-column sidecars (`poi/`, `entities/`).

use std::{io, path::PathBuf, sync::Arc};

use rustc_hash::FxHashMap;

use steel_utils::{ChunkPos, locks::SyncRwLock};

use super::{
    RegionEntry, RegionPos,
    region_file::{
        RegionFileHandle, RegionStoreConfig, RegionStoreCore, compress_payload, decompress_payload,
        region_location, run_blocking_io,
    },
};
use crate::save::SaveDurability;

const MAX_OPEN_COLUMN_REGIONS: usize = 256;

fn validate_column_flags(index: usize, entry: RegionEntry) -> io::Result<()> {
    if entry.flags != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "column region entry {index} has unexpected flags {}",
                entry.flags
            ),
        ));
    }
    Ok(())
}

/// Storage backend for per-chunk-column payloads, either in region files or in RAM.
pub enum ColumnStorage {
    /// Sector-indexed region files on disk.
    Disk(ColumnRegionStore),
    /// In-memory storage for tests and ephemeral worlds.
    RamOnly(RamOnlyColumnStorage),
}

/// Column bytes prepared outside the region lock (compressed for disk, raw for RAM).
pub struct PreparedColumn(Vec<u8>);

impl ColumnStorage {
    /// Prepares raw column bytes for [`RegionWriteHandle::save_prepared_column`] without
    /// holding any region lock.
    pub fn prepare_column(&self, data: Vec<u8>) -> io::Result<PreparedColumn> {
        match self {
            Self::Disk(_) => compress_payload(&data).map(PreparedColumn),
            Self::RamOnly(_) => Ok(PreparedColumn(data)),
        }
    }

    /// Opens a disk-backed column store rooted at `base_path`.
    #[must_use]
    pub fn disk(base_path: impl Into<PathBuf>, magic: [u8; 4], format_version: u16) -> Self {
        Self::Disk(ColumnRegionStore::new(base_path, magic, format_version))
    }

    /// Creates an empty in-memory column store.
    #[must_use]
    pub fn ram_only() -> Self {
        Self::RamOnly(RamOnlyColumnStorage::new())
    }

    /// Returns whether this backend keeps all data in memory.
    #[must_use]
    pub const fn is_ram_only(&self) -> bool {
        matches!(self, Self::RamOnly(_))
    }

    /// Returns whether `pos` is already known to be absent without performing disk I/O.
    #[must_use]
    pub fn is_column_absent_cached(&self, pos: ChunkPos) -> bool {
        match self {
            Self::Disk(store) => store.core.is_entry_absent_cached(pos),
            Self::RamOnly(ram) => !ram.columns.read().contains_key(&pos),
        }
    }

    /// Loads one column's raw uncompressed payload synchronously, if present.
    pub fn load_column_sync(&self, pos: ChunkPos) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::Disk(store) => store.load_column_sync(pos),
            Self::RamOnly(ram) => Ok(ram.load_column_sync(pos)),
        }
    }

    /// Loads one column's raw uncompressed payload, if present.
    pub async fn load_column(&self, pos: ChunkPos) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::Disk(store) => store.load_column(pos).await,
            Self::RamOnly(ram) => Ok(ram.load_column_sync(pos)),
        }
    }

    /// Writes one column's raw uncompressed payload synchronously.
    pub fn save_column_sync(&self, pos: ChunkPos, data: &[u8]) -> io::Result<()> {
        match self {
            Self::Disk(store) => store.save_column_sync(pos, data),
            Self::RamOnly(ram) => {
                ram.save_column_sync(pos, data.to_vec());
                Ok(())
            }
        }
    }

    /// Writes one column's raw uncompressed payload.
    pub async fn save_column(&self, pos: ChunkPos, data: Vec<u8>) -> io::Result<()> {
        match self {
            Self::Disk(store) => store.save_column(pos, data).await,
            Self::RamOnly(ram) => {
                ram.save_column_sync(pos, data);
                Ok(())
            }
        }
    }

    /// Deletes one column synchronously if present.
    pub fn delete_column_sync(&self, pos: ChunkPos) -> io::Result<()> {
        match self {
            Self::Disk(store) => store.delete_column_sync(pos),
            Self::RamOnly(ram) => {
                ram.delete_column_sync(pos);
                Ok(())
            }
        }
    }

    /// Deletes one column asynchronously if present.
    pub async fn delete_column(&self, pos: ChunkPos) -> io::Result<()> {
        match self {
            Self::Disk(store) => store.delete_column(pos).await,
            Self::RamOnly(ram) => {
                ram.delete_column_sync(pos);
                Ok(())
            }
        }
    }

    /// Runs `f` while holding the exclusive write lock for `pos`'s region.
    pub fn with_region_write_sync<R>(
        &self,
        pos: ChunkPos,
        f: impl FnOnce(&mut RegionWriteHandle<'_>) -> io::Result<R>,
    ) -> io::Result<R> {
        match self {
            Self::Disk(store) => store.with_region_write_sync(pos, f),
            Self::RamOnly(ram) => {
                let mut guard = ram.columns.write();
                let mut handle = RegionWriteHandle {
                    pos,
                    kind: RegionWriteHandleKind::RamOnly(&mut guard),
                };
                f(&mut handle)
            }
        }
    }

    /// Saves or deletes a batch of `(pos, tag, payload)` entries and flushes in one blocking
    /// task, returning each succeeded tag and the first error encountered (if any).
    pub async fn save_or_delete_batch<T: Send + 'static>(
        &self,
        entries: Vec<(ChunkPos, T, Option<Vec<u8>>)>,
        durability: SaveDurability,
    ) -> (Vec<T>, Option<io::Error>) {
        match self {
            Self::Disk(store) => {
                let core = Arc::clone(&store.core);
                let result = run_blocking_io(move || {
                    let mut saved = Vec::with_capacity(entries.len());
                    let mut first_error = None;
                    for (pos, tag, payload) in entries {
                        let outcome = match payload {
                            Some(data) => compress_payload(&data).and_then(|compressed| {
                                save_compressed_sync_core(&core, pos, &compressed)
                            }),
                            None => delete_column_sync_core(&core, pos),
                        };
                        match outcome {
                            Ok(()) => saved.push(tag),
                            Err(error) => {
                                tracing::error!(chunk = ?pos, "Failed to save column: {error}");
                                if first_error.is_none() {
                                    first_error = Some(error);
                                }
                            }
                        }
                    }
                    if let Err(error) = core.flush_all_sync(durability)
                        && first_error.is_none()
                    {
                        first_error = Some(error);
                    }
                    Ok((saved, first_error))
                })
                .await;
                match result {
                    Ok(pair) => pair,
                    Err(error) => (Vec::new(), Some(error)),
                }
            }
            Self::RamOnly(ram) => {
                let mut saved = Vec::with_capacity(entries.len());
                for (pos, tag, payload) in entries {
                    match payload {
                        Some(data) => ram.save_column_sync(pos, data),
                        None => ram.delete_column_sync(pos),
                    }
                    saved.push(tag);
                }
                (saved, None)
            }
        }
    }

    /// Syncs open (and recently closed unsynced) region files for [`SaveDurability::Synced`].
    /// Handles stay open.
    pub async fn flush_all(&self, durability: SaveDurability) -> io::Result<()> {
        match self {
            Self::Disk(store) => store.flush_all(durability).await,
            Self::RamOnly(_) => Ok(()),
        }
    }

    /// Flushes and closes all open region handles.
    pub async fn close_all(&self) -> io::Result<()> {
        match self {
            Self::Disk(store) => store.close_all().await,
            Self::RamOnly(_) => Ok(()),
        }
    }
}

/// Exclusive write access to one column's region, ensuring writes to the same
/// region execute in strict sequence order.
pub struct RegionWriteHandle<'a> {
    pos: ChunkPos,
    kind: RegionWriteHandleKind<'a>,
}

enum RegionWriteHandleKind<'a> {
    Disk {
        core: &'a RegionStoreCore,
        region_pos: RegionPos,
        index: usize,
        guard: &'a mut Option<RegionFileHandle>,
    },
    RamOnly(&'a mut FxHashMap<ChunkPos, Vec<u8>>),
}

impl RegionWriteHandle<'_> {
    /// Saves bytes previously prepared with [`ColumnStorage::prepare_column`].
    pub fn save_prepared_column(&mut self, prepared: &PreparedColumn) -> io::Result<()> {
        match &mut self.kind {
            RegionWriteHandleKind::Disk {
                core,
                region_pos,
                index,
                guard,
            } => save_compressed_locked(core, *region_pos, *index, guard, &prepared.0),
            RegionWriteHandleKind::RamOnly(columns) => {
                columns.insert(self.pos, prepared.0.clone());
                Ok(())
            }
        }
    }

    /// Clears the locked column if present.
    pub fn delete_column(&mut self) -> io::Result<()> {
        match &mut self.kind {
            RegionWriteHandleKind::Disk {
                core,
                region_pos,
                index,
                guard,
            } => delete_column_locked(core, *region_pos, *index, guard),
            RegionWriteHandleKind::RamOnly(columns) => {
                columns.remove(&self.pos);
                Ok(())
            }
        }
    }
}

/// In-memory column storage.
pub struct RamOnlyColumnStorage {
    columns: SyncRwLock<FxHashMap<ChunkPos, Vec<u8>>>,
}

impl RamOnlyColumnStorage {
    /// Creates an empty in-memory column store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            columns: SyncRwLock::new(FxHashMap::default()),
        }
    }

    fn load_column_sync(&self, pos: ChunkPos) -> Option<Vec<u8>> {
        self.columns.read().get(&pos).cloned()
    }

    fn save_column_sync(&self, pos: ChunkPos, data: Vec<u8>) {
        self.columns.write().insert(pos, data);
    }

    fn delete_column_sync(&self, pos: ChunkPos) {
        self.columns.write().remove(&pos);
    }
}

impl Default for RamOnlyColumnStorage {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-region locked disk store for 32×32 chunk columns with bounded LRU open-handle caching.
pub struct ColumnRegionStore {
    core: Arc<RegionStoreCore>,
}

impl ColumnRegionStore {
    /// Creates a column region store rooted at `base_path`.
    #[must_use]
    pub fn new(base_path: impl Into<PathBuf>, magic: [u8; 4], format_version: u16) -> Self {
        Self::with_max_open_handles(base_path, magic, format_version, MAX_OPEN_COLUMN_REGIONS)
    }

    #[must_use]
    fn with_max_open_handles(
        base_path: impl Into<PathBuf>,
        magic: [u8; 4],
        format_version: u16,
        max_open_handles: usize,
    ) -> Self {
        Self {
            core: Arc::new(RegionStoreCore::new(
                base_path,
                RegionStoreConfig {
                    magic,
                    format_version,
                    max_open_handles: Some(max_open_handles),
                    validate_flags: validate_column_flags,
                },
            )),
        }
    }

    /// Loads one column's raw uncompressed payload synchronously, if present.
    pub fn load_column_sync(&self, pos: ChunkPos) -> io::Result<Option<Vec<u8>>> {
        load_column_sync_core(&self.core, pos)
    }

    /// Loads one column's raw uncompressed payload, if present.
    pub async fn load_column(&self, pos: ChunkPos) -> io::Result<Option<Vec<u8>>> {
        if self.core.is_entry_absent_cached(pos) {
            return Ok(None);
        }
        let core = Arc::clone(&self.core);
        run_blocking_io(move || load_column_sync_core(&core, pos)).await
    }

    /// Writes one column's raw uncompressed payload synchronously.
    pub fn save_column_sync(&self, pos: ChunkPos, data: &[u8]) -> io::Result<()> {
        let compressed = compress_payload(data)?;
        save_compressed_sync_core(&self.core, pos, &compressed)
    }

    /// Writes one column's raw uncompressed payload.
    pub async fn save_column(&self, pos: ChunkPos, data: Vec<u8>) -> io::Result<()> {
        let core = Arc::clone(&self.core);
        run_blocking_io(move || {
            let compressed = compress_payload(&data)?;
            save_compressed_sync_core(&core, pos, &compressed)
        })
        .await
    }

    /// Deletes one column synchronously if present.
    pub fn delete_column_sync(&self, pos: ChunkPos) -> io::Result<()> {
        delete_column_sync_core(&self.core, pos)
    }

    /// Deletes one column asynchronously if present.
    pub async fn delete_column(&self, pos: ChunkPos) -> io::Result<()> {
        if self.core.is_entry_absent_cached(pos) {
            return Ok(());
        }
        let core = Arc::clone(&self.core);
        run_blocking_io(move || delete_column_sync_core(&core, pos)).await
    }

    fn with_region_write_sync<R>(
        &self,
        pos: ChunkPos,
        f: impl FnOnce(&mut RegionWriteHandle<'_>) -> io::Result<R>,
    ) -> io::Result<R> {
        let (region_pos, index) = region_location(pos);
        let result = self.core.with_slot(region_pos, |slot| {
            let mut handle = RegionWriteHandle {
                pos,
                kind: RegionWriteHandleKind::Disk {
                    core: &self.core,
                    region_pos,
                    index,
                    guard: slot,
                },
            };
            f(&mut handle)
        });
        self.core.evict_lru_handles_if_needed(region_pos);
        result
    }

    /// Flushes dirty entries and, for [`SaveDurability::Synced`], truncates trailing free
    /// sectors and fsyncs open and recently closed region files. Handles stay open.
    pub async fn flush_all(&self, durability: SaveDurability) -> io::Result<()> {
        let core = Arc::clone(&self.core);
        run_blocking_io(move || core.flush_all_sync(durability)).await
    }

    /// Flushes, truncates, fsyncs, and closes all open region handles.
    pub async fn close_all(&self) -> io::Result<()> {
        let core = Arc::clone(&self.core);
        run_blocking_io(move || core.close_all_sync()).await
    }
}

fn load_column_sync_core(core: &RegionStoreCore, pos: ChunkPos) -> io::Result<Option<Vec<u8>>> {
    let (region_pos, index) = region_location(pos);
    if core.is_region_missing(region_pos) {
        return Ok(None);
    }
    let compressed = core.with_slot(region_pos, |slot| {
        let handle = if let Some(handle) = slot.as_mut() {
            handle
        } else {
            let Some(opened) = core.open_region_sync(region_pos, false)? else {
                return Ok(None);
            };
            core.cache_handle(region_pos, slot, opened)
        };

        let entry = handle.table.entries[index];
        if !entry.exists() {
            return Ok(None);
        }

        core.read_entry_bytes_sync(handle, entry).map(Some)
    });
    core.evict_lru_handles_if_needed(region_pos);

    let Some(compressed) = compressed? else {
        return Ok(None);
    };
    let data = decompress_payload(&compressed)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok(Some(data))
}

fn save_compressed_sync_core(
    core: &RegionStoreCore,
    pos: ChunkPos,
    compressed: &[u8],
) -> io::Result<()> {
    let (region_pos, index) = region_location(pos);
    let result = core.with_slot(region_pos, |slot| {
        save_compressed_locked(core, region_pos, index, slot, compressed)
    });
    core.evict_lru_handles_if_needed(region_pos);
    result
}

fn save_compressed_locked(
    core: &RegionStoreCore,
    region_pos: RegionPos,
    index: usize,
    guard: &mut Option<RegionFileHandle>,
    compressed: &[u8],
) -> io::Result<()> {
    let handle = if let Some(handle) = guard.as_mut() {
        handle
    } else {
        let Some(opened) = core.open_region_sync(region_pos, true)? else {
            return Err(io::Error::other(
                "creating a column region returned no handle",
            ));
        };
        core.cache_handle(region_pos, guard, opened)
    };

    core.write_entry_locked(handle, index, compressed, 0)
}

fn delete_column_sync_core(core: &RegionStoreCore, pos: ChunkPos) -> io::Result<()> {
    let (region_pos, index) = region_location(pos);
    if core.is_region_missing(region_pos) {
        return Ok(());
    }
    let result = core.with_slot(region_pos, |slot| {
        delete_column_locked(core, region_pos, index, slot)
    });
    core.evict_lru_handles_if_needed(region_pos);
    result
}

fn delete_column_locked(
    core: &RegionStoreCore,
    region_pos: RegionPos,
    index: usize,
    guard: &mut Option<RegionFileHandle>,
) -> io::Result<()> {
    let handle = if let Some(handle) = guard.as_mut() {
        handle
    } else {
        if core.is_region_missing(region_pos) {
            return Ok(());
        }
        let Some(opened) = core.open_region_sync(region_pos, false)? else {
            return Ok(());
        };
        core.cache_handle(region_pos, guard, opened)
    };

    core.delete_entry_locked(handle, index)
}

#[cfg(test)]
mod tests {
    use std::{
        env, fs as std_fs, io,
        path::PathBuf,
        process,
        sync::atomic::{AtomicU64, Ordering},
    };

    use tokio::fs;

    use steel_utils::ChunkPos;

    use super::ColumnRegionStore;
    use crate::chunk_saver::{REGION_HEADER_END, RegionPos, SECTOR_SIZE};
    use crate::save::SaveDurability;

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn test_directory(name: &str) -> PathBuf {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        env::temp_dir().join(format!(
            "steel-column-region-{name}-{}-{sequence}",
            process::id()
        ))
    }

    #[tokio::test]
    async fn loading_from_an_outdated_region_finds_no_column() {
        let directory = test_directory("outdated");
        let pos = ChunkPos::new(0, 0);
        let region_path = directory.join(RegionPos::from_chunk(0, 0).filename());
        let old_store = ColumnRegionStore::new(&directory, *b"STLT", 1);
        old_store
            .save_column(pos, b"old column".to_vec())
            .await
            .expect("column should save");
        old_store.close_all().await.expect("store should close");

        let store = ColumnRegionStore::new(&directory, *b"STLT", 2);
        assert_eq!(
            store
                .load_column(pos)
                .await
                .expect("an outdated region should not fail the load"),
            None
        );
        assert!(!region_path.exists());
        assert!(region_path.with_extension("srg.v1.bak").exists());

        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn columns_round_trip_delete_and_truncate_trailing_sectors() {
        let directory = test_directory("roundtrip-delete");
        let pos = ChunkPos::new(-3, 7);
        let region_path = directory.join(RegionPos::from_chunk(pos.0.x, pos.0.y).filename());
        let store = ColumnRegionStore::new(&directory, *b"STLT", 1);

        store
            .save_column(pos, b"hello column".to_vec())
            .await
            .expect("column should save");
        store
            .flush_all(SaveDurability::Synced)
            .await
            .expect("synced flush should succeed");
        let size_with_entry = fs::metadata(&region_path)
            .await
            .expect("region metadata")
            .len();
        assert!(size_with_entry > REGION_HEADER_END as u64);
        store.close_all().await.expect("store should close");

        let reopened = ColumnRegionStore::new(&directory, *b"STLT", 1);
        assert_eq!(
            reopened.load_column(pos).await.expect("column should load"),
            Some(b"hello column".to_vec())
        );

        reopened
            .delete_column_sync(pos)
            .expect("column should delete");
        reopened.close_all().await.expect("store should close");

        let size_after_delete = fs::metadata(&region_path)
            .await
            .expect("region metadata after delete")
            .len();
        assert_eq!(
            size_after_delete, REGION_HEADER_END as u64,
            "deleting trailing column should truncate region back to header size on close"
        );

        let reopened_after_delete = ColumnRegionStore::new(&directory, *b"STLT", 1);
        assert_eq!(
            reopened_after_delete
                .load_column(pos)
                .await
                .expect("deleted column should load as None"),
            None
        );

        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn saved_columns_are_readable_without_flushing_or_closing_the_store() {
        let directory = test_directory("crash");
        let pos = ChunkPos::new(4, 4);
        let crashed = ColumnRegionStore::new(&directory, *b"STLT", 1);
        for payload in [b"first".as_slice(), b"second"] {
            crashed
                .save_column_sync(pos, payload)
                .expect("column should save");
        }

        let restarted = ColumnRegionStore::new(&directory, *b"STLT", 1);
        assert_eq!(
            restarted.load_column_sync(pos).expect("column should load"),
            Some(b"second".to_vec())
        );

        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn truncated_region_past_entry_end_is_rejected_without_mutating_file() {
        let directory = test_directory("truncated-tail");
        let kept = ChunkPos::new(0, 0);
        let lost = ChunkPos::new(1, 0);
        let region_path = directory.join(RegionPos::from_chunk(0, 0).filename());
        let store = ColumnRegionStore::new(&directory, *b"STLT", 1);
        for pos in [kept, lost] {
            store
                .save_column_sync(pos, b"column")
                .expect("column should save");
        }
        store.close_all().await.expect("store should close");

        std_fs::OpenOptions::new()
            .write(true)
            .open(&region_path)
            .and_then(|file| file.set_len((REGION_HEADER_END + SECTOR_SIZE) as u64))
            .expect("region should shrink");
        let before = std_fs::read(&region_path).expect("truncated region bytes");

        let reopened = ColumnRegionStore::new(&directory, *b"STLT", 1);
        let error = reopened
            .load_column_sync(lost)
            .expect_err("region ending before a table entry must fail validation");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            std_fs::read(&region_path).expect("region bytes after failed open"),
            before
        );

        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn rewriting_a_column_reuses_its_freed_sectors() {
        const TWO_COPIES: u64 = 2;
        let directory = test_directory("rewrite");
        let pos = ChunkPos::new(0, 0);
        let region_path = directory.join(RegionPos::from_chunk(0, 0).filename());
        let store = ColumnRegionStore::new(&directory, *b"STLT", 1);
        for generation in 0..10_u8 {
            store
                .save_column_sync(pos, &[generation])
                .expect("column should save");
        }

        let length = std_fs::metadata(&region_path)
            .expect("region metadata")
            .len();
        assert!(length <= REGION_HEADER_END as u64 + TWO_COPIES * SECTOR_SIZE as u64);
        assert_eq!(
            store.load_column_sync(pos).expect("column should load"),
            Some(vec![9])
        );

        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn lru_eviction_caps_open_handles_and_preserves_data() {
        let directory = test_directory("lru-eviction");
        let store = ColumnRegionStore::with_max_open_handles(&directory, *b"STLT", 1, 2);

        for region_x in 0..5 {
            let pos = ChunkPos::new(region_x * 32, 0);
            store
                .save_column(pos, format!("region-{region_x}").into_bytes())
                .await
                .expect("column should save");
            assert!(
                store.core.open_handle_count_for_test() <= 2,
                "open handles must stay bounded by LRU limit"
            );
        }

        store
            .flush_all(SaveDurability::Synced)
            .await
            .expect("synced flush should sync open and previously evicted regions");

        for region_x in 0..5 {
            let pos = ChunkPos::new(region_x * 32, 0);
            assert_eq!(
                store.load_column(pos).await.expect("column should reload"),
                Some(format!("region-{region_x}").into_bytes())
            );
        }

        store.close_all().await.expect("store should close");
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }
}
