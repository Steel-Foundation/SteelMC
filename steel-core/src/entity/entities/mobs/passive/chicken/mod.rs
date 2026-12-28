//! Vanilla Chicken entity with variant + sound-variant parity, wing-flap
//! slow-fall, and periodic egg-laying behavior.

use std::sync::Arc;

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_registry::chicken_sound_variant::{
    ChickenAge, ChickenSoundVariantRef, ChickenSoundVariantRegistry,
};
use steel_registry::chicken_variant::{ChickenVariantRef, ChickenVariantRegistry};
use steel_registry::data_components::DataComponentMap;
use steel_registry::data_components::vanilla_components::{CHICKEN_SOUND_VARIANT, CHICKEN_VARIANT};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entity_data::ChickenEntityData;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{
    REGISTRY, RegistryReference, TaggedRegistryExt, sound_events, vanilla_game_events,
};
use steel_registry::{SoundVariantRegistry as _, SpawnVariantRegistry as _};
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{BlockPos, BlockStateId};

use crate::entity::EntityProps;
use crate::entity::EntitySpawnReason;
use crate::entity::EntityTable;
use crate::entity::Living;
use crate::entity::LivingTable;
use crate::entity::SpawnGroupData;
use crate::entity::ageable;
use crate::entity::ageable::{Age, AgeableProps, AgeableTable};
use crate::entity::ai::goal::{
    BreedGoal, FloatGoal, FollowParentGoal, LookAtPlayerGoal, PanicGoal, RandomLookAroundGoal,
    TemptGoal, WaterAvoidingRandomStrollGoal,
};
use crate::entity::ai::path::PathType;
use crate::entity::animal::{self, AnimalProps, AnimalTable, Breeding};
use crate::entity::entity;
use crate::entity::prelude::*;
use crate::entity::variant::{self, Variants};
use crate::entity::{
    Entity, EntityBase, LivingEntityBase, LivingProps, MobBase, MobProps, SpawnRule,
};
use crate::entity::{MobTable, RiderMove};
use crate::loot::vanilla_loot_tables;
use crate::physics::MoveResult;
use crate::world::{DifficultyInstance, World};
use crate::worldgen::spawn::finalize::{
    DEFAULT_AGEABLE_GROUP_DATA, Sample, SpawnGroupFactory, required_variant, variant_initializer,
    with_ageable_group,
};
use crate::worldgen::spawn::rules::WorldgenSpawnRule;

mod flapping {
    pub const AIR_GAIN: f32 = 4.0;
    pub const GROUND_LOSS: f32 = 1.0;
    pub const ADJUST_SCALE: f32 = 0.3;
    pub const STRENGTH_DECAY: f32 = 0.9;
    pub const ROTATION_SCALE: f32 = 2.0;
    pub const FALL_DRAG_Y: f64 = 0.6;
}

mod egg_lay {
    pub const MIN_DELAY_TICKS: i32 = 6000;
    pub const RANDOM_RANGE_TICKS: i32 = 6000;
    pub const SOUND_PITCH_JITTER: f32 = 0.2;
}

const JOCKEY_EXPERIENCE_REWARD: i32 = 10;

/// Runtime state unique to chickens: wing-flap animation, egg timer, and jockey flag.
#[derive(Debug, Clone, Copy)]
struct ChickenState {
    flap: f32,
    flap_speed: f32,
    o_flap: f32,
    o_flap_speed: f32,
    flapping: f32,
    next_flap: f32,
    egg_time: i32,
    is_chicken_jockey: bool,
}

impl ChickenState {
    const fn new() -> Self {
        Self {
            flap: 0.0,
            flap_speed: 0.0,
            o_flap: 0.0,
            o_flap_speed: 0.0,
            flapping: 1.0,
            next_flap: 1.0,
            egg_time: 0,
            is_chicken_jockey: false,
        }
    }
}

/// Vanilla chicken entity.
#[entity_behavior(class = "Chicken", spawn_rule)]
#[derive(Entity)]
#[entity(save = Self::save_chicken, load = Self::load_chicken)]
pub struct ChickenEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    age: Age,
    #[entity(component)]
    breeding: Breeding,
    state: SyncMutex<ChickenState>,
    entity_data: SyncMutex<ChickenEntityData>,
}

