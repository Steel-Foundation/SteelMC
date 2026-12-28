//! Shared sector-indexed region file engine used by terrain (`region/`),
//! POI (`poi/`), and entity (`entities/`) stores.

use std::{
    cell::RefCell,
    fs::{self as std_fs, File as StdFile, OpenOptions as StdOpenOptions},
    io::{self, Read, Seek, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

use rustc_hash::{FxBuildHasher, FxHashSet};
use tokio::task::spawn_blocking;
use zstd::bulk::Compressor;

use steel_utils::{ChunkPos, locks::SyncMutex};

use super::format::{
    CHUNKS_PER_REGION, FIRST_DATA_SECTOR, MAX_CHUNK_SIZE, REGION_ENTRY_SIZE,
    REGION_FILE_HEADER_SIZE, REGION_HEADER_END, REGION_TABLE_OFFSET, REGION_TABLE_SIZE,
    RegionEntry, RegionPos, RegionTable, SECTOR_SIZE,
};
use crate::save::SaveDurability;

const ZSTD_COMPRESSION_LEVEL: i32 = 3;
const TARGETED_HEADER_WRITE_THRESHOLD: u32 = 8;
const MAX_MISSING_REGION_CACHE: usize = 65_536;
const DIRTY_BITMAP_WORDS: usize = CHUNKS_PER_REGION / 64;
static ZERO_SECTOR: [u8; SECTOR_SIZE] = [0u8; SECTOR_SIZE];

thread_local! {
    static ZSTD_COMPRESSOR: RefCell<Option<Compressor<'static>>> = const { RefCell::new(None) };
}

/// Compresses a region payload using a thread-local zstd compressor with frame checksums
/// enabled, enforcing [`MAX_CHUNK_SIZE`].
pub(crate) fn compress_payload(data: &[u8]) -> io::Result<Vec<u8>> {
    let compressed = ZSTD_COMPRESSOR.with(|cell| {
        let mut compressor = cell.borrow_mut();
        let compressor = if let Some(existing) = compressor.as_mut() {
            existing
        } else {
            let mut created = Compressor::new(ZSTD_COMPRESSION_LEVEL)?;
            created.include_checksum(true)?;
            compressor.insert(created)
        };
        compressor.compress(data)
    })?;

    if compressed.len() > MAX_CHUNK_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "region payload too large: {} bytes (max {MAX_CHUNK_SIZE})",
                compressed.len()
            ),
        ));
    }

    Ok(compressed)
}

/// Decompresses a zstd-compressed region payload, validating its frame checksum if present.
pub(crate) fn decompress_payload(compressed: &[u8]) -> io::Result<Vec<u8>> {
    zstd::decode_all(compressed)
}

