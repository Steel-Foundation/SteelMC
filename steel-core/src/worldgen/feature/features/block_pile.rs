use crate::worldgen::feature::prelude::*;
use crate::worldgen::feature::runner::FeatureDecorationRunner;

impl FeatureDecorationRunner {
    pub(in crate::worldgen::feature) fn place_block_pile_feature(
        level: &impl LevelAccessor,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &BlockPileConfiguration,
        origin: BlockPos,
    ) -> bool {
        if origin.y() < level.min_y() + 5 {
            return false;
        }

        let x_radius = 2 + random.next_i32_bounded(2);
        let z_radius = 2 + random.next_i32_bounded(2);

        Self::for_each_vanilla_between_closed(
            origin.offset(-x_radius, 0, -z_radius),
            origin.offset(x_radius, 1, z_radius),
            |pos| {
                let dx = origin.x() - pos.x();
                let dz = origin.z() - pos.z();
                let distance_squared = (dx * dx + dz * dz) as f32;
                if distance_squared <= random.next_f32() * 10.0 - random.next_f32() * 6.0
                    || random.next_f32() < 0.031
                {
                    Self::try_place_block_pile_block(level, registry, random, config, pos);
                }
            },
        );

        true
    }

    pub(in crate::worldgen::feature) fn try_place_block_pile_block(
        level: &impl LevelAccessor,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &BlockPileConfiguration,
        pos: BlockPos,
    ) {
        if !level.get_block_state(pos).is_air()
            || !Self::block_pile_may_place_on(level, random, pos)
        {
            return;
        }

        let state = BlockStateProviderEvaluator::sample_block_state_provider(
            level,
            registry,
            random,
            &config.state_provider,
            pos,
        );
        let _ = level.set_block_state(pos, state, UpdateFlags::UPDATE_NONE);
    }

    pub(in crate::worldgen::feature) fn block_pile_may_place_on(
        level: &impl LevelAccessor,
        random: &mut WorldgenRandom,
        pos: BlockPos,
    ) -> bool {
        let below_pos = pos.below();
        let below = level.get_block_state(below_pos);
        if below.get_block() == &vanilla_blocks::DIRT_PATH {
            return random.next_bool();
        }

        below.is_face_sturdy_at(below_pos, Direction::Up)
    }
}
