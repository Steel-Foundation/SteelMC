use std::sync::{Arc, LazyLock};

use rand::{Rng, RngExt};

use steel_macros::block_behavior;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::Direction;
use steel_registry::blocks::shapes::SupportType;
use steel_registry::feature::{ConfiguredFeature, ConfiguredFeatureKind};
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::{REGISTRY, vanilla_blocks};
use steel_utils::random::worldgen_random::WorldgenRandom;
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId};

use super::BlockRef;
use crate::behavior::block::BlockBehavior;
use crate::behavior::blocks::vegetation::bonemealable::Bonemealable;
use crate::behavior::context::BlockPlaceContext;
use crate::world::{LevelReader, ScheduledTickAccess, World};
use crate::worldgen::feature::FeatureDecorationRunner;

const SPREAD_CHANCE: u32 = 25; //
const SPREAD_ATTEMPTS: usize = 4; //
/// Raw brightness from which mushrooms no longer spread.
const MAX_SPREAD_BRIGHTNESS: u8 = 13;
const NEARBY_MUSHROOM_HORIZONTAL_RANGE: i32 = 4;
const NEARBY_MUSHROOM_VERTICAL_RANGE: i32 = 1;
const MAX_NEARBY_MUSHROOMS_TO_SPREAD: usize = 4;
const BASE_HUGE_MUSHROOM_HEIGHT: i32 = 4;
const BONEMEAL_SUCCESS_CHANCE: f32 = 0.4; //

/// Vanilla `MushroomBlock` survival and growth.
#[block_behavior]
pub struct MushroomBlock {
    block: BlockRef,
    #[json_arg(vanilla_configured_features, json = "feature")]
    feature: &'static LazyLock<ConfiguredFeature>,
}

impl MushroomBlock {
    /// Creates a new mushroom block behavior.
    #[must_use]
    pub const fn new(block: BlockRef, feature: &'static LazyLock<ConfiguredFeature>) -> Self {
        Self { block, feature }
    }

    fn can_support_center(world: &dyn LevelReader, pos: BlockPos) -> bool {
        let below_pos = pos.below();
        world.is_face_sturdy_for(
            world.get_block_state(below_pos),
            below_pos,
            Direction::Up,
            SupportType::Center,
        )
    }

    /// Returns whether few enough mushrooms of this kind are nearby for another one to grow.
    fn can_spread(&self, world: &dyn LevelReader, pos: BlockPos) -> bool {
        const HORIZONTAL: i32 = NEARBY_MUSHROOM_HORIZONTAL_RANGE;
        const VERTICAL: i32 = NEARBY_MUSHROOM_VERTICAL_RANGE;

        let from = pos.offset(-HORIZONTAL, -VERTICAL, -HORIZONTAL);
        let to = pos.offset(HORIZONTAL, VERTICAL, HORIZONTAL);
        BlockPos::between_closed(from, to)
            .filter(|&nearby| world.get_block_state(nearby).get_block() == self.block)
            .nth(MAX_NEARBY_MUSHROOMS_TO_SPREAD)
            .is_none()
    }

    fn can_spread_to(world: &dyn LevelReader, pos: BlockPos) -> bool {
        if !world.get_block_state(pos).is_air() {
            return false;
        }

        world
            .get_block_state(pos.below())
            .get_block()
            .has_tag(BlockTag::OVERRIDES_MUSHROOM_LIGHT_REQUIREMENT)
            || (world.raw_brightness(pos, 0) < MAX_SPREAD_BRIGHTNESS
                && Self::can_support_center(world, pos))
    }

    fn grow_mushroom(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        random: &mut dyn Rng,
    ) -> bool {
        let configured_feature = &**self.feature;
        world.remove_block(pos, false);

        let mut worldgen_random = WorldgenRandom::from_seed(random.random());
        let placed = match &configured_feature.kind {
            ConfiguredFeatureKind::HugeBrownMushroom(config) => {
                FeatureDecorationRunner::place_huge_brown_mushroom_feature(
                    world,
                    &REGISTRY,
                    &mut worldgen_random,
                    config,
                    pos,
                )
            }
            ConfiguredFeatureKind::HugeRedMushroom(config) => {
                FeatureDecorationRunner::place_huge_red_mushroom_feature(
                    world,
                    &REGISTRY,
                    &mut worldgen_random,
                    config,
                    pos,
                )
            }
            _ => false,
        };

        if placed {
            true
        } else {
            world.set_block(pos, state, UpdateFlags::UPDATE_ALL);
            false
        }
    }
}

