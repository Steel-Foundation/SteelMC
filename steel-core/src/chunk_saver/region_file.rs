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

use rustc_hash::{FxBuildHasher, FxHashMap};
use tokio::task::spawn_blocking;
use zstd::bulk::Compressor;

use steel_utils::{ChunkPos, locks::SyncMutex};

use super::format::{
    FIRST_DATA_SECTOR, MAX_CHUNK_SIZE, REGION_ENTRY_SIZE, REGION_FILE_HEADER_SIZE,
    REGION_HEADER_END, REGION_TABLE_OFFSET, REGION_TABLE_SIZE, RegionEntry, RegionPos, RegionTable,
    SECTOR_SIZE,
};
use crate::save::SaveDurability;

const ZSTD_COMPRESSION_LEVEL: i32 = 3;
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

/// Open handle to one `.srg` region file with copy-on-write sector allocation.
///
/// Each write updates its 8-byte location-table entry immediately so a process crash
/// observes every completed write, while `committed_table` keeps sectors from the last
/// durably synced table untouched until [`RegionStoreCore::flush_all_sync`] fsyncs the
/// replacement table.
pub(crate) struct RegionFileHandle {
    pub(crate) file: StdFile,
    pub(crate) table: RegionTable,
    pub(crate) committed_table: RegionTable,
    pub(crate) loaded_chunk_count: usize,
    file_sectors: u32,
    has_free_gaps: bool,
    pub(crate) needs_sync: bool,
    last_used: u64,
}

impl RegionFileHandle {
    /// Makes everything written so far durable and releases superseded committed sectors.
    fn sync(&mut self) -> io::Result<()> {
        if self.needs_sync {
            self.file.sync_all()?;
            self.needs_sync = false;
            self.committed_table = self.table.clone();
        }
        Ok(())
    }

    fn write_header_entry(&mut self, index: usize) -> io::Result<()> {
        let offset = REGION_TABLE_OFFSET as u64 + (index * REGION_ENTRY_SIZE) as u64;
        self.file.seek(io::SeekFrom::Start(offset))?;
        self.file.write_all(&self.table.entries[index].to_bytes())
    }

    /// Truncates trailing unused sectors after ensuring the updated header is durable.
    fn truncate_trailing_sectors(&mut self) -> io::Result<()> {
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
        Ok(())
    }
}

pub(crate) type RegionSlot = Arc<SyncMutex<Option<RegionFileHandle>>>;

/// Shared per-region locked store backing both `RegionManager` and `ColumnRegionStore`.
pub(crate) struct RegionStoreCore {
    base_path: PathBuf,
    config: RegionStoreConfig,
    pub(crate) regions: scc::HashMap<RegionPos, RegionSlot, FxBuildHasher>,
    open_handle_count: AtomicUsize,
    access_clock: AtomicU64,
    dir_needs_sync: AtomicBool,
    /// Last durably synced table for regions closed (or written uncached) before `sync_all`.
    unsynced_closed_regions: SyncMutex<FxHashMap<RegionPos, RegionTable>>,
}

