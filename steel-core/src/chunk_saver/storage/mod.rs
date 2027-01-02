use std::{
    cmp::Ordering as CmpOrdering,
    io::{self, Cursor},
    sync::{Weak, atomic::Ordering},
};

use glam::{DVec3, IVec3};
use rustc_hash::{FxHashMap, FxHashSet};
use simdnbt::borrow::read_compound as read_borrowed_compound;
use simdnbt::owned::NbtCompound;
use text_components::TextComponent;

use steel_registry::structure::{
    LiquidSettingsData, OceanRuinBiomeTempData, RuinedPortalPlacementData, TerrainAdjustment,
};
use steel_registry::template_pool::{PoolElement, ProcessorList, Projection};
use steel_registry::{
    REGISTRY, Registry, RegistryExt,
    blocks::{BlockRef, block_state_ext::BlockStateExt as _},
    fluid::FluidRef,
};
use steel_utils::{
    BlockPos, BlockStateId, ChunkPos, Direction, Identifier, PackedChunkPos, Rotation,
    version::DATA_VERSION,
};
use steel_worldgen::structure::desert_pyramid::DesertPyramidPieceData;
use steel_worldgen::structure::fortress::FortressPieceData;
use steel_worldgen::structure::jigsaw::{JigsawJunction, JigsawPieceData};
use steel_worldgen::structure::jungle_temple::JungleTemplePieceData;
use steel_worldgen::structure::mineshaft::{
    MineshaftPieceKind, MineshaftPiecePayload, MineshaftType,
};
use steel_worldgen::structure::ocean_monument::{
    OceanMonumentChildPiece, OceanMonumentChildPieceKind, OceanMonumentPieceData,
    OceanMonumentRoomData,
};
use steel_worldgen::structure::stronghold::{StrongholdPieceData, StrongholdSmallDoorType};
use steel_worldgen::structure::swamp_hut::SwampHutPieceData;
use steel_worldgen::structure::{
    ProceduralPieceData, RuinedPortalProperties, StructureBlockIgnore, StructureMirror,
    StructurePiece, StructurePiecePayload, StructureReferenceMap, StructureStart,
    StructureStartMap, TemplateMarkerHandling, TemplatePieceData, TemplatePlacementAdjustment,
    TemplatePlacementClip, TemplatePostProcess, TemplateProcessorList,
};

use super::ram_only::RamOnlyStorage;
use super::region_manager::RegionManager;
use super::{
    PersistentBiomeData, PersistentBlockEntity, PersistentBlockState, PersistentBoundingBox,
    PersistentChunk, PersistentDesertPyramidPieceData, PersistentEntity, PersistentHeightmap,
    PersistentJigsawJunction, PersistentJigsawPieceData, PersistentJungleTemplePieceData,
    PersistentLightData, PersistentLightSection, PersistentMineshaftPieceData,
    PersistentMineshaftPieceKind, PersistentNetherFortressPieceData,
    PersistentOceanMonumentChildPiece, PersistentOceanMonumentChildPieceKind,
    PersistentOceanMonumentPieceData, PersistentOceanMonumentRoomData, PersistentPoolElement,
    PersistentProceduralPieceData, PersistentProcessorList, PersistentSection,
    PersistentStrongholdPieceData, PersistentStrongholdSmallDoorType, PersistentStructurePiece,
    PersistentStructurePiecePayload, PersistentStructureReference, PersistentStructureStart,
    PersistentSwampHutPieceData, PersistentTemplatePieceData,
    PersistentTemplatePlacementAdjustment, PersistentTemplateProcessorList, PersistentTick,
    PreparedChunkSave,
};
use crate::block_entity::{BLOCK_ENTITIES, SharedBlockEntity};
use crate::chunk::full_chunk::FullChunkRef;
use crate::chunk::heightmap::{ChunkHeightmaps, Heightmap, HeightmapType};
use crate::chunk::light::{
    ChunkLightData, ChunkLightLayerStorage, DATA_LAYER_SIZE, LightSection, LightSectionData,
};
use crate::chunk::noise_biomes::NoiseBiomeChunk;
use crate::chunk::paletted_container::{BiomePalette, NoiseBiomePalette, PalettedContainer};
use crate::chunk::section::{ChunkSection, SectionHolder, Sections};
use crate::chunk::{Chunk, status::ChunkStatus};
use crate::chunk_saver::bit_pack::{bits_for_palette_len, indices_below};
use crate::entity::{
    ENTITIES, Entity, EntityBase, EntityBaseSaveData, EntityFireFreezeState, EntityLoadRequest,
    MAX_ENTITY_TAGS, RemovalReason, SharedEntity,
};
use crate::save::SaveDurability;
use crate::world::World;
use crate::world::tick_scheduler::{BlockTickList, FluidTickList, SavedTick, TickPriority};

