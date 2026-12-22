//! Region access for chunk feature generation.
//!
//! Feature placement needs the center chunk plus its direct dependencies, while writes must
//! stay inside the stage's block-state write radius. `WorldGenRegion` centralizes that
//! contract so feature, structure, and vegetation code cannot bypass the chunk pyramid.

use std::{
    cell::RefCell,
    ops::RangeInclusive,
    sync::{Arc, Weak, atomic::Ordering},
    time::Instant,
};

use parking_lot::{RwLockReadGuard, RwLockWriteGuard};
use simdnbt::owned::NbtCompound;
use small_map::FxSmallMap;

use steel_registry::{
    REGISTRY, block_entity_type::BlockEntityTypeRef, blocks::BlockRef,
    blocks::block_state_ext::BlockStateExt as _, blocks::properties::Direction,
    blocks::shapes::SupportType, fluid::FluidRef, vanilla_blocks,
};
use steel_utils::random::RandomSource;
use steel_utils::{
    BlockPos, BlockStateId, ChunkPos, PackedChunkPos, PackedSectionBlockPos, SectionPos,
    types::UpdateFlags,
};
use steel_worldgen::structure::{StructureReferenceMap, StructureStartMap};

use crate::behavior::{BLOCK_BEHAVIORS, FLUID_BEHAVIORS};
use crate::block_entity::{BLOCK_ENTITIES, SharedBlockEntity};
use crate::chunk::{
    Chunk,
    chunk_holder::ChunkHolder,
    chunk_holder_cache::ChunkHolderCache,
    chunk_pyramid::ChunkStep,
    full_chunk::FullChunkRef,
    heightmap::{Heightmap, HeightmapType},
    light::{ChunkLightData, LightLayer, MAX_LIGHT_LEVEL},
    paletted_container::{BiomePalette, BlockPalette, BuildingCube},
    section::{SectionHolder, SectionWriteGuard, Sections},
    status::ChunkStatus,
};
use crate::entity::SharedEntity;
use crate::world::tick_scheduler::TickPriority;
use crate::world::{LevelAccessor, LevelReader, ScheduledTickAccess, World};
use crate::worldgen::feature::instrumentation::OreFeatureStats;
use crate::worldgen::generator::context::WorldGenContext;
use crate::worldgen::generator::vanilla::fuzzed_biome_at_block;

/// Chunk-cache backed worldgen view for the current generation step.
///
/// This deliberately differs from vanilla's `WorldGenRegion` in one area: it only exposes
/// chunks already collected by Steel's `ChunkHolderCache` and validated against `ChunkStep`.
/// That keeps generation deterministic and makes missing dependency declarations fail at
/// the region boundary instead of silently reading farther chunks.
pub struct WorldGenRegion<'a> {
    context: &'a WorldGenContext,
    step: &'a ChunkStep,
    cache: &'a ChunkHolderCache,
    center: ChunkPos,
    chunk_cache_radius: i32,
    chunks: RefCell<Box<[Option<CachedWorldGenChunk<'a>>]>>,
    worldgen_heightmaps: RefCell<Box<[CachedWorldgenHeightmaps]>>,
    random: RandomSource,
}

/// Size of 8 is fine here because analysis showed that 91.7% only ever reach <=2 and the largest one ever grew was 6.
/// Decreasing the size below 8 resulted in no change in speed.
const BULK_SECTION_INLINE_CHUNKS: usize = 8;

type BulkSectionChunkMap<'region> =
    FxSmallMap<BULK_SECTION_INLINE_CHUNKS, i64, CachedWorldGenChunk<'region>>;

/// Cached section-level access for feature code that mirrors vanilla `BulkSectionAccess`.
///
/// Vanilla exposes acquired `LevelChunkSection`s and lets some features mutate section-local
/// block states directly. Steel keeps chunk views cached instead of section references because
/// sections live behind Rust locks; callers still get the same direct section semantics without
/// bypassing the worldgen dependency and write-radius checks.
pub(crate) struct WorldGenBulkSectionAccess<'region, 'world, 'profile> {
    region: &'region WorldGenRegion<'world>,
    chunk_cache_radius: i32,
    /// Sparse per-chunk cache. Features only touch the few chunks around their
    /// origin, so a map avoids materializing the full radius² grid per placement.
    chunks: BulkSectionChunkMap<'region>,
    air: BlockStateId,
    ore_profile: Option<&'profile RefCell<OreFeatureStats>>,
}

struct CachedWorldGenChunk<'region> {
    holder: &'region ChunkHolder,
    chunk: &'region Chunk,
    verified_status: ChunkStatus,
    access_mode: WorldGenAccessMode,
    /// Per-section lock-free [`BuildingCube`] cache populated lazily on heterogeneous reads.
    building_cubes: Box<[Option<Arc<BuildingCube>>]>,
}

/// A generation dependency with access semantics captured when it was acquired.
///
/// The underlying chunk has stable storage, while this view preserves vanilla's
/// stale-reference behavior across promotion: a view acquired before Full remains
/// writable, and a newly acquired Full view behaves like `ImposterProtoChunk(false)`.
#[derive(Clone, Copy)]
pub(crate) struct WorldGenChunkRef<'a> {
    holder: &'a ChunkHolder,
    chunk: &'a Chunk,
    access_mode: WorldGenAccessMode,
}

impl WorldGenChunkRef<'_> {
    fn published_status(self) -> ChunkStatus {
        let Some(status) = self.holder.published_status() else {
            panic!("worldgen chunk data cannot lose its published status");
        };
        status
    }

    #[must_use]
    pub(crate) const fn sections(&self) -> &Sections {
        self.chunk.sections()
    }

    pub(crate) fn structure_starts(&self) -> RwLockReadGuard<'_, StructureStartMap> {
        self.chunk.structure_starts()
    }

    pub(crate) fn structure_starts_mut(&self) -> RwLockWriteGuard<'_, StructureStartMap> {
        self.chunk.structure_starts_mut()
    }

    pub(crate) fn structure_references(&self) -> RwLockReadGuard<'_, StructureReferenceMap> {
        self.chunk.structure_references()
    }

    fn full_imposter_height_at(
        self,
        heightmap_type: HeightmapType,
        local_x: usize,
        local_z: usize,
    ) -> i32 {
        let mapped_type = match heightmap_type {
            HeightmapType::WorldSurfaceWg => HeightmapType::WorldSurface,
            HeightmapType::OceanFloorWg => HeightmapType::OceanFloor,
            other => other,
        };
        FullChunkRef::from_full_context(self.chunk).get_height(mapped_type, local_x, local_z)
    }
}

/// The access mode is captured when a generation dependency is acquired.
///
/// This mirrors vanilla's distinction between a writable `ProtoChunk` and a
/// read-only `ImposterProtoChunk(false)`. It must not be recomputed after
/// acquisition: later holder publication will replace the holder view, but an
/// in-flight generation region keeps the semantics it originally acquired.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WorldGenAccessMode {
    WritableProto,
    ReadOnlyFull,
}

impl WorldGenAccessMode {
    const fn capture(status: ChunkStatus) -> Self {
        if matches!(status, ChunkStatus::Full) {
            Self::ReadOnlyFull
        } else {
            Self::WritableProto
        }
    }

    const fn allows_writes(self) -> bool {
        matches!(self, Self::WritableProto)
    }
}

#[derive(Default)]
struct CachedWorldgenHeightmaps {
    world_surface_wg: Option<Box<[i32; 256]>>,
    ocean_floor_wg: Option<Box<[i32; 256]>>,
}

impl CachedWorldgenHeightmaps {
    const fn supports(heightmap_type: HeightmapType) -> bool {
        matches!(
            heightmap_type,
            HeightmapType::WorldSurfaceWg | HeightmapType::OceanFloorWg
        )
    }

    fn get(&self, heightmap_type: HeightmapType) -> Option<&[i32; 256]> {
        match heightmap_type {
            HeightmapType::WorldSurfaceWg => self.world_surface_wg.as_deref(),
            HeightmapType::OceanFloorWg => self.ocean_floor_wg.as_deref(),
            _ => None,
        }
    }

