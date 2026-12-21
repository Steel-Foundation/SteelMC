use std::sync::Arc;

use rand::{Rng, RngExt};

use steel_macros::block_behavior;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{BlockStateProperties, IntProperty};
use steel_registry::vanilla_block_tags::BlockTag;
use steel_utils::{BlockPos, BlockStateId, types::UpdateFlags};

use super::{BlockRef, TreeGrower, default_surviving_state, survives_on_tag};
use crate::behavior::block::BlockBehavior;
use crate::behavior::blocks::bonemealable::{BonemealAction, Bonemealable};
use crate::behavior::context::BlockPlaceContext;
use crate::world::{LevelReader, World};

const BONEMEAL_SUCCESS_CHANCE: f64 = 0.45;
const MIN_GROWTH_LIGHT_LEVEL: u8 = 9;
const GROWTH_CHANCE_DENOMINATOR: u8 = 7;
const STAGE: &IntProperty = &BlockStateProperties::STAGE;

/// Vanilla `SaplingBlock` survival, random ticking, bonemeal growth, and tree grower behavior.
#[block_behavior]
pub struct SaplingBlock {
    block: BlockRef,
    #[json_arg(r#enum = "TreeGrower", json = "tree_grower_name")]
    tree_grower: TreeGrower,
}

impl SaplingBlock {
    /// Creates a new sapling block behavior.
    #[must_use]
    pub const fn new(block: BlockRef, tree_grower: TreeGrower) -> Self {
        Self { block, tree_grower }
    }

    fn advance_tree(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        rng: &mut dyn Rng,
    ) {
        if state.get_value(STAGE) == 0 {
            world.set_block(pos, state.set_value(STAGE, 1), UpdateFlags::UPDATE_NONE);
        } else {
            self.tree_grower.grow_tree(world, pos, state, rng);
        }
    }

    fn random_tick_with_rng(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        rng: &mut dyn Rng,
    ) {
        if world.max_local_raw_brightness(pos.above(), world.sky_darkening())
            >= MIN_GROWTH_LIGHT_LEVEL
            && rng.random_range(0..GROWTH_CHANCE_DENOMINATOR) == 0
        {
            self.advance_tree(world, pos, state, rng);
        }
    }
}

impl BlockBehavior for SaplingBlock {
    fn can_survive(&self, _state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        survives_on_tag(world, pos, BlockTag::SUPPORTS_VEGETATION)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        default_surviving_state(self.block, self, context)
    }

    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        self.random_tick_with_rng(state, world, pos, &mut rand::rng());
    }

    fn as_bonemealable(&self) -> Option<&dyn Bonemealable> {
        Some(self)
    }
}

impl Bonemealable for SaplingBlock {
    /// Returns whether this block is a valid bonemeal target.
    fn is_valid_bonemeal_target(
        &self,
        state: BlockStateId,
        world: &dyn LevelReader,
        pos: BlockPos,
    ) -> bool {
        if !self.tree_grower.can_grow(world, pos, state) {
            return false;
        }
        let min_height = self.tree_grower.minimum_height().unwrap_or(0);
        !world.is_outside_build_height(pos.y() + min_height)
    }

    /// Returns whether bonemeal succeeds after the target check passes.
    fn is_bonemeal_success(
        &self,
        _state: BlockStateId,
        _world: &Arc<World>,
        rng: &mut dyn Rng,
        _pos: BlockPos,
    ) -> bool {
        f64::from(rng.random::<f32>()) < BONEMEAL_SUCCESS_CHANCE
    }

    /// Applies the bonemeal effect.
    fn perform_bonemeal(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        rng: &mut dyn Rng,
        pos: BlockPos,
    ) {
        self.advance_tree(world, pos, state, rng);
    }

    /// Returns how this block uses bonemeal.
    fn bonemeal_action_type(&self) -> BonemealAction {
        BonemealAction::Grower
    }
}