mod chunk;
mod entities;
mod light;
mod structures;
mod ticks;

#[cfg(test)]
mod tests;

/// Converts `Option<Direction>` to the vanilla 2D data value encoding for persistence.
/// -1 = none, 0 = south, 1 = west, 2 = north, 3 = east.
const fn direction_to_2d(dir: Option<Direction>) -> i8 {
    match dir {
        Some(Direction::South) => 0,
        Some(Direction::West) => 1,
        Some(Direction::North) => 2,
        Some(Direction::East) => 3,
        None | Some(Direction::Down | Direction::Up) => -1,
    }
}

/// Converts a vanilla 2D data value to `Option<Direction>`.
const fn direction_from_2d(value: i8) -> Option<Direction> {
    match value {
        0 => Some(Direction::South),
        1 => Some(Direction::West),
        2 => Some(Direction::North),
        3 => Some(Direction::East),
        _ => None,
    }
}

const fn required_direction_from_2d(value: i8) -> Direction {
    match value {
        1 => Direction::West,
        2 => Direction::North,
        3 => Direction::East,
        _ => Direction::South,
    }
}

const fn mineshaft_type_to_persistent(mineshaft_type: MineshaftType) -> i8 {
    match mineshaft_type {
        MineshaftType::Normal => 0,
        MineshaftType::Mesa => 1,
    }
}

const fn mineshaft_type_from_persistent(value: i8) -> MineshaftType {
    match value {
        1 => MineshaftType::Mesa,
        _ => MineshaftType::Normal,
    }
}

const fn projection_to_persistent(projection: Option<Projection>) -> i8 {
    match projection {
        None => -1,
        Some(Projection::Rigid) => 0,
        Some(Projection::TerrainMatching) => 1,
    }
}

const fn projection_from_persistent(value: i8) -> Option<Projection> {
    match value {
        0 => Some(Projection::Rigid),
        1 => Some(Projection::TerrainMatching),
        _ => None,
    }
}

const fn required_projection_from_persistent(value: i8) -> Projection {
    match value {
        1 => Projection::TerrainMatching,
        _ => Projection::Rigid,
    }
}

const fn rotation_to_persistent(rotation: Rotation) -> i8 {
    match rotation {
        Rotation::None => 0,
        Rotation::Clockwise90 => 1,
        Rotation::Clockwise180 => 2,
        Rotation::CounterClockwise90 => 3,
    }
}

const fn rotation_from_persistent(value: i8) -> Rotation {
    match value {
        1 => Rotation::Clockwise90,
        2 => Rotation::Clockwise180,
        3 => Rotation::CounterClockwise90,
        _ => Rotation::None,
    }
}

const fn liquid_settings_to_persistent(settings: LiquidSettingsData) -> i8 {
    match settings {
        LiquidSettingsData::ApplyWaterlogging => 0,
        LiquidSettingsData::IgnoreWaterlogging => 1,
    }
}

const fn liquid_settings_from_persistent(value: i8) -> LiquidSettingsData {
    match value {
        1 => LiquidSettingsData::IgnoreWaterlogging,
        _ => LiquidSettingsData::ApplyWaterlogging,
    }
}

const fn ruined_portal_placement_to_persistent(placement: RuinedPortalPlacementData) -> i8 {
    match placement {
        RuinedPortalPlacementData::OnLandSurface => 0,
        RuinedPortalPlacementData::PartlyBuried => 1,
        RuinedPortalPlacementData::Underground => 2,
        RuinedPortalPlacementData::InMountain => 3,
        RuinedPortalPlacementData::OnOceanFloor => 4,
        RuinedPortalPlacementData::InNether => 5,
    }
}

const fn ruined_portal_placement_from_persistent(value: i8) -> RuinedPortalPlacementData {
    match value {
        1 => RuinedPortalPlacementData::PartlyBuried,
        2 => RuinedPortalPlacementData::Underground,
        3 => RuinedPortalPlacementData::InMountain,
        4 => RuinedPortalPlacementData::OnOceanFloor,
        5 => RuinedPortalPlacementData::InNether,
        _ => RuinedPortalPlacementData::OnLandSurface,
    }
}