    fn set(&mut self, heightmap_type: HeightmapType, columns: Box<[i32; 256]>) {
        match heightmap_type {
            HeightmapType::WorldSurfaceWg => self.world_surface_wg = Some(columns),
            HeightmapType::OceanFloorWg => self.ocean_floor_wg = Some(columns),
            _ => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WritableSectionKey {
    chunk_x: i32,
    chunk_z: i32,
    status: ChunkStatus,
    section_index: usize,
}

impl<'a> WorldGenRegion<'a> {
    /// Creates a new region over the chunks collected for a generation step.
    #[must_use]
    pub fn new(
        context: &'a WorldGenContext,
        step: &'a ChunkStep,
        cache: &'a ChunkHolderCache,
        center: ChunkPos,
        random: RandomSource,
    ) -> Self {
        let step_radius = i32::try_from(step.direct_dependencies.get_radius()).unwrap_or(i32::MAX);
        let chunk_cache_radius = if cache.is_empty() {
            step_radius
        } else {
            step_radius.min(cache.radius())
        };
        let chunk_cache_size = chunk_cache_radius.saturating_mul(2).saturating_add(1);
        let chunk_cache_len =
            usize::try_from(chunk_cache_size.saturating_mul(chunk_cache_size)).unwrap_or(0);
        let chunks = (0..chunk_cache_len).map(|_| None).collect();

        let worldgen_heightmaps = if step.target_status == ChunkStatus::Spawn {
            Box::default()
        } else {
            (0..chunk_cache_len)
                .map(|_| CachedWorldgenHeightmaps::default())
                .collect()
        };

        Self {
            context,
            step,
            cache,
            center,
            chunk_cache_radius,
            chunks: RefCell::new(chunks),
            worldgen_heightmaps: RefCell::new(worldgen_heightmaps),
            random,
        }
    }

    /// Returns the center chunk being generated.
    #[must_use]
    pub const fn center(&self) -> ChunkPos {
        self.center
    }

    /// Returns the random source exposed by vanilla `WorldGenRegion.getRandom()`.
    pub const fn random_mut(&mut self) -> &mut RandomSource {
        &mut self.random
    }

    /// Returns the minimum build height.
    #[must_use]
    pub const fn min_y(&self) -> i32 {
        self.context.min_y()
    }

    /// Returns the world height.
    #[must_use]
    pub const fn height(&self) -> i32 {
        self.context.height()
    }

    /// Returns the minimum Y coordinate used by vanilla `WorldGenerationContext`.
    #[must_use]
    pub fn generation_min_y(&self) -> i32 {
        self.context.generation_min_y()
    }

    /// Returns the vertical generation depth used by vanilla `WorldGenerationContext`.
    #[must_use]
    pub fn generation_height(&self) -> i32 {
        self.context.generation_height()
    }

    /// Returns this dimension's sea level.
    #[must_use]
    pub const fn sea_level(&self) -> i32 {
        self.context.sea_level()
    }

    /// Returns the world seed.
    #[must_use]
    pub fn seed(&self) -> i64 {
        self.context.world().seed()
    }

    /// Returns the weak world reference used by generated chunks and entities.
    #[must_use]
    pub fn weak_world(&self) -> Weak<World> {
        self.context.weak_world()
    }

    /// Returns block light as seen by feature-stage worldgen.
    ///
    /// Vanilla routes this through the level light engine from `WorldGenRegion`, but block light
    /// is not generated for the feature-stage proto chunks. Treating the region as dark keeps
    /// snow and freeze checks aligned with vanilla feature placement.
    #[must_use]
    #[expect(
        clippy::unused_self,
        reason = "keeps light lookup callable through the region instance"
    )]
    pub const fn block_light_at(&self, _pos: BlockPos) -> u8 {
        0
    }

    fn with_generated_light<R>(&self, pos: BlockPos, read: impl FnOnce(&ChunkLightData) -> R) -> R {
        let chunk_x = SectionPos::block_to_section_coord(pos.x());
        let chunk_z = SectionPos::block_to_section_coord(pos.z());
        self.with_cached_chunk(chunk_x, chunk_z, ChunkStatus::Empty, |chunk| {
            read(&chunk.chunk.light())
        })
    }

    /// Returns the exclusive maximum build height.
    #[must_use]
    pub const fn max_y_exclusive(&self) -> i32 {
        self.min_y() + self.height()
    }

    /// Checks if a Y coordinate is outside the build height.
    #[must_use]
    pub const fn is_outside_build_height(&self, y: i32) -> bool {
        y < self.min_y() || y >= self.max_y_exclusive()
    }

    /// Returns the strongest status directly available for a chunk position in this step.
    #[must_use]
    pub const fn required_status_at(&self, chunk_x: i32, chunk_z: i32) -> Option<ChunkStatus> {
        self.step
            .direct_dependencies
            .get(Self::chessboard_distance(self.center, chunk_x, chunk_z))
    }

    /// Returns whether block writes are allowed in the given chunk.
    #[must_use]
    pub const fn can_write_to_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        let radius = self.step.block_state_write_radius;
        radius >= 0
            && (chunk_x - self.center.0.x).abs() <= radius
            && (chunk_z - self.center.0.y).abs() <= radius
    }

    /// Gets a chunk if the step declares enough direct dependency status for it.
    #[must_use]
    pub(crate) fn try_chunk(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        status: ChunkStatus,
    ) -> Option<WorldGenChunkRef<'a>> {
        let available_status = self.required_status_at(chunk_x, chunk_z)?;
        if status > available_status {
            return None;
        }

