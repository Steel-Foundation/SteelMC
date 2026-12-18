//! Region file manager with seek-based chunk access.
//!
//! Uses the shared sector-based `.srg` engine where only the 16KB location table is kept in
//! memory. Chunk data is read on-demand from disk and converted directly to runtime format,
//! avoiding memory duplication.

use std::{
    io,
    path::PathBuf,
    sync::{Arc, Weak},
};

use tokio::sync::oneshot;

use steel_utils::ChunkPos;

use super::{
    ChunkStorage, LoadedChunk, PersistentChunk,
    format::{CHUNK_SECTOR_SIZE, FORMAT_VERSION, REGION_MAGIC, RegionEntry, RegionPos},
    region_file::{
        RegionStoreConfig, RegionStoreCore, compress_payload, decompress_payload, region_location,
        run_blocking_io,
    },
};
use crate::chunk::status::ChunkStatus;
use crate::save::SaveDurability;
use crate::world::World;

mod structure_info;

fn validate_chunk_flags(index: usize, entry: RegionEntry) -> io::Result<()> {
    if entry.chunk_status().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("region chunk table entry {index} has invalid chunk flags"),
        ));
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum CorruptChunkData {
    #[error("zstd decode failed: {0}")]
    Decompression(#[source] io::Error),
    #[error("chunk decode failed: {0}")]
    Deserialization(#[source] wincode::ReadError),
    #[error("chunk materialization failed: {0}")]
    Materialization(#[source] io::Error),
}

/// Manages terrain region files with seek-based chunk access.
pub struct RegionManager {
    core: Arc<RegionStoreCore>,
}

/// Prepared chunk data ready to be saved asynchronously.
/// Created by `prepare_chunk_save` during the holder's snapshot-preparation phase.
pub struct PreparedChunkSave {
    /// The chunk position.
    pub pos: ChunkPos,
    /// The highest persisted status captured with the chunk data.
    pub status: ChunkStatus,
    /// The serialized chunk data.
    pub persistent: PersistentChunk<'static>,
}

impl RegionManager {
    /// Creates a new region manager rooted at `base_path`.
    pub fn new(base_path: impl Into<PathBuf>) -> Self {
        Self {
            core: Arc::new(RegionStoreCore::new(
                base_path,
                RegionStoreConfig {
                    magic: REGION_MAGIC,
                    format_version: FORMAT_VERSION,
                    sector_size: CHUNK_SECTOR_SIZE as u16,
                    max_open_handles: None,
                    validate_flags: validate_chunk_flags,
                },
            )),
        }
    }

    #[cfg(test)]
    fn region_path(&self, pos: RegionPos) -> PathBuf {
        self.core.region_path(pos)
    }

    /// Saves prepared chunk data synchronously on the caller's thread.
    pub fn save_chunk_data_sync(&self, prepared: PreparedChunkSave) -> io::Result<()> {
        let pos = prepared.pos;
        let (compressed, last_modified, flags) = Self::encode_chunk(prepared)?;
        write_encoded_chunk_sync(&self.core, pos, last_modified, flags, &compressed)
    }

    /// Saves prepared chunk data to disk after the snapshot-preparation phase has ended.
    pub async fn save_chunk_data(
        &self,
        prepared: PreparedChunkSave,
        thread_pool: &rayon::ThreadPool,
    ) -> io::Result<()> {
        let pos = prepared.pos;

        let (sender, receiver) = oneshot::channel();
        thread_pool.spawn(move || {
            let result = Self::encode_chunk(prepared);
            if sender.send(result).is_err() {
                tracing::trace!(
                    chunk = ?pos,
                    "Discarding encoded chunk after its save task was canceled"
                );
            }
        });
        let (compressed, last_modified, flags) = receiver.await.map_err(|_| {
            io::Error::other("chunk encode task ended without returning a result")
        })??;

        let core = Arc::clone(&self.core);
        run_blocking_io(move || {
            write_encoded_chunk_sync(&core, pos, last_modified, flags, &compressed)
        })
        .await
    }

    fn encode_chunk(prepared: PreparedChunkSave) -> io::Result<(Vec<u8>, u32, u32)> {
        let has_structures = prepared
            .persistent
            .structure_starts
            .iter()
            .any(|start| !start.pieces.is_empty());
        let last_modified = prepared.persistent.last_modified;
        let flags = RegionEntry::chunk_flags(prepared.status, has_structures);
        let data = wincode::serialize(&prepared.persistent)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        let compressed = compress_payload(&data)?;
        Ok((compressed, last_modified, flags))
    }

    fn finish_corrupt_chunk_discard(
        pos: ChunkPos,
        error: &CorruptChunkData,
        cleared: bool,
    ) -> io::Result<Option<LoadedChunk>> {
        if !cleared {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("corrupt chunk payload was superseded before it could be removed: {error}"),
            ));
        }
        tracing::error!(
            chunk = ?pos,
            "Discarded corrupt chunk payload and will regenerate it: {error}",
        );
        Ok(None)
    }

    /// Loads and decodes a chunk synchronously on the caller's thread.
    ///
    /// The region must already be acquired via `acquire_chunk_sync` before calling this.
    pub fn load_chunk_sync(
        &self,
        pos: ChunkPos,
        min_y: i32,
        height: i32,
        level: Weak<World>,
    ) -> io::Result<Option<LoadedChunk>> {
        Self::validate_world_geometry(min_y, height)?;
        let Some((compressed, entry)) = read_chunk_payload_sync(&self.core, pos)? else {
            return Ok(None);
        };
        let status = entry.chunk_status().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid chunk status flags")
        })?;

        match Self::decode_chunk(&compressed, pos, status, min_y, height, level) {
            Ok(loaded) => Ok(Some(loaded)),
            Err(error) => {
                let (region_pos, index) = region_location(pos);
                let cleared =
                    clear_corrupt_chunk_if_unchanged_sync(&self.core, region_pos, index, entry)?;
                Self::finish_corrupt_chunk_discard(pos, &error, cleared)
            }
        }
    }

    /// Loads a chunk from the appropriate region.
    ///
    /// The region must already be acquired via `acquire_chunk` before calling this.
    pub async fn load_chunk(
        &self,
        pos: ChunkPos,
        min_y: i32,
        height: i32,
        level: Weak<World>,
        thread_pool: &rayon::ThreadPool,
    ) -> io::Result<Option<LoadedChunk>> {
        Self::validate_world_geometry(min_y, height)?;

        let core = Arc::clone(&self.core);
        let Some((compressed, entry)) =
            run_blocking_io(move || read_chunk_payload_sync(&core, pos)).await?
        else {
            return Ok(None);
        };
        let status = entry.chunk_status().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid chunk status flags")
        })?;

        let (sender, receiver) = oneshot::channel();
        thread_pool.spawn(move || {
            let result = Self::decode_chunk(&compressed, pos, status, min_y, height, level);
            if sender.send(result).is_err() {
                tracing::trace!(
                    chunk = ?pos,
                    "Discarding decoded chunk after its load task was canceled"
                );
            }
        });

        let decoded = receiver
            .await
            .map_err(|_| io::Error::other("chunk decode task ended without returning a result"))?;
        match decoded {
            Ok(loaded) => Ok(Some(loaded)),
            Err(error) => {
                let (region_pos, index) = region_location(pos);
                let core = Arc::clone(&self.core);
                let cleared = run_blocking_io(move || {
                    clear_corrupt_chunk_if_unchanged_sync(&core, region_pos, index, entry)
                })
                .await?;
                Self::finish_corrupt_chunk_discard(pos, &error, cleared)
            }
        }
    }

    fn validate_world_geometry(min_y: i32, height: i32) -> io::Result<()> {
        if height <= 0 || height % 16 != 0 || min_y % 16 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "chunk world range must be section-aligned, got min_y={min_y}, height={height}"
                ),
            ));
        }
        Ok(())
    }

    fn decode_chunk(
        compressed: &[u8],
        pos: ChunkPos,
        status: ChunkStatus,
        min_y: i32,
        height: i32,
        level: Weak<World>,
    ) -> Result<LoadedChunk, CorruptChunkData> {
        Self::with_persistent_chunk(compressed, |persistent| {
            ChunkStorage::try_persistent_to_chunk(persistent, pos, status, min_y, height, level)
                .map_err(CorruptChunkData::Materialization)
        })
    }

    fn with_persistent_chunk<T>(
        compressed: &[u8],
        read: impl FnOnce(&PersistentChunk<'_>) -> Result<T, CorruptChunkData>,
    ) -> Result<T, CorruptChunkData> {
        let data = decompress_payload(compressed).map_err(CorruptChunkData::Decompression)?;
        let persistent =
            wincode::deserialize_exact(&data).map_err(CorruptChunkData::Deserialization)?;
        read(&persistent)
    }

    /// Acquires a chunk synchronously, incrementing the region's reference count.
    pub fn acquire_chunk_sync(&self, pos: ChunkPos) -> io::Result<bool> {
        acquire_chunk_sync_core(&self.core, pos)
    }

    /// Acquires a chunk, incrementing the region's reference count.
    pub async fn acquire_chunk(&self, pos: ChunkPos) -> io::Result<bool> {
        let core = Arc::clone(&self.core);
        run_blocking_io(move || acquire_chunk_sync_core(&core, pos)).await
    }

    /// Releases a loaded chunk synchronously, closing the region handle if refcount hits 0.
    pub fn release_chunk_sync(&self, pos: ChunkPos) -> io::Result<()> {
        release_chunk_sync_core(&self.core, pos)
    }

    /// Releases a loaded chunk, decrementing the region's reference count.
    pub async fn release_chunk(&self, pos: ChunkPos) -> io::Result<()> {
        let core = Arc::clone(&self.core);
        run_blocking_io(move || release_chunk_sync_core(&core, pos)).await
    }

    /// Checks if a chunk exists on disk without loading it.
    #[cfg(test)]
    pub(crate) async fn chunk_exists(&self, pos: ChunkPos) -> io::Result<bool> {
        let core = Arc::clone(&self.core);
        run_blocking_io(move || chunk_exists_sync_core(&core, pos)).await
    }

    /// Writes all dirty headers, syncing open and recently closed region files for
    /// [`SaveDurability::Synced`]. Handles stay open.
    pub async fn flush_all(&self, durability: SaveDurability) -> io::Result<()> {
        let core = Arc::clone(&self.core);
        run_blocking_io(move || core.flush_all_sync(durability)).await
    }

    /// Flushes all dirty headers, truncates trailing free sectors, fsyncs, and closes all
    /// region file handles.
    pub async fn close_all(&self) -> io::Result<()> {
        let core = Arc::clone(&self.core);
        run_blocking_io(move || core.close_all_sync()).await
    }
}

