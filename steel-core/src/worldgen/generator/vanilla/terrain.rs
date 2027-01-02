//! Terrain generation of one chunk: noise first, then surface rules and carving in one pass.

use std::cell::Cell;

use smallvec::SmallVec;

use steel_math::lerp2;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::{RegistryEntry as _, vanilla_biomes, vanilla_blocks};
use steel_utils::{BlockPos, BlockStateId, ChunkPos, SectionPos};
use steel_worldgen::density::{ColumnCache as _, DimensionNoises, NoiseSettings as _};
use steel_worldgen::noise::{Aquifer, AquiferResult, Beardifier, NoiseChunk};
use steel_worldgen::surface::{SurfaceConditionNoiseCache, SurfaceRuleContext};
use steel_worldgen::surface_partial::PartialSurfaceOutcome;

use super::VanillaGenerator;
use crate::worldgen::carver::{CarvingMask, is_uncarvable};
use crate::worldgen::generator::noise_column::{NoiseBlock, NoiseColumn};
use crate::worldgen::generator::{GenerationChunk, TerrainPhase};

const CHUNK_WIDTH: usize = 16;
const INLINE_ORE_VEIN_RESULTS: usize = 2;
const COLUMN_COUNT: usize = CHUNK_WIDTH * CHUNK_WIDTH;
/// Height difference between neighboring columns that surface rules treat as steep.
const STEEP_HEIGHT_DIFFERENCE: i32 = 4;
/// How far below the preliminary surface the surface rule's surface range starts.
const PRELIMINARY_SURFACE_MARGIN: i32 = 8;

const fn column_index(local_x: usize, local_z: usize) -> usize {
    local_x * CHUNK_WIDTH + local_z
}

/// Noise-stage output for one chunk, stored column by column.
pub(super) struct NoiseTerrain<N: DimensionNoises> {
    blocks: Box<[NoiseBlock]>,
    /// Index of each column's highest block that is not air, or `-1`.
    top_indices: [i32; COLUMN_COUNT],
    aquifer: Aquifer<N>,
    /// Ore-vein densities by column, then relative Y, then rule value.
    ore_vein_values: Box<[f32]>,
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
        column_cache.init_grid(chunk_min_x, chunk_min_z, noises);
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

        let vein_value_count = N::material_ore_vein_value_count();
        let vein_height = ore_vein_height::<N>();
        let vein_column_size = vein_height * vein_value_count;
        let mut ore_vein_values = vec![0.0; COLUMN_COUNT * vein_column_size].into_boxed_slice();
        let mut vein_cache = N::ColumnCache::default();

        let mut blocks = vec![NoiseBlock::Air; COLUMN_COUNT * Self::HEIGHT].into_boxed_slice();
        let mut top_indices = [-1; COLUMN_COUNT];
        let unsampled_air_min_y = aquifer
            .unsampled_air_min_y()
            .max(min_y + vein_height as i32);

        NoiseChunk::<N>::new(chunk_min_x, chunk_min_z).fill(
            noises,
            &mut column_cache,
            beardifier,
            unsampled_air_min_y,
            &generator.corner_columns,
            |local_x, block_y, local_z, density, interpolated, _| {
                let block_x = chunk_min_x + local_x as i32;
                let block_z = chunk_min_z + local_z as i32;
                let column = column_index(local_x, local_z);
                let index_y = (block_y - min_y) as usize;

                if index_y < vein_height {
                    let start = column * vein_column_size + index_y * vein_value_count;
                    noises.fill_material_ore_vein_values(
                        &mut vein_cache,
                        interpolated,
                        block_x,
                        block_y,
                        block_z,
                        &mut ore_vein_values[start..start + vein_value_count],
                    );
                }

                let block = match aquifer.compute_substance(
                    noises,
                    block_x,
                    block_y,
                    block_z,
                    f64::from(density),
                ) {
                    AquiferResult::Air => return,
                    AquiferResult::Solid => NoiseBlock::Solid,
                    AquiferResult::Fluid(state) => NoiseBlock::Fluid {
                        state,
                        schedule_update: aquifer.should_schedule_fluid_update(),
                    },
                };
                blocks[column * Self::HEIGHT + index_y] = block;
                top_indices[column] = top_indices[column].max(index_y as i32);
            },
        );

