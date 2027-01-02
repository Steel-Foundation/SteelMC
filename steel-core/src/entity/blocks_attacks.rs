//! Server side effects of the `minecraft:blocks_attacks` item component.
//!
//! The pure damage math lives on [`BlocksAttacks`] in `steel-registry`; these
//! helpers need the world, the blocking entity, and its inventory.

use steel_registry::data_components::BlocksAttacks;
use steel_registry::equipment::EquipmentSlot;
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_event::SoundEventHolder;
use steel_registry::stat::vanilla_stat_types;
use steel_utils::types::InteractionHand;

use crate::entity::EntityCast as _;
use crate::entity::Living;
use crate::player::Player;
use crate::world::World;

/// Plays the block sound after `user` blocks an attack.
pub(crate) fn on_blocked(blocks_attacks: &BlocksAttacks, world: &World, user: &Living<'_>) {
    play_user_sound(world, user, blocks_attacks.block_sound(), 1.0);
}

/// Disables blocking after an attack with `base_seconds` of blocking disable.
pub(crate) fn disable(
    blocks_attacks: &BlocksAttacks,
    world: &World,
    user: &Living<'_>,
    base_seconds: f32,
    blocking_with: &ItemStack,
) {
    let cooldown_ticks = blocks_attacks.disable_blocking_for_ticks(base_seconds);
    if cooldown_ticks <= 0 {
        return;
    }
    if let Some(player) = user.cast::<Player>() {
        player.add_item_cooldown(blocking_with, cooldown_ticks);
    }
    user.stop_using_item();
    play_user_sound(world, user, blocks_attacks.disabled_sound(), 0.8);
}

/// Awards item use and applies durability damage for blocking `damage`.
pub(crate) fn hurt_blocking_item(
    blocks_attacks: &BlocksAttacks,
    item: &ItemStack,
    user: &Living<'_>,
    hand: InteractionHand,
    damage: f32,
) {
    let Some(player) = user.cast::<Player>() else {
        return;
    };
    player.award_stat(&vanilla_stat_types::ITEM_USED, item.item());

    let item_damage = blocks_attacks.item_damage().apply(damage);
    if item_damage <= 0 {
        return;
    }
    let slot = EquipmentSlot::from(hand);
    let mut used_item = item.copy_with_count(item.count());
    let broke = used_item.hurt_and_break(item_damage, user.has_infinite_materials());
    user.living_base()
        .set_use_item(used_item.copy_with_count(used_item.count()));
    user.living_base()
        .equipment()
        .lock()
        .write_use_item(hand, used_item);
    if broke {
        user.on_equipped_item_broken(item.item(), slot);
    }
}

fn play_user_sound(
    world: &World,
    user: &Living<'_>,
    sound: Option<&SoundEventHolder>,
    volume: f32,
) {
    let Some(sound) = sound else {
        return;
    };
    world.play_sound_holder_at(
        sound,
        user.sound_source(),
        user.position(),
        volume,
        0.8 + rand::random::<f32>() * 0.4,
        None,
    );
}

#[cfg(test)]
mod tests;