impl RegionStoreCore {
    #[must_use]
    pub(crate) fn new(base_path: impl Into<PathBuf>, config: RegionStoreConfig) -> Self {
        Self {
            base_path: base_path.into(),
            config,
            regions: scc::HashMap::default(),
            open_handle_count: AtomicUsize::new(0),
            access_clock: AtomicU64::new(1),
            dir_needs_sync: AtomicBool::new(false),
            unsynced_closed_regions: SyncMutex::new(FxHashMap::default()),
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

    /// Restores the last durably synced table onto a reopened handle so copy-on-write
    /// continues protecting durable sectors until the next `sync_all`.
    pub(crate) fn restore_unsynced_state(
        &self,
        region_pos: RegionPos,
        handle: &mut RegionFileHandle,
    ) {
        let committed_table = self.unsynced_closed_regions.lock().remove(&region_pos);
        if let Some(committed_table) = committed_table {
            handle.committed_table = committed_table;
            handle.needs_sync = true;
            handle.has_free_gaps = true;
        }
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
        self.restore_unsynced_state(region_pos, &mut handle);
        handle.last_used = self.next_access_tick();
        self.open_handle_count.fetch_add(1, Ordering::Relaxed);
        guard.insert(handle)
    }

    /// Closes a cached handle, optionally truncating trailing free sectors and fsyncing.
    ///
    /// Unsynced writes retain their last durably synced table so a later reopen or
    /// `flush_all(SaveDurability::Synced)` still preserves and fsyncs them.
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

        let result = if sync {
            handle
                .truncate_trailing_sectors()
                .and_then(|()| handle.sync())
        } else {
            Ok(())
        };
        if handle.needs_sync {
            self.record_closed_region_unsynced(region_pos, handle.committed_table);
        }
        result
    }

    /// Records that a closed or uncached handle wrote data without fsyncing, preserving its
    /// last durably synced table.
    pub(crate) fn record_closed_region_unsynced(
        &self,
        region_pos: RegionPos,
        committed_table: RegionTable,
    ) {
        self.unsynced_closed_regions
            .lock()
            .entry(region_pos)
            .or_insert(committed_table);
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
                    return Ok(None);
                }
                return self.create_region_sync(pos).map(Some);
            }
            Err(error) => return Err(error),
        };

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

        Ok(RegionFileHandle {
            file,
            table,
            committed_table,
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

        Ok(RegionFileHandle {
            file,
            table,
            committed_table,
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

    /// Writes `compressed` using copy-on-write sector allocation so neither live entries
    /// nor durably synced entries are overwritten in place before the replacement header is synced.
    pub(crate) fn write_entry_locked(
        &self,
        handle: &mut RegionFileHandle,
        index: usize,
        compressed: &[u8],
        flags: u8,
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
                handle
                    .table
                    .find_free_sectors(&[&handle.committed_table], sectors_needed)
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

        let prev_gaps = handle.has_free_gaps;
        handle.table.entries[index] = entry;
        if old_entry.exists() || committed_entry.exists() {
            handle.has_free_gaps = true;
        }

        if let Err(error) = handle.write_header_entry(index) {
            handle.table.entries[index] = old_entry;
            handle.has_free_gaps = prev_gaps;
            return Err(error);
        }
        handle.needs_sync = true;

        Ok(())
    }

    /// Clears an entry in `handle`, rolling back in-memory state if the header write fails.
    pub(crate) fn delete_entry_locked(
        &self,
        handle: &mut RegionFileHandle,
        index: usize,
    ) -> io::Result<()> {
        handle.last_used = self.next_access_tick();
        let old_entry = handle.table.entries[index];
        if !old_entry.exists() {
            return Ok(());
        }

        let prev_gaps = handle.has_free_gaps;
        handle.table.entries[index] = RegionEntry::empty();
        handle.has_free_gaps = true;

        if let Err(error) = handle.write_header_entry(index) {
            handle.table.entries[index] = old_entry;
            handle.has_free_gaps = prev_gaps;
            return Err(error);
        }
        handle.needs_sync = true;

        Ok(())
    }

    /// For [`SaveDurability::Synced`], truncates trailing sectors and fsyncs open and
    /// previously-closed unsynced regions, plus the region directory if new files were created.
    pub(crate) fn flush_all_sync(&self, durability: SaveDurability) -> io::Result<()> {
        if !durability.syncs() {
            return Ok(());
        }
        let mut result = Ok(());
        for region_pos in self.slot_positions() {
            let flushed = self.with_existing_slot(region_pos, |slot| {
                let Some(handle) = slot.as_mut() else {
                    return Ok(());
                };
                handle.truncate_trailing_sectors()?;
                handle.sync()?;
                self.unsynced_closed_regions.lock().remove(&region_pos);
                Ok(())
            });
            result = result.and(flushed.unwrap_or(Ok(())));
        }

        result.and(self.sync_closed_regions_and_dir())
    }

    /// Truncates, fsyncs, and closes all open region handles, plus any previously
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
        let pending: Vec<(RegionPos, RegionTable)> = {
            let mut map = self.unsynced_closed_regions.lock();
            map.drain().collect()
        };

        let mut first_error = None;
        for (region_pos, committed_table) in pending {
            let synced = self.with_slot(region_pos, |slot| {
                if let Some(handle) = slot.as_mut() {
                    // It may have been reopened after `pending` was drained.
                    handle.needs_sync = true;
                    handle.truncate_trailing_sectors()?;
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
                self.record_closed_region_unsynced(region_pos, committed_table);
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
    use crate::chunk_saver::{REGION_HEADER_END, RegionPos, SECTOR_SIZE};
    use crate::save::SaveDurability;

    #[test]
    fn unsynced_close_and_reopen_preserves_durable_cow_sectors() {
        const ENTRY: usize = 0;
        let directory = env::temp_dir().join(format!("steel-region-reopen-cow-{}", process::id()));
        let config = RegionStoreConfig {
            magic: *b"STLT",
            format_version: 1,
            max_open_handles: None,
            validate_flags: |_, _| Ok(()),
        };
        let pos = RegionPos::from_chunk(0, 0);
        let store = RegionStoreCore::new(&directory, config);
        let region_path = store.region_path(pos);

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
                    .write_entry_locked(handle, ENTRY, payload, 0)
                    .expect("entry should write");
            });
        };

        save(b"durable-v0");
        store
            .flush_all_sync(SaveDurability::Synced)
            .expect("synced flush should succeed");
        let durable_sector = fs::read(&region_path).expect("region bytes")
            [REGION_HEADER_END..REGION_HEADER_END + SECTOR_SIZE]
            .to_vec();

        // Write v1 unsynced, close without sync (like chunk release / LRU eviction), then
        // reopen and rewrite repeatedly before syncing. The durably synced sector must stay intact.
        save(b"unsynced-v1");
        store.with_existing_slot(pos, |slot| {
            store
                .close_cached_handle(pos, slot, false)
                .expect("unsynced close should succeed");
        });

        for generation in 2..8_u8 {
            save(&[generation; 16]);
            store.with_existing_slot(pos, |slot| {
                store
                    .close_cached_handle(pos, slot, false)
                    .expect("unsynced close should succeed");
            });
        }

        let after_rewrites = fs::read(&region_path).expect("region bytes");
        assert_eq!(
            &after_rewrites[REGION_HEADER_END..REGION_HEADER_END + SECTOR_SIZE],
            durable_sector.as_slice(),
            "closing and reopening before sync must not overwrite the durably synced sector"
        );

        store
            .flush_all_sync(SaveDurability::Synced)
            .expect("final sync should succeed");
        fs::remove_dir_all(directory).expect("test directory should be removable");
    }
}
