use std::sync::Arc;

use steel_macros::block_behavior;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entity_type_tags::EntityTypeTag;
use steel_registry::vanilla_game_rules::MOB_GRIEFING;
use steel_registry::{REGISTRY, TaggedRegistryExt, level_events, sound_events, vanilla_blocks};
use steel_utils::{BlockPos, BlockStateId};

use super::cracking_ice_block::{AGE, CrackingIceBlock};
use super::ice_block::IceBlock;
use crate::behavior::{BlockBehavior, BlockPlaceContext};
use crate::block_entity::SharedBlockEntity;
use crate::entity::{Entity, EntityCast as _, Living};
use crate::player::Player;
use crate::world::World;

const CRACK_COOLDOWN_TICKS: i32 = 24;

// TODO: Prevent villager-summoned iron golems from spawning on brittle ice once villagers can
// summon them.
/// Ice that cracks when living entities step on it
#[block_behavior]
pub struct BrittleIceBlock {
    block: BlockRef,
}

impl BrittleIceBlock {
    /// creates a brittle ice block behavior
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }

    fn should_entity_increase_cracking(entity: &dyn Entity, world: &World, pos: BlockPos) -> bool {
        if !entity.is_type::<Living<'_>>()
            || REGISTRY.entity_types.is_in_tag(
                entity.entity_type(),
                EntityTypeTag::DOES_NOT_BREAK_BRITTLE_ICE,
            )
        {
            return false;
        }

        match entity.cast::<Player>() {
            Some(player) => !world.is_under_spawn_protection(player, pos),
            None => world.get_game_rule(&MOB_GRIEFING),
        }
    }
}

impl CrackingIceBlock for BrittleIceBlock {
    fn block(&self) -> BlockRef {
        self.block
    }

    fn tick_delay(&self) -> i32 {
        CRACK_COOLDOWN_TICKS
    }

    fn melt(&self, _state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        world.destroy_block(pos, false);
    }

    fn play_cracking_effects(&self, state: BlockStateId, world: &World, pos: BlockPos) {
        world.play_block_sound(&sound_events::BLOCK_BRITTLE_ICE_CRACK, pos, 1.0, 1.0, None);

        if state.get_value(AGE) == 0 {
            world.level_event(
                level_events::PARTICLES_DESTROY_BLOCK,
                pos,
                level_events::encode_block_state_data(u32::from(state.0)),
                None,
            );
        }
    }
}

impl BlockBehavior for BrittleIceBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }

    fn step_on(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos, entity: &dyn Entity) {
        if !Self::should_entity_increase_cracking(entity, world, pos)
            || world.has_scheduled_block_tick(pos, self.block)
        {
            return;
        }

        if self.slightly_melt(state, world, pos) {
            self.propagate_melting(world, pos);
        }

        world.schedule_block_tick_default(pos, self.block, self.tick_delay());
    }

    fn player_destroy(
        &self,
        world: &Arc<World>,
        _player: &Player,
        pos: BlockPos,
        _state: BlockStateId,
        _block_entity: Option<&SharedBlockEntity>,
        tool: &ItemStack,
    ) {
        IceBlock::replace_after_player_destroy(
            world,
            pos,
            tool,
            vanilla_blocks::AIR.default_state(),
        );
    }

    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        if IceBlock::should_melt_from_block_light(state, world, pos) {
            self.melt(state, world, pos);
        }
    }
}
