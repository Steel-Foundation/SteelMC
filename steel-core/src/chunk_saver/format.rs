//! Data structures for the chunk persistence format.
//!
//! ## Format Overview
//!
//! Region files use a page-aligned sector-based format with a fixed header for fast random access:
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────┐
//! │ Sector 0 (4KB): File Header                                 │
//! │   Magic (4 bytes): "STLR" / "STLE" / "STLP"                 │
//! │   Version (2 bytes): u16                                    │
//! │   Sector size (2 bytes): u16 (4096 chunks, 512 columns)     │
//! │   Reserved (4088 bytes): zero padding                       │
//! ├─────────────────────────────────────────────────────────────┤
//! │ Sectors 1..=4 (16KB, page-aligned at offset 4096):          │
//! │   Location table: 1024 entries × 16 bytes                   │
//! │   Each entry: offset (u32) + size (u32) +                   │
//! │               last_modified (u32) + flags (u32)             │
//! ├─────────────────────────────────────────────────────────────┤
//! │ Payload data in `sector_size`-aligned sectors (zstd+xxhash) │
//! │   [compressed payload padded to `sector_size` boundary]     │
//! │   ...                                                       │
//! └─────────────────────────────────────────────────────────────┘
//! ```
//!
//! ## Design
//!
//! Each chunk stores its own block state and biome palettes, making chunks
//! self-contained and avoiding expensive region-wide table rebuilds.
//!
//! Block data uses power-of-2 bit packing (1, 2, 4, 8, 16 bits) to avoid entries
//! spanning u64 boundaries.

use std::io;

use glam::IVec3;
use wincode::{SchemaRead, SchemaWrite};

use steel_utils::{BoundingBox, Identifier, PackedChunkPos};

use crate::chunk::status::ChunkStatus;

/// Magic bytes for region file identification: "STLR" (Steel Region)
pub const REGION_MAGIC: [u8; 4] = *b"STLR";

/// Current format version. Increment when making breaking changes.
/// v3: Added entity persistence (`PersistentEntity`).
/// v4: Added scheduled tick persistence (`PersistentTick`).
/// v5: Added heightmap persistence (`PersistentHeightmap`).
/// v6: Added structure start and structure reference persistence.
/// v7: Added POI persistence (`PersistentPoi`).
/// v8: Added typed jigsaw piece-state persistence.
/// v9: Added proto chunk carving mask persistence and typed packed chunk references.
/// v10: Added template piece clip and postprocess persistence.
/// v11: Added template piece placement adjustment persistence.
/// v12: Added igloo template marker, placement adjustment, and postprocess persistence.
/// v13: Split template processor persistence and added ruined-portal processors.
/// v14: Added buried treasure procedural piece persistence.
/// v15: Added procedural structure-piece payload persistence.
/// v16: Added entity fall distance persistence.
/// v17: Added entity `NoGravity` persistence.
/// v18: Added entity `Invulnerable` persistence.
/// v19: Added shared entity save-data persistence.
/// v20: Added chunk-owned light section persistence.
/// v21: Matched vanilla scheduled-tick persistence by rebuilding sub-tick order on load.
/// v22: Preserve Vanilla pending `DUMMY` block entities across chunk stages.
/// v23: Replaced Noise, Surface, and Carvers with Terrain status; removed persisted carving masks.
/// v24: Added chunk inhabited-time persistence.
/// v25: Moved POI persistence to a dedicated column store.
/// v26: Moved Full-chunk runtime entity persistence to a dedicated entity column store,
///      page-aligned the 16-byte unified region table at offset 4096 with per-store sector
///      size in Sector 0, and enabled zstd frame checksums.
pub const FORMAT_VERSION: u16 = 26;

/// Number of chunks per region side (32×32 = 1024 chunks per region).
pub const REGION_SIZE: usize = 32;

/// Total chunks in a region.
pub const CHUNKS_PER_REGION: usize = REGION_SIZE * REGION_SIZE;

/// Number of blocks per section side (16×16×16 = 4096 blocks per section).
pub const SECTION_SIZE: usize = 16;

/// Total blocks in a section.
pub const BLOCKS_PER_SECTION: usize = SECTION_SIZE * SECTION_SIZE * SECTION_SIZE;

/// Number of biome cells per section side (4×4×4 = 64 biomes per section).
pub const BIOME_SIZE: usize = 4;

/// Total biome cells in a section.
pub const BIOMES_PER_SECTION: usize = BIOME_SIZE * BIOME_SIZE * BIOME_SIZE;

/// Sector size in bytes for terrain chunk regions (4KB, matches disk physical pages).
pub const CHUNK_SECTOR_SIZE: usize = 4096;

/// Alias for terrain chunk sector size (4KB).
pub const SECTOR_SIZE: usize = CHUNK_SECTOR_SIZE;

/// Sector size in bytes for entity and POI column sidecar regions (512B).
pub const COLUMN_SECTOR_SIZE: usize = 512;

/// Size of the Sector-0 file header (4KB page: magic, version, sector size, reserved).
pub const REGION_FILE_HEADER_SIZE: usize = 4096;

/// Size of one unified location table entry in bytes.
pub const REGION_ENTRY_SIZE: usize = 16;

/// Byte offset of the page-aligned location table (start of Sector 1).
pub const REGION_TABLE_OFFSET: usize = REGION_FILE_HEADER_SIZE;

/// Size of the location table (1024 entries × 16 bytes = 16KB = 4 OS pages).
pub const REGION_TABLE_SIZE: usize = CHUNKS_PER_REGION * REGION_ENTRY_SIZE;

/// Byte offset where payload data sectors begin (4KB + 16KB = 20KB).
pub const REGION_HEADER_END: usize = REGION_TABLE_OFFSET + REGION_TABLE_SIZE;

/// Returns the first data sector index for a validated power-of-2 `sector_size` that divides
/// `REGION_HEADER_END` (5 for 4096-byte sectors, 40 for 512-byte sectors).
#[must_use]
pub const fn first_data_sector(sector_size: usize) -> u32 {
    (REGION_HEADER_END / sector_size) as u32
}

/// First sector where terrain chunk data can be stored (sector 5 for 4KB sectors).
pub const FIRST_DATA_SECTOR: u32 = first_data_sector(CHUNK_SECTOR_SIZE);

/// Maximum compressed payload size in bytes (16 MiB).
pub const MAX_CHUNK_SIZE: usize = 16 * 1024 * 1024;

/// Low 8 bits of `RegionEntry::flags` hold the persisted `ChunkStatus` index for chunk regions.
pub const CHUNK_STATUS_FLAG_MASK: u32 = 0xFF;

