//! Brush item behavior for continuous archaeology brushing.

use std::sync::Arc;

use steel_macros::item_behavior;
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_events;
use steel_utils::Downcast as _;
use steel_utils::types::InteractionHand;
use steel_utils::{BlockPos, Direction};

use crate::behavior::context::{InteractionResult, UseOnContext};
use crate::behavior::{BLOCK_BEHAVIORS, ItemBehavior, ItemUseAnimation};
use crate::block_entity::entities::BrushableBlockEntity;
use crate::entity::prelude::*;
use crate::entity::projectile::{ViewVectorHitResult, get_hit_result_on_view_vector};
use crate::entity::{Entity, Living, LivingEntityRef};
use crate::inventory::equipment::EquipmentSlot;
use crate::player::Player;
use crate::world::World;

const USE_DURATION: i32 = 200;
const ANIMATION_DURATION: i32 = 10;
const SOUND_TICK_OFFSET: i32 = 5;

/// Vanilla brush item behavior for continuous archaeology brushing.
#[item_behavior]
pub struct BrushItem;

impl ItemBehavior for BrushItem {
    fn use_on(&self, context: &mut UseOnContext) -> InteractionResult {
        if calculate_block_hit(context.world, context.player).is_some() {
            context.player.living().start_using_item(context.hand);
        }
        InteractionResult::Consume
    }

    fn get_use_duration(&self, _stack: &ItemStack, _user: &Living<'_>) -> i32 {
        USE_DURATION
    }

    fn get_use_animation(&self, _stack: &ItemStack) -> ItemUseAnimation {
        ItemUseAnimation::Brush
    }

    fn on_use_tick(
        &self,
        world: &Arc<World>,
        user: LivingEntityRef<'_>,
        stack: &mut ItemStack,
        ticks_remaining: i32,
    ) {
        if ticks_remaining < 0 {
            release_player_use(user);
            return;
        }

        let Some(player) = user.entity().cast::<Player>() else {
            return;
        };
        let Some((pos, direction)) = calculate_block_hit(world, player) else {
            player.living().release_using_item();
            return;
        };

        let elapsed = USE_DURATION - ticks_remaining + 1;
        if elapsed % ANIMATION_DURATION != SOUND_TICK_OFFSET {
            return;
        }

        let state = world.get_block_state(pos);
        let sound = BLOCK_BEHAVIORS
            .get_behavior_for_state(state)
            .and_then(|behavior| behavior.brushable_data(state))
            .map_or(&sound_events::ITEM_BRUSH_BRUSHING_GENERIC, |data| {
                data.brush_sound
            });
        world.play_block_sound(sound, pos, 1.0, 1.0, Some(player.id()));

        let Some(block_entity) = world.get_block_entity(pos) else {
            return;
        };
        let Some(brushable) = block_entity.downcast_ref::<BrushableBlockEntity>() else {
            return;
        };
        let outcome = brushable.brush(world.game_time(), world, player, direction, stack);
        outcome.mutation.apply(world, pos);

        if outcome.durability_damage {
            let slot = equipped_brush_slot(player, stack);
            let item_ref = stack.item;
            if stack.hurt_and_break(1, player.has_infinite_materials()) {
                player.living().on_equipped_item_broken(item_ref, slot);
            }
        }
    }
}

fn calculate_block_hit(world: &World, player: &Player) -> Option<(BlockPos, Direction)> {
    let distance = player.block_interaction_range();
    match get_hit_result_on_view_vector(world, player, distance, EntityMethods::is_pickable) {
        ViewVectorHitResult::Block(hit) => Some((hit.block_pos, hit.direction)),
        ViewVectorHitResult::Miss | ViewVectorHitResult::Entity(_) => None,
    }
}

fn equipped_brush_slot(player: &Player, _stack: &ItemStack) -> EquipmentSlot {
    match player.living().active_item_use_hand() {
        Some(InteractionHand::OffHand) => EquipmentSlot::OffHand,
        Some(InteractionHand::MainHand) | None => EquipmentSlot::MainHand,
    }
}

fn release_player_use(user: LivingEntityRef<'_>) {
    if let Some(player) = user.living().cast::<Player>() {
        player.living().release_using_item();
    }
}
