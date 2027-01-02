//! Normal chest behavior.

use steel_macros::block_behavior;
use steel_registry::{
    blocks::{BlockRef, block_state_ext::BlockStateExt as _, properties::ChestType},
    sound_event::SoundEventRef,
};
use steel_utils::{BlockPos, BlockStateId, Direction};

use super::chest_like::{ChestLikeBlock, FACING, TYPE, chest_behavior_methods};
use crate::{
    behavior::{BlockBehavior, BlockPlaceContext},
    world::ScheduledTickAccess,
};

/// Normal single/double chest behavior.
#[block_behavior]
pub struct ChestBlock {
    block: BlockRef,
    #[json_arg(sound_events)]
    pub(crate) open_sound: SoundEventRef,
    #[json_arg(sound_events)]
    pub(crate) close_sound: SoundEventRef,
}

impl ChestBlock {
    /// Creates behavior using extracted chest sounds.
    #[must_use]
    pub const fn new(
        block: BlockRef,
        open_sound: SoundEventRef,
        close_sound: SoundEventRef,
    ) -> Self {
        Self {
            block,
            open_sound,
            close_sound,
        }
    }

    /// Direction from a half of any chest-like block to its partner.
    #[must_use]
    pub fn connected_direction(state: BlockStateId) -> Direction {
        let facing = state.get_value(FACING);
        if state.get_value(TYPE) == ChestType::Left {
            facing.rotate_y_clockwise()
        } else {
            facing.rotate_y_counter_clockwise()
        }
    }
}

impl ChestLikeBlock for ChestBlock {
    fn block(&self) -> BlockRef {
        self.block
    }

    fn sounds(&self) -> (SoundEventRef, SoundEventRef) {
        (self.open_sound, self.close_sound)
    }
}

impl BlockBehavior for ChestBlock {
    chest_behavior_methods!();

    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor: BlockStateId,
    ) -> BlockStateId {
        self.default_update_shape(state, world, pos, direction, neighbor)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.default_state_for_placement(context))
    }
}
