//! Region file manager with seek-based chunk access.
//!
//! Uses the shared sector-based `.srg` engine where only the 8KB location table is kept in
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
    format::{FORMAT_VERSION, REGION_MAGIC, RegionEntry, RegionPos},
    region_file::{
        RegionStoreConfig, RegionStoreCore, compress_payload, decompress_payload, region_location,
        run_blocking_io,
    },
    write_queue::ChunkWriteQueue,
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
#[derive(Clone)]
pub struct RegionManager {
    core: Arc<RegionStoreCore>,
    queue: Arc<ChunkWriteQueue>,
}

/// A copy of a chunk that no longer depends on the live one.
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
                    max_open_handles: None,
                    validate_flags: validate_chunk_flags,
                },
            )),
            queue: Arc::new(ChunkWriteQueue::default()),
        }
    }

    #[cfg(test)]
    fn region_path(&self, pos: RegionPos) -> PathBuf {
        self.core.region_path(pos)
    }

    /// Queues a chunk copy. Loads see it at once; [`Self::write_queued_sync`] stores it.
    pub(super) fn queue_save(&self, copy: PreparedChunkSave) {
        self.queue.push(copy);
    }

    /// Writes the queued copy of a chunk, if there is one. A failed write stays queued.
    pub(super) fn write_queued_sync(&self, pos: ChunkPos) -> io::Result<()> {
        let Some((seq, copy)) = self.queue.get(pos) else {
            return Ok(());
        };
        let result = Self::encode_chunk(&copy)
            .and_then(|(compressed, flags)| self.write_encoded_chunk(pos, seq, flags, &compressed));
        if let Err(error) = &result {
            tracing::error!(chunk = ?pos, "Failed to save chunk: {error}");
            self.queue.mark_failed(pos);
        }
        result
    }

    /// Writes every queued copy.
    fn write_all_queued_sync(&self) -> io::Result<()> {
        let positions = self.queue.positions();
        let total = positions.len();
        let failed = positions
            .into_iter()
            .filter(|&pos| self.write_queued_sync(pos).is_err())
            .count();
        if failed > 0 {
            return Err(io::Error::other(format!(
                "failed to save {failed} of {total} chunk(s)"
            )));
        }
        Ok(())
    }

    #[cfg(test)]
    fn save_chunk_data_sync(&self, copy: PreparedChunkSave) -> io::Result<()> {
        let pos = copy.pos;
        self.queue_save(copy);
        self.write_queued_sync(pos)
    }

    pub(super) fn take_failed_writes(&self) -> Vec<ChunkPos> {
        self.queue.take_failed()
    }

    fn encode_chunk(prepared: &PreparedChunkSave) -> io::Result<(Vec<u8>, u8)> {
        let has_structures = prepared
            .persistent
            .structure_starts
            .iter()
            .any(|start| !start.pieces.is_empty());
        let flags = RegionEntry::chunk_flags(prepared.status, has_structures);
        let data = wincode::serialize(&prepared.persistent)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        let compressed = compress_payload(&data)?;
        Ok((compressed, flags))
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
        if let Some((_, copy)) = self.queue.get(pos) {
            return copy.to_chunk(min_y, height, level).map(Some);
        }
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
        if let Some((_, copy)) = self.queue.get(pos) {
            return copy.to_chunk(min_y, height, level).map(Some);
        }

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
        // Checked before the file: a copy leaves the queue only after it is written.
        let queued = self.queue.contains(pos);
        acquire_chunk_sync_core(&self.core, pos).map(|stored| queued || stored)
    }

    /// Acquires a chunk, incrementing the region's reference count.
    pub async fn acquire_chunk(&self, pos: ChunkPos) -> io::Result<bool> {
        let manager = self.clone();
        run_blocking_io(move || manager.acquire_chunk_sync(pos)).await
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

    /// Writes all queued chunks and dirty headers, syncing open and recently closed region
    /// files for [`SaveDurability::Synced`]. Handles stay open.
    ///
    /// Headers are written even if a chunk fails.
    pub async fn flush_all(&self, durability: SaveDurability) -> io::Result<()> {
        let manager = self.clone();
        run_blocking_io(move || {
            let written = manager.write_all_queued_sync();
            written.and(manager.core.flush_all_sync(durability))
        })
        .await
    }

    /// Flushes all dirty headers, truncates trailing free sectors, fsyncs, and closes all
    /// region file handles. Call [`Self::flush_all`] first: queued chunks are not written.
    pub async fn close_all(&self) -> io::Result<()> {
        let core = Arc::clone(&self.core);
        run_blocking_io(move || core.close_all_sync()).await?;
        let unwritten = self.queue.positions().len();
        if unwritten > 0 {
            return Err(io::Error::other(format!(
                "closed chunk storage with {unwritten} unwritten chunk(s)"
            )));
        }
        Ok(())
    }

    fn write_encoded_chunk(
        &self,
        pos: ChunkPos,
        seq: u64,
        flags: u8,
        compressed: &[u8],
    ) -> io::Result<()> {
        let core = &self.core;
        let (region_pos, index) = region_location(pos);
        core.with_slot(region_pos, |slot| {
            // Checked under the region lock, so an older copy can never follow a newer one.
            if !self.queue.is_newest(pos, seq) {
                return Ok(());
            }
            if let Some(handle) = slot.as_mut() {
                core.write_entry_locked(handle, index, compressed, flags)?;
            } else {
                // Keep newly opened handles local so a write or header error never leaves
                // an unacquired handle cached in `slot`.
                let Some(mut uncached_handle) = core.open_region_sync(region_pos, true)? else {
                    return Err(io::Error::other(
                        "creating a chunk region returned no handle",
                    ));
                };
                core.restore_unsynced_state(region_pos, &mut uncached_handle);
                let write_result =
                    core.write_entry_locked(&mut uncached_handle, index, compressed, flags);
                if uncached_handle.needs_sync {
                    core.record_closed_region_unsynced(region_pos, uncached_handle.committed_table);
                }
                write_result?;
            }
            self.queue.finish(pos, seq);
            Ok(())
        })
    }
}

