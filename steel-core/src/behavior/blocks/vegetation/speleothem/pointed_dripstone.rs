use std::sync::Arc;

use steel_macros::block_behavior;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{BlockStateProperties, IntProperty};
use steel_registry::blocks::shapes::{BooleanOp, VoxelShape, join_is_not_empty};
use steel_registry::fluid::{FluidRef, FluidState};
use steel_registry::{level_events, vanilla_blocks, vanilla_fluids, vanilla_game_events};
use steel_utils::{BlockLocalAabb, BlockPos, BlockStateId, Direction, types::UpdateFlags};

use super::{BlockRef, SpeleothemBlockBehavior, SpeleothemKind, VERTICAL_DIRECTION};
use crate::behavior::BLOCK_BEHAVIORS;
use crate::behavior::block::{
    BlockBehavior, BlockCollisionContext, EntityFallDamage, EntityFallOnContext, Fallable,
    push_entities_up,
};
use crate::behavior::context::BlockPlaceContext;
use crate::entity::ai::path::PathComputationType;
use crate::entity::projectile::Projectile;
use crate::world::game_event::GameEventContext;
use crate::world::{ClipHitResult, LevelReader, ScheduledTickAccess, World};

const LEVEL_CAULDRON: &IntProperty = &BlockStateProperties::LEVEL_CAULDRON;
pub(super) const WATER_TRANSFER_PROBABILITY_PER_RANDOM_TICK: f32 = 45.0 / 256.0;
pub(super) const LAVA_TRANSFER_PROBABILITY_PER_RANDOM_TICK: f32 = 15.0 / 256.0;
const MAX_SEARCH_LENGTH_WHEN_CHECKING_DRIP_TYPE: i32 = 11;
const MAX_SEARCH_LENGTH_BETWEEN_STALACTITE_TIP_AND_CAULDRON: i32 = 11;
const DRIP_THROUGH_COLUMN_BOXES: &[BlockLocalAabb] =
    &[BlockLocalAabb::new(0.375, 0.0, 0.375, 0.625, 1.0, 0.625)];
const REQUIRED_SPACE_TO_DRIP_THROUGH_NON_SOLID_BLOCK: VoxelShape =
    VoxelShape::from_boxes(DRIP_THROUGH_COLUMN_BOXES);

struct FluidInfo {
    pos: BlockPos,
    fluid_state: FluidState,
    source_state: BlockStateId,
}

/// mc `PointedDripstoneBlock` survival and thickness updates
#[block_behavior]
pub struct PointedDripstoneBlock {
    speleothem: SpeleothemBlockBehavior,
}

impl PointedDripstoneBlock {
    /// creates a new pointed dripstone block behavior
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self {
            speleothem: SpeleothemBlockBehavior {
                block,
                kind: SpeleothemKind::PointedDripstone,
            },
        }
    }
}

impl BlockBehavior for PointedDripstoneBlock {
    fn can_survive(&self, state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        self.speleothem.can_survive(state, world, pos)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        self.speleothem.state_for_placement(context)
    }

    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        _neighbor_state: BlockStateId,
    ) -> BlockStateId {
        self.speleothem.update_shape(state, world, pos, direction)
    }

    fn tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        self.speleothem.tick(state, world, pos);
    }

    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        self.speleothem.random_tick(state, world, pos);
    }

    fn fall_on(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        context: EntityFallOnContext<'_>,
    ) -> Option<EntityFallDamage> {
        SpeleothemBlockBehavior::fall_on_damage(state, context.fall_distance)
            .or_else(|| self.default_fall_on(state, world, pos, context))
    }

    fn on_projectile_hit(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        hit: &ClipHitResult,
        projectile: &Projectile<'_>,
    ) {
        SpeleothemBlockBehavior::on_projectile_hit(world, hit.block_pos, projectile);
    }

    fn is_pathfindable(&self, _state: BlockStateId, _type: PathComputationType) -> bool {
        false
    }

    fn is_speleothem(&self) -> bool {
        true
    }

    fn as_fallable(&self) -> Option<&dyn Fallable> {
        Some(&self.speleothem)
    }
}

