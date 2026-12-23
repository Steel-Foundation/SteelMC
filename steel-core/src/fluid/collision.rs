//! Fluid collision and passability logic.
//!
//! Equivalent to various collision checks in FlowingFluid.java.

use std::sync::Arc;

use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::Direction;
use steel_registry::fluid::FluidState;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::vanilla_blocks;
use steel_utils::{BlockPos, BlockStateId};

use crate::behavior::BLOCK_BEHAVIORS;
use crate::behavior::BlockStateBehaviorExt;
use crate::fluid::FluidBehavior;
use crate::physics::shapes::merged_offset_face_occludes;
use crate::world::World;

// TODO: Add occlusion cache for performance (vanilla uses 200-entry ThreadLocal LRU)

/// Checks if fluid can pass through a wall between two positions.
#[must_use]
pub fn can_pass_through_wall(
    world: &Arc<World>,
    from: BlockPos,
    from_state: BlockStateId,
    to: BlockPos,
    to_state: BlockStateId,
    direction: Direction,
) -> bool {
    if !world.is_in_valid_bounds(to) {
        return false;
    }

    let from_shape = from_state.get_collision_shape_at(from);
    let to_shape = to_state.get_collision_shape_at(to);

    !merged_offset_face_occludes(from_shape, to_shape, direction)
}

/// Checks if a block state can hold any fluid, without world access.
///
/// Vanilla equivalent: `FlowingFluid.canHoldAnyFluid(BlockState)`.
/// Uses `blocksMotion()` check instead of `has_collision` — vanilla's
/// `blocksMotion()` = `block != Cobweb && block != BambooSapling && isSolid()`.
#[must_use]
pub fn can_hold_any_fluid_state(state: BlockStateId) -> bool {
    let block = state.get_block();

    // Vanilla: block instanceof LiquidBlockContainer → true
    if state.is_liquid_container() {
        return true;
    }

    // Vanilla: state.blocksMotion() ? false : !(exclusion list)
    if state.blocks_motion() {
        return false;
    }

    // Non-solid blocks that still reject fluid.
    !is_fluid_excluded_block(block)
}

/// Returns true if a block is in the vanilla fluid exclusion list.
fn is_fluid_excluded_block(block: BlockRef) -> bool {
    block == &vanilla_blocks::LADDER
        || block == &vanilla_blocks::SUGAR_CANE
        || block == &vanilla_blocks::BUBBLE_COLUMN
        || block == &vanilla_blocks::NETHER_PORTAL
        || block == &vanilla_blocks::END_PORTAL
        || block == &vanilla_blocks::END_GATEWAY
        || block == &vanilla_blocks::STRUCTURE_VOID
        || block.has_tag(BlockTag::SIGNS)
        || block.has_tag(BlockTag::DOORS)
}

/// Vanilla equivalent: `FlowingFluid.canHoldSpecificFluid(BlockGetter, BlockPos, BlockState, FluidState)`.
///
/// For `LiquidBlockContainer` blocks, delegates to `canPlaceLiquid(null, ...)`.
/// For other blocks, always returns true.
#[must_use]
pub fn can_hold_specific_fluid(state: BlockStateId, fluid_state: FluidState) -> bool {
    if state.is_liquid_container() {
        let behavior = BLOCK_BEHAVIORS.get_behavior(state.get_block());
        behavior.can_place_liquid(state, fluid_state)
    } else {
        true
    }
}

/// Vanilla equivalent: `FlowingFluid.canHoldFluid(BlockGetter, BlockPos, BlockState, FluidState)`.
///
/// Combined check: `canHoldAnyFluid(state) && canHoldSpecificFluid(state, fluidState)`.
#[must_use]
pub fn can_hold_fluid(state: BlockStateId, fluid_state: FluidState) -> bool {
    can_hold_any_fluid_state(state) && can_hold_specific_fluid(state, fluid_state)
}

/// Core passability logic for horizontal fluid spread.
///
/// Vanilla equivalent: `!isSourceBlockOfThisType(testFluidState) && canHoldAnyFluid(testState)`.
#[must_use]
pub(super) fn can_pass_horizontally_internal(
    state: BlockStateId,
    fluid_state: FluidState,
    behavior: &dyn FluidBehavior,
) -> bool {
    if fluid_state.is_source() && behavior.is_same(fluid_state.fluid_id) {
        return false;
    }

    // Vanilla: canHoldAnyFluid
    can_hold_any_fluid_state(state)
}

#[cfg(test)]
mod tests {
    use steel_registry::blocks::properties::{BlockStateProperties, SlabType};
    use steel_registry::{init_vanilla_registry, vanilla_blocks, vanilla_fluids};

    use super::*;
    use crate::behavior::{FLUID_BEHAVIORS, init_behaviors};

    #[test]
    fn waterlogged_source_blocks_block_same_fluid_spread() {
        init_vanilla_registry();
        init_behaviors();

        let waterlogged = vanilla_blocks::OAK_LEAVES
            .default_state()
            .set_value(&BlockStateProperties::WATERLOGGED, true);

        assert!(!can_pass_horizontally_internal(
            waterlogged,
            waterlogged.get_fluid_state(),
            FLUID_BEHAVIORS.get_behavior(&vanilla_fluids::WATER),
        ));
    }

    #[test]
    fn dry_waterloggable_blocks_reject_flowing_water() {
        init_vanilla_registry();
        init_behaviors();

        let dry = vanilla_blocks::OAK_SLAB
            .default_state()
            .set_value(&BlockStateProperties::SLAB_TYPE, SlabType::Bottom)
            .set_value(&BlockStateProperties::WATERLOGGED, false);

        assert!(can_hold_specific_fluid(
            dry,
            FluidState::source(&vanilla_fluids::WATER)
        ));
        assert!(!can_hold_specific_fluid(
            dry,
            FluidState::flowing(&vanilla_fluids::WATER, FluidState::AMOUNT_FULL)
        ));
    }

    #[test]
    fn kelp_is_liquid_container_without_waterlogged_property() {
        init_vanilla_registry();
        init_behaviors();

        let kelp = vanilla_blocks::KELP.default_state();

        assert!(
            kelp.try_get_value(&BlockStateProperties::WATERLOGGED)
                .is_none()
        );
        assert!(kelp.is_liquid_container());
        assert!(can_hold_any_fluid_state(kelp));
        assert!(!can_hold_specific_fluid(
            kelp,
            FluidState::source(&vanilla_fluids::WATER)
        ));
        assert!(!can_hold_specific_fluid(
            kelp,
            FluidState::source(&vanilla_fluids::LAVA)
        ));
    }
}
