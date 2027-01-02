use std::sync::Arc;

use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{BlockStateProperties, IntProperty};
use steel_registry::vanilla_game_events;
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId, Direction};

use crate::world::World;
use crate::world::game_event::GameEventContext;

pub(super) const AGE: &IntProperty = &BlockStateProperties::AGE_3;
pub(super) const MAX_AGE: u8 = 3;

pub(super) trait CrackingIceBlock {
    fn block(&self) -> BlockRef;

    fn tick_delay(&self) -> i32;

    fn melt(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos);

    fn play_cracking_effects(&self, _state: BlockStateId, _world: &World, _pos: BlockPos) {}

    /// Advances a crack. Returns true if the ice broke or melted.
    fn slightly_melt(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) -> bool {
        let age = state.get_value(AGE);
        if age >= MAX_AGE {
            self.melt(state, world, pos);
            return true;
        }

        world.set_block(
            pos,
            state.set_value(AGE, age + 1),
            UpdateFlags::UPDATE_CLIENTS,
        );

        self.play_cracking_effects(state, world, pos);

        world.game_event(
            &vanilla_game_events::BLOCK_CHANGE,
            pos,
            &GameEventContext::new(None, Some(state)),
        );

        false
    }

    fn propagate_melting(&self, world: &Arc<World>, pos: BlockPos) {
        let block = self.block();
        for direction in Direction::ALL {
            let neighbor_pos = pos.relative(direction);
            let neighbor = world.get_block_state(neighbor_pos);

            if neighbor.get_block() == block && !self.slightly_melt(neighbor, world, neighbor_pos) {
                world.schedule_block_tick_default(neighbor_pos, block, self.tick_delay());
            }
        }
    }
}
