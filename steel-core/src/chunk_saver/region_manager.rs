//! Region file manager with seek-based chunk access.
//!
//! Uses a sector-based format where only the header (8KB) is kept in memory.
//! Chunk data is read on-demand from disk and converted directly to runtime
//! format, avoiding memory duplication.

use std::{
    cell::RefCell,
    fs::{self as std_fs, File as StdFile, OpenOptions as StdOpenOptions},
    io::{self, Read, Seek, Write},
    path::PathBuf,
    sync::{Arc, Weak},
};

use rustc_hash::FxBuildHasher;
use tokio::{sync::oneshot, task::spawn_blocking};
use zstd::bulk::Compressor;

use steel_utils::{ChunkPos, locks::SyncMutex};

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

const ZSTD_COMPRESSION_LEVEL: i32 = 3;
static ZERO_SECTOR: [u8; SECTOR_SIZE] = [0u8; SECTOR_SIZE];

thread_local! {
    static ZSTD_COMPRESSOR: RefCell<Option<Compressor<'static>>> = const { RefCell::new(None) };
}

fn compress_chunk_payload(data: &[u8]) -> io::Result<Vec<u8>> {
    ZSTD_COMPRESSOR.with(|cell| {
        let mut compressor = cell.borrow_mut();
        let compressor = match compressor.as_mut() {
            Some(existing) => existing,
            None => compressor.insert(Compressor::new(ZSTD_COMPRESSION_LEVEL)?),
        };
        compressor.compress(data)
    })
}

