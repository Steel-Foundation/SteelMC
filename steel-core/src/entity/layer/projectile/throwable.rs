//! Vanilla `ThrowableProjectile`: projectiles moved by gravity and drag.

use steel_registry::{blocks::block_state_ext::BlockStateExt as _, vanilla_blocks};
use steel_utils::{BlockPos, axis::Axis};

use crate::behavior::BLOCK_BEHAVIORS;
use crate::entity::prelude::*;
use crate::entity::projectile::{self, Parts, Projectile};
use crate::entity::{EntityProps, InsideBlockEffectCollector, ProjectileProps, RemovalReason};

const WATER_INERTIA: f32 = 0.8;

/// `ThrowableProjectile`'s [`EntityProps::default_gravity`].
#[must_use]
pub const fn default_gravity<E: Parts>(_: &E) -> f64 {
    0.03
}

/// `ThrowableProjectile`'s [`EntityProps::air_drag`].
#[must_use]
pub const fn air_drag<E: Parts>(_: &E) -> f32 {
    projectile::PROJECTILE_AIR_DRAG
}

/// `ThrowableProjectile`'s [`EntityProps::can_use_portal`].
#[must_use]
pub const fn can_use_portal<E: Parts>(_: &E, _: bool) -> bool {
    true
}

/// `ThrowableProjectile`'s overrides of the entity properties.
#[must_use]
pub const fn entity_props<E: Parts>() -> EntityProps<E, ThrowableLayer> {
    EntityProps {
        default_gravity: default_gravity::<E>,
        air_drag: air_drag::<E>,
        can_use_portal: can_use_portal::<E>,
        tick: tick::<E>,
        ..projectile::entity_props().inherited()
    }
}

/// `ThrowableProjectile` overrides no projectile property.
#[must_use]
pub const fn projectile_props<E: Parts>() -> ProjectileProps<E, ThrowableLayer> {
    ProjectileProps::new().inherited()
}

/// `ThrowableProjectile`'s [`EntityProps::tick`]: applies gravity and drag, moves to
/// the first hit on the move vector, runs `super.tick()`, then resolves the hit.
pub fn tick<E: Parts>(entity: &E) {
    let this = &entity.projectile();
    handle_first_tick_bubble_column(this);
    this.apply_gravity();
    apply_inertia(this);

    let hit = this.hit_result_on_move_vector();
    let new_position = match &hit {
        Some(result) => result.location(),
        None => this.position() + this.velocity(),
    };
    if let Err(error) = this.try_set_position(new_position) {
        log::debug!("failed to advance this {}: {error}", this.id());
        this.set_removed(RemovalReason::Discarded);
        return;
    }

    this.update_rotation();
    this.apply_effects_from_blocks();
    projectile::tick(entity);

    if let Some(result) = hit
        && this.is_alive()
        && !this.is_world_change_pending()
    {
        this.hit_target_or_deflect_self(&result);
    }
}

/// `ThrowableProjectile.applyInertia`: water or air drag.
fn apply_inertia(projectile: &Projectile<'_>) {
    // VANILLA CLIENT-LOCAL: the trailing bubbles in water.
    let inertia = if projectile.is_in_water() {
        WATER_INERTIA
    } else {
        projectile.air_drag()
    };
    projectile.set_velocity(projectile.velocity() * f64::from(inertia));
}

/// Applies bubble columns the projectile starts in on its first tick.
fn handle_first_tick_bubble_column(projectile: &Projectile<'_>) {
    if !projectile.is_first_tick() {
        return;
    }
    let Some(world) = projectile.level() else {
        return;
    };

    let bounds = projectile.bounding_box();
    let min = BlockPos::containing(
        bounds.min(Axis::X),
        bounds.min(Axis::Y),
        bounds.min(Axis::Z),
    );
    let max = BlockPos::containing(
        bounds.max(Axis::X),
        bounds.max(Axis::Y),
        bounds.max(Axis::Z),
    );
    let mut ignored_effects = InsideBlockEffectCollector::new();
    for pos in BlockPos::between_closed(min, max) {
        let state = world.get_block_state(pos);
        if state.get_block() != &vanilla_blocks::BUBBLE_COLUMN {
            continue;
        }
        BLOCK_BEHAVIORS
            .get_behavior(state.get_block())
            .entity_inside(
                state,
                &world,
                pos,
                projectile.entity(),
                &mut ignored_effects,
                true,
            );
    }
}

#[cfg(test)]
mod tests;
