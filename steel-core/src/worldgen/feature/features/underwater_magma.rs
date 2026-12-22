use crate::worldgen::feature::prelude::*;
use crate::worldgen::feature::runner::FeatureDecorationRunner;

impl FeatureDecorationRunner {
    pub(in crate::worldgen::feature) fn place_underwater_magma_feature(
        level: &impl LevelAccessor,
        random: &mut WorldgenRandom,
        config: &UnderwaterMagmaConfiguration,
        origin: BlockPos,
    ) -> bool {
        let Some(floor_y) = Self::underwater_magma_floor_y(level, origin, config) else {
            return false;
        };

        let floor_pos = origin.at_y(floor_y);
        let radius = config.placement_radius_around_floor;
        let mut placed = false;

        Self::for_each_vanilla_between_closed(
            floor_pos.offset(-radius, -radius, -radius),
            floor_pos.offset(radius, radius, radius),
            |pos| {
                if random.next_f32() < config.placement_probability_per_valid_position
                    && Self::underwater_magma_valid_placement(level, pos)
                {
                    let did_place = level.set_block_state(
                        pos,
                        vanilla_blocks::MAGMA_BLOCK.default_state(),
                        UpdateFlags::UPDATE_CLIENTS,
                    );
                    placed |= did_place;
                }
            },
        );

        placed
    }

    fn underwater_magma_floor_y(
        level: &impl LevelAccessor,
        origin: BlockPos,
        config: &UnderwaterMagmaConfiguration,
    ) -> Option<i32> {
        if level.get_block_state(origin).get_block() != &vanilla_blocks::WATER {
            return None;
        }

        let mut pos = origin;
        for _ in 1..config.floor_search_range {
            if level.get_block_state(pos).get_block() != &vanilla_blocks::WATER {
                break;
            }
            pos = pos.below();
        }

        if level.get_block_state(pos).get_block() == &vanilla_blocks::WATER {
            return None;
        }

        Some(pos.y())
    }

    fn underwater_magma_valid_placement(level: &impl LevelAccessor, pos: BlockPos) -> bool {
        let state = level.get_block_state(pos);
        if Self::underwater_magma_is_water_or_air(state)
            || Self::underwater_magma_visible_from_outside(level, pos.below(), Direction::Up)
        {
            return false;
        }

        for direction in Self::VANILLA_HORIZONTAL_DIRECTIONS {
            if Self::underwater_magma_visible_from_outside(
                level,
                pos.relative(direction),
                direction.opposite(),
            ) {
                return false;
            }
        }

        true
    }

    fn underwater_magma_is_water_or_air(state: BlockStateId) -> bool {
        state.get_block() == &vanilla_blocks::WATER || state.is_air()
    }

    fn underwater_magma_visible_from_outside(
        level: &impl LevelAccessor,
        pos: BlockPos,
        covered_direction: Direction,
    ) -> bool {
        let state = level.get_block_state(pos);
        let face_occlusion_shape = state.get_occlusion_shape();
        face_occlusion_shape.is_empty()
            || !shapes::is_face_full(face_occlusion_shape, covered_direction)
    }
}