/// Executes blocking region I/O on Tokio's blocking thread pool.
pub(crate) async fn run_blocking_io<T, F>(f: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> io::Result<T> + Send + 'static,
{
    spawn_blocking(f)
        .await
        .map_err(|error| io::Error::other(format!("region I/O task failed: {error}")))?
}

/// Maps a chunk coordinate to its region coordinate and 0..1024 table index.
#[inline]
#[must_use]
pub(crate) const fn region_location(pos: ChunkPos) -> (RegionPos, usize) {
    let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
    let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
    (region_pos, RegionTable::chunk_index(local_x, local_z))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RegionReadError {
    #[error("unsupported region file version {found} (expected {expected})")]
    UnsupportedVersion { found: u16, expected: u16 },
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<RegionReadError> for io::Error {
    fn from(error: RegionReadError) -> Self {
        match error {
            RegionReadError::Io(error) => error,
            error @ RegionReadError::UnsupportedVersion { .. } => {
                Self::new(io::ErrorKind::InvalidData, error)
            }
        }
    }
}

/// Configuration for one region-file directory (`region/`, `poi/`, `entities/`).
#[derive(Clone, Copy)]
pub(crate) struct RegionStoreConfig {
    pub(crate) magic: [u8; 4],
    pub(crate) format_version: u16,
    pub(crate) max_open_handles: Option<usize>,
    pub(crate) validate_flags: fn(usize, RegionEntry) -> io::Result<()>,
}

/// Open handle to one `.srg` region file with strict copy-on-write header tracking.
///
/// `committed_table` tracks the last durably synced table so sectors referenced by durable
/// on-disk entries are never overwritten in place before the replacement table is fsynced.
/// `written_table` tracks the table last handed to the OS, which is what a server crash leaves
/// behind, so its sectors are not reused while newer entries exist only in `table`.
pub(crate) struct RegionFileHandle {
    pub(crate) file: StdFile,
    pub(crate) table: RegionTable,
    committed_table: RegionTable,
    written_table: RegionTable,
    dirty_bitmap: [u64; DIRTY_BITMAP_WORDS],
    pub(crate) loaded_chunk_count: usize,
    file_sectors: u32,
    has_free_gaps: bool,
    needs_sync: bool,
    last_used: u64,
}

impl RegionFileHandle {
    #[inline]
    fn dirty_count(&self) -> u32 {
        self.dirty_bitmap.iter().map(|word| word.count_ones()).sum()
    }

    #[inline]
    const fn is_entry_dirty(&self, index: usize) -> bool {
        (self.dirty_bitmap[index / 64] & (1u64 << (index % 64))) != 0
    }

    #[inline]
    const fn set_entry_dirty(&mut self, index: usize, dirty: bool) {
        let mask = 1u64 << (index % 64);
        if dirty {
            self.dirty_bitmap[index / 64] |= mask;
        } else {
            self.dirty_bitmap[index / 64] &= !mask;
        }
    }

    #[inline]
    const fn clear_dirty(&mut self) {
        self.dirty_bitmap = [0; DIRTY_BITMAP_WORDS];
    }

    /// Makes everything written so far durable and releases superseded committed sectors
    /// once no dirty table entries remain unwritten.
    fn sync(&mut self) -> io::Result<()> {
        if self.needs_sync {
            self.file.sync_all()?;
            self.needs_sync = false;
            if self.dirty_count() == 0 {
                self.committed_table = self.table.clone();
            }
        }
        Ok(())
    }

    /// Flushes dirty table entries (using targeted 8-byte writes when few entries changed, or
    /// one contiguous 8KB write otherwise) and optionally truncates trailing unused sectors.
    ///
    /// When `sync_data_before_header` is true, issues a `sync_data()` barrier before updating
    /// the on-disk header so copy-on-write data sectors reach stable storage before header pointers flip.
    fn flush_header_and_truncate(
        &mut self,
        truncate: bool,
        sync_data_before_header: bool,
    ) -> io::Result<()> {
        let dirty_count = self.dirty_count();
        if dirty_count > 0 {
            if sync_data_before_header {
                self.file.sync_data()?;
            }
            if dirty_count <= TARGETED_HEADER_WRITE_THRESHOLD {
                for (word_index, &word) in self.dirty_bitmap.iter().enumerate() {
                    let mut remaining = word;
                    while remaining != 0 {
                        let bit = remaining.trailing_zeros() as usize;
                        remaining &= remaining - 1;
                        let entry_index = word_index * 64 + bit;
                        let offset =
                            REGION_TABLE_OFFSET as u64 + (entry_index * REGION_ENTRY_SIZE) as u64;
                        self.file.seek(io::SeekFrom::Start(offset))?;
                        self.file
                            .write_all(&self.table.entries[entry_index].to_bytes())?;
                        self.written_table.entries[entry_index] = self.table.entries[entry_index];
                    }
                }
            } else {
                self.file
                    .seek(io::SeekFrom::Start(REGION_TABLE_OFFSET as u64))?;
                self.file.write_all(&self.table.to_bytes())?;
                self.written_table = self.table.clone();
            }
            self.clear_dirty();
            self.needs_sync = true;
        }

        if truncate {
            let max_end = self.table.max_end_sector();
            if max_end < self.file_sectors {
                // The rewritten header must be durable before the file shrinks, or a crash
                // can leave an old table pointing past the new end of the file.
                if self.needs_sync {
                    self.file.sync_data()?;
                }
                self.file.set_len(u64::from(max_end) * SECTOR_SIZE as u64)?;
                self.file_sectors = max_end;
                self.needs_sync = true;
            }
        }

        Ok(())
    }
}

pub(crate) type RegionSlot = Arc<SyncMutex<Option<RegionFileHandle>>>;

/// Shared per-region locked store backing both `RegionManager` and `ColumnRegionStore`.
pub(crate) struct RegionStoreCore {
    base_path: PathBuf,
    config: RegionStoreConfig,
    pub(crate) regions: scc::HashMap<RegionPos, RegionSlot, FxBuildHasher>,
    /// Region files confirmed absent on disk (`NotFound` on read-only open).
    /// Inserted and cleared while holding the region slot mutex so readers cannot
    /// observe a stale missing entry after a region file is created.
    missing_regions: scc::HashSet<RegionPos, FxBuildHasher>,
    open_handle_count: AtomicUsize,
    access_clock: AtomicU64,
    dir_needs_sync: AtomicBool,
    unsynced_closed_regions: SyncMutex<FxHashSet<RegionPos>>,
}

impl RegionStoreCore {
    #[must_use]
    pub(crate) fn new(base_path: impl Into<PathBuf>, config: RegionStoreConfig) -> Self {
        Self {
            base_path: base_path.into(),
            config,
            regions: scc::HashMap::default(),
            missing_regions: scc::HashSet::default(),
            open_handle_count: AtomicUsize::new(0),
            access_clock: AtomicU64::new(1),
            dir_needs_sync: AtomicBool::new(false),
            unsynced_closed_regions: SyncMutex::new(FxHashSet::default()),
        }
    }

    #[must_use]
    pub(crate) fn region_path(&self, pos: RegionPos) -> PathBuf {
        self.base_path.join(pos.filename())
    }

    #[inline]
    pub(crate) fn next_access_tick(&self) -> u64 {
        self.access_clock.fetch_add(1, Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn is_region_missing(&self, pos: RegionPos) -> bool {
        self.missing_regions.contains_sync(&pos)
    }

    /// Returns true if `pos`'s region file is known absent on disk, or if its header
    /// table is currently cached in memory and shows `index` has no entry.
    ///
    /// Uses `try_lock` so callers holding an outer lock (e.g. `EntityColumnStorage`)
    /// never block or invert lock order; contended slots conservatively return `false`.
    #[inline]
    pub(crate) fn is_entry_known_absent(&self, pos: RegionPos, index: usize) -> bool {
        if self.is_region_missing(pos) {
            return true;
        }
        self.regions
            .read_sync(&pos, |_, slot| {
                slot.try_lock()
                    .and_then(|guard| guard.as_ref().map(|h| !h.table.entries[index].exists()))
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    #[inline]
    fn mark_region_missing(&self, pos: RegionPos) {
        if self.missing_regions.len() < MAX_MISSING_REGION_CACHE {
            let _ = self.missing_regions.insert_sync(pos);
        }
    }

    #[inline]
    fn clear_region_missing(&self, pos: RegionPos) {
        let _ = self.missing_regions.remove_sync(&pos);
    }

    /// Runs `operation` with exclusive access to a region's slot, adding the slot if needed.
    pub(crate) fn with_slot<R>(
        &self,
        region_pos: RegionPos,
        operation: impl FnOnce(&mut Option<RegionFileHandle>) -> R,
    ) -> R {
        let existing = self
            .regions
            .read_sync(&region_pos, |_, slot| Arc::clone(slot));
        let slot = existing.unwrap_or_else(|| {
            Arc::clone(
                self.regions
                    .entry_sync(region_pos)
                    .or_insert_with(|| Arc::new(SyncMutex::new(None)))
                    .get(),
            )
        });
        let result = operation(&mut slot.lock());
        self.release_slot(region_pos, slot);
        result
    }

    /// Runs `operation` with exclusive access to a region's slot, if it has one.
    pub(crate) fn with_existing_slot<R>(
        &self,
        region_pos: RegionPos,
        operation: impl FnOnce(&mut Option<RegionFileHandle>) -> R,
    ) -> Option<R> {
        let slot = self
            .regions
            .read_sync(&region_pos, |_, slot| Arc::clone(slot))?;
        let result = operation(&mut slot.lock());
        self.release_slot(region_pos, slot);
        Some(result)
    }

    /// Lets go of `slot` and removes it from the map if it is closed and nobody else uses it.
    ///
    /// Slots are only cloned out of the map, so while the map holds the sole reference no other
    /// thread can open the file through a slot that is about to be detached. Every clone must
    /// end here because only the last one can remove the slot.
    fn release_slot(&self, region_pos: RegionPos, slot: RegionSlot) {
        drop(slot);
        let _ = self.regions.remove_if_sync(&region_pos, |slot| {
            Arc::strong_count(slot) == 1 && slot.lock().is_none()
        });
    }

    fn slot_positions(&self) -> Vec<RegionPos> {
        let mut positions = Vec::new();
        self.regions.iter_sync(|&region_pos, _| {
            positions.push(region_pos);
            true
        });
        positions
    }

    /// Caches a newly opened handle inside `guard`, inheriting any pending unsynced state
    /// from a prior close and updating open-handle accounting.
    pub(crate) fn cache_handle<'a>(
        &self,
        region_pos: RegionPos,
        guard: &'a mut Option<RegionFileHandle>,
        mut handle: RegionFileHandle,
    ) -> &'a mut RegionFileHandle {
        debug_assert!(guard.is_none());
        if self.unsynced_closed_regions.lock().remove(&region_pos) {
            handle.needs_sync = true;
        }
        handle.last_used = self.next_access_tick();
        self.open_handle_count.fetch_add(1, Ordering::Relaxed);
        guard.insert(handle)
    }

    /// Closes a cached handle, flushing dirty table entries and optionally truncating/syncing.
    ///
    /// Unsynced writes are recorded so a later `flush_all(SaveDurability::Synced)` still
    /// fsyncs the file.
    pub(crate) fn close_cached_handle(
        &self,
        region_pos: RegionPos,
        guard: &mut Option<RegionFileHandle>,
        sync: bool,
    ) -> io::Result<()> {
        let Some(mut handle) = guard.take() else {
            return Ok(());
        };
        self.open_handle_count.fetch_sub(1, Ordering::Relaxed);

        let mut result = handle.flush_header_and_truncate(sync, sync);
        if sync {
            result = result.and(handle.sync());
        }
        if handle.needs_sync {
            self.mark_closed_region_unsynced(region_pos);
        }
        result
    }

    /// Records that an uncached handle wrote data without fsyncing.
    pub(crate) fn mark_closed_region_unsynced(&self, region_pos: RegionPos) {
        self.unsynced_closed_regions.lock().insert(region_pos);
    }

    /// Evicts least-recently-used unlocked handles (with `loaded_chunk_count == 0`) when the
    /// configured handle limit is exceeded.
    pub(crate) fn evict_lru_handles_if_needed(&self, exclude: RegionPos) {
        let Some(limit) = self.config.max_open_handles else {
            return;
        };
        if self.open_handle_count.load(Ordering::Relaxed) <= limit {
            return;
        }

        let mut candidates: Vec<(u64, RegionPos, RegionSlot)> = Vec::new();
        self.regions.iter_sync(|&pos, slot| {
            if pos != exclude
                && let Some(guard) = slot.try_lock()
                && let Some(handle) = guard.as_ref()
                && handle.loaded_chunk_count == 0
            {
                candidates.push((handle.last_used, pos, Arc::clone(slot)));
            }
            true
        });

        candidates.sort_unstable_by_key(|&(last_used, _, _)| last_used);

        for (_, pos, slot) in candidates {
            if self.open_handle_count.load(Ordering::Relaxed) > limit
                && let Some(mut guard) = slot.try_lock()
                && guard
                    .as_ref()
                    .is_some_and(|handle| handle.loaded_chunk_count == 0)
                && let Err(error) = self.close_cached_handle(pos, &mut guard, false)
            {
                tracing::error!(?pos, "Error closing region during handle eviction: {error}");
            }
            self.release_slot(pos, slot);
        }
    }

    /// Opens an existing region file read-only without creating or backing up mismatched versions.
    pub(crate) fn open_existing_readonly_sync(
        &self,
        pos: RegionPos,
    ) -> io::Result<Option<RegionFileHandle>> {
        let file = match StdFile::open(self.region_path(pos)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        self.read_region_file_sync(file)
            .map(Some)
            .map_err(io::Error::from)
    }

    /// Opens an existing region file read+write, or creates one if `create` is true.
    ///
    /// An existing file with an unsupported version is renamed to `.srg.v<version>.bak` and then
    /// treated as missing.
    pub(crate) fn open_region_sync(
        &self,
        pos: RegionPos,
        create: bool,
    ) -> io::Result<Option<RegionFileHandle>> {
        let path = self.region_path(pos);
        let file = match StdOpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !create {
                    self.mark_region_missing(pos);
                    return Ok(None);
                }
                let handle = self.create_region_sync(pos)?;
                self.clear_region_missing(pos);
                return Ok(Some(handle));
            }
            Err(error) => return Err(error),
        };

        self.clear_region_missing(pos);
        let (error, backup_extension) = match self.read_region_file_sync(file) {
            Ok(handle) => return Ok(Some(handle)),
            Err(error @ RegionReadError::UnsupportedVersion { found, .. }) => {
                (error, format!("srg.v{found}.bak"))
            }
            Err(error) => return Err(error.into()),
        };

        let backup_path = path.with_extension(backup_extension);
        tracing::warn!(
            "Region file {}: {error}, backing up to {}",
            path.display(),
            backup_path.display()
        );
        std_fs::rename(&path, &backup_path)?;
        self.dir_needs_sync.store(true, Ordering::Release);
        if !create {
            self.mark_region_missing(pos);
            return Ok(None);
        }
        self.create_region_sync(pos).map(Some)
    }

    pub(crate) fn read_region_file_sync(
        &self,
        mut file: StdFile,
    ) -> Result<RegionFileHandle, RegionReadError> {
        let mut header_bytes = [0u8; REGION_FILE_HEADER_SIZE];
        file.read_exact(&mut header_bytes)?;

        if header_bytes[0..4] != self.config.magic {
            return Err(
                io::Error::new(io::ErrorKind::InvalidData, "Invalid region file magic").into(),
            );
        }

        let version = u16::from_le_bytes([header_bytes[4], header_bytes[5]]);
        if version != self.config.format_version {
            return Err(RegionReadError::UnsupportedVersion {
                found: version,
                expected: self.config.format_version,
            });
        }

        let mut table_bytes = vec![0u8; REGION_TABLE_SIZE];
        file.read_exact(&mut table_bytes)?;
        let table = RegionTable::from_bytes(&table_bytes);

        let file_sectors = u32::try_from(file.metadata()?.len().div_ceil(SECTOR_SIZE as u64))
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "region file exceeds sector range",
                )
            })?;
        let has_free_gaps = table.validate_entries(file_sectors, self.config.validate_flags)?;
        let committed_table = table.clone();
        let written_table = table.clone();

        Ok(RegionFileHandle {
            file,
            table,
            committed_table,
            written_table,
            dirty_bitmap: [0; DIRTY_BITMAP_WORDS],
            loaded_chunk_count: 0,
            file_sectors,
            has_free_gaps,
            needs_sync: false,
            last_used: self.next_access_tick(),
        })
    }

    /// Creates a new region file atomically by writing a complete header to a temporary file
    /// and renaming it into place.
    fn create_region_sync(&self, pos: RegionPos) -> io::Result<RegionFileHandle> {
        std_fs::create_dir_all(&self.base_path)?;

        let path = self.region_path(pos);
        let temp_path = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut header = vec![0u8; REGION_HEADER_END];
        header[0..4].copy_from_slice(&self.config.magic);
        header[4..6].copy_from_slice(&self.config.format_version.to_le_bytes());

        let create_result = (|| -> io::Result<()> {
            let mut temp_file = StdOpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
            temp_file.write_all(&header)?;
            temp_file.sync_all()?;
            drop(temp_file);
            std_fs::rename(&temp_path, &path)?;
            Ok(())
        })();
        if create_result.is_err() {
            let _ = std_fs::remove_file(&temp_path);
        }
        create_result?;

        self.dir_needs_sync.store(true, Ordering::Release);
        let file = StdOpenOptions::new().read(true).write(true).open(&path)?;

        let table = RegionTable::new();
        let committed_table = table.clone();
        let written_table = table.clone();

        Ok(RegionFileHandle {
            file,
            table,
            committed_table,
            written_table,
            dirty_bitmap: [0; DIRTY_BITMAP_WORDS],
            loaded_chunk_count: 0,
            file_sectors: FIRST_DATA_SECTOR,
            has_free_gaps: false,
            needs_sync: true,
            last_used: self.next_access_tick(),
        })
    }

    /// Reads the raw compressed payload bytes for `entry`.
    pub(crate) fn read_entry_bytes_sync(
        &self,
        handle: &mut RegionFileHandle,
        entry: RegionEntry,
    ) -> io::Result<Vec<u8>> {
        handle.last_used = self.next_access_tick();
        let byte_offset = u64::from(entry.sector_offset) * SECTOR_SIZE as u64;
        handle.file.seek(io::SeekFrom::Start(byte_offset))?;
        let mut compressed = vec![0u8; entry.size_bytes as usize];
        handle.file.read_exact(&mut compressed)?;
        Ok(compressed)
    }

    /// Writes `compressed` using strict copy-on-write sector allocation so neither committed
    /// nor uncommitted live entries are ever overwritten in place before the header is synced.
    pub(crate) fn write_entry_locked(
        &self,
        handle: &mut RegionFileHandle,
        index: usize,
        compressed: &[u8],
        flags: u8,
        flush_immediately: bool,
    ) -> io::Result<()> {
        handle.last_used = self.next_access_tick();
        let size_bytes = u32::try_from(compressed.len())
            .ok()
            .filter(|&size| size as usize <= MAX_CHUNK_SIZE)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "region payload too large: {} bytes (max {MAX_CHUNK_SIZE})",
                        compressed.len()
                    ),
                )
            })?;

        let old_entry = handle.table.entries[index];
        let committed_entry = handle.committed_table.entries[index];
        let sectors_needed = RegionEntry::new(0, size_bytes, flags).sector_count();
        let sector_offset =
            if !handle.has_free_gaps && !old_entry.exists() && !committed_entry.exists() {
                Some(handle.file_sectors.max(FIRST_DATA_SECTOR))
            } else {
                handle.table.find_free_sectors(
                    &[&handle.committed_table, &handle.written_table],
                    sectors_needed,
                )
            };
        let allocation = sector_offset
            .map(|offset| RegionEntry::new(offset, size_bytes, flags))
            .and_then(|entry| Some((entry, entry.end_sector()?)));
        let Some((entry, end_sector)) = allocation else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "region sector range exhausted",
            ));
        };

        let byte_offset = u64::from(entry.sector_offset) * SECTOR_SIZE as u64;
        handle.file.seek(io::SeekFrom::Start(byte_offset))?;
        handle.file.write_all(compressed)?;
        let padding = (SECTOR_SIZE - (compressed.len() % SECTOR_SIZE)) % SECTOR_SIZE;
        if padding > 0 {
            handle.file.write_all(&ZERO_SECTOR[..padding])?;
        }
        handle.file_sectors = handle.file_sectors.max(end_sector);

        let prev_dirty = handle.is_entry_dirty(index);
        let prev_gaps = handle.has_free_gaps;
        handle.table.entries[index] = entry;
        handle.set_entry_dirty(index, true);
        if old_entry.exists() || committed_entry.exists() {
            handle.has_free_gaps = true;
        }
        handle.needs_sync = true;

        if flush_immediately && let Err(error) = handle.flush_header_and_truncate(false, false) {
            handle.table.entries[index] = old_entry;
            handle.set_entry_dirty(index, prev_dirty);
            handle.has_free_gaps = prev_gaps;
            return Err(error);
        }

        Ok(())
    }

    /// Clears an entry in `handle`, rolling back in-memory state if an immediate header write fails.
    pub(crate) fn delete_entry_locked(
        &self,
        handle: &mut RegionFileHandle,
        index: usize,
        flush_immediately: bool,
    ) -> io::Result<()> {
        handle.last_used = self.next_access_tick();
        let old_entry = handle.table.entries[index];
        if !old_entry.exists() {
            return Ok(());
        }

        let prev_dirty = handle.is_entry_dirty(index);
        let prev_gaps = handle.has_free_gaps;
        handle.table.entries[index] = RegionEntry::empty();
        handle.set_entry_dirty(index, true);
        handle.has_free_gaps = true;
        handle.needs_sync = true;

        if flush_immediately && let Err(error) = handle.flush_header_and_truncate(false, false) {
            handle.table.entries[index] = old_entry;
            handle.set_entry_dirty(index, prev_dirty);
            handle.has_free_gaps = prev_gaps;
            return Err(error);
        }

        Ok(())
    }

    /// Writes dirty headers across all open regions; for [`SaveDurability::Synced`], also
    /// truncates trailing sectors, fsyncs open and previously-closed unsynced regions, and
    /// fsyncs the region directory if new files were created.
    pub(crate) fn flush_all_sync(&self, durability: SaveDurability) -> io::Result<()> {
        let sync = durability.syncs();
        let mut result = Ok(());
        for region_pos in self.slot_positions() {
            let flushed = self.with_existing_slot(region_pos, |slot| {
                let Some(handle) = slot.as_mut() else {
                    return Ok(());
                };
                let flush_result = handle.flush_header_and_truncate(sync, sync);
                if sync {
                    let sync_result = handle.sync();
                    let combined = flush_result.and(sync_result);
                    if combined.is_ok() {
                        self.unsynced_closed_regions.lock().remove(&region_pos);
                    }
                    combined
                } else {
                    flush_result
                }
            });
            result = result.and(flushed.unwrap_or(Ok(())));
        }

        if sync {
            result = result.and(self.sync_closed_regions_and_dir());
        }
        result
    }

    /// Flushes, truncates, fsyncs, and closes all open region handles, plus any previously
    /// closed unsynced regions and newly created directory entries.
    pub(crate) fn close_all_sync(&self) -> io::Result<()> {
        let mut first_error = None;
        for region_pos in self.slot_positions() {
            let closed = self.with_existing_slot(region_pos, |slot| {
                self.close_cached_handle(region_pos, slot, true)
            });
            if let Some(Err(error)) = closed
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }

        if let Err(error) = self.sync_closed_regions_and_dir()
            && first_error.is_none()
        {
            first_error = Some(error);
        }

        first_error.map_or(Ok(()), Err)
    }

    fn sync_closed_regions_and_dir(&self) -> io::Result<()> {
        let pending: Vec<RegionPos> = {
            let mut set = self.unsynced_closed_regions.lock();
            set.drain().collect()
        };

        let mut first_error = None;
        for region_pos in pending {
            let synced = self.with_slot(region_pos, |slot| {
                if let Some(handle) = slot.as_mut() {
                    // It may have been reopened after `pending` was drained.
                    handle.needs_sync = true;
                    return handle.sync();
                }
                let opened = StdOpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(self.region_path(region_pos));
                match opened {
                    Ok(file) => file.sync_all(),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(error),
                }
            });
            if let Err(error) = synced {
                self.unsynced_closed_regions.lock().insert(region_pos);
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }

        if cfg!(unix) && self.dir_needs_sync.swap(false, Ordering::AcqRel) {
            let dir_result = StdFile::open(&self.base_path).and_then(|dir| dir.sync_all());
            if let Err(error) = dir_result
                && error.kind() != io::ErrorKind::NotFound
            {
                self.dir_needs_sync.store(true, Ordering::Release);
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }

        first_error.map_or(Ok(()), Err)
    }

    #[cfg(test)]
    pub(crate) fn open_handle_count_for_test(&self) -> usize {
        self.open_handle_count.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use std::{env, fs, process};

    use super::{RegionStoreConfig, RegionStoreCore};
    use crate::chunk_saver::RegionPos;
    use crate::save::SaveDurability;

    #[test]
    fn unflushed_rewrites_keep_the_last_written_entry_readable() {
        const ENTRY: usize = 0;
        let directory = env::temp_dir().join(format!("steel-region-written-{}", process::id()));
        let config = RegionStoreConfig {
            magic: *b"STLT",
            format_version: 1,
            max_open_handles: None,
            validate_flags: |_, _| Ok(()),
        };
        let pos = RegionPos::from_chunk(0, 0);
        let store = RegionStoreCore::new(&directory, config);
        let save = |payload: &[u8]| {
            store.with_slot(pos, |slot| {
                if slot.is_none() {
                    let opened = store
                        .open_region_sync(pos, true)
                        .expect("region should open")
                        .expect("region should be created");
                    store.cache_handle(pos, slot, opened);
                }
                let handle = slot.as_mut().expect("handle should be cached");
                store
                    .write_entry_locked(handle, ENTRY, payload, 0, false)
                    .expect("entry should write");
            });
        };

        save(b"synced");
        store
            .flush_all_sync(SaveDurability::Synced)
            .expect("synced flush should succeed");
        save(b"written");
        store
            .flush_all_sync(SaveDurability::Written)
            .expect("written flush should succeed");
        for generation in 0..4_u8 {
            save(&[generation]);
        }

        // Opening the file separately sees what a server crash would leave behind.
        let mut crashed = store
            .open_existing_readonly_sync(pos)
            .expect("region should read")
            .expect("region should exist");
        let entry = crashed.table.entries[ENTRY];
        assert_eq!(
            store
                .read_entry_bytes_sync(&mut crashed, entry)
                .expect("entry should read"),
            b"written"
        );

        fs::remove_dir_all(directory).expect("test directory should be removable");
    }
}