const fn mirror_to_persistent(mirror: StructureMirror) -> i8 {
    match mirror {
        StructureMirror::None => 0,
        StructureMirror::FrontBack => 1,
        StructureMirror::LeftRight => 2,
    }
}

const fn mirror_from_persistent(value: i8) -> StructureMirror {
    match value {
        1 => StructureMirror::FrontBack,
        2 => StructureMirror::LeftRight,
        _ => StructureMirror::None,
    }
}

const fn block_ignore_to_persistent(block_ignore: StructureBlockIgnore) -> i8 {
    match block_ignore {
        StructureBlockIgnore::None => 0,
        StructureBlockIgnore::StructureBlock => 1,
        StructureBlockIgnore::StructureAndAir => 2,
    }
}

const fn block_ignore_from_persistent(value: i8) -> StructureBlockIgnore {
    match value {
        1 => StructureBlockIgnore::StructureBlock,
        2 => StructureBlockIgnore::StructureAndAir,
        _ => StructureBlockIgnore::None,
    }
}

const fn marker_handling_to_persistent(marker_handling: TemplateMarkerHandling) -> i8 {
    match marker_handling {
        TemplateMarkerHandling::Ignore => 0,
        TemplateMarkerHandling::DataMarkers => 1,
        TemplateMarkerHandling::Shipwreck => 2,
        TemplateMarkerHandling::Igloo => 3,
        TemplateMarkerHandling::OceanRuin { is_large: false } => 4,
        TemplateMarkerHandling::OceanRuin { is_large: true } => 5,
        TemplateMarkerHandling::EndCity => 6,
        TemplateMarkerHandling::WoodlandMansion => 7,
    }
}

const fn marker_handling_from_persistent(value: i8) -> TemplateMarkerHandling {
    match value {
        1 => TemplateMarkerHandling::DataMarkers,
        2 => TemplateMarkerHandling::Shipwreck,
        3 => TemplateMarkerHandling::Igloo,
        4 => TemplateMarkerHandling::OceanRuin { is_large: false },
        5 => TemplateMarkerHandling::OceanRuin { is_large: true },
        6 => TemplateMarkerHandling::EndCity,
        7 => TemplateMarkerHandling::WoodlandMansion,
        _ => TemplateMarkerHandling::Ignore,
    }
}

const fn ocean_ruin_biome_temp_to_persistent(biome_temp: OceanRuinBiomeTempData) -> i8 {
    match biome_temp {
        OceanRuinBiomeTempData::Warm => 0,
        OceanRuinBiomeTempData::Cold => 1,
    }
}

const fn ocean_ruin_biome_temp_from_persistent(value: i8) -> OceanRuinBiomeTempData {
    match value {
        1 => OceanRuinBiomeTempData::Cold,
        _ => OceanRuinBiomeTempData::Warm,
    }
}

const fn placement_adjustment_to_persistent(
    adjustment: TemplatePlacementAdjustment,
) -> PersistentTemplatePlacementAdjustment {
    match adjustment {
        TemplatePlacementAdjustment::None => PersistentTemplatePlacementAdjustment::None,
        TemplatePlacementAdjustment::Shipwreck {
            is_beached,
            height_adjusted,
        } => PersistentTemplatePlacementAdjustment::Shipwreck {
            is_beached,
            height_adjusted,
        },
        TemplatePlacementAdjustment::Igloo { template_offset } => {
            PersistentTemplatePlacementAdjustment::Igloo {
                template_offset: [template_offset.0, template_offset.1, template_offset.2],
            }
        }
        TemplatePlacementAdjustment::OceanRuin => PersistentTemplatePlacementAdjustment::OceanRuin,
    }
}

const fn placement_adjustment_from_persistent(
    adjustment: &PersistentTemplatePlacementAdjustment,
) -> TemplatePlacementAdjustment {
    match adjustment {
        PersistentTemplatePlacementAdjustment::None => TemplatePlacementAdjustment::None,
        PersistentTemplatePlacementAdjustment::Shipwreck {
            is_beached,
            height_adjusted,
        } => TemplatePlacementAdjustment::Shipwreck {
            is_beached: *is_beached,
            height_adjusted: *height_adjusted,
        },
        PersistentTemplatePlacementAdjustment::Igloo { template_offset } => {
            TemplatePlacementAdjustment::Igloo {
                template_offset: (template_offset[0], template_offset[1], template_offset[2]),
            }
        }
        PersistentTemplatePlacementAdjustment::OceanRuin => TemplatePlacementAdjustment::OceanRuin,
    }
}

