//! `FreezingMobEffect` behavior.

use super::MobEffectBehavior;
use crate::entity::Living;
use crate::entity::prelude::*;
use crate::world::World;

/// Freeze ticks added per tick.
const TICKS_ADDED: i32 = 1;

/// Freezing mob effect behavior.
pub struct FreezingBehavior;

impl MobEffectBehavior for FreezingBehavior {
    fn should_apply_effect_tick_this_tick(&self, _tick_count: i32, _amplifier: i32) -> bool {
        true
    }

    fn apply_effect_tick(&self, _world: &World, user: &Living<'_>, _amplifier: i32) -> bool {
        user.freeze_for_ticks(TICKS_ADDED);
        true
    }
}
