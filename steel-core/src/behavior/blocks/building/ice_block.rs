use std::sync::Arc;

use steel_macros::block_behavior;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::vanilla_enchantment_tags::EnchantmentTag;
use steel_registry::{
    REGISTRY, RegistryExt, TaggedRegistryExt, vanilla_blocks, vanilla_game_events,
};
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId};

use crate::behavior::{BlockBehavior, BlockPlaceContext};
use crate::block_entity::SharedBlockEntity;
use crate::chunk::light::LightLayer;
use crate::player::Player;
use crate::world::World;
use crate::world::game_event::GameEventContext;

/// Ice block behavior.
#[block_behavior]
pub struct IceBlock {
    block: BlockRef,
}

pub(crate) const BASE_MELT_LIGHT_LEVEL: u8 = 11;

impl IceBlock {
    /// Creates an ice block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }

    /// Returns the block state that ice melts into.
    #[must_use]
    pub fn melts_into() -> BlockStateId {
        vanilla_blocks::WATER.default_state()
    }

    /// Melts the ice block at the given position.
    pub fn melt(state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        world.game_event(
            &vanilla_game_events::BLOCK_DESTROY,
            pos,
            &GameEventContext::new(None, Some(state)),
        );
        if world.dimension_type.water_evaporates {
            world.set_block(
                pos,
                vanilla_blocks::AIR.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
        } else {
            world.set_block(pos, Self::melts_into(), UpdateFlags::UPDATE_ALL);
            world.update_neighbors_at(pos, Self::melts_into().get_block());
        }
    }

    /// Checks if tool prevents ice from melting (e.g. Silk Touch / `PREVENTS_ICE_MELTING` tag).
    #[must_use]
    pub fn prevents_ice_melting(tool: &ItemStack) -> bool {
        let Some(enchantments) = tool.get_enchantments() else {
            return false;
        };
        enchantments.iter().any(|(key, _)| {
            REGISTRY.enchantments.by_key(key).is_some_and(|ench| {
                REGISTRY
                    .enchantments
                    .is_in_tag(ench, EnchantmentTag::PREVENTS_ICE_MELTING)
            })
        })
    }

    pub(super) fn replace_after_player_destroy(
        world: &Arc<World>,
        pos: BlockPos,
        tool: &ItemStack,
        melted_state: BlockStateId,
    ) {
        if Self::prevents_ice_melting(tool) {
            return;
        }

        if world.dimension_type.water_evaporates {
            world.remove_block(pos, false);
            return;
        }

        let below = world.get_block_state(pos.below()).get_block();
        if below.has_tag(BlockTag::ICE_MELTS_WHEN_DESTROYED_ABOVE) || below.config.liquid {
            world.set_block(pos, melted_state, UpdateFlags::UPDATE_ALL);
        }
    }

    pub(super) fn should_melt_from_block_light(
        state: BlockStateId,
        world: &World,
        pos: BlockPos,
    ) -> bool {
        i32::from(world.light_value_at(LightLayer::Block, pos))
            > i32::from(BASE_MELT_LIGHT_LEVEL) - i32::from(state.get_light_dampening())
    }
}

impl BlockBehavior for IceBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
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
        Self::replace_after_player_destroy(world, pos, tool, Self::melts_into());
    }

    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        if Self::should_melt_from_block_light(state, world, pos) {
            Self::melt(state, world, pos);
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;
    use steel_registry::item_stack::ItemStack;
    use steel_registry::{vanilla_blocks, vanilla_enchantments, vanilla_items};

    use super::IceBlock;

    #[test]
    fn melts_into_water_by_default() {
        init_vanilla_registry();
        assert_eq!(
            IceBlock::melts_into(),
            vanilla_blocks::WATER.default_state()
        );
    }

    #[test]
    fn prevents_ice_melting_with_silk_touch() {
        init_vanilla_registry();
        let mut tool = ItemStack::new(&vanilla_items::DIAMOND_PICKAXE);
        assert!(!IceBlock::prevents_ice_melting(&tool));

        tool.upgrade_enchantment(vanilla_enchantments::SILK_TOUCH.key.clone(), 1);
        assert!(IceBlock::prevents_ice_melting(&tool));
    }
}