const fn placement_clip_to_persistent(placement_clip: TemplatePlacementClip) -> i8 {
    match placement_clip {
        TemplatePlacementClip::CenterChunk => 0,
        TemplatePlacementClip::CenterChunkExpandedToTemplate => 1,
        TemplatePlacementClip::CenterChunkContainsTemplateCenterExpandedToTemplate => 2,
    }
}

const fn placement_clip_from_persistent(value: i8) -> TemplatePlacementClip {
    match value {
        1 => TemplatePlacementClip::CenterChunkExpandedToTemplate,
        2 => TemplatePlacementClip::CenterChunkContainsTemplateCenterExpandedToTemplate,
        _ => TemplatePlacementClip::CenterChunk,
    }
}

const fn post_process_to_persistent(post_process: TemplatePostProcess) -> i8 {
    match post_process {
        TemplatePostProcess::None => 0,
        TemplatePostProcess::NetherFossil => 1,
        TemplatePostProcess::IglooTop => 2,
        TemplatePostProcess::RuinedPortal => 3,
    }
}

const fn post_process_from_persistent(value: i8) -> TemplatePostProcess {
    match value {
        1 => TemplatePostProcess::NetherFossil,
        2 => TemplatePostProcess::IglooTop,
        3 => TemplatePostProcess::RuinedPortal,
        _ => TemplatePostProcess::None,
    }
}

fn compare_identifiers(a: &Identifier, b: &Identifier) -> CmpOrdering {
    a.namespace
        .cmp(&b.namespace)
        .then_with(|| a.path.cmp(&b.path))
}

fn homogeneous_packed_light_value(data: &[u8; DATA_LAYER_SIZE]) -> Option<u8> {
    let first = data[0];
    let value = first & 0x0F;
    if first >> 4 != value {
        return None;
    }
    data.iter().all(|byte| *byte == first).then_some(value)
}

#[derive(Clone, Copy)]
enum EntityPersistenceMode {
    ChunkSave,
    DimensionTransition,
}

/// Builder for creating a persistent chunk with its own palettes.
struct ChunkBuilder<'a> {
    block_states: Vec<PersistentBlockState<'static>>,
    block_state_indices: FxHashMap<BlockStateId, u16>,
    biomes: Vec<Identifier>,
    biome_indices: FxHashMap<u16, u16>,
    registry: &'a Registry,
}

impl<'a> ChunkBuilder<'a> {
    fn new(registry: &'a Registry) -> Self {
        Self {
            block_states: Vec::new(),
            block_state_indices: FxHashMap::default(),
            biomes: Vec::new(),
            biome_indices: FxHashMap::default(),
            registry,
        }
    }

    /// Ensures a block state exists in the chunk's palette, returning its index.
    fn ensure_block_state(&mut self, block_id: BlockStateId) -> u16 {
        if let Some(&idx) = self.block_state_indices.get(&block_id) {
            return idx;
        }

        let block = self
            .registry
            .blocks
            .by_state_id(block_id)
            .expect("Invalid block state ID");
        let properties = self.registry.blocks.properties(block_id).collect();
        let idx = self.block_states.len() as u16;
        self.block_states.push(PersistentBlockState {
            name: block.key.clone(),
            properties,
        });
        self.block_state_indices.insert(block_id, idx);
        idx
    }

    /// Ensures a biome exists in the chunk's palette, returning its index.
    fn ensure_biome(&mut self, biome_id: u16) -> u16 {
        if let Some(&idx) = self.biome_indices.get(&biome_id) {
            return idx;
        }

        let biome = self
            .registry
            .biomes
            .by_id(biome_id as usize)
            .expect("Invalid biome ID");
        let idx = self.biomes.len() as u16;
        self.biomes.push(biome.key.clone());
        self.biome_indices.insert(biome_id, idx);
        idx
    }
}

/// Chunk storage backend.
///
/// This enum provides persistence for chunks, either to disk (region files)
/// or in-memory (for testing/minigames).
/// TODO: make it possible to give plugins the option to load a custom backend
pub enum ChunkStorage {
    /// Disk-based storage using region files.
    Disk(RegionManager),
    /// In-memory storage for testing and minigames.
    RamOnly(RamOnlyStorage),
}