/// Flag bit indicating a saved terrain chunk contains at least one valid structure start.
pub const CHUNK_FLAG_HAS_STRUCTURES: u32 = 1 << 8;

/// All flag bits currently defined for terrain chunk entries.
pub const CHUNK_KNOWN_FLAGS_MASK: u32 = CHUNK_STATUS_FLAG_MASK | CHUNK_FLAG_HAS_STRUCTURES;

/// Unified entry in a region file's 1024-slot location table.
///
/// Layout (16 bytes total, little-endian):
/// - `sector_offset`: `u32` — sector offset from start of file (0 = absent)
/// - `size_bytes`: `u32` — compressed payload size in bytes (up to `MAX_CHUNK_SIZE`)
/// - `last_modified`: `u32` — Unix timestamp in seconds (0 = unset)
/// - `flags`: `u32` — store-specific flags (for chunks: status in low byte + feature bits)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct RegionEntry {
    /// Sector offset from start of file. 0 means entry does not exist.
    pub sector_offset: u32,
    /// Size of compressed payload in bytes.
    pub size_bytes: u32,
    /// Unix timestamp of last modification in seconds.
    pub last_modified: u32,
    /// Store-specific flags.
    pub flags: u32,
}

impl RegionEntry {
    /// Creates a new populated entry.
    #[must_use]
    pub const fn new(sector_offset: u32, size_bytes: u32, last_modified: u32, flags: u32) -> Self {
        Self {
            sector_offset,
            size_bytes,
            last_modified,
            flags,
        }
    }

    /// Creates an empty/absent entry.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            sector_offset: 0,
            size_bytes: 0,
            last_modified: 0,
            flags: 0,
        }
    }

    /// Encodes terrain chunk status and metadata bits into `flags`.
    #[must_use]
    pub const fn chunk_flags(status: ChunkStatus, has_structures: bool) -> u32 {
        let base = status.get_index() as u32;
        if has_structures {
            base | CHUNK_FLAG_HAS_STRUCTURES
        } else {
            base
        }
    }

    /// Returns whether this entry points to a stored payload.
    #[must_use]
    pub const fn exists(self) -> bool {
        self.sector_offset != 0
    }

    /// Decodes the persisted `ChunkStatus` from a terrain chunk entry.
    #[must_use]
    pub const fn chunk_status(self) -> Option<ChunkStatus> {
        if !self.exists() {
            return Some(ChunkStatus::Empty);
        }
        if self.flags & !CHUNK_KNOWN_FLAGS_MASK != 0 {
            return None;
        }
        ChunkStatus::from_index((self.flags & CHUNK_STATUS_FLAG_MASK) as usize)
    }

    /// Returns whether a terrain chunk entry recorded at least one valid structure start.
    #[must_use]
    pub const fn has_structures(self) -> bool {
        self.flags & CHUNK_FLAG_HAS_STRUCTURES != 0
    }

    /// Calculates the number of `sector_size`-byte sectors this payload occupies.
    #[must_use]
    pub const fn sector_count(self, sector_size: usize) -> u32 {
        if self.size_bytes == 0 {
            0
        } else {
            (self.size_bytes as usize).div_ceil(sector_size) as u32
        }
    }

    /// Serializes to 16 little-endian bytes.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; REGION_ENTRY_SIZE] {
        let offset = self.sector_offset.to_le_bytes();
        let size = self.size_bytes.to_le_bytes();
        let modified = self.last_modified.to_le_bytes();
        let flags = self.flags.to_le_bytes();
        [
            offset[0],
            offset[1],
            offset[2],
            offset[3],
            size[0],
            size[1],
            size[2],
            size[3],
            modified[0],
            modified[1],
            modified[2],
            modified[3],
            flags[0],
            flags[1],
            flags[2],
            flags[3],
        ]
    }

    /// Deserializes from 16 little-endian bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; REGION_ENTRY_SIZE]) -> Self {
        Self {
            sector_offset: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            size_bytes: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            last_modified: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            flags: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        }
    }
}

/// 1024-entry region location table.
#[derive(Clone)]
pub struct RegionTable {
    /// Location entries (1024 = 32×32).
    pub entries: Box<[RegionEntry; CHUNKS_PER_REGION]>,
}