impl PreparedChunkSave {
    pub(super) fn to_chunk(
        &self,
        min_y: i32,
        height: i32,
        level: Weak<World>,
    ) -> io::Result<LoadedChunk> {
        ChunkStorage::try_persistent_to_chunk(
            &self.persistent,
            self.pos,
            self.status,
            min_y,
            height,
            level,
        )
    }
}

fn read_chunk_payload_sync(
    core: &RegionStoreCore,
    pos: ChunkPos,
) -> io::Result<Option<(Vec<u8>, RegionEntry)>> {
    let (region_pos, index) = region_location(pos);

    core.with_existing_slot(region_pos, |slot| {
        let handle = slot.as_mut()?;
        let entry = handle.table.entries[index];
        if !entry.exists() {
            return Some(Ok(None));
        }
        let compressed = core.read_entry_bytes_sync(handle, entry);
        Some(compressed.map(|bytes| Some((bytes, entry))))
    })
    .flatten()
    .unwrap_or_else(|| {
        tracing::warn!(?region_pos, "chunk load called without acquiring region");
        Ok(None)
    })
}

fn clear_corrupt_chunk_if_unchanged_sync(
    core: &RegionStoreCore,
    region_pos: RegionPos,
    index: usize,
    expected_entry: RegionEntry,
) -> io::Result<bool> {
    core.with_existing_slot(region_pos, |slot| {
        let Some(handle) = slot
            .as_mut()
            .filter(|handle| handle.table.entries[index] == expected_entry)
        else {
            return Ok(false);
        };
        core.delete_entry_locked(handle, index)?;
        Ok(true)
    })
    .unwrap_or(Ok(false))
}

