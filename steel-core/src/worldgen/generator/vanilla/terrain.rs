//! Terrain generation of one chunk: noise first, then surface rules and carving in one pass.

use std::cell::{Cell, RefCell};
use std::mem;

use rustc_hash::FxHashMap;

use steel_math::lerp2;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::{RegistryEntry as _, vanilla_biomes, vanilla_blocks};
use steel_utils::{BlockPos, BlockStateId, ChunkPos, SectionPos};
use steel_worldgen::density::{ColumnCache as _, DimensionNoises, NoiseSettings as _};
use steel_worldgen::noise::{
    Aquifer, AquiferResult, Beardifier, NoiseChunk, NoiseChunkSink, OreVeinifier,
};
use steel_worldgen::surface::{SurfaceConditionNoiseCache, SurfaceRuleContext};
use steel_worldgen::surface_partial::PartialSurfaceOutcome;

use super::VanillaGenerator;
use crate::worldgen::carver::{CarvingMask, is_uncarvable};
use crate::worldgen::generator::noise_column::{NoiseBlock, NoiseColumn};
use crate::worldgen::generator::surface_biomes::UniformRunOutcome;
use crate::worldgen::generator::{GenerationChunk, TerrainPhase};

const CHUNK_WIDTH: usize = 16;
const COLUMN_COUNT: usize = CHUNK_WIDTH * CHUNK_WIDTH;
/// Height difference between neighboring columns that surface rules treat as steep.
const STEEP_HEIGHT_DIFFERENCE: i32 = 4;
/// How far below the preliminary surface the surface rule's surface range starts.
const PRELIMINARY_SURFACE_MARGIN: i32 = 8;

thread_local! {
    static NOISE_BLOCKS_SCRATCH: RefCell<Vec<NoiseBlock>> = const { RefCell::new(Vec::new()) };
    static TERRAIN_BLOCKS_SCRATCH: RefCell<Vec<BlockStateId>> = const { RefCell::new(Vec::new()) };
}

fn take_noise_blocks(len: usize) -> Vec<NoiseBlock> {
    let mut blocks = NOISE_BLOCKS_SCRATCH.with(|cache| mem::take(&mut *cache.borrow_mut()));
    blocks.clear();
    blocks.resize(len, NoiseBlock::Air);
    blocks
}

fn return_noise_blocks(mut blocks: Vec<NoiseBlock>) {
    NOISE_BLOCKS_SCRATCH.with(|cache| {
        let mut cached = cache.borrow_mut();
        if blocks.capacity() > cached.capacity() {
            blocks.clear();
            mem::swap(&mut blocks, &mut *cached);
        }
    });
}

fn take_terrain_blocks(len: usize, air: BlockStateId) -> Vec<BlockStateId> {
    let mut blocks = TERRAIN_BLOCKS_SCRATCH.with(|cache| mem::take(&mut *cache.borrow_mut()));
    blocks.clear();
    blocks.resize(len, air);
    blocks
}

fn return_terrain_blocks(mut blocks: Vec<BlockStateId>) {
    TERRAIN_BLOCKS_SCRATCH.with(|cache| {
        let mut cached = cache.borrow_mut();
        if blocks.capacity() > cached.capacity() {
            blocks.clear();
            mem::swap(&mut blocks, &mut *cached);
        }
    });
}

const fn column_index(local_x: usize, local_z: usize) -> usize {
    local_x * CHUNK_WIDTH + local_z
}

/// Noise-stage output for one chunk, stored column by column.
pub(super) struct NoiseTerrain<N: DimensionNoises> {
    blocks: Vec<NoiseBlock>,
    /// Index of each column's highest block that is not air, or `-1`.
    top_indices: [i32; COLUMN_COUNT],
    aquifer: Aquifer<N>,
    ore_veins: OreVeinDecisions,
}

impl<N: DimensionNoises> Drop for NoiseTerrain<N> {
    fn drop(&mut self) {
        return_noise_blocks(mem::take(&mut self.blocks));
    }
}

/// Packed results of the ore-vein rules, only stored for blocks where one matched.
///
/// Most chunks contain no active vein, so a dense table would be mostly zeros.
#[derive(Default)]
struct OreVeinDecisions {
    /// Keyed by column index and relative Y.
    by_block: FxHashMap<(u8, u16), u32>,
    /// Bitset of columns (`0..256`) that contain at least one vein decision.
    column_bits: [u64; 4],
}