        let holder = self.cache.try_get(chunk_x, chunk_z)?;
        let chunk = holder.try_chunk(available_status)?;
        let published_status = holder.published_status()?;
        Some(WorldGenChunkRef {
            holder,
            chunk,
            access_mode: WorldGenAccessMode::capture(published_status),
        })
    }

    /// Gets a chunk or panics if generation requested an undeclared dependency.
    ///
    /// # Panics
    /// Panics if the chunk is outside this step's direct dependencies, if the requested
    /// status is higher than the dependency contract, or if the holder has not reached
    /// the declared status. Those cases indicate a chunk-pyramid or scheduler bug.
    pub(crate) fn chunk(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        status: ChunkStatus,
    ) -> WorldGenChunkRef<'a> {
        let Some(chunk) = self.try_chunk(chunk_x, chunk_z, status) else {
            let available = self.required_status_at(chunk_x, chunk_z);
            panic!(
                "Worldgen requested chunk ({chunk_x}, {chunk_z}) at status {status:?}, \
                 but the {:?} step only provides {available:?} at that distance from ({}, {})",
                self.step.target_status, self.center.0.x, self.center.0.y
            );
        };

        chunk
    }

    fn with_cached_chunk<R>(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        status: ChunkStatus,
        f: impl FnOnce(WorldGenChunkRef<'_>) -> R,
    ) -> R {
        let Some(cache_index) = self.chunk_cache_index(chunk_x, chunk_z) else {
            let chunk = self.chunk(chunk_x, chunk_z, status);
            return f(chunk);
        };

        let cached_hit = self
            .chunks
            .borrow()
            .get(cache_index)
            .and_then(Option::as_ref)
            .filter(|cached| status <= cached.verified_status)
            .map(|cached| WorldGenChunkRef {
                holder: cached.holder,
                chunk: cached.chunk,
                access_mode: cached.access_mode,
            });
        if let Some(chunk_ref) = cached_hit {
            return f(chunk_ref);
        }

        let chunk = self.chunk(chunk_x, chunk_z, status);
        {
            let mut chunks = self.chunks.borrow_mut();
            let Some(slot) = chunks.get_mut(cache_index) else {
                panic!("Worldgen region cache index {cache_index} escaped its storage");
            };
            if let Some(cached) = slot {
                cached.verified_status = status;
            } else {
                *slot = Some(CachedWorldGenChunk {
                    access_mode: chunk.access_mode,
                    holder: chunk.holder,
                    chunk: chunk.chunk,
                    verified_status: status,
                    building_cubes: Box::default(),
                });
            }
        }

        f(chunk)
    }

    const fn chunk_cache_index(&self, chunk_x: i32, chunk_z: i32) -> Option<usize> {
        let radius = self.chunk_cache_radius;
        let size = (radius * 2 + 1) as u32;
        let rel_x = chunk_x.wrapping_sub(self.center.0.x).wrapping_add(radius) as u32;
        let rel_z = chunk_z.wrapping_sub(self.center.0.y).wrapping_add(radius) as u32;
        if rel_x < size && rel_z < size {
            Some((rel_z * size + rel_x) as usize)
        } else {
            None
        }
    }

    /// Gets a block state through the region dependency contract.
    ///
    /// Uses per-section lock-free [`BuildingCube`] caching for heterogeneous sections
    /// in worldgen `Building` mode and lock-free homogeneous mirrors to avoid section
    /// `RwLock` atomic traffic across concurrent feature workers.
    ///
    /// # Panics
    /// Panics if the position's chunk is outside this step's direct dependencies.
    #[inline]
    #[must_use]
    pub fn block_state(&self, pos: BlockPos) -> BlockStateId {
        let y = pos.0.y;
        let min_y = self.min_y();
        if y < min_y || y >= min_y + self.height() {
            return REGISTRY.blocks.get_default_state_id(&vanilla_blocks::AIR);
        }
        let chunk_x = SectionPos::block_to_section_coord(pos.x());
        let chunk_z = SectionPos::block_to_section_coord(pos.z());
        let section_index = ((y - min_y) as usize) >> 4;
        let local_x = (pos.0.x & 15) as usize;
        let local_y = (y & 15) as usize;
        let local_z = (pos.0.z & 15) as usize;
        let linear = (local_y << 8) | (local_z << 4) | local_x;

        if let Some(cache_index) = self.chunk_cache_index(chunk_x, chunk_z) {
            let chunks = self.chunks.borrow();
            if let Some(cached) = chunks[cache_index].as_ref() {
                if let Some(cube) = cached
                    .building_cubes
                    .get(section_index)
                    .and_then(Option::as_ref)
                    && let Some(raw) = cube.get_if_attached(linear)
                {
                    return BlockStateId(raw);
                }
                if let Some(state) =
                    cached.chunk.sections().sections[section_index].try_get_homogeneous()
                {
                    return state;
                }
            }
            drop(chunks);
            return self.block_state_cached_slow(
                cache_index,
                chunk_x,
                chunk_z,
                section_index,
                local_x,
                local_y,
                local_z,
            );
        }

        self.block_state_uncached(pos, chunk_x, chunk_z)
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "cold slow path unpacked by inline block_state fast path"
    )]
    fn block_state_cached_slow(
        &self,
        cache_index: usize,
        chunk_x: i32,
        chunk_z: i32,
        section_index: usize,
        local_x: usize,
        local_y: usize,
        local_z: usize,
    ) -> BlockStateId {
        let mut chunks = self.chunks.borrow_mut();
        if let Some(cached) = chunks[cache_index].as_mut() {
            if !cached.building_cubes.is_empty() {
                cached.building_cubes[section_index] = None;
            }
            let sections = &cached.chunk.sections().sections;
            let (state, maybe_cube) =
                sections[section_index].get_block_state_or_building(local_x, local_y, local_z);
            if let Some(cube) = maybe_cube {
                if cached.building_cubes.is_empty() {
                    cached.building_cubes = vec![None; sections.len()].into_boxed_slice();
                }
                cached.building_cubes[section_index] = Some(cube);
            }
            return state;
        }
        drop(chunks);

        let chunk = self.chunk(chunk_x, chunk_z, ChunkStatus::Empty);
        let sections = &chunk.chunk.sections().sections;
        let (state, maybe_cube) =
            sections[section_index].get_block_state_or_building(local_x, local_y, local_z);
        let mut building_cubes = Box::default();
        if let Some(cube) = maybe_cube {
            let mut cubes = vec![None; sections.len()].into_boxed_slice();
            cubes[section_index] = Some(cube);
            building_cubes = cubes;
        }
        let mut chunks = self.chunks.borrow_mut();
        chunks[cache_index] = Some(CachedWorldGenChunk {
            access_mode: chunk.access_mode,
            holder: chunk.holder,
            chunk: chunk.chunk,
            verified_status: ChunkStatus::Empty,
            building_cubes,
        });
        state
    }

    #[cold]
    #[inline(never)]
    fn block_state_uncached(&self, pos: BlockPos, chunk_x: i32, chunk_z: i32) -> BlockStateId {
        self.with_cached_chunk(chunk_x, chunk_z, ChunkStatus::Empty, |chunk| {
            chunk.chunk.get_block_state(pos)
        })
    }

    /// Gets a block entity through the region dependency contract.
    ///
    /// # Panics
    /// Panics if the position's chunk is outside this step's direct dependencies.
    #[must_use]
    pub fn block_entity(&self, pos: BlockPos) -> Option<SharedBlockEntity> {
        let chunk_x = SectionPos::block_to_section_coord(pos.x());
        let chunk_z = SectionPos::block_to_section_coord(pos.z());
        self.with_cached_chunk(chunk_x, chunk_z, ChunkStatus::Empty, |chunk| {
            let block_entity = match chunk.access_mode {
                WorldGenAccessMode::ReadOnlyFull => {
                    FullChunkRef::from_full_context(chunk.chunk).get_block_entity(pos)
                }
                WorldGenAccessMode::WritableProto => chunk
                    .chunk
                    .get_block_entity(pos)
                    .or_else(|| chunk.chunk.promote_pending_block_entity(pos)),
            };
            if block_entity.is_none() && chunk.chunk.get_block_state(pos).has_block_entity() {
                log::warn!("Tried to access a block entity before it was created at {pos:?}");
            }
            block_entity
        })
    }

    /// Gets the biome id at quart coordinates through the region dependency contract.
    ///
    /// The vertical quart coordinate is clamped to the chunk's biome section range,
    /// matching vanilla `ChunkAccess.getNoiseBiome`.
    ///
    /// # Panics
    /// Panics if the position's chunk is outside this step's direct dependencies.
    #[must_use]
    pub fn noise_biome_id(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        let chunk_x = quart_x >> 2;
        let chunk_z = quart_z >> 2;
        let local_quart_x = (quart_x & 3) as usize;
        let local_quart_z = (quart_z & 3) as usize;

        self.with_cached_chunk(chunk_x, chunk_z, ChunkStatus::Biomes, |chunk| {
            let sections = chunk.chunk.sections();
            let (section_index, local_quart_y) =
                Self::biome_quart_y_indices(self.min_y(), sections.sections.len(), quart_y);
            let section = &sections.sections[section_index];

            section
                .read()
                .biomes
                .get(local_quart_x, local_quart_y, local_quart_z)
        })
    }

    /// Gets the vanilla-fuzzed biome id at a block position, short-circuiting Voronoi
    /// fuzzing when all 8 candidate quart corners lie inside homogeneous sections of
    /// the same biome within the containing chunk.
    #[must_use]
    pub(crate) fn fuzzed_biome_id(&self, biome_zoom_seed: i64, pos: BlockPos) -> u16 {
        let local_x = pos.x() & 15;
        let local_z = pos.z() & 15;
        if (2..=13).contains(&local_x) && (2..=13).contains(&local_z) {
            let chunk_x = SectionPos::block_to_section_coord(pos.x());
            let chunk_z = SectionPos::block_to_section_coord(pos.z());
            let uniform_biome =
                self.with_cached_chunk(chunk_x, chunk_z, ChunkStatus::Biomes, |chunk| {
                    let sections = chunk.chunk.sections();
                    let section_count = sections.sections.len();
                    let parent_y = (pos.y() - 2) >> 2;
                    let (sec0, _) =
                        Self::biome_quart_y_indices(self.min_y(), section_count, parent_y);
                    let (sec1, _) =
                        Self::biome_quart_y_indices(self.min_y(), section_count, parent_y + 1);
                    let uniform_in = |section: usize| match sections.sections[section].read().biomes
                    {
                        BiomePalette::Homogeneous(id) => Some(id),
                        _ => None,
                    };
                    let id = uniform_in(sec0)?;
                    (sec0 == sec1 || uniform_in(sec1) == Some(id)).then_some(id)
                });
            if let Some(id) = uniform_biome {
                return id;
            }
        }

        fuzzed_biome_at_block(biome_zoom_seed, pos, |quart| {
            self.noise_biome_id(quart.x, quart.y, quart.z)
        })
    }

    /// Sets a block state if the position is inside the step's write radius.
    ///
    /// Returns whether the write was accepted by the region. Positions outside the write
    /// radius are rejected without touching chunk data, matching vanilla's
    /// `WorldGenRegion.ensureCanWrite` gate.
    ///
    /// # Panics
    /// Panics if a position inside the write radius is not covered by this step's
    /// direct dependencies, or if the holder has not reached the declared status.
    #[must_use]
    pub fn set_block_state(&self, pos: BlockPos, state: BlockStateId, flags: UpdateFlags) -> bool {
        let Some((chunk_x, chunk_z, status)) = self.writable_chunk_for_pos(pos, "write block")
        else {
            return false;
        };
        let changed_proto = self.with_cached_chunk(chunk_x, chunk_z, status, |chunk| {
            if !chunk.access_mode.allows_writes() {
                // Vanilla exposes an already-Full dependency through
                // `ImposterProtoChunk(false)`, whose block writes are no-ops.
                return false;
            }
            let old_state = chunk.chunk.set_block_state_for_generation(
                chunk.published_status(),
                pos,
                state,
                flags,
            );
            if state.has_block_entity() {
                chunk.chunk.set_pending_block_entity_if_state(pos, state);
            } else if old_state.is_some_and(|old_state| old_state.has_block_entity()) {
                chunk.chunk.remove_block_entity_if_state(pos, state);
            }
            old_state.is_some()
        });
        if changed_proto {
            self.invalidate_cached_worldgen_heightmaps(chunk_x, chunk_z);
        }
        if !flags.contains(UpdateFlags::UPDATE_KNOWN_SHAPE)
            && let Some(postprocess_pos) = Self::postprocess_pos_for_state(state, pos)
        {
            self.mark_pos_for_postprocessing(postprocess_pos);
        }
        true
    }

    /// Mirrors the vanilla `Blocks` post-process hooks that can affect worldgen output.
    ///
    /// Vanilla hardcodes these callbacks in `Blocks.java`: mushrooms postprocess themselves,
    /// while soul sand and magma blocks postprocess the block above.
    fn postprocess_pos_for_state(state: BlockStateId, pos: BlockPos) -> Option<BlockPos> {
        let block = state.get_block();
        if block == &vanilla_blocks::BROWN_MUSHROOM || block == &vanilla_blocks::RED_MUSHROOM {
            Some(pos)
        } else if block == &vanilla_blocks::SOUL_SAND || block == &vanilla_blocks::MAGMA_BLOCK {
            Some(pos.above())
        } else {
            None
        }
    }

    /// Attaches block entity data at a writable worldgen position.
    ///
    /// This mirrors vanilla's feature paths that place a block first, then configure its block
    /// entity. For unimplemented types, the fallback keeps the NBT intact for later save/load.
    #[must_use]
    pub fn set_block_entity_data(
        &self,
        pos: BlockPos,
        block_entity_type: BlockEntityTypeRef,
        state: BlockStateId,
        nbt: NbtCompound,
    ) -> bool {
        let Some((chunk_x, chunk_z, status)) =
            self.writable_chunk_for_pos(pos, "write block entity")
        else {
            return false;
        };
        if !block_entity_type.is_valid(state.get_block()) {
            log::warn!(
                "Worldgen block entity {} at {pos:?} does not accept block {}",
                block_entity_type.key,
                state.get_block().key,
            );
            return false;
        }

        self.with_cached_chunk(chunk_x, chunk_z, status, |chunk| {
            if !chunk.access_mode.allows_writes() {
                return false;
            }
            let entity = BLOCK_ENTITIES.create_and_load_owned_or_unimplemented(
                block_entity_type,
                chunk.chunk.level_weak(),
                pos,
                state,
                nbt,
            );
            chunk.chunk.set_block_entity(entity)
        })
    }

    /// Removes block entity data at a writable worldgen position.
    #[must_use]
    pub fn remove_block_entity(&self, pos: BlockPos) -> bool {
        let Some((chunk_x, chunk_z, status)) =
            self.writable_chunk_for_pos(pos, "remove block entity")
        else {
            return false;
        };

        self.with_cached_chunk(chunk_x, chunk_z, status, |chunk| {
            if chunk.access_mode.allows_writes() {
                chunk.chunk.remove_block_entity(pos);
            }
        });
        true
    }

    /// Adds an entity to the chunk that owns its position.
    ///
    /// Vanilla `WorldGenRegion.addFreshEntity` does not call `ensureCanWrite`, so entity
    /// insertion is allowed anywhere covered by the generation step's chunk dependencies.
    #[must_use]
    pub fn add_fresh_entity(&self, entity: SharedEntity) -> bool {
        let pos = BlockPos::from(entity.position());
        let (chunk_x, chunk_z, status) = self.dependency_chunk_for_pos(pos, "add entity");

        self.with_cached_chunk(chunk_x, chunk_z, status, |chunk| {
            if chunk.access_mode.allows_writes() {
                chunk.chunk.add_entity(entity)
            } else {
                drop(entity);
                true
            }
        })
    }

    /// Schedules a block tick in the chunk that owns the target position.
    ///
    /// Vanilla `WorldGenTickAccess` resolves the owning chunk directly and does not apply
    /// `WorldGenRegion.ensureCanWrite`, so ticks can be recorded outside the block write radius
    /// as long as the generation step declared the chunk dependency.
    #[must_use]
    pub fn schedule_block_tick(
        &self,
        pos: BlockPos,
        block: BlockRef,
        _delay: i32,
        priority: TickPriority,
    ) -> bool {
        let (chunk_x, chunk_z, status) = self.dependency_chunk_for_pos(pos, "schedule block tick");
        self.with_cached_chunk(chunk_x, chunk_z, status, |chunk| {
            if chunk.access_mode.allows_writes() {
                chunk.chunk.schedule_block_tick(pos, block, priority);
            }
        });
        true
    }

    /// Schedules a block tick with vanilla's normal priority.
    #[must_use]
    pub fn schedule_block_tick_default(&self, pos: BlockPos, block: BlockRef, delay: i32) -> bool {
        self.schedule_block_tick(pos, block, delay, TickPriority::Normal)
    }

    /// Schedules a fluid tick in the chunk that owns the target position.
    ///
    /// This mirrors vanilla tick scheduling and intentionally does not apply the block write radius.
    #[must_use]
    pub fn schedule_fluid_tick(
        &self,
        pos: BlockPos,
        fluid: FluidRef,
        _delay: i32,
        priority: TickPriority,
    ) -> bool {
        let (chunk_x, chunk_z, status) = self.dependency_chunk_for_pos(pos, "schedule fluid tick");
        self.with_cached_chunk(chunk_x, chunk_z, status, |chunk| {
            if chunk.access_mode.allows_writes() {
                chunk.chunk.schedule_fluid_tick(pos, fluid, priority);
            }
        });
        true
    }

    /// Schedules a fluid tick with vanilla's normal priority.
    #[must_use]
    pub fn schedule_fluid_tick_default(&self, pos: BlockPos, fluid: FluidRef, delay: i32) -> bool {
        self.schedule_fluid_tick(pos, fluid, delay, TickPriority::Normal)
    }

    /// Marks a position for vanilla proto-chunk postprocessing after full promotion.
    ///
    /// # Panics
    /// Panics if the target chunk is outside this step's direct dependencies.
    pub fn mark_pos_for_postprocessing(&self, pos: BlockPos) {
        let chunk_x = SectionPos::block_to_section_coord(pos.x());
        let chunk_z = SectionPos::block_to_section_coord(pos.z());
        self.with_cached_chunk(chunk_x, chunk_z, ChunkStatus::Empty, |chunk| {
            if chunk.access_mode.allows_writes() {
                chunk.chunk.mark_pos_for_postprocessing(pos);
            }
        });
    }

    /// Gets the first available Y coordinate for a heightmap column.
    ///
    /// Mirrors vanilla `WorldGenRegion.getHeight`, which requests the target
    /// chunk at `EMPTY` and then reads whichever generated status the step
    /// dependency cache already holds for that chunk.
    #[must_use]
    pub fn height_at(&self, heightmap_type: HeightmapType, x: i32, z: i32) -> i32 {
        let chunk_x = SectionPos::block_to_section_coord(x);
        let chunk_z = SectionPos::block_to_section_coord(z);
        let local_x = (x & 15) as usize;
        let local_z = (z & 15) as usize;
        self.with_cached_chunk(chunk_x, chunk_z, ChunkStatus::Empty, |chunk| {
            match chunk.access_mode {
                // Never copy a Full heightmap into the region cache. Runtime
                // block changes update the canonical final maps, and vanilla's
                // read-only imposter delegates each query to the wrapped chunk.
                WorldGenAccessMode::ReadOnlyFull => {
                    chunk.full_imposter_height_at(heightmap_type, local_x, local_z)
                }
                WorldGenAccessMode::WritableProto => self.cached_proto_height_at(
                    chunk.chunk,
                    heightmap_type,
                    chunk_x,
                    chunk_z,
                    local_x + local_z * 16,
                ),
            }
        })
    }

    /// Returns whether any column in this inclusive rectangle reaches `min_height`.
    ///
    /// Visits chunks in x-then-z order so the first lookup per chunk preserves
    /// normal access validation and cache population order without copying
    /// cached heightmap arrays.
    #[must_use]
    pub fn any_height_at_least(
        &self,
        heightmap_type: HeightmapType,
        (min_x, min_z): (i32, i32),
        (max_x, max_z): (i32, i32),
        min_height: i32,
    ) -> bool {
        if min_x > max_x || min_z > max_z {
            return false;
        }

        let min_chunk_x = SectionPos::block_to_section_coord(min_x);
        let max_chunk_x = SectionPos::block_to_section_coord(max_x);
        let min_chunk_z = SectionPos::block_to_section_coord(min_z);
        let max_chunk_z = SectionPos::block_to_section_coord(max_z);

        for chunk_x in min_chunk_x..=max_chunk_x {
            let x0 = min_x.max(chunk_x << 4);
            let x1 = max_x.min((chunk_x << 4) + 15);
            for chunk_z in min_chunk_z..=max_chunk_z {
                let z0 = min_z.max(chunk_z << 4);
                let z1 = max_z.min((chunk_z << 4) + 15);

                // First lookup validates chunk access and populates the proto cache.
                if self.height_at(heightmap_type, x0, z0) >= min_height {
                    return true;
                }
                if x0 == x1 && z0 == z1 {
                    continue;
                }

                if let Some(found) = self.scan_cached_proto_height_rect(
                    heightmap_type,
                    chunk_x,
                    chunk_z,
                    (x0 & 15) as usize..=(x1 & 15) as usize,
                    (z0 & 15) as usize..=(z1 & 15) as usize,
                    min_height,
                ) {
                    if found {
                        return true;
                    }
                    continue;
                }

                for x in x0..=x1 {
                    let z_start = if x == x0 { z0 + 1 } else { z0 };
                    for z in z_start..=z1 {
                        if self.height_at(heightmap_type, x, z) >= min_height {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn scan_cached_proto_height_rect(
        &self,
        heightmap_type: HeightmapType,
        chunk_x: i32,
        chunk_z: i32,
        x_bounds: RangeInclusive<usize>,
        z_bounds: RangeInclusive<usize>,
        min_height: i32,
    ) -> Option<bool> {
        let cache_index = self.chunk_cache_index(chunk_x, chunk_z)?;
        let writable = self
            .chunks
            .borrow()
            .get(cache_index)
            .and_then(Option::as_ref)
            .is_some_and(|cached| cached.access_mode == WorldGenAccessMode::WritableProto);
        if !writable {
            return None;
        }

        let heightmaps = self.worldgen_heightmaps.borrow();
        let columns = heightmaps.get(cache_index)?.get(heightmap_type)?;
        for local_z in z_bounds {
            let row = &columns[local_z * 16..(local_z + 1) * 16];
            if row[*x_bounds.start()..=*x_bounds.end()]
                .iter()
                .any(|&height| height >= min_height)
            {
                return Some(true);
            }
        }
        Some(false)
    }

    fn cached_proto_height_at(
        &self,
        proto: &Chunk,
        heightmap_type: HeightmapType,
        chunk_x: i32,
        chunk_z: i32,
        column_index: usize,
    ) -> i32 {
        if !CachedWorldgenHeightmaps::supports(heightmap_type)
            || self.step.target_status == ChunkStatus::Spawn
        {
            return proto.generation_height_at(
                heightmap_type,
                column_index % 16,
                column_index / 16,
            );
        }
        let Some(cache_index) = self.chunk_cache_index(chunk_x, chunk_z) else {
            return proto.generation_height_at(
                heightmap_type,
                column_index % 16,
                column_index / 16,
            );
        };

        {
            let heightmaps = self.worldgen_heightmaps.borrow();
            let Some(cached) = heightmaps.get(cache_index) else {
                panic!("Worldgen heightmap cache index {cache_index} escaped its storage");
            };
            if let Some(columns) = cached.get(heightmap_type) {
                return columns[column_index];
            }
        }

        let columns = Self::proto_heightmap_columns(proto, heightmap_type);
        let height = columns[column_index];
        let mut heightmaps = self.worldgen_heightmaps.borrow_mut();
        let Some(cached) = heightmaps.get_mut(cache_index) else {
            panic!("Worldgen heightmap cache index {cache_index} escaped its storage");
        };
        cached.set(heightmap_type, columns);
        height
    }

    fn proto_heightmap_columns(proto: &Chunk, heightmap_type: HeightmapType) -> Box<[i32; 256]> {
        {
            let heightmaps = proto.heightmaps.read();
            if let Some(heightmap) = heightmaps.get(heightmap_type) {
                return Self::copy_heightmap_columns(heightmap, proto.min_y());
            }
        }

        let mut heightmaps = proto.heightmaps.write();
        heightmaps.prime_from_sections(
            &[heightmap_type],
            proto.min_y(),
            proto.height(),
            &proto.sections.sections,
        );
        let Some(heightmap) = heightmaps.get(heightmap_type) else {
            panic!("heightmap {heightmap_type:?} missing after priming");
        };

        Self::copy_heightmap_columns(heightmap, proto.min_y())
    }

    fn invalidate_cached_worldgen_heightmaps(&self, chunk_x: i32, chunk_z: i32) {
        let Some(cache_index) = self.chunk_cache_index(chunk_x, chunk_z) else {
            return;
        };
        let mut heightmaps = self.worldgen_heightmaps.borrow_mut();
        let Some(cached) = heightmaps.get_mut(cache_index) else {
            panic!("Worldgen heightmap cache index {cache_index} escaped its storage");
        };
        *cached = CachedWorldgenHeightmaps::default();
    }

    fn copy_heightmap_columns(heightmap: &Heightmap, min_y: i32) -> Box<[i32; 256]> {
        let mut columns = Box::new([0; 256]);
        for (index, &height) in heightmap.raw_data().iter().enumerate() {
            columns[index] = i32::from(height) + min_y;
        }
        columns
    }

    pub(crate) fn bulk_section_access_for_ore<'profile>(
        &self,
        profile: Option<&'profile RefCell<OreFeatureStats>>,
    ) -> WorldGenBulkSectionAccess<'_, 'a, 'profile> {
        WorldGenBulkSectionAccess::new(self, profile)
    }

    fn writable_chunk_for_pos(
        &self,
        pos: BlockPos,
        action: &str,
    ) -> Option<(i32, i32, ChunkStatus)> {
        let chunk_x = SectionPos::block_to_section_coord(pos.x());
        let chunk_z = SectionPos::block_to_section_coord(pos.z());

        if !self.can_write_to_chunk(chunk_x, chunk_z) {
            log::error!(
                "Worldgen attempted to {action} at ({}, {}, {}) outside {:?} write radius {} centered on ({}, {})",
                pos.x(),
                pos.y(),
                pos.z(),
                self.step.target_status,
                self.step.block_state_write_radius,
                self.center.0.x,
                self.center.0.y,
            );
            return None;
        }

        let Some(status) = self.required_status_at(chunk_x, chunk_z) else {
            panic!(
                "Worldgen attempted to {action} at ({}, {}, {}) in chunk ({chunk_x}, {chunk_z}), \
                 but {:?} declares no direct dependency for that chunk",
                pos.x(),
                pos.y(),
                pos.z(),
                self.step.target_status,
            );
        };

        Some((chunk_x, chunk_z, status))
    }

    fn dependency_chunk_for_pos(&self, pos: BlockPos, action: &str) -> (i32, i32, ChunkStatus) {
        let chunk_x = SectionPos::block_to_section_coord(pos.x());
        let chunk_z = SectionPos::block_to_section_coord(pos.z());
        let Some(status) = self.required_status_at(chunk_x, chunk_z) else {
            panic!(
                "Worldgen attempted to {action} at ({}, {}, {}) in chunk ({chunk_x}, {chunk_z}), \
                 but {:?} declares no direct dependency for that chunk",
                pos.x(),
                pos.y(),
                pos.z(),
                self.step.target_status,
            );
        };

        (chunk_x, chunk_z, status)
    }

    const fn chessboard_distance(center: ChunkPos, chunk_x: i32, chunk_z: i32) -> usize {
        let dx = abs_diff(center.0.x, chunk_x);
        let dz = abs_diff(center.0.y, chunk_z);
        if dx > dz { dx as usize } else { dz as usize }
    }

    fn biome_quart_y_indices(min_y: i32, section_count: usize, quart_y: i32) -> (usize, usize) {
        let Some(total_quart_y) = section_count.checked_mul(4) else {
            panic!("Worldgen chunk section count {section_count} overflows biome quart range");
        };
        assert!(
            total_quart_y > 0,
            "Worldgen chunk must have at least one biome section"
        );

        let relative_quart_y = i64::from(quart_y) - i64::from(min_y >> 2);
        let max_relative_quart_y = total_quart_y - 1;
        let clamped_relative_quart_y = if relative_quart_y <= 0 {
            0
        } else {
            usize::try_from(relative_quart_y).map_or(max_relative_quart_y, |relative| {
                relative.min(max_relative_quart_y)
            })
        };

        (clamped_relative_quart_y / 4, clamped_relative_quart_y & 3)
    }
}

impl<'region, 'world, 'profile> WorldGenBulkSectionAccess<'region, 'world, 'profile> {
    fn new(
        region: &'region WorldGenRegion<'world>,
        ore_profile: Option<&'profile RefCell<OreFeatureStats>>,
    ) -> Self {
        Self {
            region,
            chunk_cache_radius: region.chunk_cache_radius,
            chunks: BulkSectionChunkMap::default(),
            air: REGISTRY.blocks.get_default_state_id(&vanilla_blocks::AIR),
            ore_profile,
        }
    }

    pub(crate) fn record_ore_candidate_position(&mut self) {
        self.with_ore_profile(OreFeatureStats::record_candidate_position);
    }

    pub(crate) fn record_ore_unique_position(&mut self) {
        self.with_ore_profile(OreFeatureStats::record_unique_position);
    }

    pub(crate) fn record_ore_write_allowed_position(&mut self) {
        self.with_ore_profile(OreFeatureStats::record_write_allowed_position);
    }

    pub(crate) fn ore_target_block_state(&mut self, pos: BlockPos) -> BlockStateId {
        self.with_ore_profile(OreFeatureStats::record_target_read);
        self.block_state(pos)
    }

    pub(crate) fn ore_neighbor_block_state(&mut self, pos: BlockPos) -> BlockStateId {
        self.with_ore_profile(OreFeatureStats::record_neighbor_read);
        self.block_state(pos)
    }

    /// Replaces an ore target block after reading it under the section write lock.
    ///
    /// This is only suitable for ore paths that do not need neighbor reads while deciding
    /// whether the replacement is allowed.
    #[must_use]
    pub(crate) fn replace_ore_target_block_state(
        &mut self,
        pos: BlockPos,
        replacement: impl FnOnce(BlockStateId) -> Option<BlockStateId>,
    ) -> bool {
        self.with_ore_profile(OreFeatureStats::record_target_read);
        let ore_profile = self.ore_profile;
        let started_at = ore_profile.map(|_| Instant::now());
        let Some(key) = self.writable_section_key(pos) else {
            Self::record_ore_write_time(ore_profile, started_at);
            return false;
        };

        let chunk = self.chunk(key.chunk_x, key.chunk_z, key.status);
        if !chunk.access_mode.allows_writes() {
            Self::record_ore_write_time(ore_profile, started_at);
            return false;
        }
        let Some(section) = chunk.chunk.sections().sections.get(key.section_index) else {
            panic!(
                "Worldgen bulk section write at ({}, {}, {}) resolved missing section index {}",
                pos.x(),
                pos.y(),
                pos.z(),
                key.section_index
            );
        };

        let mut section_guard = Self::ore_section_write_guard(ore_profile, section, key);

        let local_x = Self::local_coord(pos.x());
        let local_y = Self::local_coord(pos.y());
        let local_z = Self::local_coord(pos.z());
        let old_state = section_guard.states().get(local_x, local_y, local_z);
        let Some(state) = replacement(old_state) else {
            Self::record_ore_write_time(ore_profile, started_at);
            return false;
        };

        let old_state = Self::set_bulk_block_state(
            chunk.holder,
            &mut section_guard,
            local_x,
            local_y,
            local_z,
            state,
        );
        Self::with_ore_profile_ref(ore_profile, OreFeatureStats::record_write);
        if old_state != state {
            chunk.chunk.mark_dirty();
        }

        Self::record_ore_write_time(ore_profile, started_at);
        true
    }

    /// Replaces already-filtered ore target positions that all belong to one section.
    #[expect(
        clippy::too_many_lines,
        reason = "keeps homogeneous, building, and heterogeneous ore-replacement fast paths together"
    )]
    pub(crate) fn replace_ore_target_block_states_in_section(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
        section_index: usize,
        positions: &[PackedSectionBlockPos],
        mut replacement: impl FnMut(BlockStateId, i32) -> Option<BlockStateId>,
    ) -> u64 {
        let ore_profile = self.ore_profile;
        let started_at = ore_profile.map(|_| Instant::now());
        if !self.region.can_write_to_chunk(chunk_x, chunk_z) {
            Self::record_ore_write_time(ore_profile, started_at);
            return 0;
        }
        Self::with_ore_profile_ref(ore_profile, |profile| {
            profile.record_write_allowed_positions(positions.len() as u64);
        });
        let Some(status) = self.region.required_status_at(chunk_x, chunk_z) else {
            panic!(
                "Worldgen attempted to bulk write ore in chunk ({chunk_x}, {chunk_z}), \
                 but {:?} declares no direct dependency for that chunk",
                self.region.step.target_status,
            );
        };
        let key = WritableSectionKey {
            chunk_x,
            chunk_z,
            status,
            section_index,
        };
        let section_base_y = self.region.min_y() + (section_index as i32) * 16;
        let chunk = self.chunk(chunk_x, chunk_z, status);
        if !chunk.access_mode.allows_writes() {
            Self::record_ore_write_time(ore_profile, started_at);
            return 0;
        }
        let Some(section) = chunk.chunk.sections().sections.get(section_index) else {
            panic!(
                "Worldgen bulk section write in chunk ({chunk_x}, {chunk_z}) resolved missing section index {section_index}",
            );
        };

        // Skip acquiring the exclusive write lock when a homogeneous section has no matching targets.
        if ore_profile.is_none()
            && let Some(old_state) = section.try_get_homogeneous()
            && !positions
                .iter()
                .any(|pos| replacement(old_state, section_base_y + i32::from(pos.y())).is_some())
        {
            return 0;
        }

        let mut section_guard = Self::ore_section_write_guard(ore_profile, section, key);
        let mut placed = 0_u64;
        let mut dirty = false;

        if let Some(profile) = ore_profile {
            for &pos in positions {
                Self::with_ore_profile_ref(Some(profile), OreFeatureStats::record_target_read);
                let local_x = usize::from(pos.x());
                let local_y = usize::from(pos.y());
                let local_z = usize::from(pos.z());
                let old_state = section_guard.states().get(local_x, local_y, local_z);
                if let Some(state) = replacement(old_state, section_base_y + local_y as i32) {
                    let old_state = Self::set_bulk_block_state(
                        chunk.holder,
                        &mut section_guard,
                        local_x,
                        local_y,
                        local_z,
                        state,
                    );
                    Self::with_ore_profile_ref(Some(profile), OreFeatureStats::record_write);
                    dirty |= old_state != state;
                    placed += 1;
                }
            }
        } else {
            let Some(published_status) = chunk.holder.published_status() else {
                panic!("worldgen chunk data cannot lose its published status");
            };
            if !chunk.chunk.tracks_generation_writes(published_status) {
                if let BlockPalette::Homogeneous(old_state) = section_guard.states() {
                    let old_state = *old_state;
                    let mut first_match = None;
                    for (idx, &pos) in positions.iter().enumerate() {
                        let local_y = usize::from(pos.y());
                        if let Some(state) = replacement(old_state, section_base_y + local_y as i32)
                        {
                            first_match = Some((idx, pos, state));
                            break;
                        }
                    }
                    if let Some((start_idx, first_pos, first_state)) = first_match {
                        section_guard.states_mut().enter_building_mode();
                        let Some(cube) = section_guard.states().as_building_atomics() else {
                            unreachable!("just entered building mode");
                        };
                        let first_linear = (usize::from(first_pos.y()) << 8)
                            | (usize::from(first_pos.z()) << 4)
                            | usize::from(first_pos.x());
                        cube[first_linear].store(first_state.0, Ordering::Relaxed);
                        dirty |= old_state != first_state;
                        placed += 1;
                        for &pos in &positions[start_idx + 1..] {
                            let local_y = usize::from(pos.y());
                            let linear =
                                (local_y << 8) | (usize::from(pos.z()) << 4) | usize::from(pos.x());
                            let prev = BlockStateId(cube[linear].load(Ordering::Relaxed));
                            if let Some(state) = replacement(prev, section_base_y + local_y as i32)
                            {
                                cube[linear].store(state.0, Ordering::Relaxed);
                                dirty |= prev != state;
                                placed += 1;
                            }
                        }
                    }
                } else if matches!(section_guard.states(), BlockPalette::Building(_)) {
                    // Trigger DerefMut once so stable_air_occupancy is invalidated before mutation.
                    let _ = section_guard.states_mut();
                    let Some(cube) = section_guard.states().as_building_atomics() else {
                        unreachable!("checked Building variant");
                    };
                    for &pos in positions {
                        let local_y = usize::from(pos.y());
                        let linear =
                            (local_y << 8) | (usize::from(pos.z()) << 4) | usize::from(pos.x());
                        let prev = BlockStateId(cube[linear].load(Ordering::Relaxed));
                        if let Some(state) = replacement(prev, section_base_y + local_y as i32) {
                            cube[linear].store(state.0, Ordering::Relaxed);
                            dirty |= prev != state;
                            placed += 1;
                        }
                    }
                } else {
                    for &pos in positions {
                        let local_x = usize::from(pos.x());
                        let local_y = usize::from(pos.y());
                        let local_z = usize::from(pos.z());
                        let old_state = section_guard.states().get(local_x, local_y, local_z);
                        if let Some(state) = replacement(old_state, section_base_y + local_y as i32)
                        {
                            let old_state = section_guard
                                .set_block_state_for_generation(local_x, local_y, local_z, state);
                            dirty |= old_state != state;
                            placed += 1;
                        }
                    }
                }
            } else {
                for &pos in positions {
                    let local_x = usize::from(pos.x());
                    let local_y = usize::from(pos.y());
                    let local_z = usize::from(pos.z());
                    let old_state = section_guard.states().get(local_x, local_y, local_z);
                    if let Some(state) = replacement(old_state, section_base_y + local_y as i32) {
                        section_guard.finalize_generation_counts_if_needed();
                        let old_state =
                            section_guard.set_block_state(local_x, local_y, local_z, state);
                        dirty |= old_state != state;
                        placed += 1;
                    }
                }
            }
        }

        drop(section_guard);
        if dirty {
            chunk.chunk.mark_dirty();
        }

        Self::record_ore_write_time(ore_profile, started_at);
        placed
    }

    /// Reads a block state through cached section access.
    ///
    /// Out-of-height reads return air, matching vanilla `BulkSectionAccess.getBlockState`.
    #[must_use]
    pub(crate) fn block_state(&mut self, pos: BlockPos) -> BlockStateId {
        let ore_profile = self.ore_profile;
        let started_at = ore_profile.map(|_| Instant::now());
        let air = self.air;
        let Some(section_index) =
            Self::section_index(self.region.min_y(), self.region.height(), pos.y())
        else {
            Self::record_ore_read_time(ore_profile, started_at);
            return air;
        };

        let chunk_x = SectionPos::block_to_section_coord(pos.x());
        let chunk_z = SectionPos::block_to_section_coord(pos.z());
        let chunk = self.chunk(chunk_x, chunk_z, ChunkStatus::Empty);
        if ore_profile.is_none() && chunk.access_mode.allows_writes() {
            return self.region.block_state(pos);
        }
        let Some(section) = Self::section_for_read(chunk, section_index) else {
            Self::record_ore_read_time(ore_profile, started_at);
            return air;
        };

        Self::with_ore_profile_ref(ore_profile, |profile| {
            profile.record_section_read_attempt(chunk_x, chunk_z, section_index);
        });
        let section_guard = if let Some(profile) = ore_profile {
            if let Some(guard) = section.try_read() {
                guard
            } else {
                if let Ok(mut profile) = profile.try_borrow_mut() {
                    profile.record_section_read_contention();
                }
                let wait_started_at = Instant::now();
                let guard = section.read();
                if let Ok(mut profile) = profile.try_borrow_mut() {
                    profile.record_read_contention_wait_time(wait_started_at.elapsed());
                }
                guard
            }
        } else {
            section.read()
        };
        let state = section_guard.states().get(
            Self::local_coord(pos.x()),
            Self::local_coord(pos.y()),
            Self::local_coord(pos.z()),
        );
        Self::record_ore_read_time(ore_profile, started_at);
        state
    }

    /// Resolves the section exposed by vanilla `BulkSectionAccess`.
    ///
    /// A read-only `ImposterProtoChunk` exposes its own empty proto sections through
    /// `getSection`, even though ordinary chunk reads delegate to the wrapped Full chunk.
    fn section_for_read<'chunk>(
        chunk: &'chunk CachedWorldGenChunk<'_>,
        section_index: usize,
    ) -> Option<&'chunk SectionHolder> {
        if !chunk.access_mode.allows_writes() {
            return None;
        }
        chunk.chunk.sections().sections.get(section_index)
    }

    /// Writes a block state directly to the containing section.
    ///
    /// This mirrors vanilla `BulkSectionAccess` by skipping heightmaps, neighbor updates,
    /// block entity callbacks, and other `WorldGenRegion.setBlock` side effects. Steel also
    /// defers section block counts until light initialization, matching the rest of its
    /// pre-light worldgen write paths.
    #[must_use]
    pub(crate) fn set_block_state(&mut self, pos: BlockPos, state: BlockStateId) -> bool {
        let ore_profile = self.ore_profile;
        let started_at = ore_profile.map(|_| Instant::now());
        let Some(key) = self.writable_section_key(pos) else {
            Self::record_ore_write_time(ore_profile, started_at);
            return false;
        };

        let chunk = self.chunk(key.chunk_x, key.chunk_z, key.status);
        if !chunk.access_mode.allows_writes() {
            Self::record_ore_write_time(ore_profile, started_at);
            return true;
        }
        let Some(section) = chunk.chunk.sections().sections.get(key.section_index) else {
            panic!(
                "Worldgen bulk section write at ({}, {}, {}) resolved missing section index {}",
                pos.x(),
                pos.y(),
                pos.z(),
                key.section_index
            );
        };

        let mut section_guard = Self::ore_section_write_guard(ore_profile, section, key);
        let old_state = Self::set_bulk_block_state(
            chunk.holder,
            &mut section_guard,
            Self::local_coord(pos.x()),
            Self::local_coord(pos.y()),
            Self::local_coord(pos.z()),
            state,
        );
        Self::with_ore_profile_ref(ore_profile, OreFeatureStats::record_write);
        if old_state != state {
            chunk.chunk.mark_dirty();
        }

        Self::record_ore_write_time(ore_profile, started_at);
        true
    }

    fn writable_section_key(&self, pos: BlockPos) -> Option<WritableSectionKey> {
        let (chunk_x, chunk_z, status) = self
            .region
            .writable_chunk_for_pos(pos, "bulk write block")?;
        let section_index =
            Self::section_index(self.region.min_y(), self.region.height(), pos.y())?;
        Some(WritableSectionKey {
            chunk_x,
            chunk_z,
            status,
            section_index,
        })
    }

    fn set_bulk_block_state(
        holder: &ChunkHolder,
        section: &mut SectionWriteGuard<'_>,
        local_x: usize,
        local_y: usize,
        local_z: usize,
        state: BlockStateId,
    ) -> BlockStateId {
        let Some((status, chunk)) = holder
            .published_status()
            .and_then(|status| Some((status, holder.try_chunk(status)?)))
        else {
            panic!("worldgen chunk data cannot lose its published status");
        };
        if !chunk.tracks_generation_writes(status) {
            return section.set_block_state_for_generation(local_x, local_y, local_z, state);
        }

        section.finalize_generation_counts_if_needed();
        section.set_block_state(local_x, local_y, local_z, state)
    }

    fn ore_section_write_guard<'section>(
        ore_profile: Option<&RefCell<OreFeatureStats>>,
        section: &'section SectionHolder,
        key: WritableSectionKey,
    ) -> SectionWriteGuard<'section> {
        Self::with_ore_profile_ref(ore_profile, |profile| {
            profile.record_section_write_attempt(key.chunk_x, key.chunk_z, key.section_index);
        });
        if let Some(profile) = ore_profile {
            if let Some(guard) = section.try_write() {
                guard
            } else {
                if let Ok(mut profile) = profile.try_borrow_mut() {
                    profile.record_section_write_contention();
                }
                let wait_started_at = Instant::now();
                let guard = section.write();
                if let Ok(mut profile) = profile.try_borrow_mut() {
                    profile.record_write_contention_wait_time(wait_started_at.elapsed());
                }
                guard
            }
        } else {
            section.write()
        }
    }

    /// Returns whether a section-local write would be allowed for this position.
    #[must_use]
    pub(crate) const fn can_write_to_pos(&self, pos: BlockPos) -> bool {
        self.region.can_write_to_chunk(
            SectionPos::block_to_section_coord(pos.x()),
            SectionPos::block_to_section_coord(pos.z()),
        )
    }

    fn chunk(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
        status: ChunkStatus,
    ) -> &CachedWorldGenChunk<'region> {
        let Some(cache_key) = self.chunk_cache_key(chunk_x, chunk_z) else {
            panic!(
                "Worldgen bulk section requested chunk ({chunk_x}, {chunk_z}) outside the region cache centered on ({}, {})",
                self.region.center.0.x, self.region.center.0.y
            );
        };

        match self
            .chunks
            .get(&cache_key)
            .map(|cached| cached.verified_status)
        {
            Some(verified_status) if status > verified_status => {
                self.with_ore_profile(OreFeatureStats::record_chunk_status_upgrade);
                let _ = self.region.chunk(chunk_x, chunk_z, status);
                let Some(cached) = self.chunks.get_mut(&cache_key) else {
                    panic!(
                        "Worldgen bulk section cache lost verified chunk ({chunk_x}, {chunk_z})"
                    );
                };
                cached.verified_status = status;
            }
            Some(_) => {}
            None => {
                self.with_ore_profile(OreFeatureStats::record_chunk_cache_miss);
                let chunk = self.region.chunk(chunk_x, chunk_z, status);
                self.chunks.insert(
                    cache_key,
                    CachedWorldGenChunk {
                        access_mode: chunk.access_mode,
                        holder: chunk.holder,
                        chunk: chunk.chunk,
                        verified_status: status,
                        building_cubes: Box::default(),
                    },
                );
            }
        }

        let Some(cached) = self.chunks.get(&cache_key) else {
            panic!("Worldgen bulk section cache failed to store chunk ({chunk_x}, {chunk_z})");
        };
        cached
    }

    fn chunk_cache_key(&self, chunk_x: i32, chunk_z: i32) -> Option<i64> {
        let radius = self.chunk_cache_radius;
        let rel_x = chunk_x.checked_sub(self.region.center.0.x)?;
        let rel_z = chunk_z.checked_sub(self.region.center.0.y)?;
        if rel_x < -radius || rel_x > radius || rel_z < -radius || rel_z > radius {
            return None;
        }

        Some(PackedChunkPos::from(ChunkPos::new(rel_x, rel_z)).as_raw())
    }

    fn section_index(min_y: i32, height: i32, y: i32) -> Option<usize> {
        if y < min_y || y >= min_y + height {
            return None;
        }

        usize::try_from((y - min_y) / 16).ok()
    }

    const fn local_coord(coord: i32) -> usize {
        (coord & 15) as usize
    }

    fn record_ore_read_time(
        profile: Option<&RefCell<OreFeatureStats>>,
        started_at: Option<Instant>,
    ) {
        if let Some(started_at) = started_at {
            Self::with_ore_profile_ref(profile, |profile| {
                profile.record_read_time(started_at.elapsed());
            });
        }
    }

    fn record_ore_write_time(
        profile: Option<&RefCell<OreFeatureStats>>,
        started_at: Option<Instant>,
    ) {
        if let Some(started_at) = started_at {
            Self::with_ore_profile_ref(profile, |profile| {
                profile.record_write_time(started_at.elapsed());
            });
        }
    }

    fn with_ore_profile(&self, f: impl FnOnce(&mut OreFeatureStats)) {
        Self::with_ore_profile_ref(self.ore_profile, f);
    }

    fn with_ore_profile_ref(
        profile: Option<&RefCell<OreFeatureStats>>,
        f: impl FnOnce(&mut OreFeatureStats),
    ) {
        let Some(profile) = profile else {
            return;
        };
        if let Ok(mut profile) = profile.try_borrow_mut() {
            f(&mut profile);
        }
    }
}

