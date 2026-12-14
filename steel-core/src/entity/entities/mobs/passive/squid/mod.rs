//! Vanilla `Squid`, an `AgeableWaterCreature`, and shared squid layer for `GlowSquid`.

mod goals;

use std::f32::consts::{PI, TAU};
use std::f64::consts::TAU as TAU_F64;
use std::sync::Arc;

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_math::{DEGREE_90, RAD_TO_DEG, trig, vector};
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::entity_data::ParticleData;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::fluid::FluidStateExt as _;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::SquidEntityData;
use steel_registry::vanilla_mob_effects::LEVITATION;
use steel_registry::{
    sound_events, vanilla_blocks, vanilla_damage_types, vanilla_entities, vanilla_particle_types,
};
use steel_utils::entity_events::EntityStatus;
use steel_utils::locks::SyncMutex;
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::entity::EntityTable;
use crate::entity::LivingTable;
use crate::entity::MobTable;
use crate::entity::ageable::{self, Age, AgeableProps, AgeableTable};
use crate::entity::ai::path::PathType;
use crate::entity::component::{Component, Components as _, Has};
use crate::entity::damage::DamageSource;
use crate::entity::living_entity;
use crate::entity::mob;
use crate::entity::prelude::*;
use crate::entity::{
    Entity, EntityBase, EntityMovementEmission, EntityProps, LivingEntityBase, LivingProps,
    MobBase, MobProps, SharedEntity, SpawnRule, horizontal_distance, next_entity_id,
};
use crate::physics::{MoveResult, MoverType};
use crate::world::World;
use goals::{SquidFleeGoal, SquidRandomMovementGoal};

const MOVEMENT_THRESHOLD_SQR: f64 = 1.0e-5_f32 as f64;
const MAX_AIR_SUPPLY: i32 = 300;
/// The share of a stroke after which the tentacles push the squid.
const STROKE_PUSH_START: f32 = 0.75;
const STROKE_SPEED_ROLL_CHANCE: i32 = 10;
const WATER_DRAG: f64 = 0.9;

mod ink {
    pub const PARTICLE_COUNT: u32 = 30;
    pub const ADULT_POSITION_SCALE: f32 = 0.3;
    pub const BABY_POSITION_SCALE: f32 = 0.1;
    /// Width of the random horizontal spread of each ink particle's direction.
    pub const DIRECTION_SPREAD: f64 = 0.6;
}

struct SwimmingState {
    x_body_rot: f32,
    x_body_rot_o: f32,
    movement_vector: DVec3,
    tentacle_speed: f32,
    tentacle_movement: f32,
}

/// A squid's swimming component, shared by `Squid` and `GlowSquid`.
pub(crate) struct SquidSwimming {
    state: SyncMutex<SwimmingState>,
}

// SAFETY: Key is unique to `SquidSwimming` in the `steel:` namespace.
unsafe impl DowncastType for SquidSwimming {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:squid_swimming");
}

impl SquidSwimming {
    pub(crate) fn new() -> Self {
        Self {
            state: SyncMutex::new(SwimmingState {
                x_body_rot: 0.0,
                x_body_rot_o: 0.0,
                movement_vector: DVec3::ZERO,
                tentacle_speed: 1.0 / (rand::random::<f32>() + 1.0) * 0.2,
                tentacle_movement: 0.0,
            }),
        }
    }

    pub(super) fn has_movement_vector(&self) -> bool {
        self.state.lock().movement_vector.length_squared() > MOVEMENT_THRESHOLD_SQR
    }

    pub(super) fn set_movement_vector(&self, movement_vector: DVec3) {
        self.state.lock().movement_vector = movement_vector;
    }
}

impl Component for SquidSwimming {
    fn save(&self, _owner: &dyn Entity, _nbt: &mut NbtCompound) {}

    fn load(&self, _owner: &dyn Entity, _nbt: BorrowedNbtCompoundView<'_, '_>) {}
}

/// Shared squid layer behavior for `Squid` and subclasses (`GlowSquid`).
pub(crate) trait Squid:
    ageable::Parts + Has<SquidSwimming> + EntityTable<Layer: IsA<SquidLayer>>
{
    fn ink_particle(&self) -> ParticleData {
        ParticleData::simple(&vanilla_particle_types::SQUID_INK)
    }

    fn squirt_sound(&self) -> SoundEventRef {
        &sound_events::ENTITY_SQUID_SQUIRT
    }
}

/// `Squid`'s constructor chain: its goals, then its own water malus.
pub(crate) fn construct(mob_base: &MobBase) {
    let goal_selector = mob_base.goal_selector();
    goal_selector.add_goal(0, SquidRandomMovementGoal);
    goal_selector.add_goal(1, SquidFleeGoal::new());
    mob_base
        .pathfinding_malus()
        .lock()
        .set(PathType::Water, 0.0);
}

