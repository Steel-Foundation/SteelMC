//! Vanilla `Bat`: rests on cave ceilings and flutters through the dark.

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_math::trig;
use steel_math::{DEGREE_90, wrap_degrees};
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::vanilla_entity_data::BatEntityData;
use steel_registry::{level_events, sound_events};
use steel_utils::BlockPos;
use steel_utils::java::signum;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::random::Random as _;

use crate::chunk::heightmap::HeightmapType;
use crate::entity::DamageSource;
use crate::entity::EntityTable;
use crate::entity::LivingTable;
use crate::entity::MobTable;
use crate::entity::ai::targeting::{TargetingConditions, UNBOUNDED_PLAYER_SEARCH_DISTANCE};
use crate::entity::living_entity;
use crate::entity::mob;
use crate::entity::prelude::*;
use crate::entity::{
    EntityBase, EntityMovementEmission, EntityProps, LivingEntityBase, LivingProps,
    LivingTravelInput, Mob, MobBase, MobProps, SpawnRule,
};
use crate::world::{LevelReader, World, is_redstone_conductor};

const FLAG_RESTING: i8 = 1;

mod resting {
    pub const TARGETING_RANGE: f64 = 4.0;
    pub const YAW_ROLL_CHANCE: i32 = 200;
    pub const SETTLE_CHANCE: i32 = 100;
    pub const AMBIENT_SOUND_CHANCE: i32 = 4;
}

mod flight {
    pub const FLAP_INTERVAL_TICKS: i32 = 10;
    pub const AIRBORNE_Y_DRAG: f64 = 0.6;
    pub const RETARGET_CHANCE: i32 = 30;
    pub const TARGET_HORIZONTAL_RANGE: i32 = 7;
    pub const TARGET_VERTICAL_RANGE: i32 = 6;
    pub const TARGET_VERTICAL_OFFSET: f64 = 2.0;
    pub const TARGET_RECENTER_DISTANCE: f64 = 2.0;
    pub const STEER_TARGET_XZ: f64 = 0.5;
    pub const STEER_TARGET_Y: f32 = 0.7;
    pub const STEER_STEP: f32 = 0.1;
    pub const FORWARD_INPUT: f32 = 0.5;
}

/// A bat.
#[entity_behavior(class = "Bat", spawn_rule)]
#[derive(Entity)]
#[entity(save = Self::save_flags, load = Self::load_flags)]
pub struct BatEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    target_position: SyncMutex<Option<BlockPos>>,
    entity_data: SyncMutex<BatEntityData>,
}

impl FromEntityBase for BatEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = BatEntityData::new();
        let living_base = LivingEntityBase::new(entity_type, &mut entity_data);
        entity_data.id_flags.set(FLAG_RESTING);
        Self {
            base,
            entity_type,
            living_base,
            mob_base: MobBase::new(|_| {}),
            target_position: SyncMutex::new(None),
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl EntityTable for BatEntity {
    type Layer = MobLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        movement_emission: |_| EntityMovementEmission::Events,
        is_flapping: |bat| !bat.is_resting() && bat.tick_count() % flight::FLAP_INTERVAL_TICKS == 0,
        is_pushable: |_| false,
        uses_default_push: |_| false,
        is_ignoring_block_triggers: |_| true,
        push_entity: |_, _| {},
        tick: Self::entity_tick,
        // `Bat.checkFallDamage` does nothing.
        check_fall_damage: |_, _, _, _, _, _| {},
        hurt: Self::entity_hurt,
        ..mob::entity_props()
    };
}

impl BatEntity {
    fn entity_tick(&self) {
        mob::tick(self);
        self.tick_hang();
    }

    /// `Bat.hurtServer` before `super`: invulnerable bats ignore the hit;
    /// others wake up.
    fn entity_hurt(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        if self.living().is_invulnerable_to(world, source) {
            return false;
        }
        if self.is_resting() {
            self.set_resting(false);
        }
        living_entity::hurt(self, world, source, amount)
    }

    /// `Bat.checkBatSpawnRules`: below the surface, in the dark, on blocks
    /// bats spawn on.
    pub(crate) const SPAWN_RULE: SpawnRule = |entity_type, level, spawn_reason, pos, random| {
        if pos.y() >= LevelReader::height_at(level, HeightmapType::WorldSurface, pos.x(), pos.z())
            || random.next_bool()
            || i32::from(level.max_local_raw_brightness(pos, level.sky_darkening()))
                > random.next_i32_bounded(4)
        {
            return false;
        }
        level
            .get_block_state(pos.below())
            .get_block()
            .has_tag(BlockTag::BATS_SPAWNABLE_ON)
            && Mob::check_mob_spawn_rules(entity_type, level, spawn_reason, pos)
    };

