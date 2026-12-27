//! Vanilla `AbstractSkeleton`: shared goals, equipment and arrow attacks.
//!
//! State lives in [`SkeletonBase`], per-type behavior in [`SkeletonProps`].

use std::ops::Deref;
use std::sync::Arc;

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_registry::item_stack::ItemStack;
use steel_registry::items::Item;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{
    REGISTRY, TagRef, TaggedRegistryExt as _, sound_events, vanilla_entities, vanilla_items,
};
use steel_utils::locks::SyncMutex;
use steel_utils::types::{Difficulty, InteractionHand};
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey};

use crate::behavior::{ITEM_BEHAVIORS, ProjectileWeaponItem};
use crate::entity::ai::goal::{
    AvoidEntityGoal, FleeSunGoal, GoalId, GoalSelector, HurtByTargetGoal, LookAtPlayerGoal,
    MeleeAttackGoal, NearestAttackableTargetGoal, RandomLookAroundGoal, RangedBowAttackGoal,
    RestrictSunGoal, WaterAvoidingRandomStrollGoal,
};
use crate::entity::component::{Component, Components as _, Has};
use crate::entity::layer::props::layer_props;
use crate::entity::prelude::*;
use crate::entity::projectile::{get_weapon_holding_hand, spawn_projectile};
use crate::entity::{
    EntityProps, EntitySpawnReason, EntityTable, LivingEntityRef, LivingProps, Mob, MobBase,
    MobProps, Projectile, SharedEntity, SpawnGroupData, living_entity, mob, monster,
    ranged_attack_uncertainty,
};
use crate::inventory::equipment::EquipmentSlot;
use crate::special_dates;
use crate::world::{DifficultyInstance, World};

const BOW_ATTACK_SPEED: f64 = 1.0;
const BOW_ATTACK_RADIUS: f32 = 15.0;
const MELEE_ATTACK_SPEED: f64 = 1.2;
const ARROW_POWER: f32 = 1.6;
const TARGET_HEIGHT_FRACTION: f64 = 0.333_333_333_333_333_3;
const PICKUP_LOOT_CHANCE: f32 = 0.55;
const HALLOWEEN_PUMPKIN_CHANCE: f32 = 0.25;
const HALLOWEEN_JACK_O_LANTERN_CHANCE: f32 = 0.1;
const SHOOT_SOUND_PITCH_RANDOM_RANGE: f32 = 0.4;
const SHOOT_SOUND_PITCH_BASE: f32 = 0.8;

#[derive(Debug, Default)]
struct SkeletonGoalState {
    bow_goal_id: Option<GoalId>,
    melee_goal_id: Option<GoalId>,
    last_weapon_is_bow: bool,
}

/// Goal handles and weapon state shared by every skeleton variant.
pub struct SkeletonBase {
    state: SyncMutex<SkeletonGoalState>,
}

impl SkeletonBase {
    /// Creates state with no running goals.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn take_goal_ids(&self) -> (Option<GoalId>, Option<GoalId>) {
        let mut state = self.state.lock();
        (state.bow_goal_id.take(), state.melee_goal_id.take())
    }

    fn set_bow_goal(&self, goal_id: GoalId) {
        let mut state = self.state.lock();
        state.bow_goal_id = Some(goal_id);
        state.last_weapon_is_bow = true;
    }

    fn set_melee_goal(&self, goal_id: GoalId) {
        let mut state = self.state.lock();
        state.melee_goal_id = Some(goal_id);
        state.last_weapon_is_bow = false;
    }

    fn last_weapon_is_bow(&self) -> bool {
        self.state.lock().last_weapon_is_bow
    }
}

impl Default for SkeletonBase {
    fn default() -> Self {
        Self {
            state: SyncMutex::new(SkeletonGoalState::default()),
        }
    }
}

// SAFETY: This key is owned by Steel and uniquely identifies `SkeletonBase`.
unsafe impl DowncastType for SkeletonBase {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/skeleton");
}

impl Component for SkeletonBase {
    fn save(&self, _owner: &dyn Entity, _nbt: &mut NbtCompound) {}

    fn load(&self, _owner: &dyn Entity, _nbt: BorrowedNbtCompoundView<'_, '_>) {}
}

layer_props! {
    /// Per-type properties of a vanilla `AbstractSkeleton`.
    pub struct SkeletonProps<E>: SkeletonMethods for Skeleton
    where E: Parts,
    layer AbstractSkeletonLayer,
    table SkeletonTable::SKELETON,
    component SkeletonBase {
        /// Ticks between bow shots on Hard.
        fn hard_attack_interval() -> i32;
        /// Ticks between bow shots on other difficulties.
        fn attack_interval() -> i32;
        /// Block step sound.
        fn step_sound() -> SoundEventRef;
        /// Creates this variant's arrow.
        fn get_arrow(
            shooter: &SharedEntity,
            projectile: &mut ItemStack,
            power: f32,
            firing_weapon: Option<&ItemStack>,
        ) -> Option<SharedEntity>;
    }
}

