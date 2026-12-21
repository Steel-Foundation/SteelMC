//! Vanilla `FireworkRocketEntity`.
//!
//! The server owns rocket movement, collisions, elytra boosting, lifetime and
//! explosion damage; clients draw the trail and explosion from the synced
//! item and entity event 17.

use std::sync::{Arc, Weak};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::data_components::vanilla_components::FIREWORKS;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entity_data::FireworkRocketEntityData;
use steel_registry::{sound_events, vanilla_damage_types, vanilla_game_events, vanilla_items};
use steel_utils::entity_events::EntityStatus;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;

use crate::behavior::{BLOCK_BEHAVIORS, BlockCollisionContext};
use crate::entity::EntityTable;
use crate::entity::Living;
use crate::entity::damage::DamageSource;
use crate::entity::prelude::*;
use crate::entity::projectile::ProjectileTable;
use crate::entity::projectile::{
    self, ProjectileBase, ProjectileHit, ProjectileProps, triangle_random,
};
use crate::entity::{
    EntityBase, EntityProps, InsideBlockEffectCollector, RemovalReason, SharedEntity,
};
use crate::physics::MoverType;
use crate::world::{ClipBlockShape, ClipFluid, ClipHitResult, World};

const EXPLOSION_RADIUS: f64 = 5.0;
const EXPLOSION_RADIUS_SQR: f64 = EXPLOSION_RADIUS * EXPLOSION_RADIUS;

mod flight {
    pub const INITIAL_VERTICAL_VELOCITY: f64 = 0.05;
    pub const INITIAL_HORIZONTAL_DEVIATION: f64 = 0.002_297;
    pub const HORIZONTAL_ACCELERATION: f64 = 1.15;
    pub const VERTICAL_ACCELERATION: f64 = 0.04;
}

mod elytra_boost {
    pub const TARGET_SPEED: f64 = 1.5;
    pub const POWER_ADD: f64 = 0.1;
    pub const VELOCITY_BLEND: f64 = 0.5;
}

#[derive(Default)]
struct Flight {
    life: i32,
    lifetime: i32,
    attached_to_entity: Option<Weak<dyn Entity>>,
}

/// A launched firework rocket.
#[entity_behavior]
#[derive(Entity)]
#[entity(save = Self::save_rocket, load = Self::load_rocket)]
pub struct FireworkRocketEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile: ProjectileBase,
    flight: SyncMutex<Flight>,
    entity_data: SyncMutex<FireworkRocketEntityData>,
}

impl FromEntityBase for FireworkRocketEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = FireworkRocketEntityData::new();
        entity_data
            .id_fireworks_item
            .set(ItemStack::new(&vanilla_items::FIREWORK_ROCKET));
        Self {
            base,
            entity_type,
            projectile: ProjectileBase::new(),
            flight: SyncMutex::new(Flight::default()),
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl EntityTable for FireworkRocketEntity {
    type Layer = ProjectileLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        tick: Self::entity_tick,
        attackable: |_| false,
        ..projectile::entity_props()
    };
}

impl FireworkRocketEntity {
    /// A rocket launched from `position`, flying for as long as `source_item`
    /// says.
    #[must_use]
    pub fn launched(
        entity_type: EntityTypeRef,
        id: i32,
        position: DVec3,
        world: Weak<World>,
        source_item: ItemStack,
    ) -> Arc<Self> {
        let rocket = Self::new(entity_type, id, position, world);
        let flight_count = source_item
            .get(FIREWORKS)
            .map_or(1, |fireworks| 1 + fireworks.flight_duration());
        rocket.entity_data.lock().id_fireworks_item.set(source_item);
        rocket.set_velocity(DVec3::new(
            triangle_random(0.0, flight::INITIAL_HORIZONTAL_DEVIATION),
            flight::INITIAL_VERTICAL_VELOCITY,
            triangle_random(0.0, flight::INITIAL_HORIZONTAL_DEVIATION),
        ));
        rocket.flight.lock().lifetime =
            10 * flight_count + rand::random_range(0..6) + rand::random_range(0..7);
        rocket
    }

    /// A rocket stuck to `attached_to`, owned by it; it boosts it while it
    /// glides.
    #[must_use]
    pub fn attached_to_living(
        entity_type: EntityTypeRef,
        id: i32,
        world: Weak<World>,
        source_item: ItemStack,
        attached_to: &SharedEntity,
    ) -> Arc<Self> {
        let rocket = Self::launched(entity_type, id, attached_to.position(), world, source_item);
        rocket.projectile().set_owner(Some(attached_to));
        rocket.flight.lock().attached_to_entity = Some(Arc::downgrade(attached_to));
        rocket
            .entity_data
            .lock()
            .attached_to_target
            .set(u32::try_from(attached_to.id()).ok());
        rocket
    }

    /// The item the rocket was made from.
    #[must_use]
    pub fn item(&self) -> ItemStack {
        self.entity_data.lock().id_fireworks_item.get().clone()
    }