/// `AgeableWaterCreature.baseTick` around `super.baseTick()`: squids drown on land.
pub(crate) fn base_tick<E: Squid>(squid: &E) {
    let air_supply = squid.air_supply();
    mob::base_tick(squid);
    if squid.is_alive() && !squid.is_in_water() {
        squid.set_air_supply(air_supply - 1);
        if squid.living().should_take_drowning_damage() {
            squid.set_air_supply(0);
            if let Some(world) = squid.level() {
                let drown = DamageSource::environment(&vanilla_damage_types::DROWN);
                squid.hurt(&world, &drown, 2.0);
            }
        }
    } else {
        squid.set_air_supply(MAX_AIR_SUPPLY);
    }
}

/// `Squid.hurtServer` after `super`: a squid hurt by a mob squirts ink.
pub(crate) fn hurt<E: Squid>(squid: &E, world: &World, source: &DamageSource, amount: f32) -> bool {
    let hurt = living_entity::hurt(squid, world, source, amount);
    if hurt && squid.living().last_hurt_by_mob().is_some() {
        spawn_ink(squid);
        return true;
    }
    false
}

/// `Squid.rotateVector`: from squid-local space into world space.
fn rotate_vector<E: Squid>(squid: &E, local: DVec3) -> DVec3 {
    let x_rot = squid
        .get::<SquidSwimming>()
        .state
        .lock()
        .x_body_rot_o
        .to_radians();
    let y_rot = -squid
        .living()
        .living_rotation_state()
        .y_body_rot_o()
        .to_radians();
    vector::y_rot(vector::x_rot(local, x_rot), y_rot)
}

fn spawn_ink<E: Squid>(squid: &E) {
    let Some(world) = squid.level() else {
        return;
    };
    squid.living().make_sound(Some(squid.squirt_sound()));

    let position = squid.position() + rotate_vector(squid, DVec3::new(0.0, -1.0, 0.0));
    let particle_position = position + DVec3::new(0.0, 0.5, 0.0);
    let particle = squid.ink_particle();
    let position_scale = if squid.living().is_baby() {
        ink::BABY_POSITION_SCALE
    } else {
        ink::ADULT_POSITION_SCALE
    };
    for _ in 0..ink::PARTICLE_COUNT {
        let direction = rotate_vector(
            squid,
            DVec3::new(
                f64::from(rand::random::<f32>()) * ink::DIRECTION_SPREAD
                    - ink::DIRECTION_SPREAD / 2.0,
                -1.0,
                f64::from(rand::random::<f32>()) * ink::DIRECTION_SPREAD
                    - ink::DIRECTION_SPREAD / 2.0,
            ),
        );

        let speed = direction * f64::from(position_scale + rand::random::<f32>() * 2.0);
        world.send_particles(particle.clone(), particle_position, 0, speed, 0.1);
    }
}

/// `Squid.aiStep` after `super`: strokes its tentacles, swims along its
/// movement vector in water and sinks outside it, and turns to face its
/// movement.
fn swim<E: Squid>(squid: &E) {
    let (tentacle_movement, movement_vector, stroke_ended) = {
        let mut swimming = squid.get::<SquidSwimming>().state.lock();
        swimming.x_body_rot_o = swimming.x_body_rot;
        swimming.tentacle_movement += swimming.tentacle_speed;

        let stroke_ended = f64::from(swimming.tentacle_movement) > TAU_F64;
        if stroke_ended {
            swimming.tentacle_movement -= TAU;
            if rand::random_range(0..STROKE_SPEED_ROLL_CHANCE) == 0 {
                swimming.tentacle_speed = 1.0 / (rand::random::<f32>() + 1.0) * 0.2;
            }
        }

        (
            swimming.tentacle_movement,
            swimming.movement_vector,
            stroke_ended,
        )
    };

    if stroke_ended {
        squid.broadcast_entity_event(EntityStatus::SquidAnimSynch);
    }

    if squid.is_in_water() {
        // VANILLA CLIENT-LOCAL: the tentacle angle and rotate speed.
        if tentacle_movement < PI {
            if tentacle_movement / PI > STROKE_PUSH_START {
                squid.set_velocity(movement_vector);
            }
        } else {
            squid.set_velocity(squid.velocity() * WATER_DRAG);
        }

        let movement = squid.velocity();
        let living = squid.living();
        let y_body_rot = living.y_body_rot();
        let y_body_rot = y_body_rot
            + (-(trig::atan2(movement.x, movement.z) as f32) * RAD_TO_DEG - y_body_rot) * 0.1;
        living.set_y_body_rot(y_body_rot);
        squid.base().set_y_rot(y_body_rot);

        let horizontal = horizontal_distance(movement);
        let mut swimming = squid.get::<SquidSwimming>().state.lock();

        swimming.x_body_rot += (-(trig::atan2(horizontal, movement.y) as f32) * RAD_TO_DEG
            - swimming.x_body_rot)
            * 0.1;
    } else {
        let y = match squid.living().mob_effect(LEVITATION) {
            Some(levitation) => 0.05 * f64::from(levitation.amplifier() + 1),
            None => squid.velocity().y - squid.gravity(),
        };
        squid.set_velocity(DVec3::new(0.0, y * f64::from(squid.air_drag()), 0.0));
        let mut swimming = squid.get::<SquidSwimming>().state.lock();
        swimming.x_body_rot += (-DEGREE_90 - swimming.x_body_rot) * 0.02;
    }
}

