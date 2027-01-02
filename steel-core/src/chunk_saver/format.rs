//! Data structures for the chunk persistence format.
//!
//! ## Format Overview
//!
//! Terrain (`region/`), POI (`poi/`), and entity (`entities/`) files share one container: a
//! small fixed header followed by payloads packed into 512-byte sectors.
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────┐
//! │ Sector 0 (512B): File Header                                │
//! │   Magic (4 bytes): "STLR" / "STLE" / "STLP"                 │
//! │   Version (2 bytes): u16                                    │
//! │   Reserved (506 bytes): zero padding                        │
//! ├─────────────────────────────────────────────────────────────┤
//! │ Sectors 1..=16 (8KB): Location table, 1024 entries × 8 bytes│
//! │   Each entry: sector offset (u32) + size (u24) + flags (u8) │
//! ├─────────────────────────────────────────────────────────────┤
//! │ Sectors 17..: Payloads (zstd frames with a content checksum)│
//! │   Each payload starts on a sector boundary                  │
//! └─────────────────────────────────────────────────────────────┘
//! ```
//!
//! Sectors are smaller than a disk page on purpose. A compressed chunk is only a few KB, so
//! rounding it up to whole 4KB pages wastes about a quarter of an overworld region file and
//! nearly half of a nether one.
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
use steel_worldgen::structure::start::ExplorationClaimId;

use crate::chunk::{light::DATA_LAYER_SIZE, status::ChunkStatus};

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
/// v26: Stored biomes per block and added the biomes sampled during generation.
/// v27: Moved Full-chunk runtime entities to a dedicated entity column store and
///      adopted 512-byte sectors, 8-byte region table entries, and zstd frame checksums.
///      Recorded MC `data_version`, moved `structure_starts` to the chunk prefix,
///      removed `last_modified` and redundant palette `bits_per_entry`, added homogeneous
///      light variants with fixed-size light/heightmap arrays, keyed `PersistentEntity`
///      base fields into `nbt_data`, and stored the owning exploration search alongside
///      structure-start claims.
pub const FORMAT_VERSION: u16 = 27;

/// Number of chunks per region side (32×32 = 1024 chunks per region).
pub const REGION_SIZE: usize = 32;

/// Total chunks in a region.
pub const CHUNKS_PER_REGION: usize = REGION_SIZE * REGION_SIZE;

/// Number of blocks per section side (16×16×16 = 4096 blocks per section).
pub const SECTION_SIZE: usize = 16;

/// Total blocks in a section.
pub const BLOCKS_PER_SECTION: usize = SECTION_SIZE * SECTION_SIZE * SECTION_SIZE;

/// Allocation unit of every region file in bytes.
pub const SECTOR_SIZE: usize = 512;

/// Size of the file header (magic, version, reserved), padded to one sector.
pub const REGION_FILE_HEADER_SIZE: usize = SECTOR_SIZE;

/// Size of one location table entry in bytes.
///
/// Entries are aligned to their size, so none straddles a disk sector.
pub const REGION_ENTRY_SIZE: usize = 8;

/// Byte offset of the location table.
pub const REGION_TABLE_OFFSET: usize = REGION_FILE_HEADER_SIZE;

/// Size of the location table in bytes.
pub const REGION_TABLE_SIZE: usize = CHUNKS_PER_REGION * REGION_ENTRY_SIZE;

/// Byte offset where payload sectors begin.
pub const REGION_HEADER_END: usize = REGION_TABLE_OFFSET + REGION_TABLE_SIZE;

/// First sector where payloads can be stored.
pub const FIRST_DATA_SECTOR: u32 = (REGION_HEADER_END / SECTOR_SIZE) as u32;

/// Maximum compressed payload size in bytes, bounded by the u24 size field.
pub const MAX_CHUNK_SIZE: usize = (1 << 24) - 1;

/// Bits of `RegionEntry::flags` holding the persisted `ChunkStatus` index for chunk regions.
pub const CHUNK_STATUS_FLAG_MASK: u8 = 0x0F;