    /// Sets whether this rocket was fired at an angle (from a crossbow or
    /// dispenser), which turns off its acceleration.
    pub fn set_shot_at_angle(&self, shot_at_angle: bool) {
        self.entity_data.lock().shot_at_angle.set(shot_at_angle);
    }

    /// Whether this rocket was fired at an angle.
    #[must_use]
    pub fn is_shot_at_angle(&self) -> bool {
        *self.entity_data.lock().shot_at_angle.get()
    }

    fn is_attached_to_entity(&self) -> bool {
        self.entity_data.lock().attached_to_target.get().is_some()
    }

    /// The entity this rocket is stuck to: the one it was attached to, or the
    /// living entity with the synced id once (after loading).
    fn attached_entity(&self, world: &World) -> Option<SharedEntity> {
        let attached = self.flight.lock().attached_to_entity.clone();
        if let Some(attached) = attached {
            // A resolved attachment never rebinds through a reused id.
            return attached.upgrade();
        }
        let attached_id = (*self.entity_data.lock().attached_to_target.get())?;
        let attached = world.get_entity_by_id(i32::try_from(attached_id).ok()?)?;
        attached.cast::<Living<'_>>()?;
        self.flight.lock().attached_to_entity = Some(Arc::downgrade(&attached));
        Some(attached)
    }

    /// `FireworkRocketEntity.tick`.
    fn entity_tick(&self) {
        projectile::tick(self);
        let projectile = self.projectile();
        let Some(world) = self.level() else {
            return;
        };

        let hit = if self.is_attached_to_entity() {
            self.tick_attached(&world)
        } else {
            self.tick_free_flying()
        };
        if !self.no_physics()
            && self.is_alive()
            && let Some(hit) = &hit
        {
            projectile.hit_target_or_deflect_self(hit);
            self.mark_velocity_sync();
        }

        projectile.update_rotation();
        let (launched, expired) = {
            let mut flight = self.flight.lock();
            let launched = flight.life == 0;
            flight.life = flight.life.wrapping_add(1);
            (launched, flight.life > flight.lifetime)
        };
        if launched && !self.is_silent() {
            world.play_sound_at(
                &sound_events::ENTITY_FIREWORK_ROCKET_LAUNCH,
                SoundSource::Ambient,
                self.position(),
                3.0,
                1.0,
                None,
            );
        }
        if expired {
            self.explode(&world);
        }
    }

    fn tick_attached(&self, world: &World) -> Option<ProjectileHit> {
        if let Some(attached) = self.attached_entity(world)
            && let Some(living) = attached.cast::<Living<'_>>()
        {
            let hand_offset = if living.is_fall_flying() {
                living.set_velocity(elytra_boosted_velocity(
                    living.velocity(),
                    living.look_angle(),
                ));
                living.hand_holding_item_angle(&vanilla_items::FIREWORK_ROCKET)
            } else {
                DVec3::ZERO
            };
            if let Err(error) = self.try_set_position(living.position() + hand_offset) {
                log::debug!("failed to move attached firework rocket: {error}");
            }
            self.set_velocity(living.velocity());
        }
        self.projectile().hit_result_on_move_vector()
    }

    fn tick_free_flying(&self) -> Option<ProjectileHit> {
        if !self.is_shot_at_angle() {
            let horizontal_acceleration = if self.horizontal_collision() {
                1.0
            } else {
                flight::HORIZONTAL_ACCELERATION
            };
            let movement = self.velocity();
            self.set_velocity(DVec3::new(
                movement.x * horizontal_acceleration,
                movement.y + flight::VERTICAL_ACCELERATION,
                movement.z * horizontal_acceleration,
            ));
        }
        let movement = self.velocity();
        let hit = self.projectile().hit_result_on_move_vector();
        self.move_entity(MoverType::SelfMovement, movement);
        self.apply_effects_from_blocks();
        self.set_velocity(movement);
        hit
    }

    fn explosion_count(&self) -> usize {
        self.entity_data
            .lock()
            .id_fireworks_item
            .get()
            .get(FIREWORKS)
            .map_or(0, |fireworks| fireworks.explosions().len())
    }

    fn fireworks_damage(&self) -> Option<DamageSource> {
        let source = DamageSource::environment(&vanilla_damage_types::FIREWORKS)
            .with_direct_entity(self.shared()?);
        Some(match self.projectile().owner() {
            Some(owner) => source.with_causing_entity(owner),
            None => source,
        })
    }