impl RegionTable {
    /// Creates an empty location table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Box::new([RegionEntry::empty(); CHUNKS_PER_REGION]),
        }
    }

    /// Gets the local index for a chunk position within this region.
    #[must_use]
    pub const fn chunk_index(local_x: usize, local_z: usize) -> usize {
        debug_assert!(local_x < REGION_SIZE);
        debug_assert!(local_z < REGION_SIZE);
        local_z * REGION_SIZE + local_x
    }

    /// Converts a chunk index back to local coordinates.
    #[must_use]
    pub const fn index_to_local(index: usize) -> (usize, usize) {
        debug_assert!(index < CHUNKS_PER_REGION);
        (index % REGION_SIZE, index / REGION_SIZE)
    }

    /// Serializes the entire location table to bytes.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(REGION_TABLE_SIZE);
        for entry in &self.entries {
            bytes.extend_from_slice(&entry.to_bytes());
        }
        bytes
    }

    /// Deserializes the location table from bytes.
    ///
    /// # Panics
    /// Panics if `bytes.len() != REGION_TABLE_SIZE`.
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        assert_eq!(bytes.len(), REGION_TABLE_SIZE);
        let mut entries = Box::new([RegionEntry::empty(); CHUNKS_PER_REGION]);
        for (i, &chunk) in bytes.as_chunks::<REGION_ENTRY_SIZE>().0.iter().enumerate() {
            entries[i] = RegionEntry::from_bytes(chunk);
        }
        Self { entries }
    }

    /// Finds a contiguous range of free sectors that does not overlap any live allocation in
    /// `self` or in `committed` (preserving copy-on-write crash safety until header flush).
    ///
    /// Reuses gaps and trailing freed sectors without skipping past EOF.
    #[must_use]
    pub fn find_free_sectors(
        &self,
        committed: &Self,
        sectors_needed: u32,
        sector_size: usize,
    ) -> Option<u32> {
        let first_sector = first_data_sector(sector_size);
        if sectors_needed == 0 {
            return Some(first_sector);
        }

        let mut used_ranges: Vec<(u32, u32)> = Vec::new();
        for (&current, &on_disk) in self.entries.iter().zip(committed.entries.iter()) {
            if current.exists() {
                let end = current
                    .sector_offset
                    .checked_add(current.sector_count(sector_size))?;
                used_ranges.push((current.sector_offset, end));
            }
            if on_disk.exists() && on_disk != current {
                let end = on_disk
                    .sector_offset
                    .checked_add(on_disk.sector_count(sector_size))?;
                used_ranges.push((on_disk.sector_offset, end));
            }
        }
        used_ranges.sort_unstable_by_key(|r| r.0);

        let mut current_sector = first_sector;
        for (start, end) in used_ranges {
            let needed_end = current_sector.checked_add(sectors_needed)?;
            if start >= needed_end {
                return Some(current_sector);
            }
            current_sector = current_sector.max(end);
        }

        current_sector.checked_add(sectors_needed)?;
        Some(current_sector)
    }

    /// Returns the exclusive end sector of the highest live entry, or `first_data_sector`.
    #[must_use]
    pub fn max_end_sector(&self, sector_size: usize) -> u32 {
        let first_sector = first_data_sector(sector_size);
        self.entries
            .iter()
            .filter(|e| e.exists())
            .filter_map(|e| e.sector_offset.checked_add(e.sector_count(sector_size)))
            .max()
            .unwrap_or(first_sector)
            .max(first_sector)
    }

    /// Validates all entries against `file_sectors` and checks for overlapping allocations in
    /// O(K log K) time and fixed O(K) space (K ≤ 1024).
    ///
    /// Returns whether any free gap exists before `file_sectors`.
    pub fn validate_entries(
        &self,
        file_sectors: u32,
        sector_size: usize,
        mut validate_flags: impl FnMut(usize, RegionEntry) -> io::Result<()>,
    ) -> io::Result<bool> {
        let first_sector = first_data_sector(sector_size);
        let mut ranges: Vec<(u32, u32, usize)> = Vec::new();

        for (index, &entry) in self.entries.iter().enumerate() {
            if !entry.exists() {
                continue;
            }
            if entry.sector_offset < first_sector
                || entry.size_bytes == 0
                || entry.size_bytes as usize > MAX_CHUNK_SIZE
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("region entry {index} has an invalid allocation"),
                ));
            }
            validate_flags(index, entry)?;
            let Some(end_sector) = entry
                .sector_offset
                .checked_add(entry.sector_count(sector_size))
            else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("region entry {index} sector range overflowed"),
                ));
            };
            if end_sector > file_sectors {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "region entry {index} ends at sector {end_sector}, past region end {file_sectors}"
                    ),
                ));
            }
            ranges.push((entry.sector_offset, end_sector, index));
        }

        ranges.sort_unstable_by_key(|&(start, _, _)| start);
        let mut has_free_gaps = false;
        let mut cursor = first_sector;
        for (start, end, index) in ranges {
            if start < cursor {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("region entry {index} overlaps another allocation"),
                ));
            }
            if start > cursor {
                has_free_gaps = true;
            }
            cursor = end;
        }
        if cursor < file_sectors {
            has_free_gaps = true;
        }

        Ok(has_free_gaps)
    }
}

impl Default for RegionTable {
    fn default() -> Self {
        Self::new()
    }
}

/// A block state with its identifier and properties.
#[derive(SchemaWrite, SchemaRead, Clone, PartialEq, Eq, Hash, Debug)]
pub struct PersistentBlockState<'a> {
    /// Block identifier (e.g., "`minecraft:oak_stairs`").
    pub name: Identifier,
    /// Block properties as key-value pairs (e.g., [("facing", "north")]).
    pub properties: Vec<(&'a str, &'a str)>,
}

/// A heightmap stored with a chunk.
///
/// Height values are stored relative to `min_y` (same as the runtime `Heightmap`).
/// Type discriminants: 0=WorldSurface, 1=MotionBlocking, 2=MotionBlockingNoLeaves, 3=OceanFloor,
/// 4=WorldSurfaceWg, 5=OceanFloorWg.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentHeightmap {
    /// Heightmap type discriminant.
    pub heightmap_type: u8,
    /// 256 height values (one per column), stored relative to `min_y`.
    pub data: Vec<u16>,
}

/// Chunk-owned light data stored with a chunk.
#[derive(SchemaWrite, SchemaRead, Default)]
pub struct PersistentLightData {
    /// Block-light sections indexed by light-section index.
    pub block: Vec<PersistentLightSection>,
    /// Sky-light sections indexed by light-section index.
    pub sky: Vec<PersistentLightSection>,
}

/// One persisted chunk-owned light section.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentLightSection {
    /// Present zero-filled section without backing bytes.
    Uninitialized {
        /// Index in the chunk's padded light-section array.
        section_index: u32,
    },
    /// Visible initialized light bytes.
    Initialized {
        /// Index in the chunk's padded light-section array.
        section_index: u32,
        /// Packed 4-bit light values.
        data: Vec<u8>,
    },
    /// Initialized bytes hidden from vanilla packet conversion.
    Internal {
        /// Index in the chunk's padded light-section array.
        section_index: u32,
        /// Packed 4-bit light values.
        data: Vec<u8>,
    },
}

impl PersistentLightSection {
    /// Returns the padded light-section index.
    #[must_use]
    pub const fn section_index(&self) -> u32 {
        match self {
            Self::Uninitialized { section_index }
            | Self::Initialized { section_index, .. }
            | Self::Internal { section_index, .. } => *section_index,
        }
    }
}

/// A persistent chunk containing sections and metadata.
///
/// Each chunk stores its own block state and biome palettes, making it
/// self-contained. Sections reference indices into these chunk-level palettes.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentChunk<'a> {
    /// Unix timestamp of last modification.
    pub last_modified: u32,
    /// Game ticks this chunk spent as a natural-spawn candidate.
    pub inhabited_time: i64,
    /// Block states used in this chunk. Sections reference indices into this.
    pub block_states: Vec<PersistentBlockState<'a>>,
    /// Biomes used in this chunk. Sections reference indices into this.
    pub biomes: Vec<Identifier>,
    /// Vertical sections (typically 24 for -64 to 319).
    pub sections: Vec<PersistentSection>,
    /// Block entities (chests, signs, etc.).
    pub block_entities: Vec<PersistentBlockEntity>,
    /// Proto-chunk worldgen entities (empty for Full chunks; runtime entities live in `entities/`).
    pub entities: Vec<PersistentEntity>,
    /// Scheduled block ticks pending in this chunk.
    pub block_ticks: Vec<PersistentTick>,
    /// Scheduled fluid ticks pending in this chunk.
    pub fluid_ticks: Vec<PersistentTick>,
    /// Materialized heightmaps allowed by the chunk's persisted status.
    pub heightmaps: Vec<PersistentHeightmap>,
    /// Chunk-owned light sections.
    pub light: PersistentLightData,
    /// Pending postprocessing offsets grouped by section index.
    pub postprocessing: Vec<Vec<u16>>,
    /// Structure starts originating in this chunk.
    pub structure_starts: Vec<PersistentStructureStart>,
    /// References to structures from nearby origin chunks.
    pub structure_references: Vec<PersistentStructureReference>,
}