/// Flag bit indicating a saved terrain chunk contains at least one valid structure start.
pub const CHUNK_FLAG_HAS_STRUCTURES: u8 = 1 << 7;

/// All flag bits currently defined for terrain chunk entries.
pub const CHUNK_KNOWN_FLAGS_MASK: u8 = CHUNK_STATUS_FLAG_MASK | CHUNK_FLAG_HAS_STRUCTURES;

/// One entry in a region file's 1024-slot location table.
///
/// Layout (8 bytes, little-endian): `sector_offset` (u32), `size_bytes` (u24), `flags` (u8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct RegionEntry {
    /// Sector offset from start of file. 0 means entry does not exist.
    pub sector_offset: u32,
    /// Size of compressed payload in bytes, at most `MAX_CHUNK_SIZE`.
    size_bytes: u32,
    /// Store-specific flags (for chunks: status in the low bits plus feature bits).
    pub flags: u8,
}

impl RegionEntry {
    /// Creates an entry, rejecting payload sizes that do not fit the on-disk u24 field.
    pub fn new(sector_offset: u32, size_bytes: usize, flags: u8) -> io::Result<Self> {
        if size_bytes > MAX_CHUNK_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("region payload too large: {size_bytes} bytes (max {MAX_CHUNK_SIZE})"),
            ));
        }
        Ok(Self {
            sector_offset,
            size_bytes: size_bytes as u32,
            flags,
        })
    }

    /// Creates an empty/absent entry.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            sector_offset: 0,
            size_bytes: 0,
            flags: 0,
        }
    }

    /// Encodes terrain chunk status and metadata bits into `flags`.
    #[must_use]
    pub const fn chunk_flags(status: ChunkStatus, has_structures: bool) -> u8 {
        let base = status.get_index() as u8;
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

    /// Returns the compressed payload size in bytes.
    #[must_use]
    pub const fn size_bytes(self) -> usize {
        self.size_bytes as usize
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

    /// Calculates the number of sectors this payload occupies.
    #[must_use]
    pub const fn sector_count(self) -> u32 {
        self.size_bytes().div_ceil(SECTOR_SIZE) as u32
    }

    /// Returns the exclusive end sector, or `None` if it does not fit the sector range.
    #[must_use]
    pub const fn end_sector(self) -> Option<u32> {
        self.sector_offset.checked_add(self.sector_count())
    }

    /// Serializes to 8 little-endian bytes.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; REGION_ENTRY_SIZE] {
        let [o0, o1, o2, o3] = self.sector_offset.to_le_bytes();
        let [s0, s1, s2, _] = self.size_bytes.to_le_bytes();
        [o0, o1, o2, o3, s0, s1, s2, self.flags]
    }

    /// Deserializes from 8 little-endian bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; REGION_ENTRY_SIZE]) -> Self {
        let [o0, o1, o2, o3, s0, s1, s2, flags] = bytes;
        Self {
            sector_offset: u32::from_le_bytes([o0, o1, o2, o3]),
            size_bytes: u32::from_le_bytes([s0, s1, s2, 0]),
            flags,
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

    /// Finds the first contiguous range of `sectors_needed` free sectors that does not overlap
    /// any live entry in `self`.
    #[must_use]
    pub fn find_free_sectors(&self, sectors_needed: u32) -> Option<u32> {
        if sectors_needed == 0 {
            return Some(FIRST_DATA_SECTOR);
        }

        let mut used_ranges = [(0u32, 0u32); CHUNKS_PER_REGION];
        let mut used_len = 0;
        for &entry in &self.entries {
            if entry.exists() {
                used_ranges[used_len] = (entry.sector_offset, entry.end_sector()?);
                used_len += 1;
            }
        }
        let used = &mut used_ranges[..used_len];
        used.sort_unstable();

        let mut candidate = FIRST_DATA_SECTOR;
        for &(start, end) in &*used {
            if start >= candidate.checked_add(sectors_needed)? {
                return Some(candidate);
            }
            candidate = candidate.max(end);
        }

        candidate.checked_add(sectors_needed)?;
        Some(candidate)
    }

    /// Returns the exclusive end sector of the highest live entry, or `FIRST_DATA_SECTOR`.
    #[must_use]
    pub fn max_end_sector(&self) -> u32 {
        self.entries
            .iter()
            .filter(|entry| entry.exists())
            .filter_map(|entry| entry.end_sector())
            .fold(FIRST_DATA_SECTOR, u32::max)
    }

    /// Validates all entries against `file_sectors` and checks for overlapping allocations.
    ///
    /// Returns whether any free gap exists before `file_sectors`.
    pub fn validate_entries(
        &self,
        file_sectors: u32,
        mut validate_flags: impl FnMut(usize, RegionEntry) -> io::Result<()>,
    ) -> io::Result<bool> {
        let mut ranges: Vec<(u32, u32, usize)> = Vec::new();

        for (index, &entry) in self.entries.iter().enumerate() {
            if !entry.exists() {
                continue;
            }
            let end_sector = entry
                .end_sector()
                .filter(|_| entry.sector_offset >= FIRST_DATA_SECTOR && entry.size_bytes != 0);
            let Some(end_sector) = end_sector else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("region entry {index} has an invalid allocation"),
                ));
            };
            validate_flags(index, entry)?;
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

        ranges.sort_unstable();
        let mut has_free_gaps = false;
        let mut cursor = FIRST_DATA_SECTOR;
        for (start, end, index) in ranges {
            if start < cursor {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("region entry {index} overlaps another allocation"),
                ));
            }
            has_free_gaps |= start > cursor;
            cursor = end;
        }

        Ok(has_free_gaps || cursor < file_sectors)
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
    pub data: Box<[u16; 256]>,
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
    /// Visible section filled uniformly with a single light value (0..=15).
    VisibleHomogeneous {
        /// Index in the chunk's padded light-section array.
        section_index: u16,
        /// Uniform 4-bit light value.
        value: u8,
    },
    /// Visible packed 4-bit light bytes.
    VisiblePacked {
        /// Index in the chunk's padded light-section array.
        section_index: u16,
        /// Packed 4-bit light values.
        data: Box<[u8; DATA_LAYER_SIZE]>,
    },
    /// Internal section filled uniformly with a single non-zero light value (1..=15).
    InternalHomogeneous {
        /// Index in the chunk's padded light-section array.
        section_index: u16,
        /// Uniform 4-bit light value.
        value: u8,
    },
    /// Internal packed 4-bit light bytes hidden from vanilla packet conversion.
    InternalPacked {
        /// Index in the chunk's padded light-section array.
        section_index: u16,
        /// Packed 4-bit light values.
        data: Box<[u8; DATA_LAYER_SIZE]>,
    },
}