/// Hard-difficulty bow interval.
pub const fn hard_attack_interval<E: Parts>(_: &E) -> i32 {
    20
}

/// Bow interval on other difficulties.
pub const fn attack_interval<E: Parts>(_: &E) -> i32 {
    40
}

/// Step sound used when a variant does not override it.
pub fn step_sound<E: Parts>(_: &E) -> SoundEventRef {
    &sound_events::ENTITY_SKELETON_STEP
}

/// Creates an arrow with mob-scaled base damage.
pub fn get_arrow<E: Parts>(
    entity: &E,
    shooter: &SharedEntity,
    projectile: &mut ItemStack,
    power: f32,
    firing_weapon: Option<&ItemStack>,
) -> Option<SharedEntity> {
    let world = entity.level()?;
    let arrow_item = ITEM_BEHAVIORS
        .get_behavior(projectile.item())
        .as_arrow_item()
        .or_else(|| {
            ITEM_BEHAVIORS
                .get_behavior(&vanilla_items::ARROW)
                .as_arrow_item()
        })?;
    let shooter = LivingEntityRef::new(shooter)?;
    let arrow = arrow_item.create_arrow(&world, projectile, shooter, firing_weapon, false)?;
    if let Some(projectile) = arrow.cast::<Projectile<'_>>() {
        projectile.set_base_damage_from_mob(power);
    }
    Some(arrow)
}

/// A concrete skeleton type: its component, its table, and its parent layers.
pub trait SkeletonTable:
    mob::Parts + EntityTable<Layer: IsA<AbstractSkeletonLayer>> + Has<SkeletonBase>
{
    /// The `AbstractSkeleton` properties this type runs.
    const SKELETON: SkeletonProps<Self>;
}

/// Every skeleton type; keeps generic bounds short.
pub trait Parts: SkeletonTable {
    /// Returns this entity as a skeleton.
    fn skeleton(&self) -> Skeleton<'_>;
}

impl<E: SkeletonTable> Parts for E {
    fn skeleton(&self) -> Skeleton<'_> {
        Skeleton::new(self)
    }
}

/// An entity seen as a vanilla `AbstractSkeleton`. Derefs to [`Mob`].
#[derive(Clone, Copy)]
pub struct Skeleton<'a> {
    mob: Mob<'a>,
    methods: &'a dyn SkeletonMethods,
}

impl<'a> Skeleton<'a> {
    /// Pairs a concrete skeleton with its properties.
    #[must_use]
    pub fn new<E: Parts>(entity: &'a E) -> Self {
        Self {
            mob: entity.mob(),
            methods: entity,
        }
    }

    /// Returns `entity` as a skeleton, if it is one.
    #[must_use]
    pub fn of(entity: &'a dyn Entity) -> Option<Self> {
        let methods = entity.cast::<dyn SkeletonMethods>()?;
        Some(Self {
            mob: Mob::of(entity)?,
            methods,
        })
    }
}

impl<'a> Deref for Skeleton<'a> {
    type Target = Mob<'a>;

    fn deref(&self) -> &Self::Target {
        &self.mob
    }
}

/// Registers the shared monster defaults and skeleton goals.
pub fn construct(mob_base: &MobBase) {
    construct_with_targets(mob_base, |_| {});
}

/// Registers the shared goals, letting a variant insert target goals before
/// the iron-golem/turtle goals as vanilla does.
pub fn construct_with_targets(mob_base: &MobBase, extra_targets: impl FnOnce(&GoalSelector)) {
    monster::construct(mob_base);
    register_goals(mob_base, extra_targets);
}

fn register_goals(mob_base: &MobBase, extra_targets: impl FnOnce(&GoalSelector)) {
    let goals = mob_base.goal_selector();
    goals.add_goal(2, RestrictSunGoal::new());
    goals.add_goal(3, FleeSunGoal::new(1.0));
    goals.add_goal(
        3,
        AvoidEntityGoal::with_selector(6.0, 1.0, 1.2, |target, _| {
            target.entity_type() == &vanilla_entities::WOLF
        }),
    );
    goals.add_goal(5, WaterAvoidingRandomStrollGoal::new(1.0));
    goals.add_goal(6, LookAtPlayerGoal::new(8.0));
    goals.add_goal(6, RandomLookAroundGoal::new());

    let targets = mob_base.target_selector();
    targets.add_goal(1, HurtByTargetGoal::new().set_alert_others([]));
    targets.add_goal(
        2,
        NearestAttackableTargetGoal::new_for_players(true, |_, _| true),
    );
    extra_targets(targets);
    targets.add_goal(
        3,
        NearestAttackableTargetGoal::new(true, |target, _| {
            target.entity_type() == &vanilla_entities::IRON_GOLEM
        }),
    );
    targets.add_goal(
        3,
        NearestAttackableTargetGoal::new_with_interval(10, true, false, |target, _| {
            target.entity_type() == &vanilla_entities::TURTLE
                && target.is_baby()
                && !target.is_in_water()
        }),
    );
}

