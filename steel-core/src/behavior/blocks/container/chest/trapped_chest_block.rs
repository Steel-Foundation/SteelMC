//! Trapped chest behavior.

use steel_macros::block_behavior;
use steel_registry::{
    block_entity_type::BlockEntityTypeRef, blocks::BlockRef, sound_event::SoundEventRef,
    stat::custom::CustomStatRef, vanilla_block_entity_types, vanilla_custom_stats,
};
use steel_utils::{BlockPos, BlockStateId, Direction, Downcast as _};

use super::chest_like::{ChestLikeBlock, chest_behavior_methods};
use crate::{
    behavior::{
        BlockBehavior, BlockPlaceContext,
        blocks::{MAX_REDSTONE_SIGNAL, MIN_REDSTONE_SIGNAL},
    },
    block_entity::entities::ChestBlockEntity,
    world::{LevelReader, ScheduledTickAccess, SignalQueryContext},
};

/// Chest that emits a redstone signal equal to the number of players viewing it.
#[block_behavior]
pub struct TrappedChestBlock {
    block: BlockRef,
    #[json_arg(sound_events)]
    pub(crate) open_sound: SoundEventRef,
    #[json_arg(sound_events)]
    pub(crate) close_sound: SoundEventRef,
}

impl TrappedChestBlock {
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
}

impl ChestLikeBlock for TrappedChestBlock {
    fn block(&self) -> BlockRef {
        self.block
    }

    fn sounds(&self) -> (SoundEventRef, SoundEventRef) {
        (self.open_sound, self.close_sound)
    }

    fn block_entity_type(&self) -> BlockEntityTypeRef {
        &vanilla_block_entity_types::TRAPPED_CHEST
    }

    fn open_stat(&self) -> CustomStatRef {
        &vanilla_custom_stats::TRIGGER_TRAPPED_CHEST
    }
}

impl BlockBehavior for TrappedChestBlock {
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

    fn is_signal_source(&self, _state: BlockStateId, _context: SignalQueryContext) -> bool {
        true
    }

    fn get_own_signal(
        &self,
        _state: BlockStateId,
        world: &dyn LevelReader,
        pos: BlockPos,
        _context: SignalQueryContext,
    ) -> i32 {
        world
            .get_block_entity(pos)
            .and_then(|entity| {
                entity
                    .downcast_ref::<ChestBlockEntity>()
                    .map(ChestBlockEntity::open_count)
            })
            .map_or(MIN_REDSTONE_SIGNAL, |count| {
                count.clamp(MIN_REDSTONE_SIGNAL, MAX_REDSTONE_SIGNAL)
            })
    }

    fn get_direct_signal(
        &self,
        state: BlockStateId,
        world: &dyn LevelReader,
        pos: BlockPos,
        direction: Direction,
        context: SignalQueryContext,
    ) -> i32 {
        if direction == Direction::Up {
            self.get_own_signal(state, world, pos, context)
        } else {
            MIN_REDSTONE_SIGNAL
        }
    }
}