impl OreVeinDecisions {
    fn insert(&mut self, column: usize, index_y: usize, decisions: u32) {
        if decisions != 0 {
            self.column_bits[column >> 6] |= 1_u64 << (column & 63);
            self.by_block
                .insert((column as u8, index_y as u16), decisions);
        }
    }

    #[inline]
    const fn has_column(&self, column: usize) -> bool {
        self.column_bits[column >> 6] & (1_u64 << (column & 63)) != 0
    }

    /// Returns `0` where no rule matched.
    fn get(&self, column: usize, index_y: usize) -> u32 {
        if !self.has_column(column) {
            return 0;
        }
        self.by_block
            .get(&(column as u8, index_y as u16))
            .copied()
            .unwrap_or(0)
    }
}

struct NoiseTerrainSink<'a, N: DimensionNoises> {
    noises: &'a N,
    ore_veinifier: Option<&'a OreVeinifier>,
    chunk_min_x: i32,
    chunk_min_z: i32,
    min_y: i32,
    vein_height: usize,
    aquifer: &'a mut Aquifer<N>,
    ore_veins: &'a mut OreVeinDecisions,
    vein_cache: &'a mut N::ColumnCache,
    blocks: &'a mut [NoiseBlock],
    top_indices: &'a mut [i32; COLUMN_COUNT],
}

impl<N: DimensionNoises> NoiseChunkSink<N> for NoiseTerrainSink<'_, N> {
    #[inline]
    fn place_block(
        &mut self,
        local_x: usize,
        block_y: i32,
        local_z: usize,
        density: f32,
        interpolated: &[f32],
        _: &mut N::ColumnCache,
    ) {
        let block_x = self.chunk_min_x + local_x as i32;
        let block_z = self.chunk_min_z + local_z as i32;
        let column = column_index(local_x, local_z);
        let index_y = (block_y - self.min_y) as usize;

        let substance = self.aquifer.compute_substance(
            self.noises,
            block_x,
            block_y,
            block_z,
            f64::from(density),
        );
        // Air counts too: eroded badlands pillars can still turn it solid.
        if index_y < self.vein_height
            && !interpolated.is_empty()
            && !matches!(substance, AquiferResult::Fluid(_))
            && let Some(ore_veinifier) = self.ore_veinifier
        {
            let decisions = self.noises.eval_material_ore_vein_decisions(
                self.vein_cache,
                ore_veinifier,
                interpolated,
                block_x,
                block_y,
                block_z,
            );
            self.ore_veins.insert(column, index_y, decisions);
        }

        let block = match substance {
            AquiferResult::Air => return,
            AquiferResult::Solid => NoiseBlock::Solid,
            AquiferResult::Fluid(state) => NoiseBlock::Fluid {
                state,
                schedule_update: self.aquifer.should_schedule_fluid_update(),
            },
        };
        self.blocks[column * NoiseTerrain::<N>::HEIGHT + index_y] = block;
        self.top_indices[column] = self.top_indices[column].max(index_y as i32);
    }

    #[inline]
    fn place_solid_span(
        &mut self,
        x_origin: usize,
        z_origin: usize,
        cell_width: usize,
        start_world_y: i32,
        height_blocks: usize,
    ) {
        let start_index_y = (start_world_y - self.min_y) as usize;
        let end_index_y = start_index_y + height_blocks;
        let top_index = (end_index_y - 1) as i32;
        for local_x in x_origin..x_origin + cell_width {
            for local_z in z_origin..z_origin + cell_width {
                let column = column_index(local_x, local_z);
                let base = column * NoiseTerrain::<N>::HEIGHT;
                self.blocks[base + start_index_y..base + end_index_y].fill(NoiseBlock::Solid);
                self.top_indices[column] = self.top_indices[column].max(top_index);
            }
        }
    }
}

impl<N: DimensionNoises> NoiseTerrain<N> {
    const HEIGHT: usize = N::Settings::HEIGHT as usize;