impl PersistentLightSection {
    /// Returns the padded light-section index.
    #[must_use]
    pub const fn section_index(&self) -> u16 {
        match self {
            Self::VisibleHomogeneous { section_index, .. }
            | Self::VisiblePacked { section_index, .. }
            | Self::InternalHomogeneous { section_index, .. }
            | Self::InternalPacked { section_index, .. } => *section_index,
        }
    }
}

/// Prefix of [`PersistentChunk`] decoded directly by structure metadata scans without
/// deserializing sections, palettes, light, or block entities.
#[derive(SchemaRead)]
pub(crate) struct PersistentChunkStructurePrefix {
    /// Minecraft data version (`steel_utils::version::DATA_VERSION`) that wrote this chunk.
    pub data_version: i32,
    /// Structure starts originating in this chunk.
    pub structure_starts: Vec<PersistentStructureStart>,
}

/// A persistent chunk containing sections and metadata.
///
/// Each chunk stores its own block state and biome palettes, making it
/// self-contained. Sections reference indices into these chunk-level palettes.
///
/// `data_version` and `structure_starts` must stay first so
/// [`PersistentChunkStructurePrefix`] matches the wire prefix.
#[derive(SchemaWrite, SchemaRead)]
pub struct PersistentChunk<'a> {
    /// Minecraft data version (`steel_utils::version::DATA_VERSION`) that wrote this chunk.
    pub data_version: i32,
    /// Structure starts originating in this chunk.
    pub structure_starts: Vec<PersistentStructureStart>,
    /// Game ticks this chunk spent as a natural-spawn candidate.
    pub inhabited_time: i64,
    /// Block states used in this chunk. Sections reference indices into this.
    pub block_states: Vec<PersistentBlockState<'a>>,
    /// Biomes used in this chunk. Sections reference indices into this.
    pub biomes: Vec<Identifier>,
    /// Vertical sections (typically 24 for -64 to 319).
    pub sections: Vec<PersistentSection>,
    /// Quart biomes per section, or empty when generation no longer needs them.
    pub noise_biomes: Vec<PersistentBiomeData>,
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
        /// Packed block indices into section-local palette (width derived from `palette.len()`).
        block_data: Box<[u64]>,
        /// Biome data for this section.
        biomes: PersistentBiomeData,
    },
}

