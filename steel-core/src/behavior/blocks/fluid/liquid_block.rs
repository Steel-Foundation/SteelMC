//! Liquid block behavior (water, lava).
use std::sync::Arc;

use steel_macros::block_behavior;
use steel_registry::REGISTRY;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{BlockStateProperties, Direction, IntProperty};
use steel_registry::fluid::FluidRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::level_events;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::vanilla_blocks;
use steel_registry::vanilla_fluid_tags::FluidTag;
use steel_registry::vanilla_fluids;
use steel_registry::vanilla_items;
use steel_utils::BlockPos;
use steel_utils::BlockStateId;
use steel_utils::types::UpdateFlags;

use super::BubbleColumnBlock;
use crate::behavior::FLUID_BEHAVIORS;
use crate::behavior::block::{BlockBehavior, PickupResult};
use crate::behavior::context::BlockPlaceContext;
use crate::entity::ai::path::PathComputationType;
use crate::fluid::{FluidStateExt, is_lava_fluid};
use crate::player::Player;
use crate::world::{ConditionalBlockSetResult, ScheduledTickAccess, World};

/// Behavior for liquid blocks (water and lava).
///
/// Liquid blocks have a LEVEL property (0-15) that determines the fluid state:
/// - LEVEL 0 = source block (full fluid)
/// - LEVEL 1-7 = flowing fluid with decreasing height
/// - LEVEL 8-15 = falling fluid
#[block_behavior]
pub struct LiquidBlock {
    block: BlockRef,
    #[json_arg(vanilla_fluids, ref)]
    fluid: FluidRef,
}

const LEVEL: &IntProperty = &BlockStateProperties::LEVEL;

impl LiquidBlock {
    /// Creates a new liquid block behavior.
    #[must_use]
    pub const fn new(block: BlockRef, fluid: FluidRef) -> Self {
        Self { block, fluid }
    }

    /// applies neighboringblock reactions before deciding whether to schedule flow
    ///
    /// Returns `true` if the liquid should spread (schedule tick),
    /// Returns `false` if the liquid was replaced by a solid block
    fn should_spread_liquid(&self, world: &Arc<World>, pos: BlockPos) -> bool {
        if self.fluid == &vanilla_fluids::WATER {
            for direction in Direction::HORIZONTAL {
                let neighbor = world.get_block_state(pos.relative(direction.opposite()));
                if neighbor.get_block() == &vanilla_blocks::BLUE_ICE {
                    world.set_block(
                        pos,
                        vanilla_blocks::BRITTLE_ICE.default_state(),
                        UpdateFlags::UPDATE_ALL,
                    );

                    return false;
                }
            }
        }

        if !is_lava_fluid(self.fluid) {
            return true;
        }
        let below_pos = pos.offset(0, -1, 0);
        let below_state = world.get_block_state(below_pos);
        let has_soul_soil_below = below_state.get_block() == &vanilla_blocks::SOUL_SOIL;

        let fluid_state = world.get_block_state(pos).get_fluid_state();

        for direction in Direction::FLOW_NEIGHBOR_CHECK {
            let neighbor_pos = direction.relative(pos);
            let neighbor_fluid = world.get_block_state(neighbor_pos).get_fluid_state();

            // `is_water` checks the fluid tag, so flowing, waterlogged and modded water count too.
            if neighbor_fluid.is_water() {
                let new_block = if fluid_state.is_source() {
                    &vanilla_blocks::OBSIDIAN
                } else {
                    &vanilla_blocks::COBBLESTONE
                };

                Self::convert_and_fizz(world, pos, new_block);
                return false;
            }

            if has_soul_soil_below {
                let neighbor_state = world.get_block_state(neighbor_pos);
                if neighbor_state.get_block() == &vanilla_blocks::BLUE_ICE {
                    Self::convert_and_fizz(world, pos, &vanilla_blocks::BASALT);
                    return false;
                }
            }
        }

        true
    }

    /// Replaces the lava at `pos` with `block` and plays vanilla's `fizz` level event.
    fn convert_and_fizz(world: &Arc<World>, pos: BlockPos, block: BlockRef) {
        world.set_block(pos, block.default_state(), UpdateFlags::UPDATE_ALL);
        world.level_event(level_events::LAVA_FIZZ, pos, 0, None);
    }

    fn should_bubble_column_occupy(state: BlockStateId) -> bool {
        let fluid_state = state.get_fluid_state();
        fluid_state.is_source()
            && fluid_state.is_full()
            && fluid_state
                .fluid_id
                .has_tag(FluidTag::BUBBLE_COLUMN_CAN_OCCUPY)
    }

    fn try_schedule_bubble_block_column(
        &self,
        ticks: &dyn ScheduledTickAccess,
        pos: BlockPos,
        state_below: BlockStateId,
    ) {
        let block_below = state_below.get_block();
        if block_below.has_tag(BlockTag::ENABLES_BUBBLE_COLUMN_DRAG_DOWN)
            || block_below.has_tag(BlockTag::ENABLES_BUBBLE_COLUMN_PUSH_UP)
        {
            let _ = ticks.schedule_block_tick_default(pos, self.block, 20);
        }
    }
}