const fn abs_diff(left: i32, right: i32) -> i32 {
    if left >= right {
        left - right
    } else {
        right - left
    }
}

impl LevelReader for WorldGenRegion<'_> {
    fn get_block_state(&self, pos: BlockPos) -> BlockStateId {
        self.block_state(pos)
    }

    fn get_block_entity(&self, pos: BlockPos) -> Option<SharedBlockEntity> {
        self.block_entity(pos)
    }

    fn is_face_sturdy_for(
        &self,
        state: BlockStateId,
        pos: BlockPos,
        direction: Direction,
        support_type: SupportType,
    ) -> bool {
        BLOCK_BEHAVIORS
            .get_behavior(state.get_block())
            .is_face_sturdy(state, self, pos, direction, support_type)
    }

    fn raw_brightness(&self, pos: BlockPos, sky_darkening: u8) -> u8 {
        let has_skylight = self.context.world().dimension_type.has_skylight;
        if self.step.target_status > ChunkStatus::Light {
            return self.with_generated_light(pos, |light| {
                let sky_light = if has_skylight {
                    light.get_light_value(LightLayer::Sky, pos)
                } else {
                    0
                };

                let block_light = light.get_light_value(LightLayer::Block, pos);
                sky_light.saturating_sub(sky_darkening).max(block_light)
            });
        }

        if has_skylight {
            MAX_LIGHT_LEVEL.saturating_sub(sky_darkening)
        } else {
            0
        }
    }

    fn can_see_sky(&self, pos: BlockPos) -> bool {
        if !self.context.world().dimension_type.has_skylight {
            return false;
        }

        if self.step.target_status > ChunkStatus::Light {
            return self.with_generated_light(pos, |light| {
                light.get_light_value(LightLayer::Sky, pos) >= MAX_LIGHT_LEVEL
            });
        }

        self.height_at(HeightmapType::MotionBlocking, pos.x(), pos.z()) <= pos.y()
    }

    fn ambient_light(&self) -> f32 {
        self.context.world().dimension_type.ambient_light
    }

    fn height_at(&self, heightmap_type: HeightmapType, x: i32, z: i32) -> i32 {
        WorldGenRegion::height_at(self, heightmap_type, x, z)
    }

    fn min_y(&self) -> i32 {
        WorldGenRegion::min_y(self)
    }

    fn height(&self) -> i32 {
        WorldGenRegion::height(self)
    }

    fn sea_level(&self) -> i32 {
        WorldGenRegion::sea_level(self)
    }
}

