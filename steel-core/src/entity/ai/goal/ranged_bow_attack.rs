//! Vanilla `RangedBowAttackGoal`: keep distance, strafe, draw the bow, and fire.

use glam::DVec3;

use steel_math::{DEGREE_90, RAD_TO_DEG_F32_PI, trig};
use steel_registry::vanilla_items;

use super::selector::{Goal, GoalControls};
use crate::behavior::items::get_power_for_time;
use crate::entity::ai::control::rotate_towards;
use crate::entity::projectile::get_weapon_holding_hand;
use crate::entity::{Entity, EntityBody as _, EntityCast as _, Mob, RangedAttackMob, SharedEntity};

/// Ticks between strafe-direction re-rolls.
const STRAFE_CHANGE_INTERVAL: i32 = 20;
const STRAFE_FLIP_CHANCE: f32 = 0.3;
const STRAFE_SPEED: f32 = 0.5;
/// Above this fraction of the attack radius the mob stops backing up.
const STRAFE_FAR_FACTOR: f32 = 0.75;
/// Below this fraction of the attack radius the mob backs up.
const STRAFE_NEAR_FACTOR: f32 = 0.25;
/// Ticks of line of sight before the mob settles in to shoot.
const MIN_SEE_TIME: i32 = 20;
/// Ticks without line of sight before the mob stops drawing.
const LOST_SIGHT_STOP_DRAW_TICKS: i32 = -60;
const FULL_DRAW_TICKS: i32 = 20;
const LOOK_YAW_SPEED: f32 = 30.0;
const LOOK_PITCH_SPEED: f32 = 30.0;

pub(crate) struct RangedBowAttackGoal {
    speed_modifier: f64,
    attack_interval_min: i32,
    attack_radius_sqr: f32,
    attack_time: i32,
    see_time: i32,
    strafing_clockwise: bool,
    strafing_backwards: bool,
    strafing_time: i32,
}

impl RangedBowAttackGoal {
    #[must_use]
    pub(crate) const fn new(
        speed_modifier: f64,
        attack_interval_min: i32,
        attack_radius: f32,
    ) -> Self {
        Self {
            speed_modifier,
            attack_interval_min,
            attack_radius_sqr: attack_radius * attack_radius,
            attack_time: -1,
            see_time: 0,
            strafing_clockwise: false,
            strafing_backwards: false,
            strafing_time: -1,
        }
    }

    fn is_holding_bow(mob: &Mob<'_>) -> bool {
        mob.is_holding(&mut |stack| stack.item() == &*vanilla_items::BOW)
    }
}

impl Goal for RangedBowAttackGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::MOVE | GoalControls::LOOK
    }

    fn can_use(&mut self, mob: &Mob<'_>) -> bool {
        mob.target().is_some() && Self::is_holding_bow(mob)
    }

    fn can_continue_to_use(&mut self, mob: &Mob<'_>) -> bool {
        (self.can_use(mob) || !mob.mob_base().navigation().lock().is_done())
            && Self::is_holding_bow(mob)
    }

    fn start(&mut self, mob: &Mob<'_>) {
        mob.set_aggressive(true);
    }

    fn stop(&mut self, mob: &Mob<'_>) {
        mob.set_aggressive(false);
        self.see_time = 0;
        self.attack_time = -1;
        mob.stop_using_item();
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &Mob<'_>) {
        let Some(target) = mob.target() else {
            return;
        };

        let target_dist_sqr = mob.position().distance_squared(target.position());
        let can_see_target = mob.has_line_of_sight_cached(target.as_ref());
        let was_seeing_target = self.see_time > 0;
        if can_see_target != was_seeing_target {
            self.see_time = 0;
        }
        if can_see_target {
            self.see_time += 1;
        } else {
            self.see_time -= 1;
        }

        if target_dist_sqr > f64::from(self.attack_radius_sqr) || self.see_time < MIN_SEE_TIME {
            let _ = mob.move_to_pos(target.position(), self.speed_modifier);
            self.strafing_time = -1;
        } else {
            mob.mob_base().navigation().lock().stop();
            self.strafing_time += 1;
        }

        if self.strafing_time >= STRAFE_CHANGE_INTERVAL {
            if rand::random::<f32>() < STRAFE_FLIP_CHANCE {
                self.strafing_clockwise = !self.strafing_clockwise;
            }
            if rand::random::<f32>() < STRAFE_FLIP_CHANCE {
                self.strafing_backwards = !self.strafing_backwards;
            }
            self.strafing_time = 0;
        }

        if self.strafing_time > -1 {
            if target_dist_sqr > f64::from(self.attack_radius_sqr * STRAFE_FAR_FACTOR) {
                self.strafing_backwards = false;
            } else if target_dist_sqr < f64::from(self.attack_radius_sqr * STRAFE_NEAR_FACTOR) {
                self.strafing_backwards = true;
            }

            mob.mob_base().controls().lock().move_control.strafe(
                if self.strafing_backwards {
                    -STRAFE_SPEED
                } else {
                    STRAFE_SPEED
                },
                if self.strafing_clockwise {
                    STRAFE_SPEED
                } else {
                    -STRAFE_SPEED
                },
            );
            if let Some(vehicle) = mob.controlled_mob_vehicle()
                && let Some(vehicle) = Mob::of(vehicle.as_ref())
            {
                look_at_target(vehicle.living().entity(), &target);
            }
            look_at_target(mob.living().entity(), &target);
        } else {
            set_look_at_target(mob, &target);
        }

        if mob.is_using_item() {
            if !can_see_target && self.see_time < LOST_SIGHT_STOP_DRAW_TICKS {
                mob.stop_using_item();
            } else if can_see_target {
                let pull_time = mob.get_ticks_using_item();
                if pull_time >= FULL_DRAW_TICKS {
                    mob.stop_using_item();
                    if let Some(ranged) = mob.cast::<dyn RangedAttackMob>() {
                        ranged.perform_ranged_attack(&target, get_power_for_time(pull_time));
                    }
                    self.attack_time = self.attack_interval_min;
                }
            }
        } else {
            self.attack_time -= 1;
            if self.attack_time <= 0 && self.see_time >= LOST_SIGHT_STOP_DRAW_TICKS {
                let hand = get_weapon_holding_hand(&mob.living(), &vanilla_items::BOW);
                mob.start_using_item(hand);
            }
        }
    }
}

fn set_look_at_target(mob: &Mob<'_>, target: &SharedEntity) {
    let target_position = target.position();
    mob.mob_base().controls().lock().look_control.set_look_at(
        DVec3::new(target_position.x, target.eye_y(), target_position.z),
        LOOK_YAW_SPEED,
        LOOK_PITCH_SPEED,
    );
}

/// Vanilla `Mob.lookAt(Entity, 30, 30)`: clamp the entity rotation toward the target.
fn look_at_target(mob: &dyn Entity, target: &SharedEntity) {
    let position = mob.position();
    let target_position = target.position();
    let xd = target_position.x - position.x;
    let zd = target_position.z - position.z;
    let yd = target.eye_y() - mob.eye_y();
    let sd = (xd * xd + zd * zd).sqrt();

    let y_rot_d = (trig::atan2(zd, xd) * RAD_TO_DEG_F32_PI) as f32 - DEGREE_90;
    let x_rot_d = -(trig::atan2(yd, sd) * RAD_TO_DEG_F32_PI) as f32;
    let (yaw, pitch) = mob.rotation();
    mob.set_rotation((
        rotate_towards(yaw, y_rot_d, LOOK_YAW_SPEED),
        rotate_towards(pitch, x_rot_d, LOOK_PITCH_SPEED),
    ));
}