/// Runtime chunk data loaded from persistence.
pub struct LoadedChunk {
    /// The deserialized chunk.
    pub chunk: Chunk,
    /// The highest persisted status for the chunk.
    pub status: ChunkStatus,
}

impl ChunkStorage {
    /// Loads a chunk synchronously on the caller's thread.
    pub fn load_chunk_sync(
        &self,
        pos: ChunkPos,
        min_y: i32,
        height: i32,
        level: Weak<World>,
    ) -> io::Result<Option<LoadedChunk>> {
        match self {
            Self::Disk(rm) => rm.load_chunk_sync(pos, min_y, height, level),
            Self::RamOnly(ram) => ram.load_chunk_sync(pos, min_y, height, level),
        }
    }

    /// Loads a chunk from storage, returning `Ok(None)` if absent.
    pub async fn load_chunk(
        &self,
        pos: ChunkPos,
        min_y: i32,
        height: i32,
        level: Weak<World>,
        thread_pool: &rayon::ThreadPool,
    ) -> io::Result<Option<LoadedChunk>> {
        match self {
            Self::Disk(rm) => rm.load_chunk(pos, min_y, height, level, thread_pool).await,
            Self::RamOnly(ram) => ram.load_chunk_sync(pos, min_y, height, level),
        }
    }

    /// Hands over a chunk copy. Loads see it at once; disk storage still has to write it with
    /// [`Self::write_queued_sync`] or [`Self::flush_all`].
    pub fn queue_save(&self, copy: PreparedChunkSave) {
        match self {
            Self::Disk(rm) => rm.queue_save(copy),
            Self::RamOnly(ram) => ram.save(copy),
        }
    }

    /// Writes the queued copy of a chunk, if there is one. A failed write stays queued.
    pub fn write_queued_sync(&self, pos: ChunkPos) -> io::Result<()> {
        match self {
            Self::Disk(rm) => rm.write_queued_sync(pos),
            Self::RamOnly(_) => Ok(()),
        }
    }

    /// Takes the positions whose last write failed, at most once every few seconds. The caller
    /// must write each of them again.
    #[must_use]
    pub fn take_due_retries(&self) -> Vec<ChunkPos> {
        match self {
            Self::Disk(rm) => rm.take_due_retries(),
            Self::RamOnly(_) => Vec::new(),
        }
    }