impl ScheduledTickAccess for WorldGenRegion<'_> {
    fn fluid_tick_delay(&self, fluid: FluidRef) -> i32 {
        FLUID_BEHAVIORS
            .get_behavior(fluid)
            .tick_delay(&self.context.world())
    }

    fn schedule_block_tick_default(&self, pos: BlockPos, block: BlockRef, delay: i32) -> bool {
        WorldGenRegion::schedule_block_tick_default(self, pos, block, delay)
    }

    fn schedule_fluid_tick_default(&self, pos: BlockPos, fluid: FluidRef, delay: i32) -> bool {
        WorldGenRegion::schedule_fluid_tick_default(self, pos, fluid, delay)
    }
}

impl LevelAccessor for WorldGenRegion<'_> {
    fn set_block_state(&self, pos: BlockPos, state: BlockStateId, flags: UpdateFlags) -> bool {
        WorldGenRegion::set_block_state(self, pos, state, flags)
    }

    fn can_write_to_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        WorldGenRegion::can_write_to_chunk(self, chunk_x, chunk_z)
    }

    fn destroy_block(&self, pos: BlockPos, _drop_items: bool) -> bool {
        if self.block_state(pos).is_air() {
            return false;
        }

        self.set_block_state(
            pos,
            vanilla_blocks::AIR.default_state(),
            UpdateFlags::UPDATE_ALL,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Weak};

    use steel_registry::{init_vanilla_registry, vanilla_blocks};
    use steel_utils::{
        BlockPos, ChunkPos, PackedSectionBlockPos,
        random::{RandomSource, legacy_random::LegacyRandom},
        types::UpdateFlags,
    };
    use steel_worldgen::density_functions::overworld::OverworldNoiseSettings;

    use super::{
        CachedWorldGenChunk, WorldGenAccessMode, WorldGenBulkSectionAccess, WorldGenChunkRef,
        WorldGenRegion,
    };
    use crate::behavior::init_behaviors;
    use crate::chunk::{
        Chunk,
        chunk_holder::ChunkHolder,
        chunk_holder_cache::ChunkHolderCache,
        chunk_pyramid::GENERATION_PYRAMID,
        chunk_ticket_manager::ChunkTicketLevel,
        heightmap::{Heightmap, HeightmapType},
        section::{ChunkSection, SectionHolder, Sections},
        status::ChunkStatus,
    };
    use crate::test_support::fresh_test_world;

    fn test_holder() -> ChunkHolder {
        ChunkHolder::new(
            ChunkPos::new(0, 0),
            ChunkTicketLevel::FULL_CHUNK,
            Some(ChunkTicketLevel::FULL_CHUNK),
            0,
            16,
        )
    }

    fn published_holder(status: ChunkStatus) -> Arc<ChunkHolder> {
        let holder = Arc::new(test_holder());
        holder.insert_chunk(
            Chunk::new(
                Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice()),
                ChunkPos::new(0, 0),
                0,
                16,
                Weak::new(),
            ),
            status,
        );
        holder
    }

    #[test]
    fn full_imposter_maps_worldgen_height_queries_to_final_heightmaps() {
        init_vanilla_registry();
        let chunk = Chunk::new(
            Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice()),
            ChunkPos::new(0, 0),
            0,
            16,
            Weak::new(),
        );
        let mut worldgen = Heightmap::new(HeightmapType::WorldSurfaceWg, 0, 16);
        worldgen.set_height(3, 7, 4);
        let mut final_map = Heightmap::new(HeightmapType::WorldSurface, 0, 16);
        final_map.set_height(3, 7, 11);
        {
            let mut heightmaps = chunk.heightmaps.write();
            heightmaps.replace(worldgen);
            heightmaps.replace(final_map);
        }
        let _ = chunk.promote_to_full();
        let holder = test_holder();
        let view = WorldGenChunkRef {
            holder: &holder,
            chunk: &chunk,
            access_mode: WorldGenAccessMode::ReadOnlyFull,
        };

        assert_eq!(
            view.full_imposter_height_at(HeightmapType::WorldSurfaceWg, 3, 7),
            11
        );
    }

    #[test]
    fn chessboard_distance_matches_chunk_dependency_radius() {
        let center = ChunkPos::new(4, -2);

        assert_eq!(WorldGenRegion::chessboard_distance(center, 4, -2), 0);
        assert_eq!(WorldGenRegion::chessboard_distance(center, 5, -3), 1);
        assert_eq!(WorldGenRegion::chessboard_distance(center, -4, 6), 8);
    }

    #[test]
    fn biome_quart_y_indices_clamp_to_vertical_biome_range() {
        let min_y = OverworldNoiseSettings::MIN_Y;
        let section_count = (OverworldNoiseSettings::HEIGHT / 16) as usize;
        let min_quart_y = OverworldNoiseSettings::MIN_Y >> 2;
        let max_quart_y = min_quart_y + section_count as i32 * 4 - 1;
        assert_eq!(
            WorldGenRegion::biome_quart_y_indices(min_y, section_count, min_quart_y - 1),
            (0, 0)
        );
        assert_eq!(
            WorldGenRegion::biome_quart_y_indices(min_y, section_count, min_quart_y),
            (0, 0)
        );
        assert_eq!(
            WorldGenRegion::biome_quart_y_indices(min_y, section_count, min_quart_y + 3),
            (0, 3)
        );
        assert_eq!(
            WorldGenRegion::biome_quart_y_indices(min_y, section_count, min_quart_y + 4),
            (1, 0)
        );
        assert_eq!(
            WorldGenRegion::biome_quart_y_indices(min_y, section_count, max_quart_y),
            (section_count - 1, 3)
        );
        assert_eq!(
            WorldGenRegion::biome_quart_y_indices(min_y, section_count, max_quart_y + 1),
            (section_count - 1, 3)
        );
        assert_eq!(
            WorldGenRegion::biome_quart_y_indices(min_y, section_count, max_quart_y + 2),
            (section_count - 1, 3)
        );
    }

    #[test]
    fn bulk_section_index_matches_world_height_bounds() {
        let min_y = OverworldNoiseSettings::MIN_Y;
        let height = OverworldNoiseSettings::HEIGHT;
        let max_y = min_y + height - 1;
        assert_eq!(
            WorldGenBulkSectionAccess::section_index(min_y, height, min_y - 1),
            None
        );
        assert_eq!(
            WorldGenBulkSectionAccess::section_index(min_y, height, min_y),
            Some(0)
        );
        assert_eq!(
            WorldGenBulkSectionAccess::section_index(min_y, height, min_y + 15),
            Some(0)
        );
        assert_eq!(
            WorldGenBulkSectionAccess::section_index(min_y, height, min_y + 16),
            Some(1)
        );
        assert_eq!(
            WorldGenBulkSectionAccess::section_index(min_y, height, max_y),
            Some((height / 16 - 1) as usize)
        );
        assert_eq!(
            WorldGenBulkSectionAccess::section_index(min_y, height, max_y + 1),
            None
        );
    }

    #[test]
    fn bulk_section_local_coord_uses_vanilla_section_mask() {
        assert_eq!(WorldGenBulkSectionAccess::local_coord(-17), 15);
        assert_eq!(WorldGenBulkSectionAccess::local_coord(-16), 0);
        assert_eq!(WorldGenBulkSectionAccess::local_coord(-1), 15);
        assert_eq!(WorldGenBulkSectionAccess::local_coord(0), 0);
        assert_eq!(WorldGenBulkSectionAccess::local_coord(31), 15);
    }

    #[test]
    fn bulk_section_reads_use_empty_proto_sections_for_full_imposters() {
        init_vanilla_registry();
        let chunk = Chunk::new(
            Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice()),
            ChunkPos::new(0, 0),
            0,
            16,
            Weak::new(),
        );
        let holder = test_holder();

        let writable = CachedWorldGenChunk {
            holder: &holder,
            chunk: &chunk,
            verified_status: ChunkStatus::Empty,
            access_mode: WorldGenAccessMode::WritableProto,
            building_cubes: Box::default(),
        };
        let full_imposter = CachedWorldGenChunk {
            holder: &holder,
            chunk: &chunk,
            verified_status: ChunkStatus::Full,
            access_mode: WorldGenAccessMode::ReadOnlyFull,
            building_cubes: Box::default(),
        };

        assert!(WorldGenBulkSectionAccess::section_for_read(&writable, 0).is_some());
        assert!(WorldGenBulkSectionAccess::section_for_read(&full_imposter, 0).is_none());
    }

    #[test]
    fn bulk_write_defers_counts_only_for_pre_light_proto_chunks() {
        init_vanilla_registry();
        init_behaviors();
        let stone = vanilla_blocks::STONE.default_state();
        let air = vanilla_blocks::AIR.default_state();

        let pre_light_section = SectionHolder::new(ChunkSection::new_empty());
        let mut pre_light_section = pre_light_section.write();
        let pre_light_holder = published_holder(ChunkStatus::Empty);

        WorldGenBulkSectionAccess::set_bulk_block_state(
            &pre_light_holder,
            &mut pre_light_section,
            1,
            2,
            3,
            stone,
        );

        assert_eq!(pre_light_section.non_empty_block_count(), 0);

        let initialized_section = SectionHolder::new(ChunkSection::new_empty());
        let mut initialized_section = initialized_section.write();
        let initialized_holder = published_holder(ChunkStatus::InitializeLight);

        WorldGenBulkSectionAccess::set_bulk_block_state(
            &initialized_holder,
            &mut initialized_section,
            1,
            2,
            3,
            stone,
        );

        assert_eq!(initialized_section.non_empty_block_count(), 1);
        WorldGenBulkSectionAccess::set_bulk_block_state(
            &initialized_holder,
            &mut initialized_section,
            1,
            2,
            3,
            air,
        );
        assert_eq!(initialized_section.non_empty_block_count(), 0);
        assert!(initialized_section.stable_air_box_is_clear(0, 15, 0, 15, 0, 15));

        let initialized_building_section = SectionHolder::new(ChunkSection::new_empty());
        let mut initialized_building_section = initialized_building_section.write();
        initialized_building_section.set_block_state_for_generation(1, 2, 3, stone);

        let old_state = WorldGenBulkSectionAccess::set_bulk_block_state(
            &initialized_holder,
            &mut initialized_building_section,
            4,
            5,
            6,
            stone,
        );

        assert_eq!(old_state, air);
        assert_eq!(initialized_building_section.non_empty_block_count(), 2);
    }

    #[test]
    fn cached_worldgen_view_observes_holder_status_advancement() {
        init_vanilla_registry();
        init_behaviors();
        let holder = published_holder(ChunkStatus::Features);
        let Some(chunk) = holder.try_chunk(ChunkStatus::Features) else {
            panic!("test chunk was not published");
        };
        let view = WorldGenChunkRef {
            holder: &holder,
            chunk,
            access_mode: WorldGenAccessMode::WritableProto,
        };

        holder.finish_generation_status_for_test(ChunkStatus::InitializeLight);

        let stone = vanilla_blocks::STONE.default_state();
        let old_state = view.chunk.set_block_state_for_generation(
            view.published_status(),
            BlockPos::new(1, 2, 3),
            stone,
            UpdateFlags::UPDATE_NONE,
        );
        assert!(old_state.is_some());
        assert_eq!(
            chunk.sections().sections[0].read().non_empty_block_count(),
            1
        );

        let mut section = chunk.sections().sections[0].write();
        WorldGenBulkSectionAccess::set_bulk_block_state(&holder, &mut section, 4, 5, 6, stone);
        assert_eq!(section.non_empty_block_count(), 2);
    }

    /// A neighbor's ore vein can reach this chunk between its light initialization and its
    /// publication, while it still reports the Features status.
    #[test]
    fn ore_write_during_light_initialization_updates_section_counts() {
        let world = fresh_test_world("ore_write_during_light_initialization");
        let center = ChunkPos::new(0, 0);
        let holder = published_holder(ChunkStatus::Features);
        let Some(chunk) = holder.try_chunk(ChunkStatus::Features) else {
            panic!("test chunk was not published");
        };
        chunk.initialize_light_sources();

        let cache =
            ChunkHolderCache::from_pinned(0, 0, 0, vec![Some(holder.add_save_dependency())]);
        let region = WorldGenRegion::new(
            &world.world.chunk_map.world_gen_context,
            GENERATION_PYRAMID.get_step_to(ChunkStatus::Features),
            &cache,
            center,
            RandomSource::Legacy(LegacyRandom::from_seed(0)),
        );
        let stone = vanilla_blocks::STONE.default_state();
        let placed = region
            .bulk_section_access_for_ore(None)
            .replace_ore_target_block_states_in_section(
                0,
                0,
                0,
                &[PackedSectionBlockPos::from_block_pos(BlockPos::new(
                    1, 2, 3,
                ))],
                |_, _| Some(stone),
            );

        assert_eq!(placed, 1);
        assert_eq!(
            chunk.sections().sections[0].read().non_empty_block_count(),
            1
        );
    }
}
