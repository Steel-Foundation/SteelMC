use std::sync::Arc;

use rand::{Rng, RngExt, rng};

use steel_registry::{
    blocks::{
        BlockRef,
        block_state_ext::BlockStateExt,
        properties::{BlockStateProperties, IntProperty, Property},
    },
    vanilla_fluids,
};
use steel_utils::{BlockPos, BlockStateId, Direction, types::UpdateFlags};

use crate::behavior::blocks::vegetation::bonemealable::{BonemealAction, Bonemealable};
use crate::behavior::blocks::vegetation::growing_plant_block;
use crate::behavior::{BlockBehavior, BlockPlaceContext};
use crate::world::{LevelAccessor, LevelReader, ScheduledTickAccess, World};

/// Shared behavior for growing plant head blocks.
pub(crate) struct GrowingPlantHeadBlock {
    block: BlockRef,
    growth_direction: Direction,
    schedule_fluid_ticks: bool,
    grow_per_tick_probability: f64,
    body_block: BlockRef,
    update_body_after_converted_from_head: fn(BlockStateId, BlockStateId) -> BlockStateId,
    update_grow_into_state: fn(BlockStateId, &mut dyn Rng) -> BlockStateId,
    get_blocks_to_grow_when_bonemealed: Option<fn(&mut dyn Rng) -> i32>,
    can_grow_into: fn(BlockStateId) -> bool,
}
const AGE: &IntProperty = &BlockStateProperties::AGE_25;
/// Maximum age for vanilla growing plant heads.
pub const MAX_AGE: u8 = 25;

/// Shared behavior exposed by blocks in vanilla's `GrowingPlantHeadBlock` hierarchy.
pub trait GrowingPlantHeadBehavior: Send + Sync {
    /// Returns whether the block is at maximum growth age.
    fn is_max_age(&self, state: BlockStateId) -> bool;

    /// Returns the block state at maximum age.
    fn get_max_age_state(&self, state: BlockStateId) -> BlockStateId;
}

impl GrowingPlantHeadBlock {
    /// Creates a new growing plant head behavior.
    #[must_use]
    pub const fn new(
        block: BlockRef,
        growth_direction: Direction,
        schedule_fluid_ticks: bool,
        grow_per_tick_probability: f64,
        body_block: BlockRef,
        get_blocks_to_grow_when_bonemealed: Option<fn(&mut dyn Rng) -> i32>,
        can_grow_into: fn(BlockStateId) -> bool,
    ) -> Self {
        Self {
            block,
            growth_direction,
            schedule_fluid_ticks,
            grow_per_tick_probability,
            body_block,
            update_body_after_converted_from_head: Self::unchanged_converted_state,
            update_grow_into_state: Self::unchanged_grown_state,
            get_blocks_to_grow_when_bonemealed,
            can_grow_into,
        }
    }

    /// Sets the per-block callback that computes the new body state when the
    /// head converts into a body segment (default: leave it unchanged).
    #[must_use]
    pub const fn with_update_body_after_converted_from_head(
        mut self,
        update: fn(BlockStateId, BlockStateId) -> BlockStateId,
    ) -> Self {
        self.update_body_after_converted_from_head = update;
        self
    }

    /// Configures the block-specific part of vanilla `getGrowIntoState`.
    #[must_use]
    pub const fn with_update_grow_into_state(
        mut self,
        update: fn(BlockStateId, &mut dyn Rng) -> BlockStateId,
    ) -> Self {
        self.update_grow_into_state = update;
        self
    }

    fn cycle_age(grow_from_state: BlockStateId) -> BlockStateId {
        let values = AGE.get_possible_values();
        let current = grow_from_state.get_value(AGE);

        let Some(next_age) = values
            .iter()
            .position(|v| *v == current)
            .map(|i| values[(i + 1) % values.len()])
        else {
            return grow_from_state;
        };
        grow_from_state.set_value(AGE, next_age)
    }
    const fn unchanged_converted_state(
        _head_state: BlockStateId,
        body_state: BlockStateId,
    ) -> BlockStateId {
        body_state
    }

    fn unchanged_grown_state(state: BlockStateId, _rng: &mut dyn Rng) -> BlockStateId {
        state
    }

    pub fn get_head_state(block: BlockRef, rng: &mut dyn Rng) -> BlockStateId {
        block
            .default_state()
            .set_value(AGE, rng.random_range(0..MAX_AGE))
    }

    fn state_for_placement(
        &self,
        world: &dyn LevelReader,
        pos: BlockPos,
        rng: &mut dyn Rng,
    ) -> BlockStateId {
        let growth_direction_state = world.get_block_state(pos.relative(self.growth_direction));
        let growth_direction_block = growth_direction_state.get_block();
        if growth_direction_block == self.block || growth_direction_block == self.body_block {
            return self.body_block.default_state();
        }

        Self::get_head_state(self.block, rng)
    }
}