/// A 16×16×16 section of a chunk.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentSection {
    /// All blocks are the same type.
    Homogeneous {
        /// Index into chunk's `block_states` palette.
        block_state: u16,
        /// Biome data for this section.
        biomes: PersistentBiomeData,
    },
    /// Multiple block types present.
    Heterogeneous {
        /// Section-local palette: indices into chunk's `block_states` palette.
        palette: Vec<u16>,
        /// Bits per entry (1, 2, 4, 8, or 16).
        bits_per_entry: u8,
        /// Packed block indices into section-local palette. 4096 entries.
        block_data: Box<[u64]>,
        /// Biome data for this section.
        biomes: PersistentBiomeData,
    },
}

/// Biome data for a section (4×4×4 = 64 cells).
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentBiomeData {
    /// All 64 biome cells are the same.
    Homogeneous {
        /// Index into chunk's `biomes` palette.
        biome: u16,
    },
    /// Multiple biomes present.
    Heterogeneous {
        /// Section-local palette: indices into chunk's `biomes` palette.
        palette: Vec<u16>,
        /// Bits per entry (1, 2, 4, or 8).
        bits_per_entry: u8,
        /// Packed biome indices into section-local palette. 64 entries.
        biome_data: Box<[u64]>,
    },
}

/// A block entity (tile entity) stored with a chunk.
///
/// Block entities are serialized with their type and NBT data.
/// The NBT data is stored as raw bytes (simdnbt binary format).
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentBlockEntity {
    /// Relative X position within chunk (0-15).
    pub x: u8,
    /// Absolute Y position (world height).
    pub y: i16,
    /// Relative Z position within chunk (0-15).
    pub z: u8,
    /// Block entity type identifier, or `None` for Vanilla's pending `DUMMY` marker.
    pub entity_type: Option<Identifier>,
    /// Serialized NBT data (simdnbt binary format).
    /// Contains entity-specific data and stored components without type/position metadata.
    pub nbt_data: Vec<u8>,
}

/// A serialized entity record used by entity columns, proto chunks, and player payloads.
///
/// Base entity fields are stored directly; type-specific data is in `nbt_data`.
#[derive(Debug, Clone, SchemaWrite, SchemaRead)]
pub struct PersistentEntity {
    /// Entity type identifier (e.g., "minecraft:item").
    pub entity_type: Identifier,
    /// Persistent UUID (16 bytes).
    pub uuid: [u8; 16],
    /// Position (x, y, z) in absolute world coordinates.
    pub pos: [f64; 3],
    /// Velocity (x, y, z) in blocks per tick.
    pub motion: [f64; 3],
    /// Rotation (yaw, pitch) in degrees.
    pub rotation: [f32; 2],
    /// Accumulated vanilla fall distance.
    pub fall_distance: f64,
    /// Remaining fire duration, in ticks.
    pub remaining_fire_ticks: i32,
    /// Synchronized vanilla `TicksFrozen`.
    pub ticks_frozen: i32,
    /// Whether the entity is currently standing in powder snow.
    pub is_in_powder_snow: bool,
    /// Whether the entity was standing in powder snow last tick.
    pub was_in_powder_snow: bool,
    /// Whether the entity renders as on fire regardless of actual fire ticks.
    pub has_visual_fire: bool,
    /// Whether entity is on ground.
    pub on_ground: bool,
    /// Shared vanilla `NoGravity` flag.
    pub no_gravity: bool,
    /// Shared vanilla `Invulnerable` flag.
    pub invulnerable: bool,
    /// Synchronized vanilla `Air` value.
    pub air_supply: i32,
    /// Vanilla dimension-change portal cooldown.
    pub portal_cooldown: i32,
    /// Optional vanilla custom name stored as a root compound containing `CustomName`.
    pub custom_name_nbt: Vec<u8>,
    /// Synchronized vanilla custom-name visibility flag.
    pub custom_name_visible: bool,
    /// Synchronized vanilla silent flag.
    pub silent: bool,
    /// Server-owned vanilla glowing tag.
    pub glowing: bool,
    /// Vanilla scoreboard tags.
    pub tags: Vec<String>,
    /// Vanilla custom data compound.
    pub custom_data_nbt: Vec<u8>,
    /// Type-specific NBT data from `save_additional`.
    pub nbt_data: Vec<u8>,
    /// Direct passengers nested under this entity.
    pub passengers: Vec<PersistentEntity>,
}

/// A scheduled tick stored with a chunk.
///
/// Stores the tick's position relative to the chunk, its remaining delay,
/// priority, and the block/fluid identifier. Sub-tick order is rebuilt on load.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentTick {
    /// Relative X position within chunk (0-15).
    pub x: u8,
    /// Absolute Y position (world height).
    pub y: i16,
    /// Relative Z position within chunk (0-15).
    pub z: u8,
    /// Remaining delay in game ticks until this tick fires.
    pub delay: i32,
    /// Tick priority as `i8` (maps to `TickPriority` enum, -3 to 3).
    pub priority: i8,
    /// Block or fluid identifier (e.g., "`minecraft:stone_button`").
    pub tick_type: Identifier,
}

/// A structure start stored with a chunk.
///
/// Only valid structure starts (those with at least one piece) are stored.
/// Vanilla's `INVALID_START` sentinel is represented by absence from the vec.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentStructureStart {
    /// Structure type identifier (e.g., "minecraft:village").
    pub structure: Identifier,
    /// Origin chunk X coordinate.
    pub chunk_x: i32,
    /// Origin chunk Z coordinate.
    pub chunk_z: i32,
    /// Number of chunks referencing this structure start.
    pub references: i32,
    /// The pieces composing this structure.
    pub pieces: Vec<PersistentStructurePiece>,
}

/// A structure bounding box stored as six scalar coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, SchemaWrite, SchemaRead)]
pub struct PersistentBoundingBox {
    /// Minimum X coordinate.
    pub min_x: i32,
    /// Minimum Y coordinate.
    pub min_y: i32,
    /// Minimum Z coordinate.
    pub min_z: i32,
    /// Maximum X coordinate.
    pub max_x: i32,
    /// Maximum Y coordinate.
    pub max_y: i32,
    /// Maximum Z coordinate.
    pub max_z: i32,
}