    /// Returns how many chunk snapshots are queued or in flight waiting to finish writing.
    #[must_use]
    pub fn queued_saves_len(&self) -> usize {
        match self {
            Self::Disk(rm) => rm.queued_saves_len(),
            Self::RamOnly(_) => 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn save_chunk_data_sync(&self, copy: PreparedChunkSave) -> io::Result<()> {
        let pos = copy.pos;
        self.queue_save(copy);
        self.write_queued_sync(pos)
    }

    /// Acquires a chunk synchronously for loading.
    pub fn acquire_chunk_sync(&self, pos: ChunkPos) -> io::Result<bool> {
        match self {
            Self::Disk(rm) => rm.acquire_chunk_sync(pos),
            Self::RamOnly(ram) => Ok(ram.chunk_exists_sync(pos)),
        }
    }

    /// Acquires a chunk for loading, preparing any necessary resources.
    ///
    /// For disk storage, this opens/creates the region file and returns
    /// whether the chunk exists. For RAM storage, this just checks existence.
    pub async fn acquire_chunk(&self, pos: ChunkPos) -> io::Result<bool> {
        match self {
            Self::Disk(rm) => rm.acquire_chunk(pos).await,
            Self::RamOnly(ram) => Ok(ram.chunk_exists_sync(pos)),
        }
    }

    /// Releases a loaded chunk synchronously.
    pub fn release_chunk_sync(&self, pos: ChunkPos) -> io::Result<()> {
        match self {
            Self::Disk(rm) => rm.release_chunk_sync(pos),
            Self::RamOnly(_) => Ok(()),
        }
    }

    /// Releases a loaded chunk, allowing the storage to clean up resources.
    pub async fn release_chunk(&self, pos: ChunkPos) -> io::Result<()> {
        match self {
            Self::Disk(rm) => rm.release_chunk(pos).await,
            Self::RamOnly(_) => Ok(()),
        }
    }

    /// Writes queued chunks and dirty headers, syncing files for [`SaveDurability::Synced`].
    /// Handles stay open.
    pub async fn flush_all(&self, durability: SaveDurability) -> io::Result<()> {
        match self {
            Self::Disk(rm) => rm.flush_all(durability).await,
            Self::RamOnly(_) => Ok(()),
        }
    }

    /// Closes all storage handles. Call [`Self::flush_all`] first: queued chunks are not written.
    pub async fn close_all(&self) -> io::Result<()> {
        match self {
            Self::Disk(rm) => rm.close_all().await,
            Self::RamOnly(_) => Ok(()),
        }
    }

    /// Prepares chunk data and its authoritative persisted status for saving.
    ///
    /// Returns `None` if nothing needs saving or promotion invalidated `status`; retry later.
    ///
    /// # Panics
    ///
    /// Panics if `status` is Full but the chunk has no Full runtime state.
    #[must_use]
    pub(crate) fn prepare_chunk_save(
        chunk: &Chunk,
        status: ChunkStatus,
        force: bool,
    ) -> Option<PreparedChunkSave> {
        let has_full_runtime = chunk.full_runtime().is_some();
        assert!(
            status != ChunkStatus::Full || has_full_runtime,
            "a chunk persisted as Full must have its Full runtime state initialized"
        );
        if status != ChunkStatus::Full && has_full_runtime {
            tracing::debug!(
                chunk = ?chunk.pos(),
                ?status,
                "Abandoning chunk save preparation: the chunk was promoted while it was snapshotted"
            );
            return None;
        }
        if !force && !chunk.is_dirty() {
            return None;
        }

        let pos = chunk.pos();

        let full = (status == ChunkStatus::Full).then(|| FullChunkRef::from_full_context(chunk));
        let (block_entities, pending_block_entities) = if full.is_some() {
            chunk.block_entities.save_snapshot()
        } else {
            chunk
                .block_entities
                .save_snapshot_without_lifecycle_filter()
        };

        // Only proto chunks store entities inline; Full-chunk runtime entities live in `entities/`.
        let mut entities = Vec::new();
        if full.is_none() {
            let mut seen_entity_ids = FxHashSet::default();
            let mut seen_entity_uuids = FxHashSet::default();
            for entity in chunk.get_saveable_entities() {
                if !Self::entity_position_is_finite(entity.as_ref()) {
                    Self::warn_skipping_non_finite_entity(entity.as_ref());
                    continue;
                }
                if seen_entity_ids.insert(entity.id()) {
                    Self::assert_unique_save_uuid(
                        &mut seen_entity_uuids,
                        entity.uuid(),
                        entity.id(),
                        pos,
                    );
                    entities.push(entity);
                }
            }
        }

        // Serialize scheduled ticks
        let (block_ticks, fluid_ticks) = if let Some(full) = full {
            let snapshot = full.scheduled_tick_snapshot();
            let bt = Self::block_ticks_to_persistent(snapshot.block, pos);
            let ft = Self::fluid_ticks_to_persistent(snapshot.fluid, pos);
            (bt, ft)
        } else {
            // Proto ticks are pending, so Vanilla ignores the current game
            // time when serializing their already-relative delays.
            let Some(snapshot) = chunk.scheduled_ticks.snapshot(0) else {
                tracing::debug!(
                    chunk = ?pos,
                    "Abandoning chunk save preparation: the proto scheduled-tick container was \
                     finalized while the chunk was snapshotted"
                );
                return None;
            };
            let bt = Self::block_ticks_to_persistent(snapshot.block, pos);
            let ft = Self::fluid_ticks_to_persistent(snapshot.fluid, pos);
            (bt, ft)
        };

        // Serialize the heightmaps required by the persisted generation status.
        let heightmaps = chunk.heightmaps.read();
        if full.is_some() {
            for &heightmap_type in HeightmapType::final_types() {
                let _ = heightmaps.get_final(heightmap_type);
            }
        }
        let heightmaps = Self::heightmaps_to_persistent(&heightmaps, status);

        let light = Self::light_to_persistent(&chunk.light.read());

        // Serialize structure data (works for both proto and full chunks)
        let structure_starts = Self::structure_starts_to_persistent(&chunk.structure_starts());
        let structure_references =
            Self::structure_references_to_persistent(&chunk.structure_references());

        let postprocessing = if let Some(full) = full {
            full.postprocessing_for_serialization()
        } else {
            chunk.postprocessing.lock().iter().map(Vec::clone).collect()
        };

        let persistent = Self::to_persistent(
            chunk.sections(),
            chunk.noise_biomes().as_deref(),
            &block_entities,
            &pending_block_entities,
            &entities,
            chunk.inhabited_time(),
            block_ticks,
            fluid_ticks,
            heightmaps,
            light,
            postprocessing,
            structure_starts,
            structure_references,
            pos,
        );

        Some(PreparedChunkSave {
            pos,
            status,
            persistent,
        })
    }

    fn entity_position_is_finite(entity: &dyn Entity) -> bool {
        let pos = entity.position();
        pos.x.is_finite() && pos.y.is_finite() && pos.z.is_finite()
    }

    fn warn_skipping_non_finite_entity(entity: &dyn Entity) {
        tracing::warn!(
            uuid = ?entity.uuid(),
            "Entity has non-finite position {:?}, skipping save",
            entity.position()
        );
    }

    fn assert_unique_save_uuid(
        seen_uuids: &mut FxHashSet<uuid::Uuid>,
        uuid: uuid::Uuid,
        entity_id: i32,
        chunk_pos: ChunkPos,
    ) {
        assert!(
            seen_uuids.insert(uuid),
            "duplicate saveable entity uuid {uuid} while preparing chunk {chunk_pos:?} for save; latest entity id {entity_id}"
        );
    }

    /// Converts chunk data to persistent format.
    #[expect(
        clippy::too_many_arguments,
        reason = "chunk serialization requires all fields"
    )]
    fn to_persistent(
        sections: &Sections,
        noise_biomes: Option<&NoiseBiomeChunk>,
        block_entities: &[SharedBlockEntity],
        pending_block_entities: &[BlockPos],
        entities: &[SharedEntity],
        inhabited_time: i64,
        block_ticks: Vec<PersistentTick>,
        fluid_ticks: Vec<PersistentTick>,
        heightmaps: Vec<PersistentHeightmap>,
        light: PersistentLightData,
        postprocessing: Vec<Vec<u16>>,
        structure_starts: Vec<PersistentStructureStart>,
        structure_references: Vec<PersistentStructureReference>,
        chunk_pos: ChunkPos,
    ) -> PersistentChunk<'static> {
        let mut builder = ChunkBuilder::new(&REGISTRY);