impl FromEntityBase for ChickenEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = ChickenEntityData::new();
        let living_base = LivingEntityBase::new(entity_type, &mut entity_data);
        let mob_base = MobBase::new(Self::construct);
        let mut state = ChickenState::new();
        state.egg_time = Self::roll_egg_lay_time();

        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            age: Age::new(),
            breeding: Breeding::new(),
            state: SyncMutex::new(state),
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl AgeableTable for ChickenEntity {
    const AGEABLE: AgeableProps<Self> = AgeableProps {
        breed_offspring: variant::breed_offspring::<Self>,
        ..animal::ageable_props()
    };
}

impl AnimalTable for ChickenEntity {
    const ANIMAL: AnimalProps<Self> = AnimalProps {
        is_food: |_, item_stack| Self::is_food(item_stack),
        ..AnimalProps::new()
    };
}

impl ChickenEntity {
    /// Vanilla `SpawnPlacements` predicate: `Animal.checkAnimalSpawnRules`.
    pub(crate) const SPAWN_RULE: SpawnRule = |entity_type, level, spawn_reason, pos, random| {
        animal::check_animal_spawn_rules(entity_type, level, spawn_reason, pos, random)
    };

    pub(crate) const WORLDGEN_SPAWN_RULE: WorldgenSpawnRule =
        WorldgenSpawnRule::new(|level, spawn_reason, pos| {
            animal::check_animal_spawn_placement(level, spawn_reason, pos)
        });

    pub(crate) const WORLDGEN_SPAWN_GROUP: SpawnGroupFactory = |run| {
        with_ageable_group(run, DEFAULT_AGEABLE_GROUP_DATA, (), |(), _, context| {
            let variant = REGISTRY
                .chicken_variants
                .select_spawn_variant(context.biome, context.random);
            let sound =
                required_variant(REGISTRY.chicken_sound_variants.pick_random(context.random));
            Sample::typed(variant_initializer(
                variant,
                sound,
                Self::set_variant,
                Self::set_sound_variant,
            ))
        });
    };

    /// `Mob`'s constructor registers goals before `Animal`'s sets its malus;
    /// `Chicken`'s then clears the water malus.
    fn construct(mob_base: &MobBase) {
        Self::register_goals(mob_base);
        animal::construct(mob_base);
        // Chickens do not avoid water.
        mob_base
            .pathfinding_malus()
            .lock()
            .set(PathType::Water, 0.0);
    }

    /// `Chicken.registerGoals`.
    fn register_goals(mob_base: &MobBase) {
        let goal_selector = mob_base.goal_selector();
        goal_selector.add_goal(0, FloatGoal::new(mob_base));
        goal_selector.add_goal(1, PanicGoal::new(1.4));
        goal_selector.add_goal(2, BreedGoal::new(1.0));
        goal_selector.add_goal(3, TemptGoal::new(1.0, Self::is_food, false));
        goal_selector.add_goal(4, FollowParentGoal::new(1.1));
        goal_selector.add_goal(5, WaterAvoidingRandomStrollGoal::new(1.0));
        goal_selector.add_goal(6, LookAtPlayerGoal::new(6.0));
        goal_selector.add_goal(7, RandomLookAroundGoal::new());
    }