impl PersistentBoundingBox {
    /// Converts a runtime bounding box to its persistent representation.
    #[must_use]
    pub const fn from_bounding_box(bounding_box: BoundingBox) -> Self {
        Self {
            min_x: bounding_box.min_x(),
            min_y: bounding_box.min_y(),
            min_z: bounding_box.min_z(),
            max_x: bounding_box.max_x(),
            max_y: bounding_box.max_y(),
            max_z: bounding_box.max_z(),
        }
    }

    /// Converts this persistent representation to a runtime bounding box.
    #[must_use]
    pub const fn to_bounding_box(self) -> BoundingBox {
        BoundingBox::new(
            IVec3::new(self.min_x, self.min_y, self.min_z),
            IVec3::new(self.max_x, self.max_y, self.max_z),
        )
    }
}

/// A structure piece stored with a chunk.
///
/// Common fields are stored directly; type-specific placement data is in
/// `payload`.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentStructurePiece {
    /// Piece type identifier (e.g., "minecraft:jigsaw").
    pub piece_type: Identifier,
    /// Bounding box of this piece in world coordinates.
    pub bounding_box: PersistentBoundingBox,
    /// Generation depth in the piece tree.
    pub gen_depth: i32,
    /// 2D direction orientation (-1 = none, 0-3 = south/west/north/east).
    pub orientation: i8,
    /// Type-specific structure piece placement data.
    pub payload: PersistentStructurePiecePayload,
    /// Offset from piece minY to terrain ground level.
    pub ground_level_delta: i32,
    /// Projection mode: -1 = none, 0 = rigid, 1 = terrain matching.
    pub projection: i8,
    /// Jigsaw junctions used by terrain adaptation.
    pub junctions: Vec<PersistentJigsawJunction>,
}

/// Persisted type-specific structure piece placement data.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentStructurePiecePayload {
    /// Jigsaw pool piece payload.
    Jigsaw(PersistentJigsawPieceData),
    /// Template-backed non-jigsaw payload.
    Template(PersistentTemplatePieceData),
    /// Procedural family payload.
    Procedural(PersistentProceduralPieceData),
}

/// Steel-native persistent state for a jigsaw pool piece.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentJigsawPieceData {
    /// Selected pool element.
    pub pool_element: PersistentPoolElement,
    /// World-space template origin.
    pub position: [i32; 3],
    /// Rotation: 0=none, `1=clockwise_90`, `2=clockwise_180`, `3=counterclockwise_90`.
    pub rotation: i8,
    /// Liquid settings: `0=apply_waterlogging`, `1=ignore_waterlogging`.
    pub liquid_settings: i8,
}

/// Persisted template-backed non-jigsaw piece data.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentTemplatePieceData {
    /// Structure template identifier.
    pub template_id: Identifier,
    /// World-space template origin.
    pub template_position: [i32; 3],
    /// Rotation: 0=none, `1=clockwise_90`, `2=clockwise_180`, `3=counterclockwise_90`.
    pub rotation: i8,
    /// Mirror: `0=none`, `1=front_back`, `2=left_right`.
    pub mirror: i8,
    /// Rotation pivot in template-local block coordinates.
    pub rotation_pivot: [i32; 3],
    /// Early block-ignore processor: `0=none`, `1=structure_block`, `2=structure_and_air`.
    pub block_ignore: i8,
    /// Late block-ignore processor: `0=none`, `1=structure_block`, `2=structure_and_air`.
    pub late_block_ignore: i8,
    /// Processors applied during block placement.
    pub processors: PersistentTemplateProcessorList,
    /// Liquid settings: `0=apply_waterlogging`, `1=ignore_waterlogging`.
    pub liquid_settings: i8,
    /// Marker handling:
    /// `0=ignore`, `1=data_markers`, `2=shipwreck`, `3=igloo`,
    /// `4=ocean_ruin_small`, `5=ocean_ruin_large`, `6=end_city`, `7=woodland_mansion`.
    pub marker_handling: i8,
    /// Family-specific position adjustment before template block placement.
    pub placement_adjustment: PersistentTemplatePlacementAdjustment,
    /// Placement clip: `0=center_chunk`, `1=center_chunk_expanded_to_template`,
    /// `2=center_chunk_contains_template_center_expanded_to_template`.
    pub placement_clip: i8,
    /// Postprocess: `0=none`, `1=nether_fossil`, `2=igloo_top`, `3=ruined_portal`.
    pub post_process: i8,
}

/// Persisted processors for template-backed non-jigsaw pieces.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentTemplateProcessorList {
    /// Direct empty processor list.
    Empty,
    /// Registry-backed processor list.
    Registry(Identifier),
    /// Vanilla's hardcoded ocean-ruin processor sequence.
    OceanRuin {
        /// Ocean ruin biome temperature: 0=warm, 1=cold.
        biome_temp: i8,
        /// Block-rot integrity.
        integrity: f32,
    },
    /// Vanilla's hardcoded ruined-portal processor sequence.
    RuinedPortal {
        /// Ruined-portal vertical placement.
        vertical_placement: i8,
        /// Whether cold lava/aging behavior is active.
        cold: bool,
        /// Block age processor mossiness.
        mossiness: f32,
        /// Whether structure air is preserved.
        air_pocket: bool,
        /// Whether netherrack can grow leaves.
        overgrown: bool,
        /// Whether vines can be added.
        vines: bool,
        /// Whether blackstone replacement is active.
        replace_with_blackstone: bool,
    },
}

/// Persisted template position adjustment.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentTemplatePlacementAdjustment {
    /// Place at the persisted template position.
    None,
    /// Shipwreck height adjustment state.
    Shipwreck {
        /// Whether this is the beached shipwreck variant.
        is_beached: bool,
        /// Whether the piece's terrain-based height adjustment has run.
        height_adjusted: bool,
    },
    /// Igloo per-placement height adjustment.
    Igloo {
        /// Vanilla template offset for this igloo piece.
        template_offset: [i32; 3],
    },
    /// Ocean ruin terrain height adjustment.
    OceanRuin,
}