        let persistent_sections = sections
            .sections
            .iter()
            .map(|section| Self::section_to_persistent(section, &mut builder))
            .collect();
        let persistent_noise_biomes = noise_biomes
            .map_or(&[][..], NoiseBiomeChunk::sections)
            .iter()
            .map(|biomes| Self::biomes_to_persistent(biomes, &mut builder))
            .collect();

        // Serialize block entities
        let persistent_block_entities: Vec<PersistentBlockEntity> = block_entities
            .iter()
            .map(|entity| {
                let pos = entity.get_block_pos();

                // Serialize NBT data
                let nbt = entity.save_without_metadata();
                let mut nbt_bytes = Vec::new();
                nbt.write(&mut nbt_bytes);

                PersistentBlockEntity {
                    x: (pos.0.x - chunk_pos.0.x * 16) as u8,
                    y: pos.0.y as i16,
                    z: (pos.0.z - chunk_pos.0.y * 16) as u8,
                    entity_type: Some(entity.get_type().key.clone()),
                    nbt_data: nbt_bytes,
                }
            })
            .chain(
                pending_block_entities
                    .iter()
                    .map(|pos| PersistentBlockEntity {
                        x: (pos.0.x - chunk_pos.0.x * 16) as u8,
                        y: pos.0.y as i16,
                        z: (pos.0.z - chunk_pos.0.y * 16) as u8,
                        entity_type: None,
                        nbt_data: Vec::new(),
                    }),
            )
            .collect();

        let persistent_entities = Self::entities_to_persistent(entities);

        PersistentChunk {
            data_version: DATA_VERSION,
            structure_starts,
            inhabited_time,
            block_states: builder.block_states,
            biomes: builder.biomes,
            sections: persistent_sections,
            noise_biomes: persistent_noise_biomes,
            block_entities: persistent_block_entities,
            entities: persistent_entities,
            block_ticks,
            fluid_ticks,
            heightmaps,
            light,
            postprocessing,
            structure_references,
        }
    }
}