impl BlockBehavior for GrowingPlantHeadBlock {
    fn can_survive(&self, state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        growing_plant_block::can_survive(
            world,
            pos,
            self.growth_direction,
            state.get_block(),
            self.body_block,
        )
    }
    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        let mut rng = rng();
        if state.get_value(AGE) < MAX_AGE && rng.random::<f64>() < self.grow_per_tick_probability {
            let growth_pos = pos.relative(self.growth_direction);
            if (self.can_grow_into)(world.get_block_state(growth_pos)) {
                let grown_state = (self.update_grow_into_state)(Self::cycle_age(state), &mut rng);
                world.set_block_state(growth_pos, grown_state, UpdateFlags::UPDATE_ALL);
            }
        }
    }
    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor_state: BlockStateId,
    ) -> BlockStateId {
        if direction == self.growth_direction.opposite() {
            if self.can_survive(state, world, pos) {
                let neighbor_in_growth_direction =
                    world.get_block_state(pos.relative(self.growth_direction));
                if neighbor_in_growth_direction.get_block() == self.block
                    || neighbor_in_growth_direction.get_block() == self.body_block
                {
                    return (self.update_body_after_converted_from_head)(
                        state,
                        self.body_block.default_state(),
                    );
                }
            } else {
                world.schedule_block_tick_default(pos, self.block, 1);
            }
        }
        if direction != self.growth_direction
            || neighbor_state.get_block() != self.block
                && neighbor_state.get_block() != self.body_block
        {
            if self.schedule_fluid_ticks {
                world.schedule_fluid_tick_default(
                    pos,
                    &vanilla_fluids::WATER,
                    vanilla_fluids::WATER.tick_delay as i32,
                );
            }
            return state;
        }
        (self.update_body_after_converted_from_head)(state, self.body_block.default_state())
    }
    fn tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        if !self.can_survive(state, world, pos) {
            world.destroy_block(pos, true);
        }
    }
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.state_for_placement(context.world, context.place_pos(), &mut rng()))
    }
    fn as_bonemealable(&self) -> Option<&dyn Bonemealable> {
        Some(self)
    }

    fn as_growing_plant_head(&self) -> Option<&dyn GrowingPlantHeadBehavior> {
        Some(self)
    }
}

impl GrowingPlantHeadBehavior for GrowingPlantHeadBlock {
    fn is_max_age(&self, state: BlockStateId) -> bool {
        state.get_value(AGE) == MAX_AGE
    }

    fn get_max_age_state(&self, state: BlockStateId) -> BlockStateId {
        state.set_value(AGE, MAX_AGE)
    }
}

impl Bonemealable for GrowingPlantHeadBlock {
    fn is_valid_bonemeal_target(
        &self,
        _state: BlockStateId,
        world: &dyn LevelReader,
        pos: BlockPos,
    ) -> bool {
        let growth_pos = pos.relative(self.growth_direction);
        let state = world.get_block_state(growth_pos);
        (self.can_grow_into)(state) && !world.is_outside_build_height(growth_pos.y())
    }

    fn is_bonemeal_success(
        &self,
        _state: BlockStateId,
        _world: &Arc<World>,
        _rng: &mut dyn Rng,
        _pos: BlockPos,
    ) -> bool {
        true
    }

    fn perform_bonemeal(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        rng: &mut dyn Rng,
        pos: BlockPos,
    ) {
        let mut forward_pos = pos.relative(self.growth_direction);
        let mut next_age = (state.get_value(AGE) + 1).min(MAX_AGE);
        let Some(get_blocks_to_grow) = self.get_blocks_to_grow_when_bonemealed else {
            return;
        };
        let blocks_to_grow = get_blocks_to_grow(rng);

        for _ in 0..blocks_to_grow {
            if !(self.can_grow_into)(world.get_block_state(forward_pos))
                || world.is_outside_build_height(forward_pos.y())
            {
                break;
            }

            world.set_block(
                forward_pos,
                state.set_value(AGE, next_age),
                UpdateFlags::UPDATE_ALL,
            );
            forward_pos = forward_pos.relative(self.growth_direction);
            next_age = MAX_AGE.min(next_age + 1);
        }
    }

    fn bonemeal_action_type(&self) -> BonemealAction {
        BonemealAction::Grower
    }
}

#[cfg(test)]
mod tests {
    use rand::{SeedableRng as _, rngs::StdRng};

    use steel_registry::{init_vanilla_registry, vanilla_blocks};

    use super::*;
    use crate::{behavior::blocks::CaveVinesBlock, test_support::TestLevel};

    #[test]
    fn connected_placement_uses_body_state() {
        init_vanilla_registry();

        let behavior = GrowingPlantHeadBlock::new(
            &vanilla_blocks::CAVE_VINES,
            Direction::Down,
            false,
            0.1,
            &vanilla_blocks::CAVE_VINES_PLANT,
            None,
            CaveVinesBlock::can_grow_into,
        );
        let level = TestLevel::default().with_block(
            BlockPos::ZERO.below(),
            vanilla_blocks::CAVE_VINES.default_state(),
        );
        let mut rng = StdRng::seed_from_u64(1);

        let state = behavior.state_for_placement(&level, BlockPos::ZERO, &mut rng);

        assert_eq!(state, vanilla_blocks::CAVE_VINES_PLANT.default_state());
    }
}
