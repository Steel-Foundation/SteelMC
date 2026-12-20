//! Vanilla `EnderMan.EndermanFreezeWhenLookedAt`.

use glam::DVec3;

use steel_utils::Downcast as _;

use crate::entity::Mob;
use crate::entity::ai::control::{DEFAULT_LOOK_X_MAX_ROT_ANGLE, DEFAULT_LOOK_Y_MAX_ROT_SPEED};
use crate::entity::ai::goal::{Goal, GoalControls};
use crate::entity::entities::EndermanEntity;
use crate::entity::prelude::*;

const FREEZE_MAX_DISTANCE_SQR: f64 = 16.0 * 16.0;

pub(crate) struct EndermanFreezeWhenLookedAt;

impl EndermanFreezeWhenLookedAt {
    pub(crate) const fn new() -> Self {
        Self
    }
}

impl Goal for EndermanFreezeWhenLookedAt {
    fn controls(&self) -> GoalControls {
        GoalControls::MOVE | GoalControls::JUMP
    }

    fn can_use(&mut self, mob: &Mob<'_>) -> bool {
        let Some(enderman) = mob.downcast_ref::<EndermanEntity>() else {
            return false;
        };
        let Some(target) = mob.target() else {
            return false;
        };
        target.position().distance_squared(mob.position()) <= FREEZE_MAX_DISTANCE_SQR
            && enderman.is_being_stared_by(target.as_ref())
    }

    fn start(&mut self, mob: &Mob<'_>) {
        mob.mob_base().navigation().lock().stop();
    }

    fn tick(&mut self, mob: &Mob<'_>) {
        let Some(target) = mob.target() else {
            return;
        };
        let position = target.position();
        mob.mob_base().controls().lock().look_control.set_look_at(
            DVec3::new(position.x, target.eye_y(), position.z),
            DEFAULT_LOOK_Y_MAX_ROT_SPEED,
            DEFAULT_LOOK_X_MAX_ROT_ANGLE,
        );
    }
}