/// `Squid`'s [`LivingProps::ai_step`].
pub(crate) fn ai_step<E: Squid>(squid: &E) -> Option<MoveResult> {
    let movement = ageable::ai_step(squid);
    swim(squid);
    movement
}

/// `Squid`'s entity properties preset.
#[must_use]
pub(crate) const fn entity_props<E: Squid>() -> EntityProps<E, SquidLayer> {
    EntityProps {
        default_gravity: |_| 0.08,
        movement_emission: |_| EntityMovementEmission::Events,
        // `AgeableWaterCreature.isPushedByFluid`.
        is_pushed_by_fluid: |_| false,
        base_tick: base_tick::<E>,
        hurt: hurt::<E>,
        ..ageable::entity_props().inherited()
    }
}

/// `Squid`'s mob properties preset.
#[must_use]
pub(crate) const fn mob_props<E: Squid>() -> MobProps<E, SquidLayer> {
    MobProps {
        ambient_sound: |_| Some(&sound_events::ENTITY_SQUID_AMBIENT),
        // `AgeableWaterCreature.getAmbientSoundInterval`.
        ambient_sound_interval: |_| 120,
        // Squids, unlike other water creatures, can be leashed.
        mob_can_be_leashed: |_| true,
        ..ageable::mob_props().inherited()
    }
}

/// `Squid`'s living properties preset.
#[must_use]
pub(crate) const fn living_props<E: Squid>() -> LivingProps<E, SquidLayer> {
    LivingProps {
        sound_volume: |_| 0.4,
        hurt_sound: |_, _| Some(&sound_events::ENTITY_SQUID_HURT),
        death_sound: |_| Some(&sound_events::ENTITY_SQUID_DEATH),
        ai_step: ai_step::<E>,
        // `Squid.travel` moves without `super`'s physics.
        travel: |squid, _| squid.move_entity(MoverType::SelfMovement, squid.velocity()),
        // `AgeableWaterCreature.getBaseExperienceReward`, which replaces `Mob`'s.
        base_experience_reward: |_| 1 + rand::random_range(0..3),
        ..ageable::living_props().inherited()
    }
}

/// `Squid`'s ageable properties preset.
#[must_use]
pub(crate) const fn ageable_props<E: Squid>() -> AgeableProps<E, SquidLayer> {
    AgeableProps::new().inherited()
}

/// A squid.
// TODO: `AgeableWaterCreature.checkSpawnObstruction` (`isUnobstructed`)
// once `Mob.checkSpawnObstruction` is a mob property.
#[entity_behavior(class = "Squid", spawn_rule)]
#[derive(Entity)]
pub struct SquidEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    age: Age,
    #[entity(component)]
    swimming: SquidSwimming,
    entity_data: SyncMutex<SquidEntityData>,
}

impl FromEntityBase for SquidEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = SquidEntityData::new();
        let living_base = LivingEntityBase::new(entity_type, &mut entity_data);
        Self {
            base,
            entity_type,
            living_base,
            mob_base: MobBase::new(construct),
            age: Age::new(),
            swimming: SquidSwimming::new(),
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl Squid for SquidEntity {}

impl EntityTable for SquidEntity {
    type Layer = SquidLayer;
    const ENTITY: EntityProps<Self> = entity_props();
}

impl AgeableTable for SquidEntity {
    const AGEABLE: AgeableProps<Self> = AgeableProps {
        breed_offspring: |parent, world, _| {
            let squid: SharedEntity = SquidEntity::new(
                &vanilla_entities::SQUID,
                next_entity_id(),
                parent.position(),
                Arc::downgrade(world),
            );
            Some(squid)
        },
        ..ageable_props()
    };
}

impl SquidEntity {
    /// Vanilla `SpawnPlacements` predicate:
    /// `AgeableWaterCreature.checkSurfaceAgeableWaterCreatureSpawnRules`.
    pub(crate) const SPAWN_RULE: SpawnRule = |_, level, _, pos, _| {
        let sea_level = level.sea_level();
        (sea_level - 13..=sea_level).contains(&pos.y())
            && level
                .get_block_state(pos.below())
                .get_fluid_state()
                .is_water()
            && level.get_block_state(pos.above()).get_block() == &vanilla_blocks::WATER
    };
}

impl MobTable for SquidEntity {
    const MOB: MobProps<Self> = mob_props();
}

impl LivingTable for SquidEntity {
    const LIVING: LivingProps<Self> = living_props();
}

#[cfg(test)]
mod tests;