fn acquire_chunk_sync_core(core: &RegionStoreCore, pos: ChunkPos) -> io::Result<bool> {
    let (region_pos, index) = region_location(pos);
    core.with_slot(region_pos, |slot| {
        let handle = if let Some(handle) = slot.as_mut() {
            handle
        } else {
            let Some(opened) = core.open_region_sync(region_pos, true)? else {
                return Err(io::Error::other(
                    "creating a chunk region returned no handle",
                ));
            };
            core.cache_handle(region_pos, slot, opened)
        };
        handle.loaded_chunk_count += 1;
        Ok(handle.table.entries[index].exists())
    })
}

fn release_chunk_sync_core(core: &RegionStoreCore, pos: ChunkPos) -> io::Result<()> {
    let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
    core.with_existing_slot(region_pos, |slot| {
        let Some(handle) = slot.as_mut() else {
            return Ok(());
        };
        handle.loaded_chunk_count = handle.loaded_chunk_count.saturating_sub(1);
        if handle.loaded_chunk_count > 0 {
            return Ok(());
        }
        core.close_cached_handle(region_pos, slot, false)
    })
    .unwrap_or(Ok(()))
}

#[cfg(test)]
fn chunk_exists_sync_core(core: &RegionStoreCore, pos: ChunkPos) -> io::Result<bool> {
    let (region_pos, index) = region_location(pos);
    core.with_slot(region_pos, |slot| {
        if let Some(handle) = slot.as_ref() {
            return Ok(handle.table.entries[index].exists());
        }
        let handle = core.open_existing_readonly_sync(region_pos)?;
        Ok(handle.is_some_and(|handle| handle.table.entries[index].exists()))
    })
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
        REGION_FILE_HEADER_SIZE, REGION_TABLE_OFFSET, REGION_TABLE_SIZE, RegionTable, SECTOR_SIZE,
    };

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn test_directory(name: &str) -> PathBuf {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        env::temp_dir().join(format!(
            "steel-region-manager-{name}-{}-{sequence}",
            process::id()
        ))
    }

    /// An empty chunk recognizable by its inhabited time.
    fn test_copy(pos: ChunkPos, inhabited_time: i64) -> PreparedChunkSave {
        PreparedChunkSave {
            pos,
            status: ChunkStatus::Empty,
            persistent: PersistentChunk {
                last_modified: 0,
                inhabited_time,
                block_states: Vec::new(),
                biomes: Vec::new(),
                sections: Vec::new(),
                noise_biomes: Vec::new(),
                block_entities: Vec::new(),
                entities: Vec::new(),
                block_ticks: Vec::new(),
                fluid_ticks: Vec::new(),
                heightmaps: Vec::new(),
                light: PersistentLightData::default(),
                postprocessing: Vec::new(),
                structure_starts: Vec::new(),
                structure_references: Vec::new(),
            },
        }
    }

    fn stored_time(manager: &RegionManager, pos: ChunkPos) -> Option<i64> {
        manager.acquire_chunk_sync(pos).expect("acquire region");
        let payload = read_chunk_payload_sync(&manager.core, pos).expect("read region");
        manager.release_chunk_sync(pos).expect("release region");
        payload.map(|(compressed, _)| {
            RegionManager::with_persistent_chunk(&compressed, |chunk| Ok(chunk.inhabited_time))
                .expect("stored chunk should decode")
        })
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
        file.write_all(&file_header).await?;

        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionTable::chunk_index(local_x, local_z);
        let mut table = vec![0u8; REGION_TABLE_SIZE];
        let entry = RegionEntry::new(
            FIRST_DATA_SECTOR,
            declared_size,
            RegionEntry::chunk_flags(ChunkStatus::Empty, false),
        );
        let entry_offset = index * REGION_ENTRY_SIZE;
        table[entry_offset..entry_offset + REGION_ENTRY_SIZE].copy_from_slice(&entry.to_bytes());
        file.write_all(&table).await?;
        file.seek(io::SeekFrom::Start(
            u64::from(FIRST_DATA_SECTOR) * SECTOR_SIZE as u64,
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
        let persistent = test_copy(pos, 0).persistent;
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
        // Flags are the last byte of the entry.
        file.seek(io::SeekFrom::Start(REGION_TABLE_OFFSET as u64 + 7))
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
        file.seek(io::SeekFrom::Start(REGION_TABLE_OFFSET as u64 + 7))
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

        manager.queue_save(test_copy(pos, 1));
        assert!(manager.write_queued_sync(pos).is_err());
        assert!(
            manager.core.regions.is_empty(),
            "failed uncached write must prune its empty region slot"
        );

        std_fs::remove_dir_all(directory).expect("test directory should be removable");
    }

    #[test]
    fn an_older_copy_is_never_written_after_a_newer_one() {
        let directory = test_directory("queue-order");
        let manager = RegionManager::new(&directory);
        let pos = ChunkPos::new(3, 4);

        manager.queue_save(test_copy(pos, 1));
        let (old_seq, old) = manager.queue.get(pos).expect("queued copy");
        let (old_bytes, flags) = RegionManager::encode_chunk(&old).expect("encode");
        manager.queue_save(test_copy(pos, 2));
        assert!(manager.acquire_chunk_sync(pos).expect("acquire"));
        assert_eq!(stored_time(&manager, pos), None);

        manager
            .write_encoded_chunk(pos, old_seq, flags, &old_bytes)
            .expect("a replaced copy should be skipped");
        assert_eq!(stored_time(&manager, pos), None);
        assert!(manager.queue.contains(pos));

        manager.write_queued_sync(pos).expect("write newest copy");
        manager
            .write_encoded_chunk(pos, old_seq, flags, &old_bytes)
            .expect("a finished copy should be skipped");
        assert_eq!(stored_time(&manager, pos), Some(2));
        assert!(!manager.queue.contains(pos));

        manager.release_chunk_sync(pos).expect("release");
        std_fs::remove_dir_all(directory).expect("test directory should be removable");
    }

    #[test]
    fn a_written_chunk_survives_without_closing_its_region() {
        let directory = test_directory("header-write");
        let manager = RegionManager::new(&directory);
        let pos = ChunkPos::new(0, 0);
        manager
            .save_chunk_data_sync(test_copy(pos, 1))
            .expect("create the region");
        manager.acquire_chunk_sync(pos).expect("keep it open");
        manager
            .save_chunk_data_sync(test_copy(pos, 2))
            .expect("write through the open handle");

        assert!(!manager.queue.contains(pos));
        let reopened = RegionManager::new(&directory);
        assert_eq!(stored_time(&reopened, pos), Some(2));
        std_fs::remove_dir_all(directory).expect("test directory should be removable");
    }

    #[tokio::test]
    async fn a_failed_write_keeps_the_chunk_for_the_next_flush() {
        let directory = test_directory("queue-retry");
        let manager = RegionManager::new(&directory);
        let pos = ChunkPos::new(0, 0);
        let region_path = manager.region_path(RegionPos::from_chunk(0, 0));
        std_fs::create_dir_all(&region_path).expect("block the region path");

        manager.queue_save(test_copy(pos, 7));
        assert!(manager.flush_all(SaveDurability::Written).await.is_err());
        assert_eq!(manager.take_failed_writes(), [pos]);
        assert!(manager.queue.contains(pos));

        std_fs::remove_dir(&region_path).expect("unblock the region path");
        manager
            .flush_all(SaveDurability::Written)
            .await
            .expect("the retry should succeed");
        assert_eq!(stored_time(&manager, pos), Some(7));
        manager.close_all().await.expect("nothing is left to write");
        std_fs::remove_dir_all(directory).expect("test directory should be removable");
    }
}
