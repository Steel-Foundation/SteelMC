//! Per-region sector-indexed storage for 32×32 chunk-column sidecars (`poi/`, `entities/`).

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::PathBuf,
    sync::Arc,
};

use rustc_hash::{FxBuildHasher, FxHashMap};
use tokio::task::spawn_blocking;

use steel_utils::{
    ChunkPos,
    locks::{SyncMutex, SyncRwLock},
};

use super::{
    CHUNKS_PER_REGION, FILE_HEADER_SIZE, FIRST_DATA_SECTOR, MAX_CHUNK_SIZE, REGION_SIZE, RegionPos,
    SECTOR_SIZE,
};
use crate::save::SaveDurability;

const COLUMN_ENTRY_SIZE: usize = 8;
const COLUMN_TABLE_SIZE: usize = CHUNKS_PER_REGION * COLUMN_ENTRY_SIZE;
const ZERO_PADDING: [u8; SECTOR_SIZE] = [0; SECTOR_SIZE];
const ZSTD_COMPRESSION_LEVEL: i32 = 3;

type RegionSlot = Arc<SyncMutex<Option<ColumnRegionHandle>>>;

async fn run_blocking_io<T, F>(f: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> io::Result<T> + Send + 'static,
{
    spawn_blocking(f)
        .await
        .map_err(|error| io::Error::other(format!("column region I/O task failed: {error}")))?
}

fn compress_payload(data: &[u8]) -> io::Result<Vec<u8>> {
    let compressed = zstd::encode_all(data, ZSTD_COMPRESSION_LEVEL)?;
    if compressed.len() > MAX_CHUNK_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "column payload too large: {} bytes (max {MAX_CHUNK_SIZE})",
                compressed.len()
            ),
        ));
    }
    Ok(compressed)
}