/// Persisted procedural piece data.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentProceduralPieceData {
    /// Procedural family whose placement state has not been captured yet.
    Unimplemented,
    /// Buried treasure chest placement.
    BuriedTreasure,
    /// Desert pyramid piece payload.
    DesertPyramid(PersistentDesertPyramidPieceData),
    /// Jungle temple piece payload.
    JungleTemple(PersistentJungleTemplePieceData),
    /// Mineshaft room/corridor/crossing/stairs payload.
    Mineshaft(PersistentMineshaftPieceData),
    /// Nether fortress bridge/castle payload.
    NetherFortress(PersistentNetherFortressPieceData),
    /// Ocean monument building payload.
    OceanMonument(PersistentOceanMonumentPieceData),
    /// Stronghold recursive piece payload.
    Stronghold(PersistentStrongholdPieceData),
    /// Swamp hut piece payload.
    SwampHut(PersistentSwampHutPieceData),
}

/// Persisted stronghold door variant.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentStrongholdSmallDoorType {
    /// Three-block cave-air opening.
    Opening,
    /// Oak door framed by stone bricks.
    WoodDoor,
    /// Iron-bar grate opening.
    Grates,
    /// Iron door with stone buttons.
    IronDoor,
}

/// Persisted piece-specific stronghold data.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentStrongholdPieceData {
    /// Straight corridor with optional side exits.
    Straight {
        /// Door type generated at this piece's entrance.
        entry_door: PersistentStrongholdSmallDoorType,
        /// Whether a corridor branches left from this piece.
        left_child: bool,
        /// Whether a corridor branches right from this piece.
        right_child: bool,
    },
    /// Prison hall.
    PrisonHall {
        /// Door type generated at this piece's entrance.
        entry_door: PersistentStrongholdSmallDoorType,
    },
    /// Left turn.
    LeftTurn {
        /// Door type generated at this piece's entrance.
        entry_door: PersistentStrongholdSmallDoorType,
    },
    /// Right turn.
    RightTurn {
        /// Door type generated at this piece's entrance.
        entry_door: PersistentStrongholdSmallDoorType,
    },
    /// Room crossing with one of five vanilla decorations.
    RoomCrossing {
        /// Door type generated at this piece's entrance.
        entry_door: PersistentStrongholdSmallDoorType,
        /// Index selecting this room's decoration variant.
        crossing_type: i32,
    },
    /// Straight stair corridor.
    StraightStairsDown {
        /// Door type generated at this piece's entrance.
        entry_door: PersistentStrongholdSmallDoorType,
    },
    /// Descending stairs, including the source/start piece.
    StairsDown {
        /// Door type generated at this piece's entrance.
        entry_door: PersistentStrongholdSmallDoorType,
        /// Whether this is the stronghold's starting piece.
        is_source: bool,
    },
    /// Five-way crossing with low/high side exits.
    FiveCrossing {
        /// Door type generated at this piece's entrance.
        entry_door: PersistentStrongholdSmallDoorType,
        /// Whether the crossing has a low-level opening on the left.
        left_low: bool,
        /// Whether the crossing has a high-level opening on the left.
        left_high: bool,
        /// Whether the crossing has a low-level opening on the right.
        right_low: bool,
        /// Whether the crossing has a high-level opening on the right.
        right_high: bool,
    },
    /// Corridor containing a loot chest.
    ChestCorridor {
        /// Door type generated at this piece's entrance.
        entry_door: PersistentStrongholdSmallDoorType,
        /// Whether the loot chest has already been placed.
        has_placed_chest: bool,
    },
    /// Library room.
    Library {
        /// Door type generated at this piece's entrance.
        entry_door: PersistentStrongholdSmallDoorType,
        /// Whether the library uses the two-story variant.
        is_tall: bool,
    },
    /// End portal room.
    PortalRoom {
        /// Whether the room's silverfish spawner has already been placed.
        has_placed_spawner: bool,
    },
    /// Collision filler corridor.
    FillerCorridor {
        /// Length of the filler corridor along its connecting axis.
        steps: i32,
    },
}

/// Persisted piece-specific nether fortress data.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentNetherFortressPieceData {
    /// Bridge crossing piece.
    BridgeCrossing,
    /// Dead-end bridge filler piece.
    BridgeEndFiller {
        /// Seed for this piece's own RNG, used to vary the filler pattern.
        self_seed: i32,
    },
    /// Straight bridge segment.
    BridgeStraight,
    /// Castle corridor stair segment.
    CastleCorridorStairs,
    /// Castle corridor T balcony segment.
    CastleCorridorTBalcony,
    /// Castle entrance room.
    CastleEntrance,
    /// Small castle corridor crossing.
    CastleSmallCorridorCrossing,
    /// Small castle corridor left turn.
    CastleSmallCorridorLeftTurn {
        /// Whether this corridor still needs a loot chest placed.
        is_needing_chest: bool,
    },
    /// Small straight castle corridor.
    CastleSmallCorridor,
    /// Small castle corridor right turn.
    CastleSmallCorridorRightTurn {
        /// Whether this corridor still needs a loot chest placed.
        is_needing_chest: bool,
    },
    /// Nether-wart stair room.
    CastleStalkRoom,
    /// Blaze-spawner throne room.
    MonsterThrone {
        /// Whether the throne room's blaze spawner has already been placed.
        has_placed_spawner: bool,
    },
    /// Bridge room crossing.
    RoomCrossing,
    /// Bridge stair room.
    StairsRoom,
}

/// Persisted desert pyramid piece payload.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentDesertPyramidPieceData {
    /// Vanilla `ScatteredFeaturePiece.heightPosition`; -1 means not height-adjusted yet.
    pub height_position: i32,
    /// Chest placement flags ordered by `Direction.get2DDataValue`.
    pub has_placed_chest: [bool; 4],
}

/// Persisted jungle temple piece payload.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentJungleTemplePieceData {
    /// Vanilla `ScatteredFeaturePiece.heightPosition`; -1 means not height-adjusted yet.
    pub height_position: i32,
    /// Whether the main chest has already been placed.
    pub placed_main_chest: bool,
    /// Whether the hidden chest has already been placed.
    pub placed_hidden_chest: bool,
    /// Whether the first arrow-dispenser trap has already been placed.
    pub placed_trap1: bool,
    /// Whether the second arrow-dispenser trap has already been placed.
    pub placed_trap2: bool,
}

/// Persisted mineshaft piece payload.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentMineshaftPieceData {
    /// Mineshaft type: 0=normal, 1=mesa.
    pub mineshaft_type: i8,
    /// Piece-specific mineshaft data.
    pub kind: PersistentMineshaftPieceKind,
}