        Self {
            blocks,
            top_indices,
            aquifer,
            ore_vein_values,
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

/// Height above the bottom of the dimension in which ore-vein rules can match.
fn ore_vein_height<N: DimensionNoises>() -> usize {
    if N::material_ore_vein_value_count() == 0 {
        0
    } else {
        N::material_ore_vein_value_height()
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
    /// Blocks of the current column as relative Y and state.
    writes: Vec<(usize, BlockStateId)>,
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
            writes: Vec::with_capacity(chunk.height() as usize),
        }
    }

    pub(super) fn fill_chunk(&mut self, terrain: &mut NoiseTerrain<N>) {
        let NoiseTerrain {
            blocks,
            top_indices,
            aquifer,
            ore_vein_values,
        } = terrain;
        let min_y = N::Settings::MIN_Y;
        let mut rule =
            MaterialRule::new(self.generator, self.chunk.pos(), aquifer, ore_vein_values);
        let extensions = self.generator.surface_extension_biomes;

        for local_x in 0..CHUNK_WIDTH {
            for local_z in 0..CHUNK_WIDTH {
                let column = column_index(local_x, local_z);
                let start = column * NoiseTerrain::<N>::HEIGHT;
                let mut column = NoiseColumn::new(
                    min_y,
                    &mut blocks[start..start + NoiseTerrain::<N>::HEIGHT],
                    top_indices[column],
                );
                self.chunk
                    .read_biome_column_into(local_x, local_z, &mut self.biomes);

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

                self.writes.clear();
                self.fill_column(&column, &mut rule, aquifer, local_x, local_z);
                if extensions.frozen_ocean
                    && let Some(surface_biome) = surface_biome
                    && (surface_biome == vanilla_biomes::FROZEN_OCEAN.id() as u16
                        || surface_biome == vanilla_biomes::DEEP_FROZEN_OCEAN.id() as u16)
                {
                    self.extend_frozen_ocean(
                        surface_biome,
                        &rule.column,
                        local_x,
                        local_z,
                        initial_height,
                    );
                }
                self.chunk.write_column(local_x, local_z, &self.writes);
            }
        }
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
        self.writes.push((relative_y, state));
        if needs_postprocessing {
            self.chunk.mark_pos_for_postprocessing(pos);
        }
    }

    fn fill_column(
        &mut self,
        column: &NoiseColumn<'_>,
        rule: &mut MaterialRule<'_, N>,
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

        for index in (0..=column.top_index()).rev() {
            let pos = BlockPos::new(block_x, column.min_y() + index, block_z);
            let carved = self.is_carved(local_x, pos.y(), local_z);

            match column.get_index(index) {
                NoiseBlock::Air => {
                    solid_above = 0;
                    fluid_height = i32::MIN;
                    carved_top &= carved;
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
                    continue;
                }
                NoiseBlock::Solid => solid_above += 1,
            }

            let mut solid_below = || {
                if index <= next_ceiling {
                    next_ceiling = column.ceiling_below_index(index);
                }
                index - next_ceiling + 1
            };
            let biome_id = (!self.biomes.is_empty()).then(|| self.biome_at(pos.y()));
            let ore_veins = rule.ore_vein_results(pos.y());
            let has_ore_vein_result = ore_veins.iter().any(Option::is_some);
            let outcome = if has_ore_vein_result {
                PartialSurfaceOutcome::Evaluate
            } else {
                rule.below_preliminary_outcome(pos.y(), biome_id)
            };

            let mut block = match outcome {
                PartialSurfaceOutcome::Keep => None,
                PartialSurfaceOutcome::Place(state) => Some(N::surface_rule_block_states()[state]),
                PartialSurfaceOutcome::Evaluate => rule.apply(
                    pos.y(),
                    biome_id,
                    solid_above,
                    solid_below(),
                    fluid_height,
                    &ore_veins,
                ),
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
                        continue;
                    }
                    AquiferResult::Fluid(state) => {
                        carved_top |= solid_above == 1;
                        self.set_block(pos, state, aquifer.should_schedule_fluid_update());
                        continue;
                    }
                    AquiferResult::Solid => {}
                }
            }

            if carved_top {
                if block.is_some_and(|state| state.get_block() == &vanilla_blocks::DIRT) {
                    block = rule.apply(
                        pos.y(),
                        biome_id,
                        1,
                        solid_below(),
                        fluid_height,
                        &ore_veins,
                    );
                }
                carved_top = false;
            }

            if let Some(state) = block {
                self.set_block(pos, state, state.has_fluid());
            }
        }
    }

    fn extend_frozen_ocean(
        &mut self,
        surface_biome: u16,
        column: &MaterialColumn,
        local_x: usize,
        local_z: usize,
        initial_height: i32,
    ) {
        let min_y = self.chunk.min_y();
        let mut blocks = vec![vanilla_blocks::AIR.default_state(); self.chunk.height() as usize];
        for &(relative_y, state) in &self.writes {
            blocks[relative_y] = state;
        }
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
        self.writes.append(&mut extension);
    }
}

