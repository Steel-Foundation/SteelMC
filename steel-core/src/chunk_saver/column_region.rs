//! Per-region sector-indexed storage for 32×32 chunk-column sidecars (`poi/`, `entities/`).

use std::{io, path::PathBuf, sync::Arc};

use rustc_hash::FxHashMap;

use steel_utils::{ChunkPos, locks::SyncRwLock};

use super::{
    COLUMN_SECTOR_SIZE, RegionEntry, RegionPos,
    region_file::{
        RegionFileHandle, RegionStoreConfig, RegionStoreCore, compress_payload,
        current_unix_timestamp, decompress_payload, region_location, run_blocking_io,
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

impl ColumnStorage {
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

    /// Returns whether `pos`'s column is already known absent on disk (either its
    /// region file does not exist or its cached region header marks the slot empty).
    #[must_use]
    pub fn is_column_known_absent(&self, pos: ChunkPos) -> bool {
        match self {
            Self::Disk(store) => store.is_column_known_absent(pos),
            Self::RamOnly(_) => false,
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
    /// Saves a raw uncompressed payload for the locked column.
    pub fn save_column(&mut self, data: &[u8]) -> io::Result<()> {
        match &mut self.kind {
            RegionWriteHandleKind::Disk {
                core,
                region_pos,
                index,
                guard,
            } => {
                let compressed = compress_payload(data)?;
                save_compressed_locked(core, *region_pos, *index, guard, &compressed)
            }
            RegionWriteHandleKind::RamOnly(columns) => {
                columns.insert(self.pos, data.to_vec());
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

/// Per-region locked disk store for 32×32 chunk columns using 512-byte sectors and bounded
/// LRU open-handle caching.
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
                    sector_size: COLUMN_SECTOR_SIZE as u16,
                    max_open_handles: Some(max_open_handles),
                    validate_flags: validate_column_flags,
                },
            )),
        }
    }

    /// Returns whether `pos`'s column is already known absent on disk (either its
    /// region file is missing or its open header table shows the slot empty).
    #[inline]
    #[must_use]
    pub fn is_column_known_absent(&self, pos: ChunkPos) -> bool {
        let (region_pos, index) = region_location(pos);
        self.core.is_entry_known_absent(region_pos, index)
    }

    /// Loads one column's raw uncompressed payload synchronously, if present.
    pub fn load_column_sync(&self, pos: ChunkPos) -> io::Result<Option<Vec<u8>>> {
        load_column_sync_core(&self.core, pos)
    }

    /// Loads one column's raw uncompressed payload, if present.
    pub async fn load_column(&self, pos: ChunkPos) -> io::Result<Option<Vec<u8>>> {
        if self.is_column_known_absent(pos) {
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
        if self.is_column_known_absent(pos) {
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

    core.write_entry_locked(handle, index, compressed, current_unix_timestamp(), 0, true)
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

    core.delete_entry_locked(handle, index, true)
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

    use steel_utils::ChunkPos;

    use super::ColumnRegionStore;
    use crate::chunk_saver::{REGION_HEADER_END, RegionPos};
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