    pub(super) fn generate(
        generator: &VanillaGenerator<N>,
        pos: ChunkPos,
        beardifier: Option<&Beardifier>,
    ) -> Self {
        let min_y = N::Settings::MIN_Y;
        let chunk_min_x = SectionPos::section_to_block_coord(pos.0.x, 0);
        let chunk_min_z = SectionPos::section_to_block_coord(pos.0.y, 0);
        let noises = &*generator.noises;

        let mut column_cache = N::ColumnCache::default();
        column_cache.init_terrain_grid(chunk_min_x, chunk_min_z, noises);
        let mut aquifer = Aquifer::<N>::new(
            chunk_min_x,
            chunk_min_z,
            min_y,
            N::Settings::HEIGHT,
            &generator.splitter,
            noises,
            &generator.preliminary_surface,
            // The aquifer also samples columns outside the chunk, so it needs its own cache.
            column_cache.clone(),
        );

        let vein_height = if N::material_ore_vein_count() == 0 {
            0
        } else {
            N::material_ore_vein_height()
        };
        let mut ore_veins = OreVeinDecisions::default();
        let mut vein_cache = N::ColumnCache::default();

        let mut blocks = take_noise_blocks(COLUMN_COUNT * Self::HEIGHT);
        let mut top_indices = [-1; COLUMN_COUNT];
        let unsampled_air_min_y = aquifer
            .unsampled_air_min_y()
            .max(min_y + vein_height as i32);

        let mut sink = NoiseTerrainSink {
            noises,
            ore_veinifier: generator.ore_veinifier.as_ref(),
            chunk_min_x,
            chunk_min_z,
            min_y,
            vein_height,
            aquifer: &mut aquifer,
            ore_veins: &mut ore_veins,
            vein_cache: &mut vein_cache,
            blocks: &mut blocks,
            top_indices: &mut top_indices,
        };

        NoiseChunk::<N>::new(chunk_min_x, chunk_min_z).fill_with_solid_spans(
            noises,
            &mut column_cache,
            beardifier,
            unsampled_air_min_y,
            &generator.corner_columns,
            &mut sink,
        );

        Self {
            blocks,
            top_indices,
            aquifer,
            ore_veins,
        }
    }

    /// Whether the terrain falls towards the east or rises towards the south.
    fn is_steep(top_indices: &[i32; COLUMN_COUNT], local_x: usize, local_z: usize) -> bool {
        let top = |x, z| top_indices[column_index(x, z)];
        let last = CHUNK_WIDTH - 1;
        let gradient_x =
            top((local_x + 1).min(last), local_z) - top(local_x.saturating_sub(1), local_z);
        let gradient_z =
            top(local_x, (local_z + 1).min(last)) - top(local_x, local_z.saturating_sub(1));
        gradient_x <= -STEEP_HEIGHT_DIFFERENCE || gradient_z >= STEEP_HEIGHT_DIFFERENCE
    }
}

/// Turns [`NoiseTerrain`] into blocks, one column at a time.
pub(super) struct ChunkTerrainBuilder<'a, N: DimensionNoises> {
    generator: &'a VanillaGenerator<N>,
    chunk: GenerationChunk<'a, TerrainPhase>,
    /// Absent when no carver reached the chunk.
    carving_mask: Option<CarvingMask>,
    /// Biomes of the current column, or empty when nothing in the dimension reads them.
    biomes: Box<[u16]>,
    /// Blocks of the chunk by column, then relative Y.
    blocks: Vec<BlockStateId>,
    /// Where the current column starts in `blocks`.
    column_start: usize,
}

impl<N: DimensionNoises> Drop for ChunkTerrainBuilder<'_, N> {
    fn drop(&mut self) {
        return_terrain_blocks(mem::take(&mut self.blocks));
    }
}

impl<'a, N: DimensionNoises> ChunkTerrainBuilder<'a, N> {
    pub(super) fn new(
        generator: &'a VanillaGenerator<N>,
        chunk: GenerationChunk<'a, TerrainPhase>,
        carving_mask: Option<CarvingMask>,
    ) -> Self {
        let needs_biomes = N::surface_rule_uses_biome()
            || generator.surface_extension_biomes.needs_surface_biome();
        let biome_count = if needs_biomes {
            chunk.height() as usize
        } else {
            0
        };
        Self {
            generator,
            chunk,
            carving_mask,
            biomes: vec![0; biome_count].into_boxed_slice(),
            blocks: take_terrain_blocks(
                COLUMN_COUNT * chunk.height() as usize,
                vanilla_blocks::AIR.default_state(),
            ),
            column_start: 0,
        }
    }

