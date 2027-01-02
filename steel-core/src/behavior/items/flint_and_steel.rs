//! Flint and steel item behavior with portal ignition.

use steel_macros::item_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::{
    blocks::{block_state_ext::BlockStateExt, properties::BlockStateProperties},
    sound_events, vanilla_game_events,
};
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId};

use crate::behavior::blocks::FireBlock;
use crate::behavior::context::{InteractionResult, UseOnContext};
use crate::behavior::item::ItemBehavior;
use crate::entity::prelude::*;
use crate::world::World;
use crate::world::game_event::GameEventContext;

/// Behavior for flint and steel items.
#[item_behavior]
pub struct FlintAndSteelItem;

impl FlintAndSteelItem {
    pub(crate) fn play_sound(world: &World, pos: BlockPos, source: SoundSource) {
        world.play_sound(
            &sound_events::ITEM_FLINTANDSTEEL_USE,
            source,
            pos,
            1.0,
            rand::random_range(0.8..1.2),
            None,
        );
    }
}

impl ItemBehavior for FlintAndSteelItem {
    fn use_on(&self, context: &mut UseOnContext) -> InteractionResult {
        let click_pos = context.hit_result.block_pos;
        let clicked_state = context.world.get_block_state(click_pos);
        if try_light_block(context, click_pos, clicked_state, || {
            Self::play_sound(context.world, click_pos, context.player.sound_source());
        }) {
            let has_infinite_materials = context.player.has_infinite_materials();
            context
                .inv
                .with_item(|item| item.hurt_and_break(1, has_infinite_materials));
            return InteractionResult::Success;
        }

        let fire_pos = click_pos.relative(context.hit_result.direction);
        let forward_dir = context.player.direction_yaw();

        if !FireBlock::can_be_placed_at(context.world, fire_pos, forward_dir) {
            return InteractionResult::Fail;
        }

        context.world.set_block(
            fire_pos,
            FireBlock::get_state(context.world.as_ref(), fire_pos),
            UpdateFlags::UPDATE_ALL,
        );
        context.world.game_event(
            &vanilla_game_events::BLOCK_PLACE,
            click_pos,
            &GameEventContext::new(Some(context.player.as_ref()), None),
        );
        Self::play_sound(context.world, fire_pos, context.player.sound_source());

        let has_infinite_materials = context.player.has_infinite_materials();
        context
            .inv
            .with_item(|item| item.hurt_and_break(1, has_infinite_materials));

        InteractionResult::Success
    }
}

/// Behavior for fire charge items.
#[item_behavior]
pub struct FireChargeItem;

impl FireChargeItem {
    pub(crate) fn play_sound(world: &World, pos: BlockPos) {
        let pitch = (rand::random::<f32>() - rand::random::<f32>()) * 0.2 + 1.0;
        world.play_block_sound(&sound_events::ITEM_FIRECHARGE_USE, pos, 1.0, pitch, None);
    }
}

impl ItemBehavior for FireChargeItem {
    fn use_on(&self, context: &mut UseOnContext) -> InteractionResult {
        let click_pos = context.hit_result.block_pos;
        let clicked_state = context.world.get_block_state(click_pos);
        if try_light_block(context, click_pos, clicked_state, || {
            Self::play_sound(context.world, click_pos);
        }) {
            context.inv.with_item(ItemStack::shrink_one);
            return InteractionResult::Success;
        }

        let fire_pos = click_pos.relative(context.hit_result.direction);
        let forward_dir = context.player.direction_yaw();

        if !FireBlock::can_be_placed_at(context.world, fire_pos, forward_dir) {
            return InteractionResult::Fail;
        }

        Self::play_sound(context.world, fire_pos);

        context.world.set_block(
            fire_pos,
            FireBlock::get_state(context.world.as_ref(), fire_pos),
            UpdateFlags::UPDATE_ALL,
        );
        context.world.game_event(
            &vanilla_game_events::BLOCK_PLACE,
            fire_pos,
            &GameEventContext::new(Some(context.player.as_ref()), None),
        );

        context.inv.with_item(ItemStack::shrink_one);

        InteractionResult::Success
    }
}

fn try_light_block(
    context: &UseOnContext<'_>,
    pos: BlockPos,
    state: BlockStateId,
    play_sound: impl FnOnce(),
) -> bool {
    if !can_light(state) {
        return false;
    }

    play_sound();
    context.world.set_block(
        pos,
        state.set_value(&BlockStateProperties::LIT, true),
        UpdateFlags::UPDATE_ALL_IMMEDIATE,
    );
    context.world.game_event(
        &vanilla_game_events::BLOCK_CHANGE,
        pos,
        &GameEventContext::new(Some(context.player.as_ref()), None),
    );

    true
}

fn can_light(state: BlockStateId) -> bool {
    let Some(lit) = state.try_get_value(&BlockStateProperties::LIT) else {
        return false;
    };
    if lit {
        return false;
    }

    let block = state.get_block();
    if block.has_tag(BlockTag::CAMPFIRES) {
        return state.try_get_value(&BlockStateProperties::WATERLOGGED) == Some(false);
    }

    if block.has_tag(BlockTag::CANDLES) {
        return state.try_get_value(&BlockStateProperties::WATERLOGGED) == Some(false);
    }

    block.has_tag(BlockTag::CANDLE_CAKES)
}

#[cfg(test)]
mod tests {
    use steel_registry::{
        blocks::{block_state_ext::BlockStateExt, properties::BlockStateProperties},
        init_vanilla_registry, vanilla_blocks,
    };

    use super::can_light;

    #[test]
    fn can_light_rejects_waterlogged_campfires_and_candles() {
        init_vanilla_registry();

        let waterlogged_campfire = vanilla_blocks::CAMPFIRE
            .default_state()
            .set_value(&BlockStateProperties::LIT, false)
            .set_value(&BlockStateProperties::WATERLOGGED, true);
        let dry_campfire =
            waterlogged_campfire.set_value(&BlockStateProperties::WATERLOGGED, false);

        let waterlogged_candle = vanilla_blocks::CANDLE
            .default_state()
            .set_value(&BlockStateProperties::LIT, false)
            .set_value(&BlockStateProperties::WATERLOGGED, true);
        let dry_candle = waterlogged_candle.set_value(&BlockStateProperties::WATERLOGGED, false);

        assert!(!can_light(waterlogged_campfire));
        assert!(can_light(dry_campfire));
        assert!(!can_light(waterlogged_candle));
        assert!(can_light(dry_candle));
    }

    #[test]
    fn can_light_accepts_unlit_candle_cakes() {
        init_vanilla_registry();

        let unlit_candle_cake = vanilla_blocks::CANDLE_CAKE
            .default_state()
            .set_value(&BlockStateProperties::LIT, false);
        let lit_candle_cake = unlit_candle_cake.set_value(&BlockStateProperties::LIT, true);

        assert!(can_light(unlit_candle_cake));
        assert!(!can_light(lit_candle_cake));
    }
}
