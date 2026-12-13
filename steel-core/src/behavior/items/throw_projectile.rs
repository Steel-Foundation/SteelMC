//! Shared item use logic for throwing projectiles

use std::sync::Arc;

use glam::DVec3;

use steel_protocol::packets::game::SoundSource;
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::stat::vanilla_stat_types;

use crate::behavior::context::UseItemContext;
use crate::entity::prelude::*;
use crate::entity::projectile::throwable_item;
use crate::entity::{SharedEntity, spawn_throwable_item_projectile};
use crate::player::Player;
use crate::world::World;

const THROW_PITCH_NUMERATOR: f32 = 0.4;
const THROW_PITCH_DIVISOR_MIN: f32 = 0.8;
const THROW_PITCH_VARIATION: f32 = 0.4;

pub(super) fn throw_sound_pitch() -> f32 {
    THROW_PITCH_NUMERATOR
        / (rand::random::<f32>() * THROW_PITCH_VARIATION + THROW_PITCH_DIVISOR_MIN)
}

/// The per-item constants of vanilla's throw `use`.
pub(super) struct ThrowParams {
    /// Sound played when the item is thrown
    pub sound: SoundEventRef,
    /// Category that sound is played under.
    pub sound_source: SoundSource,
    /// Volume that sound is played at.
    pub sound_volume: f32,
    /// `spawnProjectileFromRotation`'s `yOffset`, in degrees.
    pub y_offset: f32,
    /// The item's `PROJECTILE_SHOOT_POWER`.
    pub power: f32,
    /// `spawnProjectileFromRotation` uncertainty.
    pub uncertainty: f32,
}

/// Throws a throwable-item projectile from just below the player's eye, plays
/// its sound, awards `ITEM_USED` and consumes one item.
pub(super) fn throw_item_projectile<E: throwable_item::Parts>(
    context: &mut UseItemContext,
    params: &ThrowParams,
    create: impl FnOnce(DVec3) -> Arc<E>,
) -> Option<SharedEntity> {
    throw_projectile(
        context,
        params,
        ThrowSound::BeforeSpawn,
        |world, player, thrown_item| {
            spawn_throwable_item_projectile(
                world,
                player,
                thrown_item,
                params.y_offset,
                params.power,
                params.uncertainty,
                create,
            )
        },
    )
}

/// When the item plays its throw sound relative to spawning.
#[derive(Clone, Copy)]
pub(super) enum ThrowSound {
    BeforeSpawn,
    AfterSpawn,
}

/// Spawns the projectile, plays its throw sound at the requested time, awards
/// `ITEM_USED` and consumes one item.
pub(super) fn throw_projectile(
    context: &mut UseItemContext,
    params: &ThrowParams,
    sound: ThrowSound,
    spawn: impl FnOnce(&Arc<World>, &Arc<Player>, &mut ItemStack) -> Option<SharedEntity>,
) -> Option<SharedEntity> {
    let player = context.player;
    let world = context.world;

    let play_sound = || {
        world.play_sound_at(
            params.sound,
            params.sound_source,
            player.position(),
            params.sound_volume,
            throw_sound_pitch(),
            None,
        );
    };

    if matches!(sound, ThrowSound::BeforeSpawn) {
        play_sound();
    }
    let mut thrown_item = context.inv.with_item(|item| item.clone());
    let projectile = spawn(world, player, &mut thrown_item);
    if matches!(sound, ThrowSound::AfterSpawn) {
        play_sound();
    }
    if projectile.is_none() {
        log::debug!("world rejected a thrown projectile; still consuming the stack");
    }

    player.award_stat(&vanilla_stat_types::ITEM_USED, thrown_item.item);
    let has_infinite_materials = player.has_infinite_materials();
    context
        .inv
        .with_item(|item| item.consume_one(has_infinite_materials));

    projectile
}