    pub(super) fn fill_chunk(&mut self, terrain: &mut NoiseTerrain<N>) {
        let NoiseTerrain {
            blocks,
            top_indices,
            aquifer,
            ore_veins,
        } = terrain;
        let min_y = N::Settings::MIN_Y;
        let mut rule = MaterialRule::new(self.generator, self.chunk.pos(), aquifer, ore_veins);
        let extensions = self.generator.surface_extension_biomes;
        let chunk_min_y = self.chunk.min_y();
        let mut max_written_rel_y: i32 = -1;

        let biomes = (!self.biomes.is_empty()).then(|| self.chunk.unpack_biomes());

        for local_x in 0..CHUNK_WIDTH {
            for local_z in 0..CHUNK_WIDTH {
                let column = column_index(local_x, local_z);
                let start = column * NoiseTerrain::<N>::HEIGHT;
                self.column_start = column * self.chunk.height() as usize;
                let mut column = NoiseColumn::new(
                    min_y,
                    &mut blocks[start..start + NoiseTerrain::<N>::HEIGHT],
                    top_indices[column],
                );
                if let Some(biomes) = &biomes {
                    biomes.read_column_into(local_x, local_z, &mut self.biomes);
                }

                let steep = N::surface_rule_uses_steep()
                    && NoiseTerrain::<N>::is_steep(top_indices, local_x, local_z);
                rule.start_column(local_x, local_z, steep);
                let (block_x, block_z) = (rule.column.block_x, rule.column.block_z);

                let initial_height = column.top_y() + 1;
                let surface_biome = extensions
                    .needs_surface_biome()
                    .then(|| self.biome_at(initial_height));
                if extensions.eroded_badlands
                    && surface_biome == Some(vanilla_biomes::ERODED_BADLANDS.id() as u16)
                {
                    self.generator.surface_system.extend_eroded_badlands(
                        &mut column,
                        block_x,
                        block_z,
                    );
                }

                if column.top_index() >= 0 {
                    max_written_rel_y = max_written_rel_y.max(column.top_y() - chunk_min_y);
                }
                self.fill_column(&column, &rule, aquifer, local_x, local_z);
                if extensions.frozen_ocean
                    && let Some(surface_biome) = surface_biome
                    && (surface_biome == vanilla_biomes::FROZEN_OCEAN.id() as u16
                        || surface_biome == vanilla_biomes::DEEP_FROZEN_OCEAN.id() as u16)
                    && let Some(ocean_top) = self.extend_frozen_ocean(
                        surface_biome,
                        &rule.column,
                        local_x,
                        local_z,
                        initial_height,
                    )
                {
                    max_written_rel_y = max_written_rel_y.max(ocean_top as i32);
                }
            }
        }
        let non_empty_sections = if max_written_rel_y < 0 {
            0
        } else {
            (max_written_rel_y as usize) / CHUNK_WIDTH + 1
        };
        self.chunk
            .write_blocks_up_to(&self.blocks, non_empty_sections);
    }

    /// Biome at a world Y in the current column, clamped to the chunk's height.
    fn biome_at(&self, block_y: i32) -> u16 {
        let index = (block_y - self.chunk.min_y()).clamp(0, self.biomes.len() as i32 - 1);
        self.biomes[index as usize]
    }

    fn is_carved(&self, local_x: usize, block_y: i32, local_z: usize) -> bool {
        self.carving_mask
            .as_ref()
            .is_some_and(|mask| mask.get(local_x as i32, block_y, local_z as i32))
    }