fn write_encoded_chunk_sync(
    core: &RegionStoreCore,
    pos: ChunkPos,
    last_modified: u32,
    flags: u32,
    compressed: &[u8],
) -> io::Result<()> {
    let (region_pos, index) = region_location(pos);
    let slot = core.get_or_insert_slot(region_pos);

    let mut should_prune = false;
    let result = (|| -> io::Result<()> {
        let mut guard = slot.lock();
        if let Some(handle) = guard.as_mut() {
            core.write_entry_locked(handle, index, compressed, last_modified, flags, false)
        } else {
            // Keep newly opened handles local so a write or header error never leaves
            // an unacquired handle cached in `slot`.
            should_prune = true;
            let Some(mut uncached_handle) = core.open_region_sync(region_pos, true)? else {
                return Err(io::Error::other(
                    "creating a chunk region returned no handle",
                ));
            };
            core.write_entry_locked(
                &mut uncached_handle,
                index,
                compressed,
                last_modified,
                flags,
                true,
            )?;
            core.mark_closed_region_unsynced(region_pos);
            Ok(())
        }
    })();

    if should_prune {
        core.try_prune_empty_slot(region_pos, &slot);
    }

    result
}

fn read_chunk_payload_sync(
    core: &RegionStoreCore,
    pos: ChunkPos,
) -> io::Result<Option<(Vec<u8>, RegionEntry)>> {
    let (region_pos, index) = region_location(pos);

    let Some(slot) = core
        .regions
        .read_sync(&region_pos, |_, slot| Arc::clone(slot))
    else {
        tracing::warn!(?region_pos, "chunk load called without acquiring region");
        return Ok(None);
    };
    let mut guard = slot.lock();
    let Some(handle) = guard.as_mut() else {
        tracing::warn!(?region_pos, "chunk load called without acquiring region");
        return Ok(None);
    };

    let entry = handle.table.entries[index];
    if !entry.exists() {
        return Ok(None);
    }

    let compressed = core.read_entry_bytes_sync(handle, entry)?;
    Ok(Some((compressed, entry)))
}