    /// Returns the sound set for this chicken's current age (vanilla `Chicken.getSoundSet`).
    fn current_sound_set(&self) -> &'static ChickenAge {
        let sound_variant = self.sound_variant();
        if self.animal().is_baby() {
            &sound_variant.baby_sounds
        } else {
            &sound_variant.adult_sounds
        }
    }

    /// Returns whether an item stack matches the vanilla chicken food tag.
    #[must_use]
    pub fn is_food(item_stack: &ItemStack) -> bool {
        REGISTRY
            .items
            .is_in_tag(item_stack.item(), ItemTag::CHICKEN_FOOD)
    }

    /// Returns whether this chicken is currently ridden by a chicken jockey mob.
    #[must_use]
    pub fn is_chicken_jockey(&self) -> bool {
        self.state.lock().is_chicken_jockey
    }

    /// Sets whether this chicken is a chicken jockey mount.
    pub fn set_chicken_jockey(&self, is_chicken_jockey: bool) {
        self.state.lock().is_chicken_jockey = is_chicken_jockey;
    }

    /// Returns the remaining ticks before the next egg is laid.
    fn egg_time(&self) -> i32 {
        self.state.lock().egg_time
    }

    /// Sets the remaining ticks before the next egg is laid.
    fn set_egg_time(&self, egg_time: i32) {
        self.state.lock().egg_time = egg_time;
    }

    /// Rolls the vanilla randomized delay before the next egg lay.
    fn roll_egg_lay_time() -> i32 {
        egg_lay::MIN_DELAY_TICKS + rand::random_range(0..egg_lay::RANDOM_RANGE_TICKS)
    }

    /// Runs vanilla `Chicken.aiStep` wing-flap and slow-fall side effects.
    fn tick_flapping(&self) {
        let on_ground = self.on_ground();
        let velocity = self.velocity();

        {
            let mut state = self.state.lock();
            state.o_flap = state.flap;
            state.o_flap_speed = state.flap_speed;
            let adjustment = if on_ground {
                -flapping::GROUND_LOSS
            } else {
                flapping::AIR_GAIN
            };
            state.flap_speed =
                (state.flap_speed + adjustment * flapping::ADJUST_SCALE).clamp(0.0, 1.0);
            if !on_ground && state.flapping < 1.0 {
                state.flapping = 1.0;
            }
            state.flapping *= flapping::STRENGTH_DECAY;
            state.flap += state.flapping * flapping::ROTATION_SCALE;
        }

        if !on_ground && velocity.y < 0.0 {
            self.set_velocity(DVec3::new(
                velocity.x,
                velocity.y * flapping::FALL_DRAG_Y,
                velocity.z,
            ));
        }
    }

    /// Runs vanilla `Chicken.aiStep` egg-laying side effects.
    fn tick_egg_laying(&self) {
        if self.level().is_none() || !self.is_alive() || self.animal().is_baby() {
            return;
        }

        let should_lay_egg = {
            let mut state = self.state.lock();
            // Vanilla gates egg laying on `!isChickenJockey()`.
            if state.is_chicken_jockey {
                return;
            }
            state.egg_time -= 1;
            state.egg_time <= 0
        };

        if should_lay_egg {
            if self
                .living()
                .drop_from_gift_loot_table(&vanilla_loot_tables::GAMEPLAY_CHICKEN_LAY)
            {
                let pitch = 1.0
                    + (rand::random::<f32>() - rand::random::<f32>()) * egg_lay::SOUND_PITCH_JITTER;
                self.play_sound(&sound_events::ENTITY_CHICKEN_EGG, 1.0, pitch);
                self.game_event(&vanilla_game_events::ENTITY_PLACE);
            }
            self.set_egg_time(Self::roll_egg_lay_time());
        }
    }

    /// `Chicken.finalizeSpawn` picks the variants before `super`.
    fn mob_finalize_spawn(
        &self,
        world: &Arc<World>,
        difficulty: DifficultyInstance,
        reason: EntitySpawnReason,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        variant::pick_spawn_variants(self, world);
        ageable::finalize_spawn(self, world, difficulty, reason, group_data)
    }

    /// `Chicken.aiStep`: flapping and egg laying after `super`.
    fn living_ai_step(&self) -> Option<MoveResult> {
        let movement = animal::ai_step(self);
        self.tick_flapping();
        self.tick_egg_laying();
        movement
    }

    /// `Chicken.getBaseExperienceReward`: jockeys give 10 instead of `super`.
    fn living_base_experience_reward(&self) -> i32 {
        if self.is_chicken_jockey() {
            return JOCKEY_EXPERIENCE_REWARD;
        }
        animal::base_experience_reward(self)
    }

    /// `Chicken.positionRider` after `super`: the rider faces the chicken's way.
    fn entity_position_rider(&self, passenger: &dyn Entity, move_behavior: RiderMove) {
        entity::position_rider(self, passenger, move_behavior);
        if let Some(living) = passenger.cast::<Living<'_>>() {
            living.set_y_body_rot(self.living().y_body_rot());
        }
    }

    fn entity_collect_implicit_item_components(&self, components: &mut DataComponentMap) {
        components.set(
            CHICKEN_VARIANT,
            Some(RegistryReference::new(self.variant())),
        );
        components.set(
            CHICKEN_SOUND_VARIANT,
            Some(RegistryReference::new(self.sound_variant())),
        );
    }

    fn entity_apply_implicit_item_components(&self, item_stack: &ItemStack) {
        if let Some(variant) = item_stack.get(CHICKEN_VARIANT) {
            self.set_variant(variant.value());
        }
        if let Some(sound_variant) = item_stack.get(CHICKEN_SOUND_VARIANT) {
            self.set_sound_variant(sound_variant.value());
        }
    }

    fn entity_play_step_sound(&self, _pos: BlockPos, _block_state: BlockStateId) {
        self.play_sound(self.current_sound_set().step_sound, 0.15, 1.0);
    }

    fn entity_is_flapping(&self) -> bool {
        let fly_dist = self.base().movement_progress().fly_dist();
        fly_dist > self.state.lock().next_flap
    }

    fn entity_on_flap(&self) {
        let fly_dist = self.base().movement_progress().fly_dist();
        let mut state = self.state.lock();
        state.next_flap = fly_dist + state.flap_speed / 2.0;
    }

    fn save_chicken(&self, nbt: &mut NbtCompound) {
        nbt.insert("IsChickenJockey", i8::from(self.is_chicken_jockey()));
        nbt.insert("EggLayTime", self.egg_time());
        variant::save(self, nbt);
    }

    fn load_chicken(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.set_chicken_jockey(
            nbt.byte_value("IsChickenJockey")
                .is_some_and(|value| value != 0),
        );
        if let Some(egg_time) = nbt.int_value("EggLayTime") {
            self.set_egg_time(egg_time);
        }
        variant::load(self, nbt);
    }
}

