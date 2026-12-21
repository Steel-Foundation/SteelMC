use steel_utils::ChunkPos;

use crate::worldgen::feature::prelude::*;
use crate::worldgen::feature::runner::FeatureDecorationRunner;

const FREEZE_SNOW_TEMP_THRESHOLD: f32 = 0.15;
const SNOW_LEVEL_OFFSET: i32 = 17;
/// Conservative upper bound on `TEMPERATURE_NOISE.get_value(...) * 8.0` (1-octave simplex <= 1.0).
const MAX_TEMPERATURE_NOISE_OFFSET: f32 = 16.0;
const TEMPERATURE_FALLOFF_PER_BLOCK: f32 = 0.05 / 40.0;

#[inline]
fn min_possible_temperature(base_temp: f32, max_y: i32, snow_level: i32) -> f32 {
    if max_y <= snow_level {
        base_temp
    } else {
        base_temp
            - (MAX_TEMPERATURE_NOISE_OFFSET + (max_y - snow_level) as f32)
                * TEMPERATURE_FALLOFF_PER_BLOCK
    }
}

impl FeatureDecorationRunner {
    pub(in crate::worldgen::feature) fn place_freeze_top_layer_feature(
        region: &mut WorldGenRegion<'_>,
        registry: &Registry,
        origin: BlockPos,
        biome_zoom_seed: i64,
    ) -> bool {
        let origin_chunk = ChunkPos::new(
            SectionPos::block_to_section_coord(origin.x()),
            SectionPos::block_to_section_coord(origin.z()),
        );
        let chunk_aligned_center = origin_chunk == region.center()
            && origin.x().trailing_zeros() >= 4
            && origin.z().trailing_zeros() >= 4;

        let mut uniform_biome: Option<BiomeRef> = None;
        let mut heights = [0_i32; 256];
        let mut has_cached_heights = false;

        if chunk_aligned_center {
            let mut min_base_temp = f32::INFINITY;
            let mut has_frozen_modifier = false;
            let mut single_biome_id: Option<Option<u16>> = None;

            for chunk_z in origin_chunk.0.y - 1..=origin_chunk.0.y + 1 {
                for chunk_x in origin_chunk.0.x - 1..=origin_chunk.0.x + 1 {
                    let chunk = region.chunk(chunk_x, chunk_z, ChunkStatus::Biomes);
                    chunk.sections().for_each_unique_biome_id(|biome_id| {
                        single_biome_id = match single_biome_id {
                            None => Some(Some(biome_id)),
                            Some(Some(prev)) if prev == biome_id => Some(Some(prev)),
                            _ => Some(None),
                        };
                        if let Some(biome) = registry.biomes.by_id(usize::from(biome_id)) {
                            min_base_temp = min_base_temp.min(biome.temperature);
                            if matches!(biome.temperature_modifier, TemperatureModifier::Frozen) {
                                has_frozen_modifier = true;
                            }
                        }
                    });
                }
            }

            let snow_level = region.sea_level() + SNOW_LEVEL_OFFSET;
            let max_world_y = region.min_y() + region.height() - 1;
            if !has_frozen_modifier
                && min_possible_temperature(min_base_temp, max_world_y, snow_level)
                    >= FREEZE_SNOW_TEMP_THRESHOLD
            {
                return true;
            }

            let mut max_y = i32::MIN;
            for dx in 0..16 {
                let x = origin.x() + dx;
                for dz in 0..16 {
                    let y = region.height_at(HeightmapType::MotionBlocking, x, origin.z() + dz);
                    heights[(dx as usize) * 16 + dz as usize] = y;
                    max_y = max_y.max(y);
                }
            }
            has_cached_heights = true;

            if !has_frozen_modifier
                && min_possible_temperature(min_base_temp, max_y, snow_level)
                    >= FREEZE_SNOW_TEMP_THRESHOLD
            {
                return true;
            }

            uniform_biome = single_biome_id
                .flatten()
                .and_then(|id| registry.biomes.by_id(usize::from(id)));
        }

        let ice = vanilla_blocks::ICE.default_state();
        let snow = vanilla_blocks::SNOW.default_state();

        for dx in 0..16 {
            for dz in 0..16 {
                let x = origin.x() + dx;
                let z = origin.z() + dz;
                let y = if has_cached_heights {
                    heights[(dx as usize) * 16 + dz as usize]
                } else {
                    region.height_at(HeightmapType::MotionBlocking, x, z)
                };
                let top_pos = BlockPos::new(x, y, z);
                let below_pos = top_pos.below();
                let biome = uniform_biome.unwrap_or_else(|| {
                    Self::biome_at_block(region, registry, biome_zoom_seed, top_pos)
                });

                if Self::should_freeze_in_biome(region, biome, below_pos, false) {
                    let _ = region.set_block_state(below_pos, ice, UpdateFlags::UPDATE_CLIENTS);
                }

                if Self::should_snow_in_biome(region, biome, top_pos) {
                    let _ = region.set_block_state(top_pos, snow, UpdateFlags::UPDATE_CLIENTS);
                    Self::set_snowy_below(region, below_pos);
                }
            }
        }

        true
    }

    fn set_snowy_below(region: &mut WorldGenRegion<'_>, below_pos: BlockPos) {
        let below_state = region.block_state(below_pos);
        if below_state
            .try_get_value(&BlockStateProperties::SNOWY)
            .is_none()
        {
            return;
        }

        let snowy_state = below_state.set_value(&BlockStateProperties::SNOWY, true);
        let _ = region.set_block_state(below_pos, snowy_state, UpdateFlags::UPDATE_CLIENTS);
    }
}