/// Persisted piece-specific mineshaft data.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentMineshaftPieceKind {
    /// Start room.
    Room {
        /// Child entrance boxes.
        child_entrance_boxes: Vec<PersistentBoundingBox>,
    },
    /// Horizontal corridor.
    Corridor {
        /// Whether rails can generate through this corridor.
        has_rails: bool,
        /// Whether this is a cobweb-heavy cave-spider corridor.
        spider_corridor: bool,
        /// Whether the cave-spider spawner has already been placed.
        has_placed_spider: bool,
        /// Number of five-block corridor sections.
        num_sections: i32,
    },
    /// Corridor crossing.
    Crossing {
        /// Direction: 0=south, 1=west, 2=north, 3=east.
        direction: i8,
        /// Whether the crossing has the upper floor.
        is_two_floored: bool,
    },
    /// Stair segment.
    Stairs,
}

/// Persisted swamp hut piece payload.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentSwampHutPieceData {
    /// Vanilla `ScatteredFeaturePiece.heightPosition`; -1 means not height-adjusted yet.
    pub height_position: i32,
    /// Whether the structure witch has already been spawned.
    pub spawned_witch: bool,
    /// Whether the structure black cat has already been spawned.
    pub spawned_cat: bool,
}

/// Persisted ocean monument building payload.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentOceanMonumentPieceData {
    /// Internal child pieces generated by vanilla `MonumentBuilding`.
    pub child_pieces: Vec<PersistentOceanMonumentChildPiece>,
}

/// Persisted internal ocean monument child piece.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentOceanMonumentChildPiece {
    /// World-space child bounding box after building-relative offset.
    pub bounding_box: PersistentBoundingBox,
    /// Child piece variant and variant-specific placement state.
    pub kind: PersistentOceanMonumentChildPieceKind,
}

/// Persisted ocean monument child piece variant.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentOceanMonumentChildPieceKind {
    /// `OceanMonumentEntryRoom`.
    EntryRoom {
        /// Source room snapshot.
        room: PersistentOceanMonumentRoomData,
    },
    /// `OceanMonumentCoreRoom`.
    CoreRoom,
    /// `OceanMonumentDoubleXRoom`.
    DoubleXRoom {
        /// Western room snapshot.
        west: PersistentOceanMonumentRoomData,
        /// Eastern room snapshot.
        east: PersistentOceanMonumentRoomData,
    },
    /// `OceanMonumentDoubleXYRoom`.
    DoubleXYRoom {
        /// Lower western room.
        west: PersistentOceanMonumentRoomData,
        /// Lower eastern room.
        east: PersistentOceanMonumentRoomData,
        /// Upper western room.
        west_up: PersistentOceanMonumentRoomData,
        /// Upper eastern room.
        east_up: PersistentOceanMonumentRoomData,
    },
    /// `OceanMonumentDoubleYRoom`.
    DoubleYRoom {
        /// Lower room.
        room: PersistentOceanMonumentRoomData,
        /// Upper room.
        above: PersistentOceanMonumentRoomData,
    },
    /// `OceanMonumentDoubleYZRoom`.
    DoubleYZRoom {
        /// Southern lower room.
        south: PersistentOceanMonumentRoomData,
        /// Northern lower room.
        north: PersistentOceanMonumentRoomData,
        /// Southern upper room.
        south_up: PersistentOceanMonumentRoomData,
        /// Northern upper room.
        north_up: PersistentOceanMonumentRoomData,
    },
    /// `OceanMonumentDoubleZRoom`.
    DoubleZRoom {
        /// Southern room.
        south: PersistentOceanMonumentRoomData,
        /// Northern room.
        north: PersistentOceanMonumentRoomData,
    },
    /// `OceanMonumentSimpleRoom`.
    SimpleRoom {
        /// Room snapshot.
        room: PersistentOceanMonumentRoomData,
        /// Index selecting this room's structural design variant.
        main_design: i32,
    },
    /// `OceanMonumentSimpleTopRoom`.
    SimpleTopRoom {
        /// Room snapshot.
        room: PersistentOceanMonumentRoomData,
    },
    /// `OceanMonumentWingRoom`.
    WingRoom {
        /// Index selecting this room's structural design variant.
        main_design: i32,
    },
    /// `OceanMonumentPenthouse`.
    Penthouse,
}

/// Persisted ocean monument room snapshot.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentOceanMonumentRoomData {
    /// Vanilla room index.
    pub index: i32,
    /// Vanilla `hasOpening`, ordered by `Direction.get3DDataValue`.
    pub has_opening: [bool; 6],
    /// Whether `connections[UP] != null`.
    pub has_up_connection: bool,
}

/// Persisted pool element selected during jigsaw assembly.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentPoolElement {
    /// Single structure template piece.
    Single {
        /// Template location.
        location: Identifier,
        /// Processors applied during block placement.
        processors: PersistentProcessorList,
        /// Projection mode: 0 = rigid, 1 = terrain matching.
        projection: i8,
    },
    /// Legacy single piece.
    LegacySingle {
        /// Template location.
        location: Identifier,
        /// Processors applied during block placement.
        processors: PersistentProcessorList,
        /// Projection mode: 0 = rigid, 1 = terrain matching.
        projection: i8,
    },
    /// Empty placeholder element.
    Empty,
    /// Placed feature element.
    Feature {
        /// Feature identifier.
        feature: Identifier,
        /// Projection mode: 0 = rigid, 1 = terrain matching.
        projection: i8,
    },
    /// Group of sub-elements.
    List {
        /// Sub-elements.
        elements: Vec<PersistentPoolElement>,
        /// Projection mode: 0 = rigid, 1 = terrain matching.
        projection: i8,
    },
}

/// Persisted processor list holder for single pool elements.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentProcessorList {
    /// Direct empty processor list.
    Empty,
    /// Registry-backed processor list.
    Registry(Identifier),
}

/// A persisted jigsaw junction used by Beardifier terrain adaptation.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentJigsawJunction {
    /// World X.
    pub source_x: i32,
    /// Ground-adjusted Y.
    pub source_ground_y: i32,
    /// World Z.
    pub source_z: i32,
    /// Y delta between source and target.
    pub delta_y: i32,
    /// Destination projection: 0 = rigid, 1 = terrain matching.
    pub dest_projection: i8,
}

/// A structure reference entry stored with a chunk.
///
/// References point to structure starts in nearby origin chunks.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentStructureReference {
    /// Structure type identifier.
    pub structure: Identifier,
    /// Packed chunk positions of origin chunks.
    pub references: Vec<PackedChunkPos>,
}

/// Position of a region in region coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RegionPos {
    /// Region X coordinate (`chunk_x` / 32).
    pub x: i32,
    /// Region Z coordinate (`chunk_z` / 32).
    pub z: i32,
}