impl SpeleothemBlockBehavior {
    pub(super) fn can_drip_through(
        world: &dyn LevelReader,
        pos: BlockPos,
        state: BlockStateId,
    ) -> bool {
        if state.is_air() {
            return true;
        }

        if state.is_solid_render() || state.has_fluid() {
            return false;
        }

        let collision_shape = BLOCK_BEHAVIORS
            .get_behavior(state.get_block())
            .get_collision_shape(state, world, pos, BlockCollisionContext::empty());

        !join_is_not_empty(
            REQUIRED_SPACE_TO_DRIP_THROUGH_NON_SOLID_BLOCK,
            collision_shape,
            BooleanOp::And,
        )
    }

    pub(super) fn maybe_transfer_fluid(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        random_value: f32,
    ) {
        let Some(fluid_info) = Self::get_fluid_above_stalactite(world, pos, state)
            .filter(|fluid_info| fluid_info.fluid_state.is_source())
        else {
            return;
        };

        let is_water = fluid_info.fluid_state.fluid_id == &vanilla_fluids::WATER;
        let is_lava = fluid_info.fluid_state.fluid_id == &vanilla_fluids::LAVA;

        let transfer_probability = if is_water {
            WATER_TRANSFER_PROBABILITY_PER_RANDOM_TICK
        } else if is_lava {
            LAVA_TRANSFER_PROBABILITY_PER_RANDOM_TICK
        } else {
            return;
        };

        if random_value >= transfer_probability {
            return;
        }

        let Some(tip_pos) = self.find_tip(
            state,
            world.as_ref(),
            pos,
            MAX_SEARCH_LENGTH_WHEN_CHECKING_DRIP_TYPE,
            false,
        ) else {
            return;
        };

        if fluid_info.source_state.get_block() == &vanilla_blocks::MUD && is_water {
            if !world.dimension_type.water_evaporates {
                let clay_state = vanilla_blocks::CLAY.default_state();
                let _ =
                    push_entities_up(fluid_info.source_state, clay_state, world, fluid_info.pos);

                world.set_block(fluid_info.pos, clay_state, UpdateFlags::UPDATE_ALL);
                world.game_event(
                    &vanilla_game_events::BLOCK_CHANGE,
                    fluid_info.pos,
                    &GameEventContext::new(None, Some(clay_state)),
                );

                world.level_event(level_events::DRIPSTONE_DRIP, tip_pos, 0, None);
            }

            return;
        }

        let Some(cauldron_pos) = Self::find_fillable_cauldron_below_stalactite_tip(
            world,
            tip_pos,
            fluid_info.fluid_state.fluid_id,
        ) else {
            return;
        };

        world.level_event(level_events::DRIPSTONE_DRIP, tip_pos, 0, None);

        let fall_distance = tip_pos.y() - cauldron_pos.y();
        let delay = 50 + fall_distance;
        let cauldron_state = world.get_block_state(cauldron_pos);

        let _ = world.schedule_block_tick_default(cauldron_pos, cauldron_state.get_block(), delay);
    }

    fn get_fluid_above_stalactite(
        world: &Arc<World>,
        stalactite_pos: BlockPos,
        stalactite_state: BlockStateId,
    ) -> Option<FluidInfo> {
        if !Self::is_stalactite(stalactite_state) {
            return None;
        }

        let root_pos = Self::find_root_block(
            world,
            stalactite_pos,
            stalactite_state,
            MAX_SEARCH_LENGTH_WHEN_CHECKING_DRIP_TYPE,
        )?;

        let above_pos = root_pos.above();
        let above_state = world.get_block_state(above_pos);

        let fluid_state = if above_state.get_block() == &vanilla_blocks::MUD
            && !world.dimension_type.water_evaporates
        {
            FluidState::source(&vanilla_fluids::WATER)
        } else {
            above_state.get_fluid_state()
        };

        Some(FluidInfo {
            pos: above_pos,
            fluid_state,
            source_state: above_state,
        })
    }

