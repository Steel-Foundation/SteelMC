//! Vanilla `Squid`, an `AgeableWaterCreature`.

mod goals;

use std::f32::consts::{PI, TAU};
use std::f64::consts::TAU as TAU_F64;
use std::sync::Arc;

use glam::DVec3;

use steel_macros::entity_behavior;
use steel_math::{DEGREE_90, RAD_TO_DEG, trig, vector};
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::entity_data::ParticleData;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::fluid::FluidStateExt as _;
use steel_registry::vanilla_entity_data::SquidEntityData;
use steel_registry::vanilla_mob_effects::LEVITATION;
use steel_registry::{
    sound_events, vanilla_blocks, vanilla_damage_types, vanilla_entities, vanilla_particle_types,
};
use steel_utils::entity_events::EntityStatus;
use steel_utils::locks::SyncMutex;

use crate::entity::EntityTable;
use crate::entity::LivingTable;
use crate::entity::MobTable;
use crate::entity::ageable::{self, Age, AgeableProps, AgeableTable};
use crate::entity::ai::path::PathType;
use crate::entity::damage::DamageSource;
use crate::entity::living_entity;
use crate::entity::mob::{self};
use crate::entity::prelude::*;
use crate::entity::{
    EntityBase, EntityMovementEmission, EntityProps, LivingEntityBase, LivingProps, MobBase,
    MobProps, SharedEntity, SpawnRule, horizontal_distance, next_entity_id,
};
use crate::physics::MoveResult;
use crate::physics::MoverType;
use crate::world::{LevelReader, World};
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

/// The squid's swimming state.
struct Swimming {
    x_body_rot: f32,
    x_body_rot_o: f32,
    movement_vector: DVec3,
    tentacle_speed: f32,
    tentacle_movement: f32,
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
    swimming: SyncMutex<Swimming>,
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
            mob_base: MobBase::new(Self::construct),
            age: Age::new(),
            swimming: SyncMutex::new(Swimming {
                x_body_rot: 0.0,
                x_body_rot_o: 0.0,
                movement_vector: DVec3::ZERO,
                tentacle_speed: 1.0 / (rand::random::<f32>() + 1.0) * 0.2,
                tentacle_movement: 0.0,
            }),
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl EntityTable for SquidEntity {
    type Layer = AgeableLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        default_gravity: |_| 0.08,
        movement_emission: |_| EntityMovementEmission::Events,
        // `AgeableWaterCreature.isPushedByFluid`.
        is_pushed_by_fluid: |_| false,
        base_tick: Self::water_creature_base_tick,
        hurt: Self::entity_hurt,
        ..ageable::entity_props()
    };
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
        ..AgeableProps::new()
    };
}

impl SquidEntity {
    /// `Squid.hurtServer` after `super`: a squid hurt by a mob squirts ink.
    fn entity_hurt(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        let hurt = living_entity::hurt(self, world, source, amount);
        if hurt && self.living().last_hurt_by_mob().is_some() {
            self.spawn_ink();
            return true;
        }
        false
    }

    /// Vanilla `SpawnPlacements` predicate:
    /// `AgeableWaterCreature.checkSurfaceAgeableWaterCreatureSpawnRules`.
    pub(crate) const SPAWN_RULE: SpawnRule = |_, level, _, pos, _| {
        let sea_level = LevelReader::sea_level(level);
        (sea_level - 13..=sea_level).contains(&pos.y())
            && level
                .get_block_state(pos.below())
                .get_fluid_state()
                .is_water()
            && level.get_block_state(pos.above()).get_block() == &vanilla_blocks::WATER
    };

    /// `Squid`'s constructor chain: its goals, then its own water malus.
    fn construct(mob_base: &MobBase) {
        Self::register_goals(mob_base);
        mob_base
            .pathfinding_malus()
            .lock()
            .set(PathType::Water, 0.0);
    }

    fn register_goals(mob_base: &MobBase) {
        let goal_selector = mob_base.goal_selector();
        goal_selector.add_goal(0, SquidRandomMovementGoal);
        goal_selector.add_goal(1, SquidFleeGoal::new());
    }

    /// Whether the squid is set to move somewhere.
    fn has_movement_vector(&self) -> bool {
        self.swimming.lock().movement_vector.length_squared() > MOVEMENT_THRESHOLD_SQR
    }

    fn set_movement_vector(&self, movement_vector: DVec3) {
        self.swimming.lock().movement_vector = movement_vector;
    }

    /// `AgeableWaterCreature.baseTick` around `super.baseTick()`: squids
    /// drown on land.
    fn water_creature_base_tick(&self) {
        let air_supply = self.air_supply();
        mob::base_tick(self);
        if self.is_alive() && !self.is_in_water() {
            self.set_air_supply(air_supply - 1);
            if self.living().should_take_drowning_damage() {
                self.set_air_supply(0);
                if let Some(world) = self.level() {
                    let drown = DamageSource::environment(&vanilla_damage_types::DROWN);
                    self.hurt(&world, &drown, 2.0);
                }
            }
        } else {
            self.set_air_supply(MAX_AIR_SUPPLY);
        }
    }

