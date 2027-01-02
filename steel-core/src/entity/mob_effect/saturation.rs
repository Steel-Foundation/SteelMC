//! `SaturationMobEffect` behavior.

use super::{InstantaneousMobEffect, MobEffectBehavior};
use crate::entity::EntityCast as _;
use crate::entity::Living;
use crate::player::Player;
use crate::world::World;

/// Mirrors vanilla `SaturationMobEffect`. Only overrides `applyEffectTick`;
/// `applyInstantaneousEffect` falls back to `InstantaneousMobEffect`'s default
/// forwarding, matching vanilla — `SaturationMobEffect` doesn't override it either.
pub struct SaturationBehavior;

impl MobEffectBehavior for SaturationBehavior {
    fn as_instantaneous(&self) -> Option<&dyn InstantaneousMobEffect> {
        Some(self)
    }

    fn apply_effect_tick(&self, _world: &World, user: &Living<'_>, amplifier: i32) -> bool {
        if let Some(player) = user.cast::<Player>() {
            player.food_data.lock().eat(amplifier + 1, 1.0);
        }
        true
    }
}

impl InstantaneousMobEffect for SaturationBehavior {}
