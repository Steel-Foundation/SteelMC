//! Slab block behavior implementation.
//!
//! Slabs choose top/bottom/double shape during placement and only single slabs
//! implement vanilla waterlogging.

use std::sync::Arc;

use steel_macros::block_behavior;
use steel_registry::{
    REGISTRY,
    blocks::{
        BlockRef,
        block_state_ext::BlockStateExt as _,
        properties::{BlockStateProperties, BoolProperty, Direction, EnumProperty, SlabType},
    },
    fluid::FluidState,
    vanilla_fluids,
};
use steel_utils::{BlockPos, BlockStateId};

use super::weathering_block::{WeatherState, WeatheringCopper};
use crate::{
    behavior::{
        BlockBehavior, BlockPlaceContext,
        block::{place_simple_waterlogged_liquid, schedule_water_tick_if_waterlogged},
    },
    world::{LevelAccessor, ScheduledTickAccess, World},
};

/// Behavior for slab blocks.
#[block_behavior]
pub struct SlabBlock {
    block: BlockRef,
}

const SLAB_TYPE: &EnumProperty<SlabType> = &BlockStateProperties::SLAB_TYPE;
const WATERLOGGED: &BoolProperty = &BlockStateProperties::WATERLOGGED;

impl SlabBlock {
    /// Creates a new slab block behavior for the given block.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }

    fn single_slab_type_for_placement(context: &BlockPlaceContext<'_>) -> SlabType {
        if context.clicked_face() != Direction::Down
            && (context.clicked_face() == Direction::Up
                || context.click_location().y - f64::from(context.place_pos().y()) <= 0.5)
        {
            SlabType::Bottom
        } else {
            SlabType::Top
        }
    }
}

impl BlockBehavior for SlabBlock {
    fn can_be_replaced(&self, state: BlockStateId, context: &BlockPlaceContext<'_>) -> bool {
        let slab_type = state.get_value(SLAB_TYPE);
        if slab_type == SlabType::Double
            || !context.with_item(|item| item.item() == REGISTRY.items.by_block(self.block))
        {
            return false;
        }
        if !context.replaces_clicked_block() {
            return true;
        }

        let face = context.clicked_face();
        let above_half = context.click_location().y - f64::from(context.place_pos().y()) > 0.5;
        if slab_type == SlabType::Top {
            face == Direction::Down || (!above_half && face.is_horizontal())
        } else {
            face == Direction::Up || (above_half && face.is_horizontal())
        }
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let existing_state = context.world.get_block_state(context.place_pos());
        if existing_state.get_block() == self.block {
            return Some(
                existing_state
                    .set_value(SLAB_TYPE, SlabType::Double)
                    .set_value(WATERLOGGED, false),
            );
        }

        Some(
            self.block
                .default_state()
                .set_value(SLAB_TYPE, Self::single_slab_type_for_placement(context))
                .set_value(WATERLOGGED, context.is_water_source()),
        )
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
        schedule_water_tick_if_waterlogged(state, world, pos);

        state
    }

    fn can_place_liquid(&self, state: BlockStateId, fluid_state: FluidState) -> bool {
        state.try_get_value(SLAB_TYPE) != Some(SlabType::Double)
            && fluid_state.is_source_of_type(&vanilla_fluids::WATER)
    }

    fn place_liquid(
        &self,
        level: &dyn LevelAccessor,
        pos: BlockPos,
        state: BlockStateId,
        fluid_state: FluidState,
    ) -> bool {
        state.try_get_value(SLAB_TYPE) != Some(SlabType::Double)
            && place_simple_waterlogged_liquid(level, pos, state, fluid_state)
    }
}

/// Weathering copper slabs share slab shape/fluid behavior and add copper aging.
#[block_behavior]
pub struct WeatheringCopperSlabBlock {
    slab: SlabBlock,
    #[json_arg(r#enum = "WeatherState", json = "weather_state")]
    weathering: WeatheringCopper,
}

impl WeatheringCopperSlabBlock {
    /// Creates a new weathering copper slab behavior.
    #[must_use]
    pub const fn new(block: BlockRef, weather_state: WeatherState) -> Self {
        Self {
            slab: SlabBlock::new(block),
            weathering: WeatheringCopper::new(weather_state),
        }
    }
}

impl BlockBehavior for WeatheringCopperSlabBlock {
    fn can_be_replaced(&self, state: BlockStateId, context: &BlockPlaceContext<'_>) -> bool {
        self.slab.can_be_replaced(state, context)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        self.slab.get_state_for_placement(context)
    }

    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        neighbor_pos: BlockPos,
        neighbor_state: BlockStateId,
    ) -> BlockStateId {
        self.slab
            .update_shape(state, world, pos, direction, neighbor_pos, neighbor_state)
    }

    fn can_place_liquid(&self, state: BlockStateId, fluid_state: FluidState) -> bool {
        self.slab.can_place_liquid(state, fluid_state)
    }

    fn place_liquid(
        &self,
        level: &dyn LevelAccessor,
        pos: BlockPos,
        state: BlockStateId,
        fluid_state: FluidState,
    ) -> bool {
        self.slab.place_liquid(level, pos, state, fluid_state)
    }

    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        self.weathering.change_over_time(state, world, pos);
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{init_vanilla_registry, vanilla_blocks};

    use super::*;

    #[test]
    fn double_slabs_cannot_be_waterlogged() {
        init_vanilla_registry();
        let behavior = SlabBlock::new(&vanilla_blocks::SMOOTH_STONE_SLAB);
        let double_slab = vanilla_blocks::SMOOTH_STONE_SLAB
            .default_state()
            .set_value(SLAB_TYPE, SlabType::Double)
            .set_value(WATERLOGGED, false);

        assert!(
            !behavior.can_place_liquid(double_slab, FluidState::source(&vanilla_fluids::WATER))
        );
    }

    #[test]
    fn single_slabs_accept_source_water_for_container_admission() {
        init_vanilla_registry();
        let behavior = SlabBlock::new(&vanilla_blocks::SMOOTH_STONE_SLAB);
        let bottom_slab = vanilla_blocks::SMOOTH_STONE_SLAB
            .default_state()
            .set_value(SLAB_TYPE, SlabType::Bottom)
            .set_value(WATERLOGGED, false);

        assert!(behavior.can_place_liquid(bottom_slab, FluidState::source(&vanilla_fluids::WATER)));
    }

    #[test]
    fn single_slabs_reject_flowing_water_for_container_admission() {
        init_vanilla_registry();
        let behavior = SlabBlock::new(&vanilla_blocks::SMOOTH_STONE_SLAB);
        let bottom_slab = vanilla_blocks::SMOOTH_STONE_SLAB
            .default_state()
            .set_value(SLAB_TYPE, SlabType::Bottom)
            .set_value(WATERLOGGED, false);

        assert!(!behavior.can_place_liquid(
            bottom_slab,
            FluidState::flowing(&vanilla_fluids::WATER, FluidState::AMOUNT_FULL)
        ));
    }
}