/// Biome data for a section, with one cell per block or per quart.
#[derive(SchemaWrite, SchemaRead)]
pub enum PersistentBiomeData {
    /// All biome cells are the same.
    Homogeneous {
        /// Index into chunk's `biomes` palette.
        biome: u16,
    },
    /// Multiple biomes present.
    Heterogeneous {
        /// Section-local palette: indices into chunk's `biomes` palette.
        palette: Vec<u16>,
        /// Packed biome indices into section-local palette (width derived from `palette.len()`).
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
/// Structural identity and location stay typed; base entity fields and type-specific data
/// live as keyed vanilla NBT inside `nbt_data` so new entity fields do not break binary
/// chunk, entity, or player schemas.
#[derive(Debug, Clone, SchemaWrite, SchemaRead)]
pub struct PersistentEntity {
    /// Entity type identifier (e.g., "minecraft:item").
    pub entity_type: Identifier,
    /// Persistent UUID (16 bytes).
    pub uuid: [u8; 16],
    /// Position (x, y, z) in absolute world coordinates.
    pub pos: [f64; 3],
    /// Keyed entity NBT (vanilla base entity fields plus type-specific `save_additional` data).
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
    /// search that claimed this structure as a map destination
    pub exploration_claim: Option<ExplorationClaimId>,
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
    fn test_region_entry_roundtrip() {
        let entry = RegionEntry::new(
            42,
            MAX_CHUNK_SIZE,
            RegionEntry::chunk_flags(ChunkStatus::Full, true),
        )
        .expect("maximum payload size should fit");
        let bytes = entry.to_bytes();
        let decoded = RegionEntry::from_bytes(bytes);
        assert_eq!(entry, decoded);
        assert_eq!(decoded.chunk_status(), Some(ChunkStatus::Full));
        assert!(decoded.has_structures());
    }

    #[test]
    fn region_entry_rejects_size_above_u24_limit() {
        let error = RegionEntry::new(FIRST_DATA_SECTOR, MAX_CHUNK_SIZE + 1, 0)
            .expect_err("oversized payload cannot be represented in the location table");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn free_sector_search_reuses_gaps_and_freed_sectors() {
        const GAP: u32 = 5;
        let first_entry = RegionEntry::new(FIRST_DATA_SECTOR, SECTOR_SIZE + 1, 0)
            .expect("first entry size should fit");
        let gap_start = FIRST_DATA_SECTOR + 2;
        let last_entry =
            RegionEntry::new(gap_start + GAP, SECTOR_SIZE, 0).expect("last entry size should fit");

        let mut table = RegionTable::new();
        assert_eq!(table.find_free_sectors(1), Some(FIRST_DATA_SECTOR));

        table.entries[0] = first_entry;
        table.entries[1] = last_entry;
        assert_eq!(table.find_free_sectors(GAP), Some(gap_start));
        assert_eq!(table.find_free_sectors(GAP + 1), last_entry.end_sector());

        table.entries[1] = RegionEntry::empty();
        assert_eq!(table.find_free_sectors(GAP + 1), Some(gap_start));
    }
}