async fn run_blocking_io<T, F>(f: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> io::Result<T> + Send + 'static,
{
    spawn_blocking(f)
        .await
        .map_err(|error| io::Error::other(format!("region I/O task failed: {error}")))?
}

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

type RegionSlot = Arc<SyncMutex<Option<RegionHandle>>>;

struct RegionManagerInner {
    /// Base directory for region files (e.g., "world/region").
    base_path: PathBuf,
    /// Open region file handles with per-region locks.
    regions: scc::HashMap<RegionPos, RegionSlot, FxBuildHasher>,
}

/// Manages region files with seek-based chunk access.
///
/// Only keeps region headers (8KB each) in memory, not chunk data.
/// Chunks are loaded on-demand and converted directly to runtime format.
pub struct RegionManager {
    inner: Arc<RegionManagerInner>,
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
    file: StdFile,
    /// Chunk location header (8KB).
    header: RegionHeader,
    /// Number of chunks currently loaded from this region.
    loaded_chunk_count: usize,
    /// Whether the header has been modified since last save.
    header_dirty: bool,
    /// Current file size in sectors.
    file_sectors: u32,
    /// Whether any freed sector gap may exist before `file_sectors`.
    has_free_gaps: bool,
}

impl RegionManagerInner {
    fn region_path(&self, pos: RegionPos) -> PathBuf {
        self.base_path.join(pos.filename())
    }

    fn get_or_insert_region_slot(&self, region_pos: RegionPos) -> RegionSlot {
        if let Some(slot) = self
            .regions
            .read_sync(&region_pos, |_, slot| Arc::clone(slot))
        {
            return slot;
        }
        Arc::clone(
            self.regions
                .entry_sync(region_pos)
                .or_insert_with(|| Arc::new(SyncMutex::new(None)))
                .get(),
        )
    }

    fn try_prune_empty_slot(&self, region_pos: RegionPos, slot: &RegionSlot) {
        // Removing only when strong_count == 2 (map + caller) guarantees no other thread
        // holds a clone of this slot that could reopen the file outside the map.
        let _ = self.regions.remove_if_sync(&region_pos, |existing| {
            Arc::ptr_eq(existing, slot)
                && Arc::strong_count(existing) == 2
                && existing.try_lock().is_some_and(|guard| guard.is_none())
        });
    }

    fn open_region_sync(&self, pos: RegionPos) -> io::Result<RegionHandle> {
        let path = self.region_path(pos);

        let file = match StdOpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return self.create_region_sync(pos);
            }
            Err(error) => return Err(error),
        };

        match Self::read_region_file_sync(file) {
            Ok(handle) => Ok(handle),
            Err(RegionReadError::UnsupportedVersion(version)) => {
                let backup_path = path.with_extension(format!("srg.v{version}.bak"));
                tracing::warn!(
                    "Region file {} has version {version} (expected {FORMAT_VERSION}), backing up to {} and recreating",
                    path.display(),
                    backup_path.display()
                );
                std_fs::rename(&path, &backup_path)?;
                self.create_region_sync(pos)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn read_region_file_sync(mut file: StdFile) -> Result<RegionHandle, RegionReadError> {
        let mut header_bytes = [0u8; FILE_HEADER_SIZE];
        file.read_exact(&mut header_bytes)?;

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
        file.read_exact(&mut table_bytes)?;
        let header = RegionHeader::from_bytes(&table_bytes).map_err(|index| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("region chunk table entry {index} has an invalid status byte"),
            )
        })?;

        let file_size = file.metadata()?.len();
        let file_sectors = u32::try_from(file_size.div_ceil(SECTOR_SIZE as u64)).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "region file exceeds sector range",
            )
        })?;
        let has_free_gaps = Self::validate_region_entries(&header, file_sectors)?;

        Ok(RegionHandle {
            file,
            header,
            loaded_chunk_count: 0,
            header_dirty: false,
            file_sectors,
            has_free_gaps,
        })
    }

    fn create_region_sync(&self, pos: RegionPos) -> io::Result<RegionHandle> {
        std_fs::create_dir_all(&self.base_path)?;

        let path = self.region_path(pos);
        let mut file = StdOpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;

        let mut header_bytes = [0u8; FILE_HEADER_SIZE];
        header_bytes[0..4].copy_from_slice(&REGION_MAGIC);
        header_bytes[4..6].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        file.write_all(&header_bytes)?;

        let header = RegionHeader::new();
        file.write_all(&header.to_bytes())?;

        Ok(RegionHandle {
            file,
            header,
            loaded_chunk_count: 0,
            header_dirty: false,
            file_sectors: FIRST_DATA_SECTOR,
            has_free_gaps: false,
        })
    }

    fn write_header_sync(file: &mut StdFile, header: &RegionHeader) -> io::Result<()> {
        file.seek(io::SeekFrom::Start(FILE_HEADER_SIZE as u64))?;
        file.write_all(&header.to_bytes())?;
        Ok(())
    }

    fn read_chunk_data_sync(handle: &mut RegionHandle, entry: ChunkEntry) -> io::Result<Vec<u8>> {
        Self::validate_chunk_entry(entry, handle.file_sectors)?;
        let byte_offset = u64::from(entry.sector_offset) * SECTOR_SIZE as u64;
        handle.file.seek(io::SeekFrom::Start(byte_offset))?;

        let mut compressed = vec![0u8; entry.size_bytes as usize];
        handle.file.read_exact(&mut compressed)?;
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

    fn validate_region_entries(header: &RegionHeader, file_sectors: u32) -> io::Result<bool> {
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
        Ok(occupied.iter().any(|is_occupied| !*is_occupied))
    }

    fn clear_corrupt_chunk_if_unchanged_sync(
        &self,
        region_pos: RegionPos,
        index: usize,
        expected_entry: ChunkEntry,
    ) -> io::Result<bool> {
        let Some(slot) = self
            .regions
            .read_sync(&region_pos, |_, slot| Arc::clone(slot))
        else {
            return Err(io::Error::other(
                "region was released while clearing corrupt chunk data",
            ));
        };
        let mut guard = slot.lock();
        let Some(handle) = guard.as_mut() else {
            return Err(io::Error::other(
                "region was released while clearing corrupt chunk data",
            ));
        };
        if handle.header.entries[index] != expected_entry {
            return Ok(false);
        }

        handle.header.entries[index] = ChunkEntry::empty();
        if let Err(error) = Self::write_header_sync(&mut handle.file, &handle.header) {
            handle.header.entries[index] = expected_entry;
            return Err(error);
        }
        handle.header_dirty = false;
        handle.has_free_gaps = true;
        Ok(true)
    }

    fn write_chunk_data_sync(
        file: &mut StdFile,
        sector_offset: u32,
        data: &[u8],
        file_sectors: &mut u32,
    ) -> io::Result<()> {
        let byte_offset = u64::from(sector_offset) * SECTOR_SIZE as u64;
        file.seek(io::SeekFrom::Start(byte_offset))?;
        file.write_all(data)?;

        let padding_needed = (SECTOR_SIZE - (data.len() % SECTOR_SIZE)) % SECTOR_SIZE;
        if padding_needed > 0 {
            file.write_all(&ZERO_SECTOR[..padding_needed])?;
        }

        let sectors_used = data.len().div_ceil(SECTOR_SIZE) as u32;
        let end_sector = sector_offset + sectors_used;
        if end_sector > *file_sectors {
            *file_sectors = end_sector;
        }

        Ok(())
    }

    fn write_encoded_chunk_sync(
        &self,
        pos: ChunkPos,
        status: ChunkStatus,
        compressed: &[u8],
    ) -> io::Result<bool> {
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(local_x, local_z);
        let slot = self.get_or_insert_region_slot(region_pos);

        let should_prune = {
            let mut guard = slot.lock();
            let we_opened_region = guard.is_none();
            let handle = match guard.as_mut() {
                Some(handle) => handle,
                None => match self.open_region_sync(region_pos) {
                    Ok(handle) => guard.insert(handle),
                    Err(error) => {
                        drop(guard);
                        self.try_prune_empty_slot(region_pos, &slot);
                        return Err(error);
                    }
                },
            };

            let sectors_needed = compressed.len().div_ceil(SECTOR_SIZE) as u32;
            let old_entry = handle.header.entries[index];
            let sector_offset = if old_entry.exists() {
                let old_sectors = old_entry.sector_count();
                if old_sectors >= sectors_needed {
                    if old_sectors > sectors_needed {
                        handle.has_free_gaps = true;
                    }
                    old_entry.sector_offset
                } else {
                    handle.has_free_gaps = true;
                    handle
                        .header
                        .find_free_sectors(sectors_needed, handle.file_sectors)
                }
            } else if !handle.has_free_gaps {
                handle.file_sectors.max(FIRST_DATA_SECTOR)
            } else {
                handle
                    .header
                    .find_free_sectors(sectors_needed, handle.file_sectors)
            };

            Self::write_chunk_data_sync(
                &mut handle.file,
                sector_offset,
                compressed,
                &mut handle.file_sectors,
            )?;

            handle.header.entries[index] =
                ChunkEntry::new(sector_offset, compressed.len() as u32, status);

            if we_opened_region && handle.loaded_chunk_count == 0 {
                Self::write_header_sync(&mut handle.file, &handle.header)?;
                *guard = None;
                true
            } else {
                handle.header_dirty = true;
                false
            }
        };

        if should_prune {
            self.try_prune_empty_slot(region_pos, &slot);
        }

        Ok(true)
    }

    fn read_chunk_payload_sync(&self, pos: ChunkPos) -> io::Result<Option<(Vec<u8>, ChunkEntry)>> {
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(local_x, local_z);

        let Some(slot) = self
            .regions
            .read_sync(&region_pos, |_, slot| Arc::clone(slot))
        else {
            log::warn!("load_chunk called without acquire_chunk for region {region_pos:?}");
            return Ok(None);
        };
        let mut guard = slot.lock();
        let Some(handle) = guard.as_mut() else {
            log::warn!("load_chunk called without acquire_chunk for region {region_pos:?}");
            return Ok(None);
        };

        let entry = handle.header.entries[index];
        if !entry.exists() {
            return Ok(None);
        }

        let compressed = Self::read_chunk_data_sync(handle, entry)?;
        Ok(Some((compressed, entry)))
    }

    fn acquire_chunk_sync(&self, pos: ChunkPos) -> io::Result<bool> {
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(local_x, local_z);
        let slot = self.get_or_insert_region_slot(region_pos);

        let mut guard = slot.lock();
        let handle = match guard.as_mut() {
            Some(handle) => handle,
            None => match self.open_region_sync(region_pos) {
                Ok(handle) => guard.insert(handle),
                Err(error) => {
                    drop(guard);
                    self.try_prune_empty_slot(region_pos, &slot);
                    return Err(error);
                }
            },
        };

        let exists = handle.header.entries[index].exists();
        handle.loaded_chunk_count += 1;
        Ok(exists)
    }

    fn release_chunk_sync(&self, pos: ChunkPos) -> io::Result<()> {
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let Some(slot) = self
            .regions
            .read_sync(&region_pos, |_, slot| Arc::clone(slot))
        else {
            return Ok(());
        };

        let mut closed = false;
        let mut write_result = Ok(());
        {
            let mut guard = slot.lock();
            if let Some(handle) = guard.as_mut() {
                handle.loaded_chunk_count = handle.loaded_chunk_count.saturating_sub(1);
                if handle.loaded_chunk_count == 0 {
                    if handle.header_dirty {
                        write_result = Self::write_header_sync(&mut handle.file, &handle.header);
                    }
                    *guard = None;
                    closed = true;
                }
            }
        }

        if closed {
            self.try_prune_empty_slot(region_pos, &slot);
        }
        write_result
    }

    fn chunk_exists_sync(&self, pos: ChunkPos) -> io::Result<bool> {
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(local_x, local_z);

        if let Some(slot) = self
            .regions
            .read_sync(&region_pos, |_, slot| Arc::clone(slot))
        {
            let guard = slot.lock();
            if let Some(handle) = guard.as_ref() {
                return Ok(handle.header.entries[index].exists());
            }
        }

        let path = self.region_path(region_pos);
        let mut file = match StdFile::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };

        file.seek(io::SeekFrom::Start(
            FILE_HEADER_SIZE as u64 + (index * 8) as u64,
        ))?;
        let mut entry_bytes = [0u8; 8];
        file.read_exact(&mut entry_bytes)?;

        let Some(entry) = ChunkEntry::from_bytes(entry_bytes) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunk table entry has an invalid status byte",
            ));
        };
        Ok(entry.exists())
    }

    fn flush_all_sync(&self) -> io::Result<()> {
        let mut slots = Vec::new();
        self.regions.iter_sync(|_, slot| {
            slots.push(Arc::clone(slot));
            true
        });

        for slot in slots {
            let mut guard = slot.lock();
            if let Some(handle) = guard.as_mut()
                && handle.header_dirty
            {
                Self::write_header_sync(&mut handle.file, &handle.header)?;
                handle.header_dirty = false;
            }
        }

        Ok(())
    }

    fn close_all_sync(&self) -> io::Result<()> {
        let mut entries = Vec::new();
        self.regions.iter_sync(|&pos, slot| {
            entries.push((pos, Arc::clone(slot)));
            true
        });

        let mut first_error = None;
        for (region_pos, slot) in entries {
            {
                let mut guard = slot.lock();
                if let Some(mut handle) = guard.take()
                    && handle.header_dirty
                    && let Err(error) = Self::write_header_sync(&mut handle.file, &handle.header)
                    && first_error.is_none()
                {
                    first_error = Some(error);
                }
            }
            self.try_prune_empty_slot(region_pos, &slot);
        }

        first_error.map_or(Ok(()), Err)
    }
}