    /// `FireworkRocketEntity.dealExplosionDamage`: the attached entity and
    /// living entities in view within five blocks take damage.
    fn deal_explosion_damage(&self, world: &Arc<World>) {
        let explosion_count = self.explosion_count();
        if explosion_count == 0 {
            return;
        }
        let Some(damage_source) = self.fireworks_damage() else {
            return;
        };
        let damage = 5.0 + explosion_count as f32 * 2.0;
        let attached = self.attached_entity(world);
        if let Some(attached) = &attached {
            attached.hurt(world, &damage_source, damage);
        }

        let rocket_position = self.position();
        let search_box = self.bounding_box().inflate(EXPLOSION_RADIUS);
        for target in world
            .get_entities_in_aabb_matching(&search_box, |entity| entity.is_type::<Living<'_>>())
        {
            if attached
                .as_ref()
                .is_some_and(|attached| Arc::ptr_eq(attached, &target))
            {
                continue;
            }
            let delta = rocket_position - target.position();
            if delta.length_squared() > EXPLOSION_RADIUS_SQR {
                continue;
            }
            let target_height = f64::from(target.base().dimensions().height);
            let can_see = [0.0, 0.5].into_iter().any(|height_scale| {
                let to = target.position() + DVec3::new(0.0, target_height * height_scale, 0.0);
                world
                    .clip(
                        rocket_position,
                        to,
                        ClipBlockShape::Collider,
                        ClipFluid::None,
                        BlockCollisionContext::entity(self.position().y, self.is_descending()),
                    )
                    .is_miss()
            });
            if !can_see {
                continue;
            }
            // Entity.distanceTo narrows each coordinate delta before squaring and summing.
            let distance = f64::from(delta.as_vec3().length_squared()).sqrt() as f32;
            let distance_scale =
                ((EXPLOSION_RADIUS - f64::from(distance)) / EXPLOSION_RADIUS).sqrt();
            target.hurt(world, &damage_source, damage * distance_scale as f32);
        }
    }

    fn explode(&self, world: &Arc<World>) {
        self.broadcast_entity_event(EntityStatus::FireworksExplode);
        let owner = self.projectile().owner();
        self.game_event_with_source_entity(&vanilla_game_events::EXPLODE, owner.as_deref());
        self.deal_explosion_damage(world);
        self.set_removed(RemovalReason::Discarded);
    }

    /// `FireworkRocketEntity.onHitBlock`: the block reacts as if the rocket
    /// were inside it, and a rocket with explosions explodes; then `super`.
    fn projectile_on_hit_block(&self, hit: &ClipHitResult) {
        if let Some(world) = self.level() {
            let state = world.get_block_state(hit.block_pos);
            let mut ignored_effects = InsideBlockEffectCollector::new();
            BLOCK_BEHAVIORS
                .get_behavior(state.get_block())
                .entity_inside(
                    state,
                    &world,
                    hit.block_pos,
                    self,
                    &mut ignored_effects,
                    true,
                );
            if self.explosion_count() != 0 {
                self.explode(&world);
            }
        }
        projectile::on_hit_block(self, hit);
    }

    fn save_rocket(&self, nbt: &mut NbtCompound) {
        {
            let flight = self.flight.lock();
            nbt.insert("Life", flight.life);
            nbt.insert("LifeTime", flight.lifetime);
        }
        nbt.insert("FireworksItem", self.item().to_nbt_tag_ref());
        nbt.insert("ShotAtAngle", i8::from(self.is_shot_at_angle()));
    }

    fn load_rocket(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        {
            let mut flight = self.flight.lock();
            flight.life = nbt.int_value("Life").unwrap_or(0);
            flight.lifetime = nbt.int_value("LifeTime").unwrap_or(0);
        }
        let item = nbt
            .compound("FireworksItem")
            .and_then(|item| ItemStack::from_borrowed_compound(&item))
            .unwrap_or_else(|| ItemStack::new(&vanilla_items::FIREWORK_ROCKET));
        self.entity_data.lock().id_fireworks_item.set(item);
        self.set_shot_at_angle(
            nbt.byte_value("ShotAtAngle")
                .is_some_and(|value| value != 0),
        );
    }

    fn projectile_on_hit_entity(&self, target: &SharedEntity, location: DVec3) {
        projectile::on_hit_entity(self, target, location);
        if let Some(world) = self.level() {
            self.explode(&world);
        }
    }

    fn projectile_horizontal_hurt_knockback_direction(
        &self,
        hurt_entity: &Living<'_>,
        _: &DamageSource,
    ) -> (f64, f64) {
        let delta = hurt_entity.position() - self.position();
        (delta.x, delta.z)
    }
}

impl ProjectileTable for FireworkRocketEntity {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        on_hit_entity: Self::projectile_on_hit_entity,
        on_hit_block: Self::projectile_on_hit_block,
        horizontal_hurt_knockback_direction: Self::projectile_horizontal_hurt_knockback_direction,
        ..ProjectileProps::new()
    };
}

/// The velocity a rocket gives a gliding entity looking along `look_angle`.
fn elytra_boosted_velocity(movement: DVec3, look_angle: DVec3) -> DVec3 {
    movement
        + look_angle * elytra_boost::POWER_ADD
        + (look_angle * elytra_boost::TARGET_SPEED - movement) * elytra_boost::VELOCITY_BLEND
}

#[cfg(test)]
mod tests;
