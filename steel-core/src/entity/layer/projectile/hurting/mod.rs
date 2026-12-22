//! Gravity-free projectiles that accelerate along their heading.

mod component;

use steel_math::{DEGREE_90, DEGREE_180, DEGREE_360};
use steel_math::{trig, vector};
use steel_utils::TICKS_PER_SECOND;

use crate::entity::component::{Components as _, Has};
use crate::entity::prelude::*;
use crate::entity::projectile::{self, Projectile, ProjectileProps};
use crate::entity::{EntityProps, EntityTable, RemovalReason};
pub use component::{HurtingProjectileBase, INITIAL_ACCELERATION_POWER};

const DEFAULT_INERTIA: f32 = 0.95;
const DEFAULT_LIQUID_INERTIA: f32 = 0.8;
const ROTATION_SPEED: f32 = 0.2;
const MAX_HEIGHT_ABOVE_BUILD_LIMIT: i32 = 30;

/// A concrete type in the `AbstractHurtingProjectile` hierarchy.
pub trait HurtingProjectile:
    projectile::Parts + EntityTable<Layer: IsA<HurtingProjectileLayer>> + Has<HurtingProjectileBase>
{
    /// Whether the projectile ignites itself while flying.
    const SHOULD_BURN: bool = true;
    /// Velocity multiplier applied outside water.
    const INERTIA: f32 = DEFAULT_INERTIA;
    /// Velocity multiplier applied in water.
    const LIQUID_INERTIA: f32 = DEFAULT_LIQUID_INERTIA;

    /// Removes the projectile once it has flown too far above the build limit.
    fn kill_from_height(&self) {
        self.set_removed(RemovalReason::Discarded);
    }
}

/// Property overrides shared by hurting projectiles.
#[must_use]
pub const fn entity_props<E: HurtingProjectile>() -> EntityProps<E, HurtingProjectileLayer> {
    EntityProps {
        tick: tick::<E>,
        hurt: |_, _, _, _| false,
        ..projectile::entity_props().inherited()
    }
}

/// Projectile property overrides shared by hurting projectiles.
#[must_use]
pub const fn projectile_props<E: HurtingProjectile>() -> ProjectileProps<E, HurtingProjectileLayer>
{
    ProjectileProps {
        can_hit_entity: can_hit_entity::<E>,
        on_deflection: on_deflection::<E>,
        ..ProjectileProps::new().inherited()
    }
}

/// Runs inertia, movement, block effects and the projectile base tick before processing the hit.
pub fn tick<E: HurtingProjectile>(entity: &E) {
    let projectile = entity.projectile();
    let owner = projectile.owner();
    let movement = projectile.velocity();
    let inertia = if projectile.is_in_water() {
        E::LIQUID_INERTIA
    } else {
        E::INERTIA
    };

    let heading = vector::normalize(movement);
    let acceleration_power = entity.get::<HurtingProjectileBase>().acceleration_power();
    projectile.set_velocity((movement + heading * acceleration_power) * f64::from(inertia));

    let Some(world) = projectile.level() else {
        return;
    };
    if owner.is_some_and(|owner| owner.is_removed())
        || !world.is_full_chunk_loaded_at(projectile.block_position())
    {
        projectile.set_removed(RemovalReason::Discarded);
        return;
    }
    if projectile.block_position().y() > world.get_max_y() + MAX_HEIGHT_ABOVE_BUILD_LIMIT {
        entity.kill_from_height();
        return;
    }

    let hit = projectile.hit_result_on_move_vector();
    let position = hit.as_ref().map_or_else(
        || projectile.position() + projectile.velocity(),
        projectile::ProjectileHit::location,
    );
    rotate_towards_movement(&projectile);
    if let Err(error) = projectile.try_set_position(position) {
        log::debug!("failed to advance projectile {}: {error}", projectile.id());
        projectile.set_removed(RemovalReason::Discarded);
        return;
    }
    projectile.apply_effects_from_blocks();
    projectile::tick(entity);
    if E::SHOULD_BURN {
        projectile.ignite_for_ticks(TICKS_PER_SECOND);
    }

    if let Some(hit) = hit
        && projectile.is_alive()
        && !projectile.is_world_change_pending()
    {
        projectile.hit_target_or_deflect_self(&hit);
    }
}

/// Applies the base eligibility check and excludes no-physics targets.
pub fn can_hit_entity<E: HurtingProjectile>(entity: &E, target: &dyn Entity) -> bool {
    projectile::can_hit_entity(entity, target) && !target.no_physics()
}

fn on_deflection<E: HurtingProjectile>(entity: &E, by_attack: bool) {
    projectile::on_deflection(entity, by_attack);
    entity
        .get::<HurtingProjectileBase>()
        .on_deflection(by_attack);
}

fn rotate_towards_movement(projectile: &Projectile<'_>) {
    let movement = projectile.velocity();
    if movement.length_squared() == 0.0 {
        return;
    }
    let horizontal = (movement.x * movement.x + movement.z * movement.z).sqrt();
    let yaw = trig::atan2_degrees(movement.z, movement.x) + DEGREE_90;
    let pitch = trig::atan2_degrees(horizontal, movement.y) - DEGREE_90;
    let (mut yaw_old, mut pitch_old) = projectile.base().old_rotation();
    while pitch - pitch_old < -DEGREE_180 {
        pitch_old -= DEGREE_360;
    }
    while pitch - pitch_old >= DEGREE_180 {
        pitch_old += DEGREE_360;
    }
    while yaw - yaw_old < -DEGREE_180 {
        yaw_old -= DEGREE_360;
    }
    while yaw - yaw_old >= DEGREE_180 {
        yaw_old += DEGREE_360;
    }
    projectile.base().set_old_rotation((yaw_old, pitch_old));
    projectile
        .base()
        .set_y_rot(yaw_old + ROTATION_SPEED * (yaw - yaw_old));
    projectile
        .base()
        .set_x_rot(pitch_old + ROTATION_SPEED * (pitch - pitch_old));
}