    fn set_block(&mut self, pos: BlockPos, state: BlockStateId, needs_postprocessing: bool) {
        let relative_y = (pos.y() - self.chunk.min_y()) as usize;
        self.blocks[self.column_start + relative_y] = state;
        if needs_postprocessing {
            self.chunk.mark_pos_for_postprocessing(pos);
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "column surface and carver loop keeps per-block state local"
    )]
    fn fill_column(
        &mut self,
        column: &NoiseColumn<'_>,
        rule: &MaterialRule<'_, N>,
        aquifer: &mut Aquifer<N>,
        local_x: usize,
        local_z: usize,
    ) {
        let (block_x, block_z) = (rule.column.block_x, rule.column.block_z);
        let mut solid_above = 0;
        let mut fluid_height = i32::MIN;
        let mut next_ceiling = i32::MAX;
        // Set while everything between the current block and a carved surface block is carved.
        let mut carved_top = false;

        let col_carved = self
            .carving_mask
            .as_ref()
            .is_some_and(|mask| !mask.column_is_empty(local_x as i32, local_z as i32));
        let col_has_veins = rule.ore_veins.has_column(rule.column.index);
        let surface_classes = if N::surface_rule_uses_preliminary_surface()
            && !col_carved
            && !col_has_veins
            && !self.biomes.is_empty()
            && column.min_y() == self.chunk.min_y()
        {
            self.generator.surface_biome_classes.as_ref()
        } else {
            None
        };
        let min_surface_index = rule.column.min_surface_level - column.min_y();

        let mut index = column.top_index();
        while index >= 0 {
            let pos = BlockPos::new(block_x, column.min_y() + index, block_z);
            let carved = col_carved && self.is_carved(local_x, pos.y(), local_z);

            match column.get_index(index) {
                NoiseBlock::Air => {
                    solid_above = 0;
                    fluid_height = i32::MIN;
                    carved_top &= carved;
                    index -= 1;
                    continue;
                }
                NoiseBlock::Fluid {
                    state,
                    schedule_update,
                } => {
                    if fluid_height == i32::MIN {
                        fluid_height = pos.y() + 1;
                    }
                    self.set_block(pos, state, schedule_update);
                    carved_top &= carved;
                    index -= 1;
                    continue;
                }
                NoiseBlock::Solid => {
                    if index < min_surface_index
                        && !carved_top
                        && let Some(classes) = surface_classes
                    {
                        let (outcome, run_len) = classes.uniform_run_down(index as usize);
                        if run_len > 0 {
                            let lo = index + 1 - run_len as i32;
                            let noise_blocks = column.blocks();
                            match outcome {
                                UniformRunOutcome::PlaceSolid(state) => {
                                    let out_blocks = &mut self.blocks
                                        [self.column_start..self.column_start + noise_blocks.len()];
                                    loop {
                                        out_blocks[index as usize] = state;
                                        solid_above += 1;
                                        index -= 1;
                                        if index < lo
                                            || noise_blocks[index as usize] != NoiseBlock::Solid
                                        {
                                            break;
                                        }
                                    }
                                    continue;
                                }
                                UniformRunOutcome::Keep => {
                                    loop {
                                        solid_above += 1;
                                        index -= 1;
                                        if index < lo
                                            || noise_blocks[index as usize] != NoiseBlock::Solid
                                        {
                                            break;
                                        }
                                    }
                                    continue;
                                }
                                UniformRunOutcome::None => {}
                            }
                        }
                    }
                    solid_above += 1;
                }
            }

            let mut solid_below = || {
                if index <= next_ceiling {
                    next_ceiling = column.ceiling_below_index(index);
                }
                index - next_ceiling + 1
            };
            let biome_id = (!self.biomes.is_empty()).then(|| self.biome_at(pos.y()));

            let mut block = match rule.below_preliminary_outcome(pos.y(), biome_id) {
                PartialSurfaceOutcome::Keep => None,
                PartialSurfaceOutcome::Place(state) => {
                    Some(N::surface_rule_block_states()[usize::from(state)])
                }
                PartialSurfaceOutcome::Evaluate => {
                    rule.apply(pos.y(), biome_id, solid_above, solid_below(), fluid_height)
                }
            };

            if carved && !block.is_some_and(is_uncarvable) {
                match aquifer.compute_substance(
                    &self.generator.noises,
                    block_x,
                    pos.y(),
                    block_z,
                    0.0,
                ) {
                    AquiferResult::Air => {
                        carved_top |= solid_above == 1;
                        index -= 1;
                        continue;
                    }
                    AquiferResult::Fluid(state) => {
                        carved_top |= solid_above == 1;
                        self.set_block(pos, state, aquifer.should_schedule_fluid_update());
                        index -= 1;
                        continue;
                    }
                    AquiferResult::Solid => {}
                }
            }

            if carved_top {
                if block.is_some_and(|state| state.get_block() == &vanilla_blocks::DIRT) {
                    block = rule.apply(pos.y(), biome_id, 1, solid_below(), fluid_height);
                }
                carved_top = false;
            }

            if let Some(state) = block {
                let schedule_fluid = self.generator.surface_rules_have_fluid && state.has_fluid();
                self.set_block(pos, state, schedule_fluid);
            }
            index -= 1;
        }
    }

