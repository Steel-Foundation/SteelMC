use crate::worldgen::feature::prelude::*;
use crate::worldgen::feature::runner::FeatureDecorationRunner;

impl FeatureDecorationRunner {
    pub(in crate::worldgen::feature) fn place_speleothem_feature(
        region: &mut WorldGenRegion<'_>,
        random: &mut WorldgenRandom,
        config: &SpeleothemConfiguration,
        origin: BlockPos,
    ) -> bool {
        let Some(tip_direction) = Self::speleothem_tip_direction(region, random, config, origin)
        else {
            return false;
        };

        let root_pos = origin.relative(tip_direction.opposite());
        Self::create_patch_of_speleothem_base_blocks(region, random, root_pos, config);
        let height = if random.next_f32() < config.chance_of_taller_generation
            && Self::is_empty_or_water(region.block_state(origin.relative(tip_direction)))
        {
            2
        } else {
            1
        };
        Self::grow_speleothem(
            region,
            origin,
            tip_direction,
            height,
            false,
            config.base_block.block,
            config.pointed_block.block,
            &config.replaceable_blocks,
            SpeleothemBaseBlockTransformer::None,
        );
        true
    }

    fn speleothem_tip_direction(
        region: &WorldGenRegion<'_>,
        random: &mut WorldgenRandom,
        config: &SpeleothemConfiguration,
        pos: BlockPos,
    ) -> Option<Direction> {
        let can_place_above = Self::is_speleothem_base(
            region.block_state(pos.above()),
            config.base_block.block,
            &config.replaceable_blocks,
        );
        let can_place_below = Self::is_speleothem_base(
            region.block_state(pos.below()),
            config.base_block.block,
            &config.replaceable_blocks,
        );
        if can_place_above && can_place_below {
            Some(if random.next_bool() {
                Direction::Down
            } else {
                Direction::Up
            })
        } else if can_place_above {
            Some(Direction::Down)
        } else if can_place_below {
            Some(Direction::Up)
        } else {
            None
        }
    }

    fn create_patch_of_speleothem_base_blocks(
        region: &mut WorldGenRegion<'_>,
        random: &mut WorldgenRandom,
        pos: BlockPos,
        config: &SpeleothemConfiguration,
    ) {
        Self::place_speleothem_base_block_if_possible(
            region,
            pos,
            config.base_block.block,
            &config.replaceable_blocks,
        );

        for direction in Self::VANILLA_HORIZONTAL_DIRECTIONS {
            if random.next_f32() > config.chance_of_directional_spread {
                continue;
            }

            let pos1 = pos.relative(direction);
            Self::place_speleothem_base_block_if_possible(
                region,
                pos1,
                config.base_block.block,
                &config.replaceable_blocks,
            );
            if random.next_f32() > config.chance_of_spread_radius2 {
                continue;
            }

            let pos2 = pos1.relative(Self::random_speleothem_direction(random));
            Self::place_speleothem_base_block_if_possible(
                region,
                pos2,
                config.base_block.block,
                &config.replaceable_blocks,
            );
            if random.next_f32() > config.chance_of_spread_radius3 {
                continue;
            }

            let pos3 = pos2.relative(Self::random_speleothem_direction(random));
            Self::place_speleothem_base_block_if_possible(
                region,
                pos3,
                config.base_block.block,
                &config.replaceable_blocks,
            );
        }
    }

    fn random_speleothem_direction(random: &mut WorldgenRandom) -> Direction {
        Self::VANILLA_DIRECTION_VALUES[random.next_i32_bounded(6) as usize]
    }
}
