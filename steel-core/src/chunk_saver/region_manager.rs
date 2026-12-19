//! Region file manager with seek-based chunk access.
//!
//! Uses a sector-based format where only the header (8KB) is kept in memory.
//! Chunk data is read on-demand from disk and converted directly to runtime
//! format, avoiding memory duplication.

use std::{
    collections::hash_map::Entry,
    io,
    path::PathBuf,
    sync::{Arc, Weak},
};

use futures::future::join_all;
use rustc_hash::FxHashMap;
use tokio::{
    fs::{self, File, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::{OwnedMutexGuard, oneshot},
};

use steel_utils::{
    ChunkPos,
    locks::{AsyncMutex, SyncMutex},
};

use super::{
    ChunkStorage, LoadedChunk, PersistentChunk,
    format::{
        CHUNK_TABLE_SIZE, ChunkEntry, FILE_HEADER_SIZE, FIRST_DATA_SECTOR, FORMAT_VERSION,
        MAX_CHUNK_SIZE, REGION_MAGIC, RegionHeader, RegionPos, SECTOR_SIZE,
    },
};
use crate::chunk::status::ChunkStatus;
use crate::world::World;

mod structure_info;

#[derive(Debug, thiserror::Error)]
enum RegionReadError {
    #[error("unsupported region file version {0} (expected {FORMAT_VERSION})")]
    UnsupportedVersion(u16),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<RegionReadError> for io::Error {
    fn from(error: RegionReadError) -> Self {
        match error {
            RegionReadError::Io(error) => error,
            error @ RegionReadError::UnsupportedVersion(_) => {
                Self::new(io::ErrorKind::InvalidData, error)
            }
        }
    }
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

/// Manages region files with seek-based chunk access.
///
/// Only keeps region headers (8KB each) in memory, not chunk data.
/// Chunks are loaded on-demand and converted directly to runtime format.
///
/// Lock hierarchy (never reversed):
/// 1. Per-region `AsyncMutex<RegionSlot>` (held across disk I/O for that region only)
/// 2. `regions: SyncMutex<...>` (brief table lookup/insert/remove, never held across `.await`)
pub struct RegionManager {
    /// Base directory for region files (e.g., "world/region").
    base_path: PathBuf,
    /// Table of per-region synchronized slots.
    regions: SyncMutex<FxHashMap<RegionPos, Arc<AsyncMutex<RegionSlot>>>>,
}

/// Lifecycle state of an entry in [`RegionManager::regions`].
enum RegionSlot {
    /// Slot was claimed by the task holding its lock, which will open the region file.
    Unopened,
    /// Region file is open and ready for I/O.
    Open(RegionHandle),
    /// Slot was closed and evicted from the table; callers holding a stale handle must re-lookup.
    Closed,
}

/// A claimed region slot with its per-region lock held across this region's I/O.
///
/// Lock hierarchy (never reversed): the per-region slot lock first, the regions
/// table lock second; the table lock is never held across an `.await`.
///
/// Drop evicts the slot when it must not outlive this guard:
/// - still `Unopened`: the claim was abandoned (cancelled or failed open);
/// - `Open` with no referencing chunks and a clean header: a temporary open whose
///   operation was cancelled must not pin the slot. A dirty header is kept instead
///   so `flush_all`/`close_all` still persist it.
struct RegionSlotGuard<'a> {
    manager: &'a RegionManager,
    region_pos: RegionPos,
    slot_arc: Arc<AsyncMutex<RegionSlot>>,
    guard: OwnedMutexGuard<RegionSlot>,
}

impl RegionSlotGuard<'_> {
    /// Whether this slot was evicted from the table while its lock was waited on.
    fn is_closed(&self) -> bool {
        matches!(&*self.guard, RegionSlot::Closed)
    }

    /// Whether this guard holds a fresh claim that still needs the region opened.
    fn is_unopened(&self) -> bool {
        matches!(&*self.guard, RegionSlot::Unopened)
    }

    /// Returns the open region handle, if the slot is open.
    fn handle_mut(&mut self) -> Option<&mut RegionHandle> {
        match &mut *self.guard {
            RegionSlot::Open(handle) => Some(handle),
            RegionSlot::Unopened | RegionSlot::Closed => None,
        }
    }

    /// Returns the region handle, opening the region file first when this guard
    /// holds a fresh `Unopened` claim. The per-region lock stays held across the I/O.
    async fn open_handle(&mut self) -> io::Result<&mut RegionHandle> {
        if self.is_unopened() {
            let manager = self.manager;
            let handle = manager.open_region(self.region_pos).await?;
            self.finish_open(handle);
        }
        let RegionSlot::Open(handle) = &mut *self.guard else {
            unreachable!("slot is open after the check above");
        };
        Ok(handle)
    }

    /// Transitions a claimed slot to `Open` after the region file was opened.
    fn finish_open(&mut self, handle: RegionHandle) {
        *self.guard = RegionSlot::Open(handle);
    }

    /// Closes the slot and evicts it from the table if it is still the current entry.
    fn close(&mut self) {
        self.manager
            .close_slot(self.region_pos, &self.slot_arc, &mut self.guard);
    }
}

impl Drop for RegionSlotGuard<'_> {
    fn drop(&mut self) {
        let evict = match &*self.guard {
            RegionSlot::Unopened => true,
            RegionSlot::Open(handle) => handle.loaded_chunk_count == 0 && !handle.header_dirty,
            RegionSlot::Closed => false,
        };
        if evict {
            self.close();
        }
    }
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
    /// Runtime manager entity IDs that were either serialized or explicitly skipped.
    pub handled_runtime_entity_ids: Vec<i32>,
}