    fn extend_frozen_ocean(
        &mut self,
        surface_biome: u16,
        column: &MaterialColumn,
        local_x: usize,
        local_z: usize,
        initial_height: i32,
    ) -> Option<usize> {
        let min_y = self.chunk.min_y();
        let column_end = self.column_start + self.chunk.height() as usize;
        let blocks = &self.blocks[self.column_start..column_end];
        let mut extension = Vec::new();
        let void_air = vanilla_blocks::VOID_AIR.default_state();

        self.generator.surface_system.extend_frozen_ocean(
            surface_biome,
            column.block_x,
            column.block_z,
            initial_height,
            column.min_surface_level,
            |block_y| {
                usize::try_from(block_y - min_y)
                    .ok()
                    .and_then(|relative_y| blocks.get(relative_y))
                    .copied()
                    .unwrap_or(void_air)
            },
            |block_y, state| {
                let in_height = (0..self.chunk.height()).contains(&(block_y - min_y));
                if in_height && !self.is_carved(local_x, block_y, local_z) {
                    extension.push(((block_y - min_y) as usize, state));
                }
            },
        );
        let mut max_y = None;
        for (relative_y, state) in extension {
            self.blocks[self.column_start + relative_y] = state;
            max_y = Some(max_y.map_or(relative_y, |prev: usize| prev.max(relative_y)));
        }
        max_y
    }
}

/// Surface rule inputs shared by a whole column.
#[derive(Default)]
struct MaterialColumn {
    block_x: i32,
    block_z: i32,
    surface_depth: i32,
    min_surface_level: i32,
    steep: bool,
    /// Index of the column in the chunk.
    index: usize,
}

struct MaterialRule<'a, N: DimensionNoises> {
    generator: &'a VanillaGenerator<N>,
    chunk_min_x: i32,
    chunk_min_z: i32,
    /// Preliminary surface at the chunk's corners, as `[x][z]`, if the dimension reads it.
    preliminary_surface: Option<[[f64; 2]; 2]>,
    /// Precomputed 4-wide SIMD surface depths for all 256 columns.
    surface_depths: [i32; COLUMN_COUNT],
    /// Lazily evaluated surface secondary noise for the current column (`NaN` = unset).
    surface_secondary: Cell<f64>,
    column: MaterialColumn,
    ore_veins: &'a OreVeinDecisions,
    condition_noise_values: Vec<Cell<f64>>,
    condition_noise_initialized: Vec<Cell<bool>>,
}

impl<'a, N: DimensionNoises> MaterialRule<'a, N> {
    fn new(
        generator: &'a VanillaGenerator<N>,
        pos: ChunkPos,
        aquifer: &mut Aquifer<N>,
        ore_veins: &'a OreVeinDecisions,
    ) -> Self {
        let chunk_min_x = SectionPos::section_to_block_coord(pos.0.x, 0);
        let chunk_min_z = SectionPos::section_to_block_coord(pos.0.y, 0);
        let uses_preliminary_surface = N::surface_rule_uses_preliminary_surface()
            || generator.surface_extension_biomes.frozen_ocean;
        let preliminary_surface = uses_preliminary_surface.then(|| {
            let width = CHUNK_WIDTH as i32;
            [0, width].map(|x| {
                [0, width].map(|z| {
                    f64::from(aquifer.preliminary_surface_level(
                        &generator.noises,
                        chunk_min_x + x,
                        chunk_min_z + z,
                    ))
                })
            })
        });
        let surface_depths = generator
            .surface_system
            .chunk_surface_depths(chunk_min_x, chunk_min_z);
        let condition_noise_count = N::surface_noise_ids().len();

        Self {
            generator,
            chunk_min_x,
            chunk_min_z,
            preliminary_surface,
            surface_depths,
            surface_secondary: Cell::new(f64::NAN),
            column: MaterialColumn::default(),
            ore_veins,
            condition_noise_values: vec![Cell::new(0.0); condition_noise_count],
            condition_noise_initialized: vec![Cell::new(false); condition_noise_count],
        }
    }

