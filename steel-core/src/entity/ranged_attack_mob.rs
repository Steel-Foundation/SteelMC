//! Mobs that attack with projectiles.

use crate::entity::SharedEntity;
use crate::entity::prelude::*;
use crate::world::World;

/// A mob that can attack at range.
pub trait RangedAttackMob: Entity {
    /// Fires at `target`.
    fn perform_ranged_attack(&self, target: &SharedEntity, power: f32);
}

/// Spread applied to a ranged attack, by difficulty.
#[must_use]
pub fn ranged_attack_uncertainty(world: &World) -> f32 {
    14.0 - f32::from(world.difficulty() as u8) * 4.0
}