    /// Whether the bat hangs from a ceiling.
    #[must_use]
    pub fn is_resting(&self) -> bool {
        (self.entity_data.lock().id_flags.get() & FLAG_RESTING) != 0
    }

    /// Hangs the bat from the ceiling or lets it fly.
    pub fn set_resting(&self, resting: bool) {
        let mut data = self.entity_data.lock();
        let flags = *data.id_flags.get();
        data.id_flags.set(if resting {
            flags | FLAG_RESTING
        } else {
            flags & !FLAG_RESTING
        });
    }

    /// `Bat.tick` after `super.tick()`: a resting bat hangs still under its
    /// block; a flying one loses most of its vertical speed.
    fn tick_hang(&self) {
        if self.is_resting() {
            self.set_velocity(DVec3::ZERO);
            let height = f64::from(self.base().dimensions().height);
            let current = self.position();
            let hanging = DVec3::new(current.x, current.y.floor() + 1.0 - height, current.z);
            if hanging != current
                && let Err(error) = self.try_set_position(hanging)
            {
                log::debug!("bat {} failed to hang: {error}", self.id());
            }
        } else {
            let velocity = self.velocity();
            self.set_velocity(DVec3::new(
                velocity.x,
                velocity.y * flight::AIRBORNE_Y_DRAG,
                velocity.z,
            ));
        }
    }

    /// `Bat.customServerAiStep`.
    fn fly(&self) {
        let Some(world) = self.level() else {
            return;
        };
        let pos = self.block_position();
        let above = pos.above();
        if self.is_resting() {
            self.tick_resting(&world, pos, above);
        } else {
            self.tick_flying(&world, above);
        }
    }

    /// A resting bat looks around and takes off when its ceiling is gone or
    /// a player comes close.
    fn tick_resting(&self, world: &World, pos: BlockPos, above: BlockPos) {
        if is_redstone_conductor(world, world.get_block_state(above), pos) {
            if rand::random_range(0..resting::YAW_ROLL_CHANCE) == 0 {
                self.set_y_head_rot(rand::random_range(0..360) as f32);
            }
            let conditions = TargetingConditions::for_non_combat().range(resting::TARGETING_RANGE);
            let living = self.living();
            let player_near = world
                .nearest_player(
                    self.position(),
                    UNBOUNDED_PLAYER_SEARCH_DISTANCE,
                    |player| conditions.test(world, Some(&living), &player.living()),
                )
                .is_some();

            if !player_near {
                return;
            }
        }
        self.set_resting(false);
        if !self.is_silent() {
            world.level_event(level_events::SOUND_BAT_LIFTOFF, pos, 0, None);
        }
    }

    /// A flying bat steers toward a random nearby air block and sometimes
    /// settles under a ceiling.
    fn tick_flying(&self, world: &World, above: BlockPos) {
        let mut target = *self.target_position.lock();
        if target.is_some_and(|target| {
            !world.get_block_state(target).is_air() || target.y() <= world.get_min_y()
        }) {
            target = None;
        }
        if target.is_none()
            || rand::random_range(0..flight::RETARGET_CHANCE) == 0
            || target.is_some_and(|target| {
                target.closer_to_center_than(self.position(), flight::TARGET_RECENTER_DISTANCE)
            })
        {
            target = Some(self.random_target_position());
        }
        *self.target_position.lock() = target;
        let Some(target) = target else {
            return;
        };

        let position = self.position();
        let delta = DVec3::new(
            f64::from(target.x()) + 0.5 - position.x,
            f64::from(target.y()) + 0.1 - position.y,
            f64::from(target.z()) + 0.5 - position.z,
        );
        let movement = self.velocity();
        let new_movement = movement
            + DVec3::new(
                (signum(delta.x) * flight::STEER_TARGET_XZ - movement.x)
                    * f64::from(flight::STEER_STEP),
                (signum(delta.y) * f64::from(flight::STEER_TARGET_Y) - movement.y)
                    * f64::from(flight::STEER_STEP),
                (signum(delta.z) * flight::STEER_TARGET_XZ - movement.z)
                    * f64::from(flight::STEER_STEP),
            );
        self.set_velocity(new_movement);

        let y_rot = trig::atan2_degrees(new_movement.z, new_movement.x) - DEGREE_90;
        let yaw = self.rotation().0;
        let rot_diff = wrap_degrees(y_rot - yaw);
        let living = self.living();
        let input = living.travel_input();
        living.set_travel_input(LivingTravelInput::new(
            input.sideways(),
            input.vertical(),
            flight::FORWARD_INPUT,
        ));

        self.base().set_y_rot(yaw + rot_diff);

        if rand::random_range(0..resting::SETTLE_CHANCE) == 0
            && is_redstone_conductor(world, world.get_block_state(above), above)
        {
            self.set_resting(true);
        }
    }