    fn start_column(&mut self, local_x: usize, local_z: usize, steep: bool) {
        let block_x = self.chunk_min_x + local_x as i32;
        let block_z = self.chunk_min_z + local_z as i32;
        let index = column_index(local_x, local_z);
        let surface_depth = self.surface_depths[index];
        let min_surface_level = self.preliminary_surface.map_or(0, |[[nw, sw], [ne, se]]| {
            let level = lerp2(
                local_x as f64 / CHUNK_WIDTH as f64,
                local_z as f64 / CHUNK_WIDTH as f64,
                nw,
                ne,
                sw,
                se,
            );
            level.floor() as i32 + surface_depth - PRELIMINARY_SURFACE_MARGIN
        });

        self.column = MaterialColumn {
            block_x,
            block_z,
            surface_depth,
            min_surface_level,
            steep,
            index,
        };
        self.surface_secondary.set(f64::NAN);
        self.condition_noises().reset();
    }

    fn condition_noises(&self) -> SurfaceConditionNoiseCache<'_> {
        SurfaceConditionNoiseCache::new(
            &self.condition_noise_values,
            &self.condition_noise_initialized,
        )
    }

    /// Below the preliminary surface the rule is mostly decided by Y and biome alone.
    fn below_preliminary_outcome(
        &self,
        block_y: i32,
        biome_id: Option<u16>,
    ) -> PartialSurfaceOutcome {
        if !N::surface_rule_uses_preliminary_surface() || block_y >= self.column.min_surface_level {
            return PartialSurfaceOutcome::Evaluate;
        }
        let (Some(classes), Some(biome_id)) = (&self.generator.surface_biome_classes, biome_id)
        else {
            return PartialSurfaceOutcome::Evaluate;
        };
        if self.ore_vein_decisions(block_y) != 0 {
            return PartialSurfaceOutcome::Evaluate;
        }
        classes.below_preliminary_outcome(biome_id, block_y)
    }

    fn apply(
        &self,
        block_y: i32,
        biome_id: Option<u16>,
        stone_depth_above: i32,
        stone_depth_below: i32,
        water_height: i32,
    ) -> Option<BlockStateId> {
        let biome_set_mask = self
            .generator
            .surface_biome_classes
            .as_ref()
            .zip(biome_id)
            .and_then(|(classes, biome_id)| classes.set_mask(biome_id));
        let condition_noises = self.condition_noises();
        let mut context = SurfaceRuleContext::new(
            self.column.block_x,
            self.column.block_z,
            self.column.surface_depth,
            &self.surface_secondary,
            self.column.min_surface_level,
            self.column.steep,
            block_y,
            stone_depth_above,
            stone_depth_below,
            water_height,
            biome_id,
            &self.generator.surface_system,
            &condition_noises,
            N::surface_rule_block_states(),
        )
        .with_biome_set_mask(biome_set_mask)
        .with_ore_vein_decisions(self.ore_vein_decisions(block_y));
        N::try_apply_surface_rule(&mut context)
    }

    fn ore_vein_decisions(&self, block_y: i32) -> u32 {
        let index_y = (block_y - N::Settings::MIN_Y) as usize;
        self.ore_veins.get(self.column.index, index_y)
    }
}

#[cfg(test)]
mod tests {
    use steel_worldgen::density_functions::overworld::OverworldNoises;

    use super::{COLUMN_COUNT, NoiseTerrain, STEEP_HEIGHT_DIFFERENCE, column_index};

    #[test]
    fn only_slopes_falling_east_or_rising_south_are_steep() {
        let is_steep = |high: (usize, usize)| {
            let mut tops = [0; COLUMN_COUNT];
            tops[column_index(high.0, high.1)] = STEEP_HEIGHT_DIFFERENCE;
            NoiseTerrain::<OverworldNoises>::is_steep(&tops, 5, 5)
        };

        assert!(is_steep((4, 5)));
        assert!(!is_steep((6, 5)));
        assert!(is_steep((5, 6)));
        assert!(!is_steep((5, 4)));
    }
}