/// Surface rule inputs shared by a whole column.
#[derive(Default)]
struct MaterialColumn {
    block_x: i32,
    block_z: i32,
    surface_depth: i32,
    surface_secondary: f64,
    min_surface_level: i32,
    steep: bool,
    /// Offset of the column in the ore-vein values.
    ore_vein_start: usize,
}

struct MaterialRule<'a, N: DimensionNoises> {
    generator: &'a VanillaGenerator<N>,
    chunk_min_x: i32,
    chunk_min_z: i32,
    /// Preliminary surface at the chunk's corners, as `[x][z]`, if the dimension reads it.
    preliminary_surface: Option<[[f64; 2]; 2]>,
    column: MaterialColumn,
    ore_vein_values: &'a [f32],
    ore_vein_cache: N::ColumnCache,
    condition_noise_values: Vec<Cell<f64>>,
    condition_noise_initialized: Vec<Cell<bool>>,
}

impl<'a, N: DimensionNoises> MaterialRule<'a, N> {
    fn new(
        generator: &'a VanillaGenerator<N>,
        pos: ChunkPos,
        aquifer: &mut Aquifer<N>,
        ore_vein_values: &'a [f32],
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
        let condition_noise_count = N::surface_noise_ids().len();

        Self {
            generator,
            chunk_min_x,
            chunk_min_z,
            preliminary_surface,
            column: MaterialColumn::default(),
            ore_vein_values,
            ore_vein_cache: N::ColumnCache::default(),
            condition_noise_values: vec![Cell::new(0.0); condition_noise_count],
            condition_noise_initialized: vec![Cell::new(false); condition_noise_count],
        }
    }

    fn start_column(&mut self, local_x: usize, local_z: usize, steep: bool) {
        let block_x = self.chunk_min_x + local_x as i32;
        let block_z = self.chunk_min_z + local_z as i32;
        let surface_system = &self.generator.surface_system;
        let surface_depth = surface_system.get_surface_depth(block_x, block_z);
        let surface_secondary = if N::surface_rule_uses_surface_secondary() {
            surface_system.get_surface_secondary(block_x, block_z)
        } else {
            0.0
        };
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
            surface_secondary,
            min_surface_level,
            steep,
            ore_vein_start: column_index(local_x, local_z)
                * ore_vein_height::<N>()
                * N::material_ore_vein_value_count(),
        };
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
        classes.below_preliminary_outcome(biome_id, block_y)
    }

    fn apply(
        &mut self,
        block_y: i32,
        biome_id: Option<u16>,
        stone_depth_above: i32,
        stone_depth_below: i32,
        water_height: i32,
        ore_veins: &[Option<BlockStateId>],
    ) -> Option<BlockStateId> {
        let condition_noises = self.condition_noises();
        let mut context = SurfaceRuleContext::new(
            self.column.block_x,
            self.column.block_z,
            self.column.surface_depth,
            self.column.surface_secondary,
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
        .with_ore_vein_results(ore_veins);
        N::try_apply_surface_rule(&mut context)
    }

    fn ore_vein_results(
        &mut self,
        block_y: i32,
    ) -> SmallVec<Option<BlockStateId>, INLINE_ORE_VEIN_RESULTS> {
        let value_count = N::material_ore_vein_value_count();
        let mut results = smallvec::from_elem(None, value_count / 2);

        let index_y = (block_y - N::Settings::MIN_Y) as usize;
        if index_y >= ore_vein_height::<N>() {
            return results;
        }
        let Some(ore_veinifier) = &self.generator.ore_veinifier else {
            return results;
        };

        let start = self.column.ore_vein_start + index_y * value_count;
        let values = &self.ore_vein_values[start..start + value_count];
        // Each ore-vein rule stores density in an even slot and only evaluates
        // when that density is not <= 0.
        if !values
            .iter()
            .step_by(2)
            .any(|&density| density > 0.0 || density.is_nan())
        {
            return results;
        }
        N::fill_prefilled_material_ore_vein_results(
            &self.generator.noises,
            &mut self.ore_vein_cache,
            ore_veinifier,
            values,
            self.column.block_x,
            block_y,
            self.column.block_z,
            &mut results,
        );
        results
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