impl BlockBehavior for LiquidBlock {
    fn is_liquid_block(&self) -> bool {
        true
    }

    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }

    fn is_pathfindable(
        &self,
        _state: BlockStateId,
        _computation_type: PathComputationType,
    ) -> bool {
        !is_lava_fluid(self.fluid)
    }

    /// Called when the block is placed.
    fn on_place(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _old_state: BlockStateId,
        _moved_by_piston: bool,
    ) {
        if self.should_spread_liquid(world, pos) {
            let fluid = state.get_fluid_state().fluid_id;
            let delay = FLUID_BEHAVIORS.get_behavior(fluid).tick_delay(world);
            world.schedule_fluid_tick_default(pos, fluid, delay);
        }

        if Self::should_bubble_column_occupy(state) {
            self.try_schedule_bubble_block_column(world, pos, world.get_block_state(pos.below()));
        }
    }

    fn tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        if Self::should_bubble_column_occupy(state) {
            BubbleColumnBlock::update_column(
                &vanilla_blocks::BUBBLE_COLUMN,
                world,
                pos,
                world.get_block_state(pos.below()),
            );
        }
    }

    /// Called when a neighboring block changes.
    fn handle_neighbor_changed(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _source_block: BlockRef,
        _moved_by_piston: bool,
    ) {
        if self.should_spread_liquid(world, pos) {
            let fluid = world.get_block_state(pos).get_fluid_state().fluid_id;
            let delay = FLUID_BEHAVIORS.get_behavior(fluid).tick_delay(world);
            world.schedule_fluid_tick_default(pos, fluid, delay);
        }

        if Self::should_bubble_column_occupy(state) {
            self.try_schedule_bubble_block_column(world, pos, world.get_block_state(pos.below()));
        }
    }

    /// Called when a neighbor's shape changes.
    ///
    /// Schedules a tick only when either the current block or the neighbor
    /// contains a source fluid.
    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor_state: BlockStateId,
    ) -> BlockStateId {
        let fluid_state = state.get_fluid_state();
        let neighbor_fluid = neighbor_state.get_fluid_state();

        if fluid_state.is_source() || neighbor_fluid.is_source() {
            let delay = world.fluid_tick_delay(fluid_state.fluid_id);
            world.schedule_fluid_tick_default(pos, fluid_state.fluid_id, delay);
        }

        if direction == Direction::Down && Self::should_bubble_column_occupy(state) {
            self.try_schedule_bubble_block_column(world, pos, neighbor_state);
        }

        state
    }

    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        FLUID_BEHAVIORS
            .get_behavior(state.get_fluid_state().fluid_id)
            .random_tick(world, pos);
    }

    fn pickup_block(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        _player: Option<&Player>,
    ) -> Option<PickupResult> {
        if state.try_get_value(LEVEL) != Some(0) {
            return None;
        }
        let behavior = FLUID_BEHAVIORS.get_behavior(self.fluid);
        // Unlike vanilla, a fluid without a bucket stays in place.
        let bucket = behavior.bucket();
        if bucket == &*vanilla_items::AIR {
            return None;
        }

        let air = REGISTRY.blocks.get_default_state_id(&vanilla_blocks::AIR);
        if world.set_block_if_unchanged(pos, state, air, UpdateFlags::UPDATE_ALL_IMMEDIATE)
            != ConditionalBlockSetResult::Changed
        {
            return None;
        }

        Some(PickupResult {
            filled_bucket: ItemStack::new(bucket),
            sound: behavior.pickup_sound(),
        })
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{init_vanilla_registry, sound_events};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::test_support::{TestLevel, fresh_loaded_test_world};

    #[test]
    fn water_freezes_by_horizontal_blue_ice_on_placement_and_neighbor_change() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_loaded_test_world("water_freezes_by_blue_ice");
        let world = &fixture.world;
        let source = vanilla_blocks::WATER.default_state();
        let flowing = source.set_value(LEVEL, 1);
        let blue_ice = vanilla_blocks::BLUE_ICE.default_state();
        let brittle_ice = vanilla_blocks::BRITTLE_ICE.default_state();

        let source_pos = BlockPos::new(2, 64, 2);
        assert!(world.set_block(source_pos.east(), blue_ice, UpdateFlags::UPDATE_ALL));
        assert!(world.set_block(source_pos, source, UpdateFlags::UPDATE_ALL));
        assert_eq!(world.get_block_state(source_pos), brittle_ice);

        let flowing_pos = BlockPos::new(5, 64, 5);
        assert!(world.set_block(flowing_pos, flowing, UpdateFlags::UPDATE_ALL));
        assert!(world.set_block(flowing_pos.west(), blue_ice, UpdateFlags::UPDATE_ALL));
        assert_eq!(world.get_block_state(flowing_pos), brittle_ice);

        let vertical_pos = BlockPos::new(8, 64, 8);
        assert!(world.set_block(vertical_pos.below(), blue_ice, UpdateFlags::UPDATE_ALL));
        assert!(world.set_block(vertical_pos.above(), blue_ice, UpdateFlags::UPDATE_ALL));
        assert!(world.set_block(vertical_pos, source, UpdateFlags::UPDATE_ALL));
        assert_eq!(world.get_block_state(vertical_pos), source);
    }

    #[test]
    fn update_shape_schedules_actual_flowing_fluid_variant() {
        init_vanilla_registry();
        init_behaviors();

        let block = LiquidBlock::new(&vanilla_blocks::WATER, &vanilla_fluids::WATER);
        let state = vanilla_blocks::WATER.default_state().set_value(LEVEL, 1);
        let neighbor_state = vanilla_blocks::WATER.default_state();
        let level = TestLevel::default();

        let updated = block.update_shape(
            state,
            &level,
            BlockPos::ZERO,
            Direction::North,
            Direction::North.relative(BlockPos::ZERO),
            neighbor_state,
        );

        assert_eq!(updated, state);
        assert_eq!(
            level
                .scheduled_fluid_ticks
                .borrow()
                .iter()
                .map(|tick| (tick.fluid, tick.delay))
                .collect::<Vec<_>>(),
            vec![(&vanilla_fluids::WATER, 5)]
        );
    }

    #[test]
    fn source_water_above_soul_sand_schedules_bubble_column_tick() {
        init_vanilla_registry();
        init_behaviors();

        let block = LiquidBlock::new(&vanilla_blocks::WATER, &vanilla_fluids::WATER);
        let state = vanilla_blocks::WATER.default_state();
        let level = TestLevel::default();

        let updated = block.update_shape(
            state,
            &level,
            BlockPos::ZERO,
            Direction::Down,
            BlockPos::ZERO.below(),
            vanilla_blocks::SOUL_SAND.default_state(),
        );

        assert_eq!(updated, state);
        assert!(
            level
                .scheduled_block_ticks
                .borrow()
                .iter()
                .any(|tick| tick.block == &vanilla_blocks::WATER && tick.delay == 20)
        );
    }

    #[test]
    fn flowing_water_does_not_schedule_bubble_column_tick() {
        init_vanilla_registry();
        init_behaviors();

        let block = LiquidBlock::new(&vanilla_blocks::WATER, &vanilla_fluids::WATER);
        let state = vanilla_blocks::WATER.default_state().set_value(LEVEL, 1);
        let level = TestLevel::default();

        let updated = block.update_shape(
            state,
            &level,
            BlockPos::ZERO,
            Direction::Down,
            BlockPos::ZERO.below(),
            vanilla_blocks::SOUL_SAND.default_state(),
        );

        assert_eq!(updated, state);
        assert!(level.scheduled_block_ticks.borrow().is_empty());
    }

    #[test]
    fn liquid_block_behavior_and_ext_identify_liquid_blocks() {
        use crate::behavior::BlockStateBehaviorExt as _;

        init_vanilla_registry();
        init_behaviors();

        let liquid = LiquidBlock::new(&vanilla_blocks::WATER, &vanilla_fluids::WATER);
        assert!(liquid.is_liquid_block());

        assert!(vanilla_blocks::WATER.default_state().is_liquid_block());
        assert!(vanilla_blocks::LAVA.default_state().is_liquid_block());
        assert!(!vanilla_blocks::STONE.default_state().is_liquid_block());
        assert!(!vanilla_blocks::AIR.default_state().is_liquid_block());
    }

    #[test]
    fn pickup_returns_the_fluid_bucket_and_sound_from_sources_only() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_loaded_test_world("liquid_pickup");
        let world = &fixture.world;
        let pos = BlockPos::new(1, 64, 1);
        let cases = [
            (
                &vanilla_blocks::WATER,
                &vanilla_fluids::WATER,
                &*vanilla_items::WATER_BUCKET,
                &sound_events::ITEM_BUCKET_FILL,
            ),
            (
                &vanilla_blocks::LAVA,
                &vanilla_fluids::LAVA,
                &*vanilla_items::LAVA_BUCKET,
                &sound_events::ITEM_BUCKET_FILL_LAVA,
            ),
        ];
        for (block, fluid, bucket, sound) in cases {
            let liquid = LiquidBlock::new(block, fluid);
            let flowing = block.default_state().set_value(LEVEL, 3_u8);
            world.set_block(pos, flowing, UpdateFlags::UPDATE_CLIENTS);
            assert!(liquid.pickup_block(world, pos, flowing, None).is_none());

            let source = block.default_state();
            world.set_block(pos, source, UpdateFlags::UPDATE_CLIENTS);
            let Some(picked) = liquid.pickup_block(world, pos, source, None) else {
                panic!("{} source should be picked up", fluid.key);
            };
            assert_eq!(picked.filled_bucket.item().key, bucket.key);
            assert_eq!(picked.sound.map(|event| &event.key), Some(&sound.key));
            assert!(world.get_block_state(pos).is_air());
        }
    }
}