fn clear_corrupt_chunk_if_unchanged_sync(
    core: &RegionStoreCore,
    region_pos: RegionPos,
    index: usize,
    expected_entry: RegionEntry,
) -> io::Result<bool> {
    let Some(slot) = core
        .regions
        .read_sync(&region_pos, |_, slot| Arc::clone(slot))
    else {
        return Ok(false);
    };
    let mut guard = slot.lock();
    let Some(handle) = guard.as_mut() else {
        return Ok(false);
    };
    if handle.table.entries[index] != expected_entry {
        return Ok(false);
    }

    core.delete_entry_locked(handle, index, true)?;
    Ok(true)
}

fn acquire_chunk_sync_core(core: &RegionStoreCore, pos: ChunkPos) -> io::Result<bool> {
    let (region_pos, index) = region_location(pos);
    let slot = core.get_or_insert_slot(region_pos);

    let mut guard = slot.lock();
    let handle = if let Some(handle) = guard.as_mut() {
        handle
    } else {
        match core.open_region_sync(region_pos, true) {
            Ok(Some(opened)) => core.cache_handle(region_pos, &mut guard, opened),
            Ok(None) => {
                drop(guard);
                core.try_prune_empty_slot(region_pos, &slot);
                return Err(io::Error::other(
                    "creating a chunk region returned no handle",
                ));
            }
            Err(error) => {
                drop(guard);
                core.try_prune_empty_slot(region_pos, &slot);
                return Err(error);
            }
        }
    };

    let exists = handle.table.entries[index].exists();
    handle.loaded_chunk_count += 1;
    Ok(exists)
}