/// An open region file with its header.
struct RegionHandle {
    /// File handle for reading/writing.
    file: File,
    /// Chunk location header (8KB).
    header: RegionHeader,
    /// Number of chunks currently loaded from this region.
    loaded_chunk_count: usize,
    /// Whether the header has been modified since last save.
    header_dirty: bool,
    /// Current file size in sectors.
    file_sectors: u32,
}

impl RegionManager {
    /// Creates a new region manager.
    ///
    /// # Arguments
    /// * `base_path` - Directory where region files are stored.
    /// * `registry` - The registry for block state and biome conversions.
    pub fn new(base_path: impl Into<PathBuf>) -> Self {
        Self {
            base_path: base_path.into(),
            regions: SyncMutex::new(FxHashMap::default()),
        }
    }

    fn get_slot(&self, region_pos: RegionPos) -> Option<Arc<AsyncMutex<RegionSlot>>> {
        self.regions.lock().get(&region_pos).map(Arc::clone)
    }

    /// Locks the slot for `region_pos`, claiming it with a fresh `Unopened` slot when
    /// the region has none. A fresh slot is locked before it is published, so an
    /// `Unopened` slot in the table is always held by the task that will open it.
    ///
    /// The returned slot may be `Closed` when its generation was evicted while its
    /// lock was waited on; callers must then look the region up again.
    async fn lock_slot(&self, region_pos: RegionPos) -> RegionSlotGuard<'_> {
        loop {
            if let Some(slot_arc) = self.get_slot(region_pos) {
                let guard = Arc::clone(&slot_arc).lock_owned().await;
                return RegionSlotGuard {
                    manager: self,
                    region_pos,
                    slot_arc,
                    guard,
                };
            }
            let fresh = Arc::new(AsyncMutex::new(RegionSlot::Unopened));
            let guard = Arc::clone(&fresh).lock_owned().await;
            let mut regions = self.regions.lock();
            match regions.entry(region_pos) {
                Entry::Occupied(_) => {}
                Entry::Vacant(entry) => {
                    entry.insert(Arc::clone(&fresh));
                    return RegionSlotGuard {
                        manager: self,
                        region_pos,
                        slot_arc: fresh,
                        guard,
                    };
                }
            }
        }
    }

    /// Marks `slot` closed (dropping any open `File`) and removes it from `self.regions`
    /// if it is still the active entry for `region_pos`.
    fn close_slot(
        &self,
        region_pos: RegionPos,
        slot_arc: &Arc<AsyncMutex<RegionSlot>>,
        slot: &mut RegionSlot,
    ) {
        *slot = RegionSlot::Closed;
        let mut regions = self.regions.lock();
        if regions
            .get(&region_pos)
            .is_some_and(|existing| Arc::ptr_eq(existing, slot_arc))
        {
            regions.remove(&region_pos);
        }
    }

    /// Gets the file path for a region.
    fn region_path(&self, pos: RegionPos) -> PathBuf {
        self.base_path.join(pos.filename())
    }

    /// Opens or creates a region file, loading only the header.
    async fn open_region(&self, pos: RegionPos) -> io::Result<RegionHandle> {
        let path = self.region_path(pos);

        if !path.exists() {
            // Create new region file with empty header
            return self.create_region(pos).await;
        }

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .await?;
        match Self::read_region_file(file).await {
            Ok(handle) => Ok(handle),
            Err(RegionReadError::UnsupportedVersion(version)) => {
                let backup_path = path.with_extension(format!("srg.v{version}.bak"));
                tracing::warn!(
                    "Region file {} has version {version} (expected {FORMAT_VERSION}), backing up to {} and recreating",
                    path.display(),
                    backup_path.display()
                );
                fs::rename(&path, &backup_path).await?;
                self.create_region(pos).await
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn read_region_file(mut file: File) -> Result<RegionHandle, RegionReadError> {
        let mut header_bytes = [0u8; FILE_HEADER_SIZE];
        file.read_exact(&mut header_bytes).await?;

        if header_bytes[..4] != REGION_MAGIC {
            return Err(
                io::Error::new(io::ErrorKind::InvalidData, "Invalid region file magic").into(),
            );
        }

        let version = u16::from_le_bytes([header_bytes[4], header_bytes[5]]);
        if version != FORMAT_VERSION {
            return Err(RegionReadError::UnsupportedVersion(version));
        }

        let mut table_bytes = vec![0u8; CHUNK_TABLE_SIZE];
        file.read_exact(&mut table_bytes).await?;
        let header = RegionHeader::from_bytes(&table_bytes).map_err(|index| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("region chunk table entry {index} has an invalid status byte"),
            )
        })?;

        let file_size = file.metadata().await?.len();
        let file_sectors = u32::try_from(file_size.div_ceil(SECTOR_SIZE as u64)).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "region file exceeds sector range",
            )
        })?;
        Self::validate_region_entries(&header, file_sectors)?;

        Ok(RegionHandle {
            file,
            header,
            loaded_chunk_count: 0,
            header_dirty: false,
            file_sectors,
        })
    }

    /// Creates a new empty region file.
    async fn create_region(&self, pos: RegionPos) -> io::Result<RegionHandle> {
        fs::create_dir_all(&self.base_path).await?;

        let path = self.region_path(pos);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .await?;

        // Write header
        let mut header_bytes = [0u8; FILE_HEADER_SIZE];
        header_bytes[0..4].copy_from_slice(&REGION_MAGIC);
        header_bytes[4..6].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        file.write_all(&header_bytes).await?;

        // Write empty chunk table
        let header = RegionHeader::new();
        file.write_all(&header.to_bytes()).await?;
        file.flush().await?;

        Ok(RegionHandle {
            file,
            header,
            loaded_chunk_count: 0,
            header_dirty: false,
            file_sectors: FIRST_DATA_SECTOR,
        })
    }

    /// Writes the header to disk.
    async fn write_header(file: &mut File, header: &RegionHeader) -> io::Result<()> {
        file.seek(io::SeekFrom::Start(FILE_HEADER_SIZE as u64))
            .await?;
        file.write_all(&header.to_bytes()).await?;
        file.flush().await?;
        Ok(())
    }

    /// Validates the location table entry before reading a chunk's compressed data.
    async fn read_chunk_data(handle: &mut RegionHandle, entry: ChunkEntry) -> io::Result<Vec<u8>> {
        Self::validate_chunk_entry(entry, handle.file_sectors)?;
        let byte_offset = u64::from(entry.sector_offset) * SECTOR_SIZE as u64;
        handle.file.seek(io::SeekFrom::Start(byte_offset)).await?;

        let mut compressed = vec![0u8; entry.size_bytes as usize];
        handle.file.read_exact(&mut compressed).await?;
        Ok(compressed)
    }

    fn validate_chunk_entry(entry: ChunkEntry, file_sectors: u32) -> io::Result<()> {
        if entry.sector_offset < FIRST_DATA_SECTOR {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "chunk table entry points into the region header at sector {}",
                    entry.sector_offset
                ),
            ));
        }
        if entry.size_bytes == 0 || entry.size_bytes as usize > MAX_CHUNK_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid chunk table entry size {}", entry.size_bytes),
            ));
        }
        let Some(end_sector) = entry.sector_offset.checked_add(entry.sector_count()) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunk table entry sector range overflowed",
            ));
        };
        if end_sector > file_sectors {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "chunk table entry ends at sector {end_sector}, past region end {file_sectors}"
                ),
            ));
        }
        Ok(())
    }

    fn validate_region_entries(header: &RegionHeader, file_sectors: u32) -> io::Result<()> {
        let mut occupied = vec![false; file_sectors as usize];
        for sector in occupied.iter_mut().take(FIRST_DATA_SECTOR as usize) {
            *sector = true;
        }
        for (index, &entry) in header.entries.iter().enumerate() {
            if !entry.exists() {
                continue;
            }
            Self::validate_chunk_entry(entry, file_sectors)?;
            let start = entry.sector_offset as usize;
            let end = start + entry.sector_count() as usize;
            if occupied[start..end].iter().any(|is_occupied| *is_occupied) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("chunk table entry {index} overlaps another region allocation"),
                ));
            }
            occupied[start..end].fill(true);
        }
        Ok(())
    }

    async fn clear_corrupt_chunk_if_unchanged(
        &self,
        region_pos: RegionPos,
        index: usize,
        expected_entry: ChunkEntry,
    ) -> io::Result<bool> {
        let Some(slot_arc) = self.get_slot(region_pos) else {
            return Err(io::Error::other(
                "region was released while clearing corrupt chunk data",
            ));
        };
        let mut slot = slot_arc.lock().await;
        let RegionSlot::Open(handle) = &mut *slot else {
            return Err(io::Error::other(
                "region was released while clearing corrupt chunk data",
            ));
        };
        if handle.header.entries[index] != expected_entry {
            return Ok(false);
        }

        // Mark the header dirty before writing so a cancelled write leaves the slot
        // dirty and a later flush persists the cleared entry instead of losing it.
        let was_dirty = handle.header_dirty;
        handle.header.entries[index] = ChunkEntry::empty();
        handle.header_dirty = true;
        if let Err(error) = Self::write_header(&mut handle.file, &handle.header).await {
            handle.header.entries[index] = expected_entry;
            handle.header_dirty = was_dirty;
            return Err(error);
        }
        handle.header_dirty = false;
        Ok(true)
    }

    /// Writes chunk data to disk at the specified sector offset.
    async fn write_chunk_data(
        file: &mut File,
        sector_offset: u32,
        data: &[u8],
        file_sectors: &mut u32,
    ) -> io::Result<()> {
        let byte_offset = u64::from(sector_offset) * SECTOR_SIZE as u64;
        file.seek(io::SeekFrom::Start(byte_offset)).await?;
        file.write_all(data).await?;

        // Pad to sector boundary
        let padding_needed = (SECTOR_SIZE - (data.len() % SECTOR_SIZE)) % SECTOR_SIZE;
        if padding_needed > 0 {
            file.write_all(&vec![0u8; padding_needed]).await?;
        }

        // Update file sectors if we wrote past the end
        let sectors_used = data.len().div_ceil(SECTOR_SIZE) as u32;
        let end_sector = sector_offset + sectors_used;
        if end_sector > *file_sectors {
            *file_sectors = end_sector;
        }

        file.flush().await?;
        Ok(())
    }

    /// Saves prepared chunk data to disk after the snapshot-preparation phase has ended.
    ///
    /// # Cancellation
    ///
    /// If an unacquired, temporary open is cancelled while its header write is in
    /// flight, the clean count-0 slot may be evicted and the in-memory header update
    /// discarded, leaving the data write unreferenced. This deliberately avoids
    /// pinning a region file and descriptor for an aborted temporary open. Cancellation
    /// therefore means "not saved": the caller must retry from its prepared snapshot.
    /// Returned I/O errors follow a different path and keep the slot dirty so a later
    /// `flush_all`/`close_all` can retry the header write.
    pub async fn save_chunk_data(
        &self,
        prepared: PreparedChunkSave,
        thread_pool: &rayon::ThreadPool,
    ) -> io::Result<bool> {
        let pos = prepared.pos;
        let status = prepared.status;
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(local_x, local_z);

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
        let compressed = receiver.await.map_err(|_| {
            io::Error::other("chunk encode task ended without returning a result")
        })??;

        loop {
            let mut slot = self.lock_slot(region_pos).await;
            if slot.is_closed() {
                continue;
            }
            let we_opened_region = slot.is_unopened();
            let handle = slot.open_handle().await?;

            // Find space for the chunk
            let sectors_needed = compressed.len().div_ceil(SECTOR_SIZE) as u32;
            let old_entry = handle.header.entries[index];

            // Try to reuse existing space if it fits
            let sector_offset = if old_entry.exists() && old_entry.sector_count() >= sectors_needed
            {
                old_entry.sector_offset
            } else {
                handle
                    .header
                    .find_free_sectors(sectors_needed, handle.file_sectors)
            };

            // Write chunk data
            if let Err(error) = Self::write_chunk_data(
                &mut handle.file,
                sector_offset,
                &compressed,
                &mut handle.file_sectors,
            )
            .await
            {
                // The header entry is only updated after a successful data write, so
                // the in-memory header still matches disk here and evicting a region
                // we opened ourselves loses nothing.
                if we_opened_region && handle.loaded_chunk_count == 0 {
                    slot.close();
                }
                return Err(error);
            }

            // Update header entry
            handle.header.entries[index] =
                super::format::ChunkEntry::new(sector_offset, compressed.len() as u32, status);

            // If we opened this region and no chunks are loaded from it,
            // write the header and close it immediately
            if we_opened_region && handle.loaded_chunk_count == 0 {
                let header_result = Self::write_header(&mut handle.file, &handle.header).await;
                // Evict only when the header reached disk; on error keep the slot open
                // and dirty so a later flush_all/close_all retries the persistence.
                if header_result.is_ok() {
                    slot.close();
                } else {
                    handle.header_dirty = true;
                }
                header_result?;
            } else {
                handle.header_dirty = true;
            }

            return Ok(true);
        }
    }

    fn encode_chunk(prepared: PreparedChunkSave) -> io::Result<Vec<u8>> {
        let data = wincode::serialize(&prepared.persistent)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        let compressed = zstd::encode_all(&data[..], 3)?;

        if compressed.len() > MAX_CHUNK_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Chunk too large: {} bytes (max {})",
                    compressed.len(),
                    MAX_CHUNK_SIZE
                ),
            ));
        }

        Ok(compressed)
    }

    /// Loads a chunk from the appropriate region.
    ///
    /// Automatically opens the region if not already open. The region's reference
    /// count is incremented, so you must call `release_chunk` when done with the chunk.
    ///
    /// Returns `Ok(None)` if the chunk doesn't exist on disk.
    ///
    /// # Arguments
    /// * `pos` - The chunk position
    /// * `min_y` - The minimum Y coordinate of the world
    /// * `height` - The total height of the world
    /// * `level` - Weak reference to the world for Full chunk runtime access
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
        if height <= 0 || height % 16 != 0 || min_y % 16 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "chunk world range must be section-aligned, got min_y={min_y}, height={height}"
                ),
            ));
        }
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(local_x, local_z);

        let (compressed, entry) = {
            let Some(slot_arc) = self.get_slot(region_pos) else {
                log::warn!("load_chunk called without acquire_chunk for region {region_pos:?}");
                return Ok(None);
            };
            let mut slot = slot_arc.lock().await;
            let RegionSlot::Open(handle) = &mut *slot else {
                log::warn!("load_chunk called without acquire_chunk for region {region_pos:?}");
                return Ok(None);
            };

            // Check if chunk exists
            let entry = handle.header.entries[index];
            if !entry.exists() {
                return Ok(None);
            }

            // Invalid offsets and sizes indicate damage to the region's location
            // table, not a self-contained chunk payload. Do not discard the slot.
            let compressed = Self::read_chunk_data(handle, entry).await?;
            (compressed, entry)
        };

        // Keep CPU-heavy decoding off the async runtime. Awaiting the Rayon
        // handoff also lets the region-lock waiter woken above make progress.
        let (sender, receiver) = oneshot::channel();
        thread_pool.spawn(move || {
            let result = Self::decode_chunk(compressed, pos, entry.status, min_y, height, level);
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
                if !self
                    .clear_corrupt_chunk_if_unchanged(region_pos, index, entry)
                    .await?
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "corrupt chunk payload was superseded before it could be removed: {error}"
                        ),
                    ));
                }
                tracing::error!(
                    chunk = ?pos,
                    "Discarded corrupt chunk payload and will regenerate it: {error}",
                );
                Ok(None)
            }
        }
    }

    fn decode_chunk(
        compressed: Vec<u8>,
        pos: ChunkPos,
        status: ChunkStatus,
        min_y: i32,
        height: i32,
        level: Weak<World>,
    ) -> Result<LoadedChunk, CorruptChunkData> {
        Self::with_persistent_chunk(&compressed, |persistent| {
            ChunkStorage::try_persistent_to_chunk(persistent, pos, status, min_y, height, level)
                .map_err(CorruptChunkData::Materialization)
        })
    }

    fn with_persistent_chunk<T>(
        compressed: &[u8],
        read: impl FnOnce(&PersistentChunk<'_>) -> Result<T, CorruptChunkData>,
    ) -> Result<T, CorruptChunkData> {
        let data = zstd::decode_all(compressed).map_err(CorruptChunkData::Decompression)?;
        let persistent = wincode::deserialize(&data).map_err(CorruptChunkData::Deserialization)?;
        read(&persistent)
    }

    /// Acquires a chunk, incrementing the region's reference count.
    ///
    /// This opens or creates the region file. Call this before loading or
    /// generating a chunk, and call `release_chunk` when done with the chunk.
    ///
    /// Returns `Ok(true)` if the chunk exists on disk, `Ok(false)` if it doesn't.
    pub async fn acquire_chunk(&self, pos: ChunkPos) -> io::Result<bool> {
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(local_x, local_z);

        loop {
            let mut slot = self.lock_slot(region_pos).await;
            if slot.is_closed() {
                continue;
            }
            let handle = slot.open_handle().await?;
            let exists = handle.header.entries[index].exists();
            handle.loaded_chunk_count += 1;
            return Ok(exists);
        }
    }

    /// Releases a loaded chunk, decrementing the region's reference count.
    ///
    /// When all chunks from a region are released, the header is saved (if dirty)
    /// and the file handle is closed.
    ///
    /// This must be called for each chunk returned by `load_chunk`.
    pub async fn release_chunk(&self, pos: ChunkPos) -> io::Result<()> {
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);

        let Some(slot_arc) = self.get_slot(region_pos) else {
            return Ok(());
        };
        let mut slot = slot_arc.lock().await;
        let RegionSlot::Open(handle) = &mut *slot else {
            return Ok(());
        };

        handle.loaded_chunk_count = handle.loaded_chunk_count.saturating_sub(1);
        if handle.loaded_chunk_count == 0 {
            // Clear the dirty flag only once the header reached disk, so a cancelled
            // write leaves the slot dirty and a later flush retries the persistence.
            let header_result = if handle.header_dirty {
                let result = Self::write_header(&mut handle.file, &handle.header).await;
                if result.is_ok() {
                    handle.header_dirty = false;
                }
                result
            } else {
                Ok(())
            };
            // Evict only when the header is clean after the attempt; on error the slot
            // stays open and dirty so a later flush_all/close_all retries the write.
            if !handle.header_dirty {
                self.close_slot(region_pos, &slot_arc, &mut slot);
            }
            header_result?;
        }

        Ok(())
    }

    /// Checks if a chunk exists on disk without loading it.
    pub async fn chunk_exists(&self, pos: ChunkPos) -> io::Result<bool> {
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(local_x, local_z);

        loop {
            let mut slot = self.lock_slot(region_pos).await;
            if slot.is_closed() {
                continue;
            }
            if let Some(handle) = slot.handle_mut() {
                return Ok(handle.header.entries[index].exists());
            }

            // This check holds the region claim, so the read below is serialized
            // with opens of the same region; the guard evicts the claim on drop.
            let path = self.region_path(region_pos);
            if !path.exists() {
                return Ok(false);
            }

            let mut file = File::open(&path).await?;

            // Skip magic + version
            file.seek(io::SeekFrom::Start(FILE_HEADER_SIZE as u64))
                .await?;

            // Read just the one entry we need (8 bytes at index * 8)
            file.seek(io::SeekFrom::Current((index * 8) as i64)).await?;
            let mut entry_bytes = [0u8; 8];
            file.read_exact(&mut entry_bytes).await?;

            let Some(entry) = super::format::ChunkEntry::from_bytes(entry_bytes) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "chunk table entry has an invalid status byte",
                ));
            };
            return Ok(entry.exists());
        }
    }

    /// Flushes all dirty headers to disk.
    pub async fn flush_all(&self) -> io::Result<()> {
        let slots: Vec<Arc<AsyncMutex<RegionSlot>>> =
            self.regions.lock().values().map(Arc::clone).collect();

        // Every sibling flush runs to completion even when one fails; only then is
        // the first error reported, so one bad region cannot cancel the others.
        let results = join_all(slots.into_iter().map(|slot_arc| async move {
            let mut slot = slot_arc.lock().await;
            if let RegionSlot::Open(handle) = &mut *slot
                && handle.header_dirty
            {
                Self::write_header(&mut handle.file, &handle.header).await?;
                handle.header_dirty = false;
            }
            io::Result::Ok(())
        }))
        .await;
        results.into_iter().collect::<io::Result<Vec<_>>>()?;

        Ok(())
    }

    /// Flushes all dirty headers and closes every unreferenced region file handle.
    ///
    /// This should be called during graceful shutdown after all chunks have been saved.
    /// Regions with outstanding acquires keep their slot open so those acquires keep a
    /// stable generation; they close when their last chunk is released (or at process
    /// exit). Their dirty headers are still flushed here.
    pub async fn close_all(&self) -> io::Result<()> {
        let entries: Vec<(RegionPos, Arc<AsyncMutex<RegionSlot>>)> = self
            .regions
            .lock()
            .iter()
            .map(|(&pos, slot)| (pos, Arc::clone(slot)))
            .collect();

        // Every sibling close runs to completion even when one fails; only then is
        // the first error reported, so one bad region cannot cancel the others.
        let results = join_all(
            entries
                .into_iter()
                .map(|(region_pos, slot_arc)| async move {
                    let mut slot = slot_arc.lock().await;
                    if !matches!(&*slot, RegionSlot::Open(_)) {
                        // Closed slots are already evicted; drop stale entries anyway.
                        self.close_slot(region_pos, &slot_arc, &mut slot);
                        return io::Result::Ok(());
                    }
                    let RegionSlot::Open(handle) = &mut *slot else {
                        unreachable!("slot state checked above");
                    };
                    // Clear the dirty flag only once the header reached disk.
                    let header_result = if handle.header_dirty {
                        let result = Self::write_header(&mut handle.file, &handle.header).await;
                        if result.is_ok() {
                            handle.header_dirty = false;
                        }
                        result
                    } else {
                        Ok(())
                    };
                    // Evict only when the header is clean after the attempt; on error
                    // the slot stays open and dirty so a later flush_all/close_all
                    // retries the write instead of losing the only handle that could.
                    if handle.loaded_chunk_count == 0 && !handle.header_dirty {
                        self.close_slot(region_pos, &slot_arc, &mut slot);
                    }
                    header_result
                }),
        )
        .await;
        results.into_iter().collect::<io::Result<Vec<_>>>()?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env,
        path::Path,
        process,
        sync::{
            Weak,
            atomic::{AtomicU64, Ordering},
        },
    };

    use tokio::task::yield_now;

    use steel_registry::init_vanilla_registry;

    use super::*;
    use crate::chunk::{
        Chunk,
        section::{ChunkSection, Sections},
    };
    use crate::chunk_saver::{PersistentChunk, PersistentLightData, REGION_SIZE};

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
        let mut file_header = [0u8; FILE_HEADER_SIZE];
        file_header[0..4].copy_from_slice(&REGION_MAGIC);
        file_header[4..6].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        file.write_all(&file_header).await?;

        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(local_x, local_z);
        let mut header = RegionHeader::new();
        header.entries[index] =
            ChunkEntry::new(FIRST_DATA_SECTOR, declared_size, ChunkStatus::Empty);
        file.write_all(&header.to_bytes()).await?;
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
        let index = RegionHeader::chunk_index(local_x, local_z);
        file.seek(io::SeekFrom::Start(
            FILE_HEADER_SIZE as u64 + (index * 8) as u64,
        ))
        .await
        .expect("chunk table entry should be seekable");
        let mut bytes = [0; 8];
        file.read_exact(&mut bytes)
            .await
            .expect("chunk table entry should be readable");
        assert!(ChunkEntry::from_bytes(bytes).is_some_and(|entry| entry.exists()));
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
        let mut old_header = [0; FILE_HEADER_SIZE];
        old_header[..4].copy_from_slice(&REGION_MAGIC);
        old_header[4..6].copy_from_slice(&old_version.to_le_bytes());
        fs::write(&path, old_header).await.expect("old region file");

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
        file.seek(io::SeekFrom::Start(FILE_HEADER_SIZE as u64 + 7))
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
        file.seek(io::SeekFrom::Start(FILE_HEADER_SIZE as u64 + 7))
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

    #[tokio::test]
    async fn unrelated_region_io_proceeds_while_another_region_is_locked() {
        let directory = test_directory("per-region-concurrency");
        let manager = Arc::new(RegionManager::new(&directory));
        let first_chunk = ChunkPos::new(0, 0);
        let second_chunk = ChunkPos::new(32, 0);

        assert!(
            !manager
                .acquire_chunk(first_chunk)
                .await
                .expect("region A should open")
        );

        // Hold region A's per-region lock across an operation on region B.
        let first_slot = manager
            .get_slot(RegionPos::from_chunk(0, 0))
            .expect("region A should have a slot");
        let first_guard = first_slot.lock().await;

        assert!(
            !manager
                .acquire_chunk(second_chunk)
                .await
                .expect("region B should open while region A is locked")
        );
        assert!(
            !manager
                .chunk_exists(second_chunk)
                .await
                .expect("region B should answer chunk_exists while region A is locked")
        );
        manager
            .release_chunk(second_chunk)
            .await
            .expect("region B should release while region A is locked");

        drop(first_guard);
        manager
            .release_chunk(first_chunk)
            .await
            .expect("region A should release");
        assert!(manager.regions.lock().is_empty());

        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn concurrent_same_region_acquire_and_release_preserves_slot_lifecycle() {
        let directory = test_directory("same-region-race");
        let manager = Arc::new(RegionManager::new(&directory));

        let mut tasks = Vec::new();
        for task_index in 0..8 {
            let manager = Arc::clone(&manager);
            tasks.push(tokio::spawn(async move {
                let pos = ChunkPos::new(task_index, 0);
                for _ in 0..16 {
                    let _ = manager.acquire_chunk(pos).await.expect("acquire");
                    yield_now().await;
                    manager.release_chunk(pos).await.expect("release");
                }
            }));
        }

        for task in tasks {
            task.await.expect("worker task should not panic");
        }

        assert!(manager.regions.lock().is_empty());
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    /// Builds a forced save of a one-section proto chunk at `pos`.
    fn prepared_test_save(pos: ChunkPos) -> PreparedChunkSave {
        let chunk = Chunk::new(
            Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice()),
            pos,
            0,
            16,
            Weak::new(),
        );
        ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::StructureStarts, &[], true)
            .expect("forced test save should prepare")
    }

    #[tokio::test]
    async fn concurrent_same_region_saves_keep_the_region_coherent() {
        init_vanilla_registry();
        let directory = test_directory("same-region-saves");
        let manager = Arc::new(RegionManager::new(&directory));
        let pool = Arc::new(test_thread_pool());

        // Distinct chunks of one region, saved concurrently without a prior acquire:
        // every save claims the region, so the per-region lock must serialize them.
        let mut tasks = Vec::new();
        for task_index in 0..8 {
            let manager = Arc::clone(&manager);
            let pool = Arc::clone(&pool);
            tasks.push(tokio::spawn(async move {
                let pos = ChunkPos::new(task_index, 0);
                for _ in 0..4 {
                    manager
                        .save_chunk_data(prepared_test_save(pos), &pool)
                        .await
                        .expect("save");
                }
            }));
        }
        for task in tasks {
            task.await.expect("worker task should not panic");
        }
        assert!(
            manager.regions.lock().is_empty(),
            "unacquired saves should evict the region after each write"
        );

        // A fresh manager re-opens the region: the header must validate (no overlapping
        // sector allocations) and every saved chunk must be present and load back.
        let reopened = RegionManager::new(&directory);
        for task_index in 0..8 {
            let pos = ChunkPos::new(task_index, 0);
            assert!(
                reopened.chunk_exists(pos).await.expect("chunk exists"),
                "chunk {pos:?} should exist after concurrent saves"
            );
        }
        let pos = ChunkPos::new(0, 0);
        assert!(reopened.acquire_chunk(pos).await.expect("region opens"));
        let loaded = reopened
            .load_chunk(pos, 0, 16, Weak::new(), &pool)
            .await
            .expect("saved chunk should load")
            .expect("saved chunk should be present");
        assert_eq!(loaded.status, ChunkStatus::StructureStarts);
        reopened.release_chunk(pos).await.expect("release");
        assert!(reopened.regions.lock().is_empty());
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn save_without_acquire_persists_the_header_and_evicts_the_region() {
        init_vanilla_registry();
        let directory = test_directory("unacquired-save");
        let manager = RegionManager::new(&directory);
        let pos = ChunkPos::new(0, 0);

        manager
            .save_chunk_data(prepared_test_save(pos), &test_thread_pool())
            .await
            .expect("save");
        assert!(
            manager.regions.lock().is_empty(),
            "a save that opened the region should close it again"
        );

        // The header was written before the eviction, so a fresh manager sees the chunk,
        // and the uncached existence checks leave no region claimed.
        let reopened = RegionManager::new(&directory);
        assert!(reopened.chunk_exists(pos).await.expect("chunk exists"));
        assert!(
            !reopened
                .chunk_exists(ChunkPos::new(64, 0))
                .await
                .expect("missing chunk")
        );
        assert!(reopened.regions.lock().is_empty());
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn dropped_guard_evicts_abandoned_claim_and_temporary_open() {
        let directory = test_directory("guard-drop-evict");
        let manager = RegionManager::new(&directory);
        let region_pos = RegionPos::from_chunk(0, 0);

        // An abandoned claim is evicted on drop.
        {
            let slot = manager.lock_slot(region_pos).await;
            assert!(slot.is_unopened());
        }
        assert!(manager.regions.lock().is_empty());

        // A temporary open with no referencing chunks and a clean header is evicted on
        // drop, so a cancelled operation cannot pin the slot open.
        {
            let mut slot = manager.lock_slot(region_pos).await;
            slot.open_handle().await.expect("region opens");
        }
        assert!(
            manager.regions.lock().is_empty(),
            "a dropped temporary open must not pin the slot"
        );
        assert!(manager.region_path(region_pos).exists());

        // The evicted region reopens cleanly on the next claim.
        assert!(
            !manager
                .chunk_exists(ChunkPos::new(0, 0))
                .await
                .expect("exists check")
        );
        assert!(manager.regions.lock().is_empty());
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn dropped_guard_keeps_referenced_or_dirty_slots() {
        let directory = test_directory("guard-drop-keep");
        let manager = RegionManager::new(&directory);
        let region_pos = RegionPos::from_chunk(0, 0);

        // A slot referenced by an acquire survives the guard drop.
        {
            let mut slot = manager.lock_slot(region_pos).await;
            let handle = slot.open_handle().await.expect("region opens");
            handle.loaded_chunk_count += 1;
        }
        assert_eq!(manager.regions.lock().len(), 1);

        // A dirty header survives too, so a later flush still persists it.
        {
            let mut slot = manager.lock_slot(region_pos).await;
            let handle = slot.handle_mut().expect("region open");
            handle.loaded_chunk_count = 0;
            handle.header_dirty = true;
        }
        assert_eq!(
            manager.regions.lock().len(),
            1,
            "a dirty slot must stay for a later flush"
        );

        // close_all flushes the dirty header and evicts the unreferenced region.
        manager.close_all().await.expect("close_all");
        assert!(manager.regions.lock().is_empty());
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn aborted_unacquired_save_leaves_no_pinned_slot() {
        init_vanilla_registry();
        let directory = test_directory("aborted-save");
        let manager = Arc::new(RegionManager::new(&directory));
        let pool = Arc::new(test_thread_pool());

        // Cancel saves at arbitrary await points; whatever the cancellation point, no
        // slot may remain pinned in the table afterwards.
        for round in 0..16 {
            let task_manager = Arc::clone(&manager);
            let task_pool = Arc::clone(&pool);
            let task = tokio::spawn(async move {
                // A fresh region per round so a torn header from a cancelled write
                // cannot affect the next round.
                let pos = ChunkPos::new(round * REGION_SIZE as i32, 0);
                task_manager
                    .save_chunk_data(prepared_test_save(pos), &task_pool)
                    .await
                    .expect("save");
            });
            yield_now().await;
            task.abort();
            let _ = task.await;
            assert!(
                manager.regions.lock().is_empty(),
                "an aborted save must not pin a region slot (round {round})"
            );
        }

        // The manager still works normally afterwards, on a region no round touched.
        let pos = ChunkPos::new(16 * REGION_SIZE as i32, 0);
        manager
            .save_chunk_data(prepared_test_save(pos), &pool)
            .await
            .expect("save after aborts");
        assert!(manager.chunk_exists(pos).await.expect("chunk exists"));
        assert!(manager.regions.lock().is_empty());
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn close_all_flushes_and_keeps_outstanding_acquires_on_a_stable_generation() {
        init_vanilla_registry();
        let directory = test_directory("close-all-generation");
        let manager = RegionManager::new(&directory);
        let pool = test_thread_pool();
        let pos_a = ChunkPos::new(0, 0);
        let pos_b = ChunkPos::new(1, 0);

        assert!(!manager.acquire_chunk(pos_a).await.expect("acquire A"));
        manager
            .save_chunk_data(prepared_test_save(pos_a), &pool)
            .await
            .expect("save A");

        // close_all flushes the dirty header but must not evict a region with
        // outstanding acquires, so those acquires keep a stable generation.
        manager.close_all().await.expect("close_all");
        assert_eq!(manager.regions.lock().len(), 1);
        {
            let slot_arc = manager
                .get_slot(RegionPos::from_chunk(0, 0))
                .expect("cached region");
            let slot = slot_arc.lock().await;
            let RegionSlot::Open(handle) = &*slot else {
                panic!("referenced region should stay open");
            };
            assert!(!handle.header_dirty, "close_all must flush dirty headers");
        }

        // Releases after close_all decrement the same generation they acquired.
        assert!(!manager.acquire_chunk(pos_b).await.expect("acquire B"));
        manager.release_chunk(pos_a).await.expect("release A");
        assert_eq!(
            manager.regions.lock().len(),
            1,
            "B still references the region"
        );
        manager.release_chunk(pos_b).await.expect("release B");
        assert!(manager.regions.lock().is_empty());

        // The flushed header reached disk: a fresh manager sees the saved chunk.
        let reopened = RegionManager::new(&directory);
        assert!(reopened.chunk_exists(pos_a).await.expect("chunk exists"));
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }

    #[tokio::test]
    async fn failed_header_write_keeps_the_dirty_slot_for_a_later_retry() {
        init_vanilla_registry();
        let directory = test_directory("header-write-failure");
        let manager = RegionManager::new(&directory);
        let pool = test_thread_pool();
        let pos = ChunkPos::new(0, 0);
        let region_pos = RegionPos::from_chunk(0, 0);
        let path = manager.region_path(region_pos);

        assert!(!manager.acquire_chunk(pos).await.expect("acquire"));
        manager
            .save_chunk_data(prepared_test_save(pos), &pool)
            .await
            .expect("save");

        // Inject a failure without any production hook: swap the region file for a
        // read-only handle so the next header write fails.
        {
            let slot_arc = manager.get_slot(region_pos).expect("cached region");
            let mut slot = slot_arc.lock().await;
            let RegionSlot::Open(handle) = &mut *slot else {
                panic!("cached region should be open");
            };
            handle.file = File::open(&path).await.expect("read-only handle");
        }

        // The release decrements to zero and its header write fails: the error is
        // reported and the slot stays open and dirty for a later retry.
        assert!(manager.release_chunk(pos).await.is_err());
        assert_eq!(
            manager.regions.lock().len(),
            1,
            "a failed header write must not evict the slot"
        );
        {
            let slot_arc = manager.get_slot(region_pos).expect("cached region");
            let slot = slot_arc.lock().await;
            let RegionSlot::Open(handle) = &*slot else {
                panic!("slot should stay open after a failed write");
            };
            assert!(
                handle.header_dirty,
                "failed write must leave the slot dirty"
            );
            assert_eq!(handle.loaded_chunk_count, 0);
        }

        // close_all hits the same failure, reports it, and still keeps the slot.
        assert!(manager.close_all().await.is_err());
        assert_eq!(manager.regions.lock().len(), 1);

        // Restore a writable handle: the retried write persists the header and the
        // unreferenced region is evicted.
        {
            let slot_arc = manager.get_slot(region_pos).expect("cached region");
            let mut slot = slot_arc.lock().await;
            let RegionSlot::Open(handle) = &mut *slot else {
                panic!("slot should stay open after a failed write");
            };
            handle.file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .await
                .expect("writable handle");
        }
        manager.close_all().await.expect("retried close_all");
        assert!(manager.regions.lock().is_empty());

        // The retried write reached disk: a fresh manager sees the saved chunk.
        let reopened = RegionManager::new(&directory);
        assert!(reopened.chunk_exists(pos).await.expect("chunk exists"));
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }
}
