use steel_math::clamped_lerp;
use steel_registry::vanilla_block_tags::BlockTag;

use super::Column;
use crate::worldgen::feature::prelude::*;
use crate::worldgen::feature::runner::FeatureDecorationRunner;

impl FeatureDecorationRunner {
    pub(in crate::worldgen::feature) fn place_speleothem_cluster_feature(
        region: &mut WorldGenRegion<'_>,
        random: &mut WorldgenRandom,
        config: &SpeleothemClusterConfiguration,
        origin: BlockPos,
    ) -> bool {
        if !Self::is_empty_or_water(region.block_state(origin)) {
            return false;
        }

        let height = config.height.sample(random);
        let wetness = config.wetness.sample(random);
        let density = config.density.sample(random);
        let x_radius = config.radius.sample(random);
        let z_radius = config.radius.sample(random);

        for dx in -x_radius..=x_radius {
            for dz in -z_radius..=z_radius {
                let chance = Self::chance_of_speleothem(x_radius, z_radius, dx, dz, config);
                let pos = origin.offset(dx, 0, dz);
                Self::place_speleothem_cluster_column(
                    region, random, pos, dx, dz, wetness, chance, height, density, config,
                );
            }
        }

        true
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors vanilla SpeleothemClusterFeature.placeColumn state"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "mirrors vanilla SpeleothemClusterFeature.placeColumn flow"
    )]
    fn place_speleothem_cluster_column(
        region: &mut WorldGenRegion<'_>,
        random: &mut WorldgenRandom,
        pos: BlockPos,
        dx: i32,
        dz: i32,
        chance_of_water: f32,
        chance_of_stalagmite_or_stalactite: f64,
        cluster_height: i32,
        density: f32,
        config: &SpeleothemClusterConfiguration,
    ) {
        let options = &config.placement_options;
        let can_place = |state: BlockStateId| {
            if options.allow_water_placement {
                Self::is_empty_or_water(state)
            } else {
                state.is_air()
            }
        };
        let Some(scanned_column) = Column::scan(
            region,
            pos,
            config.floor_to_ceiling_search_range,
            can_place,
            |state| !Self::is_empty_or_water(state),
        ) else {
            return;
        };
        // A cluster growing from one end only is limited by the whole gap instead of its other end.
        let max_single_ended_height = match options.placement_mode {
            SpeleothemPlacementMode::FloorAndCeiling => None,
            SpeleothemPlacementMode::FloorOnly | SpeleothemPlacementMode::CeilingOnly => {
                scanned_column.height()
            }
        }
        .map_or(cluster_height, |height| cluster_height.min(height));

        let ceiling = scanned_column
            .ceiling
            .filter(|_| options.placement_mode != SpeleothemPlacementMode::FloorOnly);
        let base_floor = scanned_column
            .floor
            .filter(|_| options.placement_mode != SpeleothemPlacementMode::CeilingOnly);
        if ceiling.is_none() && base_floor.is_none() {
            return;
        }

        let want_pool = random.next_f32() < chance_of_water;
        let floor = if let Some(base_floor_y) = base_floor {
            if want_pool && Self::can_place_speleothem_pool(region, pos.at_y(base_floor_y), config)
            {
                let _ = region.set_block_state(
                    pos.at_y(base_floor_y),
                    vanilla_blocks::WATER.default_state(),
                    UpdateFlags::UPDATE_CLIENTS,
                );
                Some(base_floor_y - 1)
            } else {
                base_floor
            }
        } else {
            None
        };

        let want_stalactite = random.next_f64() < chance_of_stalagmite_or_stalactite;
        let stalactite_height = if let Some(ceiling_y) = ceiling {
            if want_stalactite && !Self::is_lava(region, pos.at_y(ceiling_y)) {
                let ceiling_thickness = config.speleothem_block_layer_thickness.sample(random);
                Self::replace_blocks_with_speleothem_base_blocks(
                    region,
                    pos.at_y(ceiling_y),
                    ceiling_thickness,
                    Direction::Up,
                    config,
                );
                let max_height = floor.map_or(max_single_ended_height, |floor_y| {
                    cluster_height.min(ceiling_y - floor_y)
                });
                Self::speleothem_cluster_height(random, dx, dz, density, max_height, config)
            } else {
                0
            }
        } else {
            0
        };

        let want_stalagmite = random.next_f64() < chance_of_stalagmite_or_stalactite;
        let stalagmite_height = if let Some(floor_y) = floor {
            if want_stalagmite && !Self::is_lava(region, pos.at_y(floor_y)) {
                let floor_thickness = config.speleothem_block_layer_thickness.sample(random);
                Self::replace_blocks_with_speleothem_base_blocks(
                    region,
                    pos.at_y(floor_y),
                    floor_thickness,
                    Direction::Down,
                    config,
                );
                if ceiling.is_some() {
                    (stalactite_height
                        + random.next_i32_between(
                            -config.max_stalagmite_stalactite_height_diff,
                            config.max_stalagmite_stalactite_height_diff,
                        ))
                    .max(0)
                } else {
                    Self::speleothem_cluster_height(
                        random,
                        dx,
                        dz,
                        density,
                        max_single_ended_height,
                        config,
                    )
                }
            } else {
                0
            }
        } else {
            0
        };

        let (actual_stalactite_height, actual_stalagmite_height) =
            if let (Some(ceiling_y), Some(floor_y)) = (ceiling, floor) {
                if ceiling_y - stalactite_height <= floor_y + stalagmite_height {
                    let lowest_stalactite_bottom = (ceiling_y - stalactite_height).max(floor_y + 1);
                    let highest_stalagmite_top = (floor_y + stalagmite_height).min(ceiling_y - 1);
                    let actual_stalactite_bottom = random
                        .next_i32_between(lowest_stalactite_bottom, highest_stalagmite_top + 1);
                    let actual_stalagmite_top = actual_stalactite_bottom - 1;
                    (
                        ceiling_y - actual_stalactite_bottom,
                        actual_stalagmite_top - floor_y,
                    )
                } else {
                    (stalactite_height, stalagmite_height)
                }
            } else {
                (stalactite_height, stalagmite_height)
            };

        let actual_stalactite_height = ceiling.map_or(actual_stalactite_height, |ceiling_y| {
            Self::available_speleothem_height(
                region,
                pos.at_y(ceiling_y - 1),
                Direction::Down,
                actual_stalactite_height,
                can_place,
            )
        });
        let actual_stalagmite_height = floor.map_or(actual_stalagmite_height, |floor_y| {
            Self::available_speleothem_height(
                region,
                pos.at_y(floor_y + 1),
                Direction::Up,
                actual_stalagmite_height,
                can_place,
            )
        });

        let merge_tips = random.next_bool()
            && actual_stalactite_height > 0
            && actual_stalagmite_height > 0
            && (Column { floor, ceiling }).height().is_some_and(|height| {
                actual_stalactite_height + actual_stalagmite_height == height
            });

        if let Some(ceiling_y) = ceiling {
            Self::grow_speleothem(
                region,
                pos.at_y(ceiling_y - 1),
                Direction::Down,
                actual_stalactite_height,
                merge_tips,
                config.base_block.block,
                config.pointed_block.block,
                &config.replaceable_blocks,
                options.base_block_transformer,
            );
        }

        if let Some(floor_y) = floor {
            Self::grow_speleothem(
                region,
                pos.at_y(floor_y + 1),
                Direction::Up,
                actual_stalagmite_height,
                merge_tips,
                config.base_block.block,
                config.pointed_block.block,
                &config.replaceable_blocks,
                options.base_block_transformer,
            );
        }
    }

    fn available_speleothem_height(
        region: &WorldGenRegion<'_>,
        mut pos: BlockPos,
        direction: Direction,
        desired_height: i32,
        can_place: impl Fn(BlockStateId) -> bool,
    ) -> i32 {
        let mut available_height = 0;
        while available_height < desired_height && can_place(region.block_state(pos)) {
            available_height += 1;
            pos = pos.relative(direction);
        }
        available_height
    }

    fn can_place_speleothem_pool(
        region: &WorldGenRegion<'_>,
        pos: BlockPos,
        config: &SpeleothemClusterConfiguration,
    ) -> bool {
        let state = region.block_state(pos);
        let block = state.get_block();
        if block == &vanilla_blocks::WATER
            || block == config.base_block.block
            || block == config.pointed_block.block
        {
            return false;
        }

        if get_fluid_state_from_block(region.block_state(pos.above())).is_water() {
            return false;
        }

        for direction in Self::VANILLA_HORIZONTAL_DIRECTIONS {
            if !Self::can_be_adjacent_to_speleothem_pool_water(region, pos.relative(direction)) {
                return false;
            }
        }

        Self::can_be_adjacent_to_speleothem_pool_water(region, pos.below())
    }

    fn can_be_adjacent_to_speleothem_pool_water(
        region: &WorldGenRegion<'_>,
        pos: BlockPos,
    ) -> bool {
        let state = region.block_state(pos);
        state.get_block().has_tag(BlockTag::BASE_STONE_OVERWORLD)
            || get_fluid_state_from_block(state).is_water()
    }

    fn replace_blocks_with_speleothem_base_blocks(
        region: &mut WorldGenRegion<'_>,
        mut pos: BlockPos,
        max_count: i32,
        direction: Direction,
        config: &SpeleothemClusterConfiguration,
    ) {
        for _ in 0..max_count {
            if !Self::place_speleothem_base_block_if_possible(
                region,
                pos,
                config.base_block.block,
                &config.replaceable_blocks,
            ) {
                return;
            }

            pos = pos.relative(direction);
        }
    }

    fn speleothem_cluster_height(
        random: &mut WorldgenRandom,
        dx: i32,
        dz: i32,
        density: f32,
        max_height: i32,
        config: &SpeleothemClusterConfiguration,
    ) -> i32 {
        if random.next_f32() > density {
            return 0;
        }

        let distance_from_center = dx.abs() + dz.abs();
        let distance_factor = f64::from(distance_from_center)
            / f64::from(config.max_distance_from_center_affecting_height_bias);
        let height_mean = clamped_lerp(f64::from(max_height) / 2.0, 0.0, distance_factor) as f32;
        Self::speleothem_random_between_biased(
            random,
            0.0,
            max_height as f32,
            height_mean,
            config.height_deviation as f32,
        ) as i32
    }

    fn chance_of_speleothem(
        x_radius: i32,
        z_radius: i32,
        dx: i32,
        dz: i32,
        config: &SpeleothemClusterConfiguration,
    ) -> f64 {
        let x_distance_from_edge = x_radius - dx.abs();
        let z_distance_from_edge = z_radius - dz.abs();
        let distance_from_edge = x_distance_from_edge.min(z_distance_from_edge);
        let distance_factor = distance_from_edge as f32
            / config.max_distance_from_edge_affecting_chance_of_speleothem as f32;
        f64::from(clamped_lerp(
            config.chance_of_speleothem_at_max_distance_from_center,
            1.0,
            distance_factor,
        ))
    }

    fn speleothem_random_between_biased(
        random: &mut WorldgenRandom,
        min: f32,
        max: f32,
        mean: f32,
        deviation: f32,
    ) -> f32 {
        let sample = mean + deviation * random.next_gaussian() as f32;
        sample.clamp(min, max)
    }
}