/// Swaps the bow/melee goal to match the held weapon.
pub fn reassess_weapon_goal<E: Parts>(entity: &E) {
    let mob = entity.mob();
    if mob.level().is_none() {
        return;
    }

    let goals = mob.mob_base().goal_selector();
    let skeleton = entity.get::<SkeletonBase>();
    let (bow_goal_id, melee_goal_id) = skeleton.take_goal_ids();
    if let Some(goal_id) = bow_goal_id {
        goals.remove_goal(&mob, goal_id);
    }
    if let Some(goal_id) = melee_goal_id {
        goals.remove_goal(&mob, goal_id);
    }

    let hand = get_weapon_holding_hand(&entity.living(), &vanilla_items::BOW);
    let used_weapon = mob.equipment_in_slot(hand.into());
    if used_weapon.is(&vanilla_items::BOW) {
        let interval = if mob
            .level()
            .is_some_and(|world| world.difficulty() == Difficulty::Hard)
        {
            entity.skeleton().hard_attack_interval()
        } else {
            entity.skeleton().attack_interval()
        };
        let goal_id = goals.add_goal(
            4,
            RangedBowAttackGoal::new(BOW_ATTACK_SPEED, interval, BOW_ATTACK_RADIUS),
        );
        skeleton.set_bow_goal(goal_id);
    } else {
        let goal_id = goals.add_goal(4, MeleeAttackGoal::new(MELEE_ATTACK_SPEED, false));
        skeleton.set_melee_goal(goal_id);
    }
}

/// Keeps a bow over a stronger melee weapon when picking up items.
#[expect(
    clippy::unnecessary_wraps,
    reason = "the table entry fixes the signature"
)]
pub const fn preferred_weapon_type<E: Parts>(_: &E) -> Option<TagRef<Item>> {
    Some(ItemTag::SKELETON_PREFERRED_WEAPONS)
}

/// Rejects spears before the normal pickup check.
pub fn wants_to_pick_up<E: Parts>(entity: &E, world: &Arc<World>, item_stack: &ItemStack) -> bool {
    !REGISTRY.items.is_in_tag(item_stack.item(), ItemTag::SPEARS)
        && mob::wants_to_pick_up(entity, world, item_stack)
}

/// Rolls spawn armor, then equips a bow.
pub fn populate_default_equipment_slots<E: Parts>(entity: &E, difficulty: DifficultyInstance) {
    mob::populate_default_equipment_slots(entity, difficulty);
    entity
        .living()
        .living_base()
        .equipment()
        .lock()
        .set(EquipmentSlot::MainHand, ItemStack::new(&vanilla_items::BOW));
}

/// Spawn-equipment enchantments await the `mob_spawn_equipment` provider registry.
pub const fn populate_default_equipment_enchantments<E: Parts>(_: &E) {}

/// Applies shared spawn equipment, weapon goal, and the Halloween head.
pub fn finalize_spawn<E: Parts>(
    entity: &E,
    world: &Arc<World>,
    difficulty: DifficultyInstance,
    spawn_reason: EntitySpawnReason,
    group_data: Option<SpawnGroupData>,
) -> Option<SpawnGroupData> {
    let group_data = mob::finalize_spawn(entity, world, difficulty, spawn_reason, group_data);
    entity.mob().populate_default_equipment_slots(difficulty);
    populate_default_equipment_enchantments(entity);
    reassess_weapon_goal(entity);

    let mob = entity.mob();
    mob.set_can_pick_up_loot(
        rand::random::<f32>() < PICKUP_LOOT_CHANCE * difficulty.special_multiplier(),
    );

    if mob.equipment_in_slot(EquipmentSlot::Head).is_empty()
        && special_dates::is_halloween()
        && rand::random::<f32>() < HALLOWEEN_PUMPKIN_CHANCE
    {
        let item = if rand::random::<f32>() < HALLOWEEN_JACK_O_LANTERN_CHANCE {
            &vanilla_items::JACK_O_LANTERN
        } else {
            &vanilla_items::CARVED_PUMPKIN
        };
        mob.living_base()
            .equipment()
            .lock()
            .set(EquipmentSlot::Head, ItemStack::new(item));
        mob.set_equipment_drop_chance(EquipmentSlot::Head, 0.0);
    }

    group_data
}