    /// `Squid.rotateVector`: from squid-local space into world space.
    fn rotate_vector(&self, local: DVec3) -> DVec3 {
        let x_rot = self.swimming.lock().x_body_rot_o.to_radians();
        let y_rot = -self
            .living()
            .living_rotation_state()
            .y_body_rot_o()
            .to_radians();
        vector::y_rot(vector::x_rot(local, x_rot), y_rot)
    }

    fn spawn_ink(&self) {
        let Some(world) = self.level() else {
            return;
        };
        self.living()
            .make_sound(Some(&sound_events::ENTITY_SQUID_SQUIRT));

        let position = self.position() + self.rotate_vector(DVec3::new(0.0, -1.0, 0.0));
        let particle_position = position + DVec3::new(0.0, 0.5, 0.0);
        let particle = ParticleData::simple(&vanilla_particle_types::SQUID_INK);
        let position_scale = if self.living().is_baby() {
            ink::BABY_POSITION_SCALE
        } else {
            ink::ADULT_POSITION_SCALE
        };
        for _ in 0..ink::PARTICLE_COUNT {
            let direction = self.rotate_vector(DVec3::new(
                f64::from(rand::random::<f32>()) * ink::DIRECTION_SPREAD
                    - ink::DIRECTION_SPREAD / 2.0,
                -1.0,
                f64::from(rand::random::<f32>()) * ink::DIRECTION_SPREAD
                    - ink::DIRECTION_SPREAD / 2.0,
            ));

            let speed = direction * f64::from(position_scale + rand::random::<f32>() * 2.0);
            world.send_particles(particle.clone(), particle_position, 0, speed, 0.1);
        }
    }

    /// `Squid.aiStep` after `super`: strokes its tentacles, swims along its
    /// movement vector in water and sinks outside it, and turns to face its
    /// movement.
    fn swim(&self) {
        let (tentacle_movement, movement_vector, stroke_ended) = {
            let mut swimming = self.swimming.lock();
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
            self.broadcast_entity_event(EntityStatus::SquidAnimSynch);
        }

        if self.is_in_water() {
            // VANILLA CLIENT-LOCAL: the tentacle angle and rotate speed.
            if tentacle_movement < PI {
                if tentacle_movement / PI > STROKE_PUSH_START {
                    self.set_velocity(movement_vector);
                }
            } else {
                self.set_velocity(self.velocity() * WATER_DRAG);
            }

            let movement = self.velocity();
            let living = self.living();
            let y_body_rot = living.y_body_rot();
            let y_body_rot = y_body_rot
                + (-(trig::atan2(movement.x, movement.z) as f32) * RAD_TO_DEG - y_body_rot) * 0.1;
            living.set_y_body_rot(y_body_rot);
            self.base().set_y_rot(y_body_rot);

            let horizontal = horizontal_distance(movement);
            let mut swimming = self.swimming.lock();

            swimming.x_body_rot += (-(trig::atan2(horizontal, movement.y) as f32) * RAD_TO_DEG
                - swimming.x_body_rot)
                * 0.1;
        } else {
            let y = match self.living().mob_effect(LEVITATION) {
                Some(levitation) => 0.05 * f64::from(levitation.amplifier() + 1),
                None => self.velocity().y - self.gravity(),
            };
            self.set_velocity(DVec3::new(0.0, y * f64::from(self.air_drag()), 0.0));
            let mut swimming = self.swimming.lock();
            swimming.x_body_rot += (-DEGREE_90 - swimming.x_body_rot) * 0.02;
        }
    }

    fn living_ai_step(&self) -> Option<MoveResult> {
        let movement = ageable::ai_step(self);
        self.swim();
        movement
    }
}

impl MobTable for SquidEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: |_| Some(&sound_events::ENTITY_SQUID_AMBIENT),
        // `AgeableWaterCreature.getAmbientSoundInterval`.
        ambient_sound_interval: |_| 120,
        // Squids, unlike other water creatures, can be leashed.
        mob_can_be_leashed: |_| true,
        ..ageable::mob_props()
    };
}

impl LivingTable for SquidEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        sound_volume: |_| 0.4,
        hurt_sound: |_, _| Some(&sound_events::ENTITY_SQUID_HURT),
        death_sound: |_| Some(&sound_events::ENTITY_SQUID_DEATH),
        ai_step: Self::living_ai_step,
        // `Squid.travel` moves without `super`'s physics.
        travel: |squid, _| squid.move_entity(MoverType::SelfMovement, squid.velocity()),
        // `AgeableWaterCreature.getBaseExperienceReward`, which replaces `Mob`'s.
        base_experience_reward: |_| 1 + rand::random_range(0..3),
        ..ageable::living_props()
    };
}

#[cfg(test)]
mod tests;