#[inline]
const fn region_slot(pos: ChunkPos) -> (RegionPos, usize) {
    let region_pos = RegionPos::from_chunk(pos.0.x, pos.0.y);
    let (local_x, local_z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
    (
        region_pos,
        ColumnRegionHeader::chunk_index(local_x, local_z),
    )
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

    /// Syncs open region files for [`SaveDurability::Synced`]. Handles stay open.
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
        inner: &'a ColumnRegionStoreInner,
        region_pos: RegionPos,
        index: usize,
        guard: &'a mut Option<ColumnRegionHandle>,
    },
    RamOnly(&'a mut FxHashMap<ChunkPos, Vec<u8>>),
}

impl RegionWriteHandle<'_> {
    /// Saves a raw uncompressed payload for the locked column.
    pub fn save_column(&mut self, data: &[u8]) -> io::Result<()> {
        match &mut self.kind {
            RegionWriteHandleKind::Disk {
                inner,
                region_pos,
                index,
                guard,
            } => {
                let compressed = compress_payload(data)?;
                inner.save_compressed_locked(*region_pos, *index, guard, &compressed)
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
                inner,
                region_pos,
                index,
                guard,
            } => inner.delete_column_locked(*region_pos, *index, guard),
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

/// Per-region locked disk store for 32×32 chunk columns.
pub struct ColumnRegionStore {
    inner: Arc<ColumnRegionStoreInner>,
}

struct ColumnRegionStoreInner {
    base_path: PathBuf,
    magic: [u8; 4],
    format_version: u16,
    regions: scc::HashMap<RegionPos, RegionSlot, FxBuildHasher>,
}

struct ColumnRegionHandle {
    file: File,
    header: ColumnRegionHeader,
    file_sectors: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ColumnRegionEntry {
    sector_offset: u32,
    size_bytes: u32,
}

impl ColumnRegionEntry {
    const fn new(sector_offset: u32, size_bytes: u32) -> Self {
        Self {
            sector_offset,
            size_bytes,
        }
    }

    const fn empty() -> Self {
        Self {
            sector_offset: 0,
            size_bytes: 0,
        }
    }

    const fn exists(self) -> bool {
        self.sector_offset != 0
    }

    const fn sector_count(self) -> u32 {
        if self.size_bytes == 0 {
            0
        } else {
            (self.size_bytes as usize).div_ceil(SECTOR_SIZE) as u32
        }
    }

    const fn to_bytes(self) -> [u8; COLUMN_ENTRY_SIZE] {
        let offset = self.sector_offset.to_le_bytes();
        let size = self.size_bytes.to_le_bytes();
        [
            offset[0], offset[1], offset[2], offset[3], size[0], size[1], size[2], size[3],
        ]
    }

    const fn from_bytes(bytes: [u8; COLUMN_ENTRY_SIZE]) -> Self {
        Self {
            sector_offset: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            size_bytes: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        }
    }
}

struct ColumnRegionHeader {
    entries: Box<[ColumnRegionEntry; CHUNKS_PER_REGION]>,
}

impl ColumnRegionHeader {
    fn new() -> Self {
        Self {
            entries: Box::new([ColumnRegionEntry::empty(); CHUNKS_PER_REGION]),
        }
    }

    const fn chunk_index(local_x: usize, local_z: usize) -> usize {
        local_z * REGION_SIZE + local_x
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(COLUMN_TABLE_SIZE);
        for entry in &self.entries {
            bytes.extend_from_slice(&entry.to_bytes());
        }
        bytes
    }

    fn from_bytes(bytes: &[u8]) -> Self {
        let mut entries = Box::new([ColumnRegionEntry::empty(); CHUNKS_PER_REGION]);
        for (i, chunk) in bytes.as_chunks::<COLUMN_ENTRY_SIZE>().0.iter().enumerate() {
            entries[i] = ColumnRegionEntry::from_bytes(*chunk);
        }
        Self { entries }
    }

    fn find_free_sectors(&self, sectors_needed: u32, file_sectors: u32) -> u32 {
        if sectors_needed == 0 {
            return FIRST_DATA_SECTOR;
        }

        let mut used_ranges: Vec<(u32, u32)> = self
            .entries
            .iter()
            .filter(|entry| entry.exists())
            .map(|entry| {
                (
                    entry.sector_offset,
                    entry.sector_offset + entry.sector_count(),
                )
            })
            .collect();
        used_ranges.sort_by_key(|range| range.0);

        let mut current_sector = FIRST_DATA_SECTOR;
        for (start, end) in used_ranges {
            if start >= current_sector + sectors_needed {
                return current_sector;
            }
            current_sector = current_sector.max(end);
        }

        current_sector.max(file_sectors)
    }
}

impl ColumnRegionStore {
    /// Creates a column region store rooted at `base_path`.
    #[must_use]
    pub fn new(base_path: impl Into<PathBuf>, magic: [u8; 4], format_version: u16) -> Self {
        Self {
            inner: Arc::new(ColumnRegionStoreInner {
                base_path: base_path.into(),
                magic,
                format_version,
                regions: scc::HashMap::default(),
            }),
        }
    }

    /// Loads one column's raw uncompressed payload synchronously, if present.
    pub fn load_column_sync(&self, pos: ChunkPos) -> io::Result<Option<Vec<u8>>> {
        self.inner.load_column_sync(pos)
    }

    /// Loads one column's raw uncompressed payload, if present.
    pub async fn load_column(&self, pos: ChunkPos) -> io::Result<Option<Vec<u8>>> {
        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.load_column_sync(pos)).await
    }

    /// Writes one column's raw uncompressed payload synchronously.
    pub fn save_column_sync(&self, pos: ChunkPos, data: &[u8]) -> io::Result<()> {
        let compressed = compress_payload(data)?;
        self.inner.save_compressed_sync(pos, &compressed)
    }

    /// Writes one column's raw uncompressed payload.
    pub async fn save_column(&self, pos: ChunkPos, data: Vec<u8>) -> io::Result<()> {
        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || {
            let compressed = compress_payload(&data)?;
            inner.save_compressed_sync(pos, &compressed)
        })
        .await
    }

    /// Deletes one column synchronously if present.
    pub fn delete_column_sync(&self, pos: ChunkPos) -> io::Result<()> {
        self.inner.delete_column_sync(pos)
    }

    fn with_region_write_sync<R>(
        &self,
        pos: ChunkPos,
        f: impl FnOnce(&mut RegionWriteHandle<'_>) -> io::Result<R>,
    ) -> io::Result<R> {
        let (region_pos, index) = region_slot(pos);
        let slot = self.inner.get_or_insert_slot(region_pos);
        let result = {
            let mut guard = slot.lock();
            let mut handle = RegionWriteHandle {
                pos,
                kind: RegionWriteHandleKind::Disk {
                    inner: &self.inner,
                    region_pos,
                    index,
                    guard: &mut guard,
                },
            };
            f(&mut handle)
        };
        self.inner.try_prune_empty_slot(region_pos, &slot);
        result
    }

    /// Syncs open region files for [`SaveDurability::Synced`]. Handles stay open.
    ///
    /// Column headers are written with each column, so [`SaveDurability::Written`] has nothing to do.
    pub async fn flush_all(&self, durability: SaveDurability) -> io::Result<()> {
        if !durability.syncs() {
            return Ok(());
        }
        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.sync_all_sync()).await
    }

    /// Flushes and closes all open region handles.
    pub async fn close_all(&self) -> io::Result<()> {
        let inner = Arc::clone(&self.inner);
        run_blocking_io(move || inner.close_all_sync()).await
    }
}

impl ColumnRegionStoreInner {
    fn region_path(&self, pos: RegionPos) -> PathBuf {
        self.base_path.join(pos.filename())
    }

    fn get_or_insert_slot(&self, region_pos: RegionPos) -> RegionSlot {
        if let Some(slot) = self
            .regions
            .read_sync(&region_pos, |_, slot| Arc::clone(slot))
        {
            return slot;
        }
        let slot = Arc::new(SyncMutex::new(None));
        match self.regions.insert_sync(region_pos, Arc::clone(&slot)) {
            Ok(()) => slot,
            Err((_, _)) => self
                .regions
                .read_sync(&region_pos, |_, existing| Arc::clone(existing))
                .unwrap_or(slot),
        }
    }

    fn try_prune_empty_slot(&self, region_pos: RegionPos, slot: &RegionSlot) {
        let _ = self.regions.remove_if_sync(&region_pos, |existing| {
            Arc::ptr_eq(existing, slot) && existing.try_lock().is_some_and(|guard| guard.is_none())
        });
    }

    fn open_region(&self, pos: RegionPos, create: bool) -> io::Result<Option<ColumnRegionHandle>> {
        let path = self.region_path(pos);
        if !path.exists() {
            if !create {
                return Ok(None);
            }
            return self.create_region(pos).map(Some);
        }

        let mut file = OpenOptions::new().read(true).write(true).open(&path)?;

        let mut header_bytes = [0u8; FILE_HEADER_SIZE];
        file.read_exact(&mut header_bytes)?;
        if header_bytes[0..4] != self.magic {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid column region file magic",
            ));
        }

        let version = u16::from_le_bytes([header_bytes[4], header_bytes[5]]);
        if version != self.format_version {
            if !create {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "column region version {version} does not match {}",
                        self.format_version
                    ),
                ));
            }
            drop(file);
            let backup_path = path.with_extension(format!("srg.v{version}.bak"));
            tracing::warn!(
                "Column region file {} has version {version} (expected {}), backing up to {} and recreating",
                path.display(),
                self.format_version,
                backup_path.display()
            );
            fs::rename(&path, &backup_path)?;
            return self.create_region(pos).map(Some);
        }

        let mut table_bytes = vec![0u8; COLUMN_TABLE_SIZE];
        file.read_exact(&mut table_bytes)?;
        let header = ColumnRegionHeader::from_bytes(&table_bytes);

        let file_size = file.seek(io::SeekFrom::End(0))?;
        let file_sectors = file_size.div_ceil(SECTOR_SIZE as u64) as u32;
        Self::validate_entries(&header, file_sectors)?;

        Ok(Some(ColumnRegionHandle {
            file,
            header,
            file_sectors,
        }))
    }

    fn create_region(&self, pos: RegionPos) -> io::Result<ColumnRegionHandle> {
        fs::create_dir_all(&self.base_path)?;

        let path = self.region_path(pos);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;

        let mut header_bytes = [0u8; FILE_HEADER_SIZE];
        header_bytes[0..4].copy_from_slice(&self.magic);
        header_bytes[4..6].copy_from_slice(&self.format_version.to_le_bytes());
        file.write_all(&header_bytes)?;

        let header = ColumnRegionHeader::new();
        file.write_all(&header.to_bytes())?;
        file.flush()?;

        Ok(ColumnRegionHandle {
            file,
            header,
            file_sectors: FIRST_DATA_SECTOR,
        })
    }

    fn validate_entries(header: &ColumnRegionHeader, file_sectors: u32) -> io::Result<()> {
        let mut occupied = vec![false; file_sectors as usize];
        for sector in occupied.iter_mut().take(FIRST_DATA_SECTOR as usize) {
            *sector = true;
        }

        for (index, &entry) in header.entries.iter().enumerate() {
            if !entry.exists() {
                continue;
            }
            if entry.sector_offset < FIRST_DATA_SECTOR
                || entry.size_bytes == 0
                || entry.size_bytes as usize > MAX_CHUNK_SIZE
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("column region entry {index} has an invalid allocation"),
                ));
            }
            let Some(end_sector) = entry.sector_offset.checked_add(entry.sector_count()) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "column region entry sector range overflowed",
                ));
            };
            if end_sector > file_sectors {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "column region entry {index} ends at sector {end_sector}, past region end {file_sectors}"
                    ),
                ));
            }
            let start = entry.sector_offset as usize;
            let end = start + entry.sector_count() as usize;
            if occupied[start..end].iter().any(|is_occupied| *is_occupied) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("column region entry {index} overlaps another allocation"),
                ));
            }
            occupied[start..end].fill(true);
        }

        Ok(())
    }

    fn write_header(file: &mut File, header: &ColumnRegionHeader) -> io::Result<()> {
        file.seek(io::SeekFrom::Start(FILE_HEADER_SIZE as u64))?;
        file.write_all(&header.to_bytes())?;
        file.flush()?;
        Ok(())
    }

    fn write_column_data(
        file: &mut File,
        sector_offset: u32,
        data: &[u8],
        file_sectors: &mut u32,
    ) -> io::Result<()> {
        let byte_offset = u64::from(sector_offset) * SECTOR_SIZE as u64;
        file.seek(io::SeekFrom::Start(byte_offset))?;
        file.write_all(data)?;

        let padding = (SECTOR_SIZE - (data.len() % SECTOR_SIZE)) % SECTOR_SIZE;
        if padding > 0 {
            file.write_all(&ZERO_PADDING[..padding])?;
        }

        let sectors_used = data.len().div_ceil(SECTOR_SIZE) as u32;
        let end_sector = sector_offset + sectors_used;
        if end_sector > *file_sectors {
            *file_sectors = end_sector;
        }

        file.flush()?;
        Ok(())
    }

    fn load_column_sync(&self, pos: ChunkPos) -> io::Result<Option<Vec<u8>>> {
        let (region_pos, index) = region_slot(pos);
        let slot = self.get_or_insert_slot(region_pos);

        let compressed = (|| -> io::Result<Option<Vec<u8>>> {
            let mut guard = slot.lock();
            let handle = if let Some(handle) = guard.as_mut() {
                handle
            } else {
                let Some(opened) = self.open_region(region_pos, false)? else {
                    return Ok(None);
                };
                guard.insert(opened)
            };

            let entry = handle.header.entries[index];
            if !entry.exists() {
                return Ok(None);
            }

            let byte_offset = u64::from(entry.sector_offset) * SECTOR_SIZE as u64;
            handle.file.seek(io::SeekFrom::Start(byte_offset))?;
            let mut compressed = vec![0u8; entry.size_bytes as usize];
            handle.file.read_exact(&mut compressed)?;
            Ok(Some(compressed))
        })();

        self.try_prune_empty_slot(region_pos, &slot);

        let Some(compressed) = compressed? else {
            return Ok(None);
        };
        let data = zstd::decode_all(&compressed[..])
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        Ok(Some(data))
    }

    fn save_compressed_sync(&self, pos: ChunkPos, compressed: &[u8]) -> io::Result<()> {
        let (region_pos, index) = region_slot(pos);
        let slot = self.get_or_insert_slot(region_pos);
        let result = {
            let mut guard = slot.lock();
            self.save_compressed_locked(region_pos, index, &mut guard, compressed)
        };
        self.try_prune_empty_slot(region_pos, &slot);
        result
    }

    fn save_compressed_locked(
        &self,
        region_pos: RegionPos,
        index: usize,
        guard: &mut Option<ColumnRegionHandle>,
        compressed: &[u8],
    ) -> io::Result<()> {
        let handle = if let Some(handle) = guard.as_mut() {
            handle
        } else {
            let Some(opened) = self.open_region(region_pos, true)? else {
                return Err(io::Error::other(
                    "creating a column region returned no handle",
                ));
            };
            guard.insert(opened)
        };

        let sectors_needed = compressed.len().div_ceil(SECTOR_SIZE) as u32;
        let old_entry = handle.header.entries[index];
        let sector_offset = if old_entry.exists() && old_entry.sector_count() >= sectors_needed {
            old_entry.sector_offset
        } else {
            // Free the old allocation so the new data can reuse it.
            handle.header.entries[index] = ColumnRegionEntry::empty();
            handle
                .header
                .find_free_sectors(sectors_needed, handle.file_sectors)
        };

        Self::write_column_data(
            &mut handle.file,
            sector_offset,
            compressed,
            &mut handle.file_sectors,
        )?;

        handle.header.entries[index] =
            ColumnRegionEntry::new(sector_offset, compressed.len() as u32);
        Self::write_header(&mut handle.file, &handle.header)
    }

    fn delete_column_sync(&self, pos: ChunkPos) -> io::Result<()> {
        let (region_pos, index) = region_slot(pos);
        let slot = self.get_or_insert_slot(region_pos);
        let result = {
            let mut guard = slot.lock();
            self.delete_column_locked(region_pos, index, &mut guard)
        };
        self.try_prune_empty_slot(region_pos, &slot);
        result
    }

    fn delete_column_locked(
        &self,
        region_pos: RegionPos,
        index: usize,
        guard: &mut Option<ColumnRegionHandle>,
    ) -> io::Result<()> {
        let handle = if let Some(handle) = guard.as_mut() {
            handle
        } else {
            let Some(opened) = self.open_region(region_pos, false)? else {
                return Ok(());
            };
            guard.insert(opened)
        };

        if !handle.header.entries[index].exists() {
            return Ok(());
        }

        handle.header.entries[index] = ColumnRegionEntry::empty();
        Self::write_header(&mut handle.file, &handle.header)
    }

    fn sync_all_sync(&self) -> io::Result<()> {
        let mut slots = Vec::new();
        self.regions.iter_sync(|_, slot| {
            slots.push(Arc::clone(slot));
            true
        });

        let mut first_error = None;
        for slot in slots {
            let guard = slot.lock();
            if let Some(handle) = guard.as_ref()
                && let Err(error) = handle.file.sync_all()
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        first_error.map_or(Ok(()), Err)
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
                if let Some(handle) = guard.take()
                    && let Err(error) = handle.file.sync_all()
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

    use super::{ColumnRegionEntry, ColumnRegionHeader, ColumnRegionStore};
    use crate::chunk_saver::{FIRST_DATA_SECTOR, SECTOR_SIZE};

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn test_directory(name: &str) -> PathBuf {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        env::temp_dir().join(format!(
            "steel-column-region-{name}-{}-{sequence}",
            process::id()
        ))
    }

    #[tokio::test]
    async fn columns_round_trip_and_delete_across_reopen() {
        let directory = test_directory("roundtrip-delete");
        let pos = ChunkPos::new(-3, 7);
        let store = ColumnRegionStore::new(&directory, *b"STLT", 1);

        store
            .save_column(pos, b"hello column".to_vec())
            .await
            .expect("column should save");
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

    #[test]
    fn freed_sector_ranges_are_reused() {
        let mut header = ColumnRegionHeader::new();
        header.entries[0] = ColumnRegionEntry::new(FIRST_DATA_SECTOR, SECTOR_SIZE as u32);
        header.entries[1] = ColumnRegionEntry::new(FIRST_DATA_SECTOR + 1, SECTOR_SIZE as u32);
        assert_eq!(
            header.find_free_sectors(1, FIRST_DATA_SECTOR + 2),
            FIRST_DATA_SECTOR + 2
        );

        header.entries[0] = ColumnRegionEntry::empty();
        assert_eq!(
            header.find_free_sectors(1, FIRST_DATA_SECTOR + 2),
            FIRST_DATA_SECTOR
        );
    }
}