    fn random_target_position(&self) -> BlockPos {
        let position = self.position();
        BlockPos::containing(
            position.x + f64::from(rand::random_range(0..flight::TARGET_HORIZONTAL_RANGE))
                - f64::from(rand::random_range(0..flight::TARGET_HORIZONTAL_RANGE)),
            position.y + f64::from(rand::random_range(0..flight::TARGET_VERTICAL_RANGE))
                - flight::TARGET_VERTICAL_OFFSET,
            position.z + f64::from(rand::random_range(0..flight::TARGET_HORIZONTAL_RANGE))
                - f64::from(rand::random_range(0..flight::TARGET_HORIZONTAL_RANGE)),
        )
    }

    fn save_flags(&self, nbt: &mut NbtCompound) {
        nbt.insert("BatFlags", *self.entity_data.lock().id_flags.get());
    }

    fn load_flags(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.entity_data
            .lock()
            .id_flags
            .set(nbt.byte_value("BatFlags").unwrap_or(0));
    }

    fn mob_ambient_sound(&self) -> Option<SoundEventRef> {
        if self.is_resting() && rand::random_range(0..resting::AMBIENT_SOUND_CHANCE) != 0 {
            None
        } else {
            Some(&sound_events::ENTITY_BAT_AMBIENT)
        }
    }

    fn mob_custom_server_ai_step(&self) {
        mob::custom_server_ai_step(self);
        self.fly();
    }
}

impl MobTable for BatEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: Self::mob_ambient_sound,
        // `AmbientCreature.canBeLeashed`.
        mob_can_be_leashed: |_| false,
        custom_server_ai_step: Self::mob_custom_server_ai_step,
        ..MobProps::new()
    };
}

impl LivingTable for BatEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        sound_volume: |_| 0.1,
        hurt_sound: |_, _| Some(&sound_events::ENTITY_BAT_HURT),
        death_sound: |_| Some(&sound_events::ENTITY_BAT_DEATH),
        push_entities: |_| {},
        // `Bat.getVoicePitch`: `super`'s pitch lowered.
        voice_pitch: |bat| living_entity::voice_pitch(bat) * 0.95,
        ..mob::living_props()
    };
}

#[cfg(test)]
mod tests {

    use std::sync::Weak;

    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use super::*;
    use crate::entity::leash::Leashable;
    use crate::test_support::load_additional;

    #[test]
    fn bat_starts_resting_and_saves_its_flags() {
        init_vanilla_registry();
        let bat = BatEntity::new(&vanilla_entities::BAT, 1, DVec3::ZERO, Weak::new());
        assert!(bat.is_resting());
        assert!(
            !bat.cast::<dyn Leashable>()
                .is_some_and(Leashable::can_be_leashed)
        );

        bat.set_resting(false);
        let mut nbt = NbtCompound::new();
        bat.save_additional(&mut nbt);
        assert_eq!(nbt.byte("BatFlags"), Some(0));

        let loaded = BatEntity::new(&vanilla_entities::BAT, 2, DVec3::ZERO, Weak::new());
        load_additional(&*loaded, &nbt);
        assert!(!loaded.is_resting());
    }

    #[test]
    fn bat_flaps_every_ten_ticks_while_flying() {
        init_vanilla_registry();
        let bat = BatEntity::new(&vanilla_entities::BAT, 1, DVec3::ZERO, Weak::new());
        assert!(!bat.is_flapping(), "resting bats never flap");

        bat.set_resting(false);
        assert!(bat.is_flapping());
        bat.advance_tick_count();
        assert!(!bat.is_flapping());
    }
}