impl RegionPos {
    /// Creates a new region position.
    #[must_use]
    pub const fn new(x: i32, z: i32) -> Self {
        Self { x, z }
    }

    /// Converts a chunk position to a region position.
    #[must_use]
    pub const fn from_chunk(chunk_x: i32, chunk_z: i32) -> Self {
        Self {
            x: chunk_x.div_euclid(REGION_SIZE as i32),
            z: chunk_z.div_euclid(REGION_SIZE as i32),
        }
    }

    /// Gets the local chunk coordinates within this region for a global chunk position.
    #[must_use]
    pub const fn local_chunk_pos(chunk_x: i32, chunk_z: i32) -> (usize, usize) {
        (
            chunk_x.rem_euclid(REGION_SIZE as i32) as usize,
            chunk_z.rem_euclid(REGION_SIZE as i32) as usize,
        )
    }

    /// Returns the filename for this region (e.g., "r.0.-1.srg").
    #[must_use]
    pub fn filename(self) -> String {
        format!("r.{}.{}.srg", self.x, self.z)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistent_block_state_properties_round_trip() {
        let state = PersistentBlockState {
            name: Identifier::vanilla_static("oak_stairs"),
            properties: vec![("facing", "north"), ("waterlogged", "false")],
        };

        let encoded = wincode::serialize(&state).expect("block state should serialize");
        let decoded: PersistentBlockState<'_> =
            wincode::deserialize_exact(&encoded).expect("block state should deserialize");

        assert_eq!(decoded, state);
    }

    #[test]
    fn test_region_pos_from_chunk() {
        // Positive chunks
        assert_eq!(RegionPos::from_chunk(0, 0), RegionPos::new(0, 0));
        assert_eq!(RegionPos::from_chunk(31, 31), RegionPos::new(0, 0));
        assert_eq!(RegionPos::from_chunk(32, 32), RegionPos::new(1, 1));

        // Negative chunks
        assert_eq!(RegionPos::from_chunk(-1, -1), RegionPos::new(-1, -1));
        assert_eq!(RegionPos::from_chunk(-32, -32), RegionPos::new(-1, -1));
        assert_eq!(RegionPos::from_chunk(-33, -33), RegionPos::new(-2, -2));
    }

    #[test]
    fn test_local_chunk_pos() {
        assert_eq!(RegionPos::local_chunk_pos(0, 0), (0, 0));
        assert_eq!(RegionPos::local_chunk_pos(31, 31), (31, 31));
        assert_eq!(RegionPos::local_chunk_pos(32, 32), (0, 0));
        assert_eq!(RegionPos::local_chunk_pos(-1, -1), (31, 31));
        assert_eq!(RegionPos::local_chunk_pos(-32, -32), (0, 0));
    }

    #[test]
    fn test_chunk_index() {
        assert_eq!(RegionTable::chunk_index(0, 0), 0);
        assert_eq!(RegionTable::chunk_index(31, 0), 31);
        assert_eq!(RegionTable::chunk_index(0, 1), 32);
        assert_eq!(RegionTable::chunk_index(31, 31), 1023);
    }

    #[test]
    fn test_region_entry_roundtrip() {
        let entry = RegionEntry::new(
            42,
            MAX_CHUNK_SIZE as u32,
            1_700_000_000,
            RegionEntry::chunk_flags(ChunkStatus::Full, true),
        );
        let bytes = entry.to_bytes();
        let decoded = RegionEntry::from_bytes(bytes);
        assert_eq!(entry, decoded);
        assert_eq!(decoded.chunk_status(), Some(ChunkStatus::Full));
        assert!(decoded.has_structures());
    }

    #[test]
    fn test_region_entry_empty() {
        let entry = RegionEntry::default();
        assert!(!entry.exists());
        assert_eq!(entry.sector_count(CHUNK_SECTOR_SIZE), 0);
    }

    #[test]
    fn test_sector_count() {
        assert_eq!(
            RegionEntry::new(1, 0, 0, 0).sector_count(CHUNK_SECTOR_SIZE),
            0
        );
        assert_eq!(
            RegionEntry::new(1, 4096, 0, 0).sector_count(CHUNK_SECTOR_SIZE),
            1
        );
        assert_eq!(
            RegionEntry::new(1, 4097, 0, 0).sector_count(CHUNK_SECTOR_SIZE),
            2
        );
        assert_eq!(
            RegionEntry::new(1, 12000, 0, 0).sector_count(CHUNK_SECTOR_SIZE),
            3
        );
        assert_eq!(
            RegionEntry::new(1, 513, 0, 0).sector_count(COLUMN_SECTOR_SIZE),
            2
        );
    }

    #[test]
    fn test_find_free_sectors_empty_and_cow_and_trailing_reuse() {
        let empty = RegionTable::new();
        assert_eq!(
            empty.find_free_sectors(&empty, 1, CHUNK_SECTOR_SIZE),
            Some(FIRST_DATA_SECTOR)
        );

        let mut table = RegionTable::new();
        table.entries[0] = RegionEntry::new(FIRST_DATA_SECTOR, 8000, 0, 0);
        table.entries[1] = RegionEntry::new(FIRST_DATA_SECTOR + 7, 8000, 0, 0);

        // Gap of 5 sectors at [FIRST_DATA_SECTOR + 2 .. FIRST_DATA_SECTOR + 7)
        assert_eq!(
            table.find_free_sectors(&table, 3, CHUNK_SECTOR_SIZE),
            Some(FIRST_DATA_SECTOR + 2)
        );
        // Needs more than gap, append after highest live entry
        assert_eq!(
            table.find_free_sectors(&table, 6, CHUNK_SECTOR_SIZE),
            Some(FIRST_DATA_SECTOR + 9)
        );

        // Deleting trailing entry frees trailing sectors immediately once committed
        let committed = table.clone();
        table.entries[1] = RegionEntry::empty();
        // While `committed` still holds entry[1], CoW avoids overlapping [FIRST_DATA_SECTOR+7..+9)
        assert_eq!(
            table.find_free_sectors(&committed, 6, CHUNK_SECTOR_SIZE),
            Some(FIRST_DATA_SECTOR + 9)
        );
        // Once committed matches `table`, trailing space at FIRST_DATA_SECTOR + 2 is reused
        assert_eq!(
            table.find_free_sectors(&table, 6, CHUNK_SECTOR_SIZE),
            Some(FIRST_DATA_SECTOR + 2)
        );
    }
}