impl BlockBehavior for MushroomBlock {
    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        let mut random = rand::rng();
        if random.random_range(0..SPREAD_CHANCE) == 0 {
            if !self.can_spread(world, pos) {
                return;
            }

            let mut offset = pos.offset(
                random.random_range(0..3) - 1,
                random.random_range(0..2) - random.random_range(0..2),
                random.random_range(0..3) - 1,
            );
            let mut pos = pos;
            for _ in 0..SPREAD_ATTEMPTS {
                if Self::can_spread_to(world, offset) {
                    pos = offset;
                }

                offset = pos.offset(
                    random.random_range(0..3) - 1,
                    random.random_range(0..2) - random.random_range(0..2),
                    random.random_range(0..3) - 1,
                );
            }

            if Self::can_spread_to(world, offset) {
                world.set_block(offset, state, UpdateFlags::UPDATE_CLIENTS);
            }
        }
    }

    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        _direction: Direction,
        _neighbor_pos: BlockPos,
        _neighbor_state: BlockStateId,
    ) -> BlockStateId {
        if self.can_survive(state, world, pos) {
            state
        } else {
            vanilla_blocks::AIR.default_state()
        }
    }

    fn can_survive(&self, _state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        Self::can_support_center(world, pos)
    }

    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }

    fn as_bonemealable(&self) -> Option<&dyn Bonemealable> {
        Some(self)
    }
}

impl Bonemealable for MushroomBlock {
    fn is_valid_bonemeal_target(
        &self,
        _state: BlockStateId,
        world: &dyn LevelReader,
        pos: BlockPos,
    ) -> bool {
        let configured_feature = &**self.feature;
        let (ConfiguredFeatureKind::HugeBrownMushroom(config)
        | ConfiguredFeatureKind::HugeRedMushroom(config)) = &configured_feature.kind
        else {
            return false;
        };
        let min_height = BASE_HUGE_MUSHROOM_HEIGHT + config.foliage_radius;

        !world.is_outside_build_height(pos.above_n(min_height).y())
    }

    fn is_bonemeal_success(
        &self,
        _state: BlockStateId,
        _world: &Arc<World>,
        rng: &mut dyn Rng,
        _pos: BlockPos,
    ) -> bool {
        rng.random::<f32>() < BONEMEAL_SUCCESS_CHANCE
    }

    fn perform_bonemeal(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        rng: &mut dyn Rng,
        pos: BlockPos,
    ) {
        self.grow_mushroom(world, pos, state, rng);
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{
        REGISTRY, init_vanilla_registry, vanilla_blocks, vanilla_configured_features,
    };

    use super::*;
    use crate::test_support::TestLevel;

    fn single_support_level(support: BlockStateId, raw_brightness: u8) -> TestLevel {
        TestLevel::default()
            .with_block(BlockPos::ZERO.below(), support)
            .with_raw_brightness(raw_brightness)
    }

    #[test]
    fn light_limits_spreading_but_not_survival() {
        init_vanilla_registry();

        let mushroom = MushroomBlock::new(
            &vanilla_blocks::BROWN_MUSHROOM,
            &vanilla_configured_features::HUGE_BROWN_MUSHROOM,
        );
        let state = vanilla_blocks::BROWN_MUSHROOM.default_state();
        let pos = BlockPos::ZERO;
        let grass_block = vanilla_blocks::GRASS_BLOCK.default_state();

        let dim_level = single_support_level(grass_block, 12);
        assert!(mushroom.can_survive(state, &dim_level, pos));
        assert!(MushroomBlock::can_spread_to(&dim_level, pos));

        let bright_level = single_support_level(grass_block, 13);
        assert!(mushroom.can_survive(state, &bright_level, pos));
        assert!(!MushroomBlock::can_spread_to(&bright_level, pos));

        let podzol = vanilla_blocks::PODZOL.default_state();
        assert!(MushroomBlock::can_spread_to(
            &single_support_level(podzol, 15),
            pos
        ));
    }

    #[test]
    fn spreading_stops_at_five_nearby_mushrooms() {
        init_vanilla_registry();

        let mushroom = MushroomBlock::new(
            &vanilla_blocks::BROWN_MUSHROOM,
            &vanilla_configured_features::HUGE_BROWN_MUSHROOM,
        );
        let state = vanilla_blocks::BROWN_MUSHROOM.default_state();
        let four_mushrooms = [(0, 0), (4, 4), (-4, 4), (4, -4)]
            .into_iter()
            .fold(TestLevel::default(), |level, (x, z)| {
                level.with_block(BlockPos::new(x, 0, z), state)
            });
        assert!(mushroom.can_spread(&four_mushrooms, BlockPos::ZERO));

        let five_mushrooms = four_mushrooms.with_block(BlockPos::new(1, 1, 0), state);
        assert!(!mushroom.can_spread(&five_mushrooms, BlockPos::ZERO));
    }

    #[test]
    fn mushroom_bonemeal_validation_checks_build_height() {
        init_vanilla_registry();

        let mushroom = MushroomBlock::new(
            &vanilla_blocks::BROWN_MUSHROOM,
            &vanilla_configured_features::HUGE_BROWN_MUSHROOM,
        );
        let state = REGISTRY
            .blocks
            .get_default_state_id(&vanilla_blocks::BROWN_MUSHROOM);
        let pos = BlockPos::new(0, 0, 0);

        let grass_block = REGISTRY
            .blocks
            .get_default_state_id(&vanilla_blocks::GRASS_BLOCK);
        let level = single_support_level(grass_block, 0);
        assert!(mushroom.is_valid_bonemeal_target(state, &level, pos));
    }
}