fn release_chunk_sync_core(core: &RegionStoreCore, pos: ChunkPos) -> io::Result<()> {
    let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
    let Some(slot) = core
        .regions
        .read_sync(&region_pos, |_, slot| Arc::clone(slot))
    else {
        return Ok(());
    };

    let mut closed = false;
    let mut close_result = Ok(());
    {
        let mut guard = slot.lock();
        if let Some(handle) = guard.as_mut() {
            handle.loaded_chunk_count = handle.loaded_chunk_count.saturating_sub(1);
            if handle.loaded_chunk_count == 0 {
                close_result = core.close_cached_handle(region_pos, &mut guard, false);
                closed = true;
            }
        }
    }

    if closed {
        core.try_prune_empty_slot(region_pos, &slot);
    }
    close_result
}

#[cfg(test)]
fn chunk_exists_sync_core(core: &RegionStoreCore, pos: ChunkPos) -> io::Result<bool> {
    let (region_pos, index) = region_location(pos);
    let slot = core.get_or_insert_slot(region_pos);
    let mut should_prune = false;
    let result = (|| -> io::Result<bool> {
        let guard = slot.lock();
        if let Some(handle) = guard.as_ref() {
            return Ok(handle.table.entries[index].exists());
        }
        should_prune = true;
        let Some(handle) = core.open_existing_readonly_sync(region_pos)? else {
            return Ok(false);
        };
        Ok(handle.table.entries[index].exists())
    })();
    if should_prune {
        core.try_prune_empty_slot(region_pos, &slot);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::{
        env, fs as std_fs,
        path::Path,
        process,
        sync::{
            Weak,
            atomic::{AtomicU64, Ordering},
        },
    };

    use tokio::{
        fs::{self, File, OpenOptions},
        io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    };

    use super::*;
    use crate::chunk_saver::{
        FIRST_DATA_SECTOR, PersistentChunk, PersistentLightData, REGION_ENTRY_SIZE,
        REGION_FILE_HEADER_SIZE, REGION_TABLE_OFFSET, RegionTable,
    };

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn test_directory(name: &str) -> PathBuf {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        env::temp_dir().join(format!(
            "steel-region-manager-{name}-{}-{sequence}",
            process::id()
        ))
    }

    async fn write_test_region(
        directory: &Path,
        pos: ChunkPos,
        payload: &[u8],
        declared_size: u32,
    ) -> io::Result<()> {
        fs::create_dir_all(directory).await?;
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let path = directory.join(region_pos.filename());
        let mut file = File::create(path).await?;
        let mut file_header = vec![0u8; REGION_FILE_HEADER_SIZE];
        file_header[0..4].copy_from_slice(&REGION_MAGIC);
        file_header[4..6].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        file_header[6..8].copy_from_slice(&(CHUNK_SECTOR_SIZE as u16).to_le_bytes());
        file.write_all(&file_header).await?;

        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionTable::chunk_index(local_x, local_z);
        let mut table = RegionTable::new();
        table.entries[index] = RegionEntry::new(
            FIRST_DATA_SECTOR,
            declared_size,
            0,
            RegionEntry::chunk_flags(ChunkStatus::Empty, false),
        );
        file.write_all(&table.to_bytes()).await?;
        file.seek(io::SeekFrom::Start(
            u64::from(FIRST_DATA_SECTOR) * CHUNK_SECTOR_SIZE as u64,
        ))
        .await?;
        file.write_all(payload).await?;
        file.flush().await
    }

    fn test_thread_pool() -> rayon::ThreadPool {
        rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("test thread pool should build")
    }

    async fn assert_slot_exists_on_disk(directory: &Path, pos: ChunkPos) {
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let path = directory.join(region_pos.filename());
        let mut file = File::open(path)
            .await
            .expect("test region should remain readable");
        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionTable::chunk_index(local_x, local_z);
        file.seek(io::SeekFrom::Start(
            REGION_TABLE_OFFSET as u64 + (index * REGION_ENTRY_SIZE) as u64,
        ))
        .await
        .expect("chunk table entry should be seekable");
        let mut bytes = [0; REGION_ENTRY_SIZE];
        file.read_exact(&mut bytes)
            .await
            .expect("chunk table entry should be readable");
        assert!(RegionEntry::from_bytes(bytes).exists());
    }

    #[tokio::test]
    async fn structure_scan_leaves_an_unsupported_region_for_normal_open() {
        let directory = test_directory("old-version");
        let manager = RegionManager::new(&directory);
        let pos = ChunkPos::new(0, 0);
        let path = manager.region_path(RegionPos::from_chunk(0, 0));
        let old_version = FORMAT_VERSION - 1;
        let backup_path = path.with_extension(format!("srg.v{old_version}.bak"));

        fs::create_dir_all(&directory)
            .await
            .expect("test directory");
        let mut old_header = vec![0; REGION_FILE_HEADER_SIZE];
        old_header[..4].copy_from_slice(&REGION_MAGIC);
        old_header[4..6].copy_from_slice(&old_version.to_le_bytes());
        old_header[6..8].copy_from_slice(&(CHUNK_SECTOR_SIZE as u16).to_le_bytes());
        fs::write(&path, &old_header)
            .await
            .expect("old region file");

        let error = manager
            .read_structure_info(pos, &test_thread_pool())
            .await
            .expect_err("structure scan should report the unsupported version");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&path).await.expect("old header"), old_header);
        assert!(!backup_path.exists());

        assert!(!manager.acquire_chunk(pos).await.expect("fresh region"));
        manager.release_chunk(pos).await.expect("release region");
        assert_eq!(fs::read(&backup_path).await.expect("backup"), old_header);
        assert!(path.exists());
        fs::remove_dir_all(directory).await.expect("remove fixture");
    }

    #[tokio::test]
    async fn invalid_zstd_payload_is_removed_for_regeneration() {
        let directory = test_directory("zstd");
        let pos = ChunkPos::new(0, 0);
        let payload = b"this is not a zstd frame";
        write_test_region(&directory, pos, payload, payload.len() as u32)
            .await
            .expect("test region should be written");

        let manager = RegionManager::new(&directory);
        assert!(
            manager
                .acquire_chunk(pos)
                .await
                .expect("region should open")
        );
        let loaded = manager
            .load_chunk(pos, 0, 16, Weak::new(), &test_thread_pool())
            .await
            .expect("corrupt payload should be handled");
        assert!(loaded.is_none());
        assert!(
            !manager
                .chunk_exists(pos)
                .await
                .expect("header should be readable")
        );
        manager
            .release_chunk(pos)
            .await
            .expect("region should release");

        let reopened = RegionManager::new(&directory);
        assert!(
            !reopened
                .chunk_exists(pos)
                .await
                .expect("header should be flushed")
        );
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn semantically_invalid_complete_payload_is_removed_for_regeneration() {
        let directory = test_directory("semantic");
        let pos = ChunkPos::new(0, 0);
        let persistent = PersistentChunk {
            last_modified: 0,
            inhabited_time: 0,
            block_states: Vec::new(),
            biomes: Vec::new(),
            sections: Vec::new(),
            block_entities: Vec::new(),
            entities: Vec::new(),
            block_ticks: Vec::new(),
            fluid_ticks: Vec::new(),
            heightmaps: Vec::new(),
            light: PersistentLightData::default(),
            postprocessing: Vec::new(),
            structure_starts: Vec::new(),
            structure_references: Vec::new(),
        };
        let encoded = wincode::serialize(&persistent).expect("test chunk should encode");
        let payload = zstd::encode_all(encoded.as_slice(), 1).expect("test chunk should compress");
        write_test_region(&directory, pos, &payload, payload.len() as u32)
            .await
            .expect("test region should be written");

        let manager = RegionManager::new(&directory);
        assert!(
            manager
                .acquire_chunk(pos)
                .await
                .expect("region should open")
        );
        let loaded = manager
            .load_chunk(pos, 0, 16, Weak::new(), &test_thread_pool())
            .await
            .expect("semantic corruption should be handled");
        assert!(loaded.is_none());
        assert!(
            !manager
                .chunk_exists(pos)
                .await
                .expect("slot should be cleared")
        );
        manager
            .release_chunk(pos)
            .await
            .expect("region should release");
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn incomplete_payload_read_is_an_error_and_keeps_slot() {
        let directory = test_directory("short-read");
        let pos = ChunkPos::new(0, 0);
        write_test_region(&directory, pos, &[1, 2, 3], 128)
            .await
            .expect("test region should be written");

        let manager = RegionManager::new(&directory);
        assert!(
            manager
                .acquire_chunk(pos)
                .await
                .expect("region should open")
        );
        let Err(error) = manager
            .load_chunk(pos, 0, 16, Weak::new(), &test_thread_pool())
            .await
        else {
            panic!("short filesystem read must not be treated as payload corruption");
        };
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert!(manager.chunk_exists(pos).await.expect("slot should remain"));
        manager
            .release_chunk(pos)
            .await
            .expect("region should release");
        assert_slot_exists_on_disk(&directory, pos).await;
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn invalid_world_geometry_is_not_classified_as_chunk_corruption() {
        let directory = test_directory("invalid-world-range");
        let pos = ChunkPos::new(0, 0);
        let payload = b"payload must not be decoded";
        write_test_region(&directory, pos, payload, payload.len() as u32)
            .await
            .expect("test region should be written");

        let manager = RegionManager::new(&directory);
        assert!(
            manager
                .acquire_chunk(pos)
                .await
                .expect("region should open")
        );
        let Err(error) = manager
            .load_chunk(pos, 1, 16, Weak::new(), &test_thread_pool())
            .await
        else {
            panic!("invalid world geometry must fail before decoding the chunk");
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(manager.chunk_exists(pos).await.expect("slot should remain"));
        manager
            .release_chunk(pos)
            .await
            .expect("region should release");
        assert_slot_exists_on_disk(&directory, pos).await;
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn invalid_chunk_status_byte_is_a_structural_error_and_is_preserved() {
        let directory = test_directory("invalid-status");
        let pos = ChunkPos::new(0, 0);
        let payload = b"payload must not be decoded";
        write_test_region(&directory, pos, payload, payload.len() as u32)
            .await
            .expect("test region should be written");

        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let path = directory.join(region_pos.filename());
        let mut file = OpenOptions::new()
            .write(true)
            .open(&path)
            .await
            .expect("test region should reopen for corruption");
        // Flags start at byte 12 of the 16-byte entry.
        file.seek(io::SeekFrom::Start(REGION_TABLE_OFFSET as u64 + 12))
            .await
            .expect("status byte should be seekable");
        file.write_all(&[u8::MAX])
            .await
            .expect("status byte should be writable");
        file.flush().await.expect("status byte should be flushed");
        drop(file);

        let manager = RegionManager::new(&directory);
        let Err(error) = manager.acquire_chunk(pos).await else {
            panic!("invalid status byte must reject the region header");
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);

        let mut file = File::open(path)
            .await
            .expect("rejected region should remain readable");
        file.seek(io::SeekFrom::Start(REGION_TABLE_OFFSET as u64 + 12))
            .await
            .expect("status byte should remain seekable");
        let mut status = [0];
        file.read_exact(&mut status)
            .await
            .expect("status byte should remain readable");
        assert_eq!(status[0], u8::MAX);

        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[test]
    fn concurrent_acquire_and_release_never_detaches_a_region_slot() {
        use std::thread;

        let directory = test_directory("concurrent-slot-lifecycle");
        let manager = Arc::new(RegionManager::new(&directory));
        let positions = [
            ChunkPos::new(0, 0),
            ChunkPos::new(1, 0),
            ChunkPos::new(32, 0),
            ChunkPos::new(-1, -1),
        ];

        let handles: Vec<_> = (0..4)
            .map(|worker| {
                let manager = Arc::clone(&manager);
                thread::spawn(move || {
                    for iter in 0..64 {
                        let pos = positions[(worker + iter) % positions.len()];
                        let _ = manager
                            .acquire_chunk_sync(pos)
                            .expect("concurrent acquire should succeed");
                        manager
                            .release_chunk_sync(pos)
                            .expect("concurrent release should succeed");
                    }
                })
            })
            .collect();

        for handle in handles {
            handle.join().expect("worker thread should not panic");
        }

        assert!(
            manager.core.regions.is_empty(),
            "all empty region slots should be pruned after balanced releases"
        );
        std_fs::remove_dir_all(directory).expect("test directory should be removable");
    }

    #[test]
    fn write_error_on_uncached_region_prunes_slot_without_leaking_handle() {
        let directory = test_directory("write-error-prune");
        let manager = RegionManager::new(&directory);
        let pos = ChunkPos::new(0, 0);
        let region_path = manager.region_path(RegionPos::from_chunk(0, 0));
        // Create a directory at the region file path so opening the file for writing fails.
        std_fs::create_dir_all(&region_path).expect("blocking directory should be created");

        let result = write_encoded_chunk_sync(
            &manager.core,
            pos,
            0,
            RegionEntry::chunk_flags(ChunkStatus::Empty, false),
            b"payload",
        );
        assert!(result.is_err());
        assert!(
            manager.core.regions.is_empty(),
            "failed uncached write must prune its empty region slot"
        );

        std_fs::remove_dir_all(directory).expect("test directory should be removable");
    }
}