impl MobTable for ChickenEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: |chicken| Some(chicken.current_sound_set().ambient_sound),
        // Chicken jockeys persist like their rider.
        remove_when_far_away: |chicken, _| chicken.is_chicken_jockey(),
        finalize_spawn: Self::mob_finalize_spawn,
        ..animal::mob_props()
    };
}

impl LivingTable for ChickenEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        hurt_sound: |chicken, _| Some(chicken.current_sound_set().hurt_sound),
        death_sound: |chicken| Some(chicken.current_sound_set().death_sound),
        chicken_loot_variant: |chicken| Some(&chicken.variant().key),
        ai_step: Self::living_ai_step,
        base_experience_reward: Self::living_base_experience_reward,
        ..animal::living_props()
    };
}

impl Variants for ChickenEntity {
    type VariantRegistry = ChickenVariantRegistry;
    type SoundVariantRegistry = ChickenSoundVariantRegistry;

    fn variant_registry() -> &'static ChickenVariantRegistry {
        &REGISTRY.chicken_variants
    }

    fn sound_variant_registry() -> &'static ChickenSoundVariantRegistry {
        &REGISTRY.chicken_sound_variants
    }

    fn variant(&self) -> ChickenVariantRef {
        self.entity_data.lock().variant.get().value()
    }

    fn set_variant(&self, variant: ChickenVariantRef) {
        self.entity_data
            .lock()
            .variant
            .set(RegistryReference::new(variant));
    }

    fn sound_variant(&self) -> ChickenSoundVariantRef {
        self.entity_data.lock().sound_variant.get().value()
    }

    fn set_sound_variant(&self, sound_variant: ChickenSoundVariantRef) {
        self.entity_data
            .lock()
            .sound_variant
            .set(RegistryReference::new(sound_variant));
    }
}

impl EntityTable for ChickenEntity {
    type Layer = AnimalLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        apply_implicit_item_components: Self::entity_apply_implicit_item_components,
        collect_implicit_item_components: Self::entity_collect_implicit_item_components,
        play_step_sound: Self::entity_play_step_sound,
        is_flapping: Self::entity_is_flapping,
        on_flap: Self::entity_on_flap,
        position_rider: Self::entity_position_rider,
        ..animal::entity_props()
    };
}

#[cfg(test)]
mod tests;