    fn find_root_block(
        world: &Arc<World>,
        pos: BlockPos,
        dripstone_state: BlockStateId,
        max_search_length: i32,
    ) -> Option<BlockPos> {
        let block = dripstone_state.get_block();
        let tip_direction = dripstone_state.get_value(VERTICAL_DIRECTION);
        let search_direction = tip_direction.opposite();

        let mut current_pos = pos;
        for _ in 1..max_search_length {
            current_pos = current_pos.relative(search_direction);
            let state = world.get_block_state(current_pos);

            if state.get_block() != block {
                return Some(current_pos);
            }

            if state.get_value(VERTICAL_DIRECTION) != tip_direction {
                return None;
            }

            if world.is_outside_build_height(current_pos.y()) {
                return None;
            }
        }

        None
    }

    fn find_fillable_cauldron_below_stalactite_tip(
        world: &Arc<World>,
        tip_pos: BlockPos,
        fluid: FluidRef,
    ) -> Option<BlockPos> {
        let mut current_pos = tip_pos;
        for _ in 1..MAX_SEARCH_LENGTH_BETWEEN_STALACTITE_TIP_AND_CAULDRON {
            current_pos = current_pos.below();
            let state = world.get_block_state(current_pos);

            if Self::is_fillable_cauldron(state, fluid) {
                return Some(current_pos);
            }

            if !Self::can_drip_through(world.as_ref(), current_pos, state) {
                return None;
            }

            if world.is_outside_build_height(current_pos.y()) {
                return None;
            }
        }

        None
    }

    fn is_fillable_cauldron(state: BlockStateId, fluid: FluidRef) -> bool {
        let block = state.get_block();
        if fluid == &vanilla_fluids::WATER {
            block == &vanilla_blocks::CAULDRON
                || (block == &vanilla_blocks::WATER_CAULDRON
                    && state.get_value(LEVEL_CAULDRON) < LEVEL_CAULDRON.max)
        } else {
            fluid == &vanilla_fluids::LAVA && block == &vanilla_blocks::CAULDRON
        }
    }
}

/// Searches upward from cauldron position to find an overhanging stalactite tip.
#[must_use]
pub fn find_stalactite_tip_above_cauldron(
    world: &dyn LevelReader,
    cauldron_pos: BlockPos,
) -> Option<BlockPos> {
    let mut current_pos = cauldron_pos;
    for _ in 1..MAX_SEARCH_LENGTH_BETWEEN_STALACTITE_TIP_AND_CAULDRON {
        current_pos = current_pos.above();
        let state = world.get_block_state(current_pos);

        if SpeleothemBlockBehavior::is_free_hanging_stalactite(state) {
            return Some(current_pos);
        }

        if !SpeleothemBlockBehavior::can_drip_through(world, current_pos, state) {
            return None;
        }

        if world.is_outside_build_height(current_pos.y()) {
            return None;
        }
    }

    None
}

/// Determines which fluid (water or lava) a stalactite would fill a cauldron with.
#[must_use]
pub fn get_cauldron_fill_fluid_type(
    world: &Arc<World>,
    stalactite_pos: BlockPos,
) -> Option<FluidRef> {
    let state = world.get_block_state(stalactite_pos);
    let fluid = SpeleothemBlockBehavior::get_fluid_above_stalactite(world, stalactite_pos, state)
        .filter(|fluid_info| fluid_info.fluid_state.is_source())?
        .fluid_state
        .fluid_id;

    if fluid == &vanilla_fluids::WATER || fluid == &vanilla_fluids::LAVA {
        Some(fluid)
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