impl RegionManager {
    /// Creates a new region manager.
    pub fn new(base_path: impl Into<PathBuf>) -> Self {
        Self {
            inner: Arc::new(RegionManagerInner {
                base_path: base_path.into(),
                regions: scc::HashMap::default(),
            }),
        }
    }

    #[cfg(test)]
    fn region_path(&self, pos: RegionPos) -> PathBuf {
        self.inner.region_path(pos)
    }

    /// Saves prepared chunk data synchronously on the caller's thread.
    pub fn save_chunk_data_sync(&self, prepared: PreparedChunkSave) -> io::Result<bool> {
        let pos = prepared.pos;
        let status = prepared.status;
        let compressed = Self::encode_chunk(prepared)?;
        self.inner
            .write_encoded_chunk_sync(pos, status, &compressed)
    }

    /// Saves prepared chunk data to disk after the snapshot-preparation phase has ended.
    pub async fn save_chunk_data(
        &self,
        prepared: PreparedChunkSave,
        thread_pool: &rayon::ThreadPool,
    ) -> io::Result<bool> {
        let pos = prepared.pos;
        let status = prepared.status;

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

        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.write_encoded_chunk_sync(pos, status, &compressed)).await
    }

    fn encode_chunk(prepared: PreparedChunkSave) -> io::Result<Vec<u8>> {
        let data = wincode::serialize(&prepared.persistent)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        let compressed = compress_chunk_payload(&data)?;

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
        let Some((compressed, entry)) = self.inner.read_chunk_payload_sync(pos)? else {
            return Ok(None);
        };

        match Self::decode_chunk(compressed, pos, entry.status, min_y, height, level) {
            Ok(loaded) => Ok(Some(loaded)),
            Err(error) => {
                let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
                let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
                let index = RegionHeader::chunk_index(local_x, local_z);
                if !self
                    .inner
                    .clear_corrupt_chunk_if_unchanged_sync(region_pos, index, entry)?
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
        let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(local_x, local_z);

        let inner = Arc::clone(&self.inner);
        let Some((compressed, entry)) =
            run_blocking_io(move || inner.read_chunk_payload_sync(pos)).await?
        else {
            return Ok(None);
        };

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
                let inner = Arc::clone(&self.inner);
                let cleared = run_blocking_io(move || {
                    inner.clear_corrupt_chunk_if_unchanged_sync(region_pos, index, entry)
                })
                .await?;
                if !cleared {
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

    /// Acquires a chunk synchronously, incrementing the region's reference count.
    pub fn acquire_chunk_sync(&self, pos: ChunkPos) -> io::Result<bool> {
        self.inner.acquire_chunk_sync(pos)
    }

    /// Acquires a chunk, incrementing the region's reference count.
    pub async fn acquire_chunk(&self, pos: ChunkPos) -> io::Result<bool> {
        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.acquire_chunk_sync(pos)).await
    }

    /// Releases a loaded chunk synchronously, closing the region handle if refcount hits 0.
    pub fn release_chunk_sync(&self, pos: ChunkPos) -> io::Result<()> {
        self.inner.release_chunk_sync(pos)
    }

    /// Releases a loaded chunk, decrementing the region's reference count.
    pub async fn release_chunk(&self, pos: ChunkPos) -> io::Result<()> {
        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.release_chunk_sync(pos)).await
    }

    /// Checks synchronously if a chunk exists on disk without loading it.
    pub fn chunk_exists_sync(&self, pos: ChunkPos) -> io::Result<bool> {
        self.inner.chunk_exists_sync(pos)
    }

    /// Checks if a chunk exists on disk without loading it.
    pub async fn chunk_exists(&self, pos: ChunkPos) -> io::Result<bool> {
        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.chunk_exists_sync(pos)).await
    }

    /// Flushes all dirty headers synchronously.
    pub fn flush_all_sync(&self) -> io::Result<()> {
        self.inner.flush_all_sync()
    }

    /// Flushes all dirty headers to disk.
    pub async fn flush_all(&self) -> io::Result<()> {
        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.flush_all_sync()).await
    }

    /// Flushes all dirty headers and closes all region file handles synchronously.
    pub fn close_all_sync(&self) -> io::Result<()> {
        self.inner.close_all_sync()
    }

    /// Flushes all dirty headers and closes all region file handles.
    pub async fn close_all(&self) -> io::Result<()> {
        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.close_all_sync()).await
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

    use tokio::{
        fs::{self, File, OpenOptions},
        io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    };

    use super::*;
    use crate::chunk_saver::{PersistentChunk, PersistentLightData};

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
            pois: Vec::new(),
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
            manager.inner.regions.is_empty(),
            "all empty region slots should be pruned after balanced releases"
        );
        std_fs::remove_dir_all(directory).expect("test directory should be removable");
    }
}