/// Fires one aimed arrow at the target.
pub fn perform_ranged_attack<E: Parts>(entity: &E, target: &SharedEntity, power: f32) {
    let mob = entity.mob();
    let Some(world) = mob.level() else {
        return;
    };
    let hand = get_weapon_holding_hand(&entity.living(), &vanilla_items::BOW);
    let bow = mob.equipment_in_slot(hand.into());
    let Some(weapon) = ITEM_BEHAVIORS
        .get_behavior(bow.item())
        .as_projectile_weapon()
    else {
        return;
    };
    let mut projectile = get_projectile(entity, weapon);
    let Some(shooter) = entity.shared() else {
        return;
    };
    let Some(arrow) = entity
        .skeleton()
        .get_arrow(&shooter, &mut projectile, power, Some(&bow))
    else {
        return;
    };

    let target_position = target.position();
    let target_box = target.bounding_box();
    let arrow_position = arrow.position();
    let xd = target_position.x - entity.position().x;
    let yd = target_position.y + (target_box.max_y() - target_box.min_y()) * TARGET_HEIGHT_FRACTION
        - arrow_position.y;
    let zd = target_position.z - entity.position().z;
    let distance_to_target = (xd * xd + zd * zd).sqrt();
    let trajectory_correction = arrow.gravity() * 4.0;
    let uncertainty = ranged_attack_uncertainty(&world);

    let _ = spawn_projectile(&world, arrow, &mut projectile, |projectile| {
        projectile.shoot_at(
            xd,
            yd + distance_to_target * trajectory_correction,
            zd,
            ARROW_POWER,
            uncertainty,
        );
    });

    entity.play_sound(
        &sound_events::ENTITY_SKELETON_SHOOT,
        1.0,
        1.0 / (rand::random::<f32>() * SHOOT_SOUND_PITCH_RANDOM_RANGE + SHOOT_SOUND_PITCH_BASE),
    );
}

fn get_projectile<E: Parts>(entity: &E, weapon: &dyn ProjectileWeaponItem) -> ItemStack {
    for hand in [InteractionHand::OffHand, InteractionHand::MainHand] {
        let stack = entity.mob().equipment_in_slot(hand.into());
        if weapon.is_supported_held_ammo(&stack) {
            return stack;
        }
    }

    ItemStack::new(&vanilla_items::ARROW)
}

/// Swaps the weapon goal after an equipment change. Vanilla does this in
/// `onEquipItem`, which is not a layer property.
pub fn custom_server_ai_step<E: Parts>(entity: &E) {
    let mob = entity.mob();
    let holds_bow = mob.is_holding(&mut |stack| stack.item() == &*vanilla_items::BOW);
    if holds_bow != entity.get::<SkeletonBase>().last_weapon_is_bow() {
        reassess_weapon_goal(entity);
    }
    mob::custom_server_ai_step(entity);
}

/// Keeps the body facing a controlled vehicle.
pub fn ride_tick<E: Parts>(entity: &E) {
    living_entity::ride_tick(entity);
    if let Some(vehicle) = entity.mob().controlled_mob_vehicle()
        && let Some(vehicle) = Mob::of(vehicle.as_ref())
    {
        entity.living().set_y_body_rot(vehicle.y_body_rot());
    }
}

/// Plays the variant's step sound at the vanilla skeleton volume.
pub fn play_step_sound<E: Parts>(entity: &E, _pos: BlockPos, _block_state: BlockStateId) {
    entity.play_sound(entity.skeleton().step_sound(), 0.15, 1.0);
}

/// `AbstractSkeleton`'s entity defaults.
#[must_use]
pub const fn entity_props<E: Parts>() -> EntityProps<E, AbstractSkeletonLayer> {
    EntityProps {
        ride_tick: ride_tick::<E>,
        play_step_sound: play_step_sound::<E>,
        ..monster::entity_props().inherited()
    }
}

/// `AbstractSkeleton`'s living defaults.
#[must_use]
pub const fn living_props<E: Parts>() -> LivingProps<E, AbstractSkeletonLayer> {
    monster::living_props().inherited()
}

/// `AbstractSkeleton`'s mob defaults.
#[must_use]
pub const fn mob_props<E: Parts>() -> MobProps<E, AbstractSkeletonLayer> {
    MobProps {
        preferred_weapon_type: preferred_weapon_type::<E>,
        wants_to_pick_up: wants_to_pick_up::<E>,
        custom_server_ai_step: custom_server_ai_step::<E>,
        finalize_spawn: finalize_spawn::<E>,
        populate_default_equipment_slots: populate_default_equipment_slots::<E>,
        ..monster::mob_props().inherited()
    }
}
