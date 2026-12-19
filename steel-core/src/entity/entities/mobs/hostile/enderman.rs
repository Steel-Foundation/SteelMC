//! Vanilla `Enderman`.

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_math::vector::normalize;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::shapes::is_shape_full_block;
use steel_registry::data_components::PotionContents;
use steel_registry::data_components::vanilla_components::POTION_CONTENTS;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::vanilla_damage_type_tags::DamageTypeTag;
use steel_registry::vanilla_entity_data::EndermanEntityData;
use steel_registry::vanilla_fluid_tags::FluidTag;
use steel_registry::vanilla_game_rules::MOB_GRIEFING;
use steel_registry::vanilla_potion_tags::PotionTag;
use steel_registry::{
    level_events, sound_events, vanilla_attributes, vanilla_blocks, vanilla_entities,
    vanilla_game_events, vanilla_items,
};
use steel_utils::locks::SyncMutex;
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId, Downcast as _, Identifier, TICKS_PER_SECOND};

use crate::behavior::{BLOCK_BEHAVIORS, BlockCollisionContext, BlockLootContext};
use crate::block_entity::block_state_nbt;
use crate::enchantment_provider::{ENDERMAN_LOOT_DROP, EnchantmentProvider as _};
use crate::entity::ai::control::{DEFAULT_LOOK_X_MAX_ROT_ANGLE, DEFAULT_LOOK_Y_MAX_ROT_SPEED};
use crate::entity::ai::goal::{
    EndermanLookForPlayerGoal, FloatGoal, Goal, GoalControls, HurtByTargetGoal, LookAtPlayerGoal,
    MeleeAttackGoal, NearestAttackableTargetGoal, RandomLookAroundGoal,
    ResetUniversalAngerTargetGoal, WaterAvoidingRandomStrollGoal, reduced_tick_delay,
};
use crate::entity::ai::path::PathType;
use crate::entity::damage::DamageSource;
use crate::entity::living_entity;
use crate::entity::mob;
use crate::entity::monster::{self, Enemy};
use crate::entity::prelude::*;
use crate::entity::projectile::throwable_item::ThrowableItem;
use crate::entity::{
    AsEntity, AttributeModifier, AttributeModifierOperation, EntityBase, EntityProps, EntityTable,
    Living, LivingEntityBase, LivingProps, LivingTable, Mob, MobBase, MobProps, MobTable,
    NeutralMob, NeutralMobBase, SharedEntity, SpawnRule,
};
use crate::fluid::get_fluid_state;
use crate::physics::MoveResult;
use crate::player::Player;
use crate::world::game_event::GameEventContext;
use crate::world::{ClipBlockShape, ClipFluid, World};

const SPEED_MODIFIER_ATTACKING_ID: Identifier = Identifier::vanilla_static("attacking");
const SPEED_MODIFIER_ATTACKING_AMOUNT: f64 = 0.15_f32 as f64;
/// Vanilla `Enderman.MAX_TELEPORT_RADIUS`.
const MAX_TELEPORT_RADIUS: i32 = 32;
const MAX_TELEPORT_DIAMETER: f64 = 64.0;
const TELEPORT_TOWARDS_SPREAD: f64 = 8.0;
const TELEPORT_TOWARDS_DISTANCE: f64 = 16.0;
const TELEPORT_TOWARDS_Y_OFFSET_MIN: i32 = -8;
const TELEPORT_TOWARDS_Y_OFFSET_BOUND: i32 = 8;
const MIN_DEAGGRESSION_TIME: i32 = 600;
const DAYLIGHT_BRIGHTNESS_THRESHOLD: f32 = 0.5;
const DAYLIGHT_BRIGHTNESS_BASE: f32 = 0.4;
const DAYLIGHT_BRIGHTNESS_SCALE: f32 = 2.0;
const DAYLIGHT_ROLL_SCALE: f32 = 30.0;
/// Gaze tolerance used to detect a staring player.
const GAZE_CONE_SIZE: f64 = 0.025;
const FREEZE_MAX_DISTANCE_SQR: f64 = 16.0 * 16.0;
const LEAVE_BLOCK_DELAY: i32 = 2000;
const TAKE_BLOCK_DELAY: i32 = 20;
const CARRIED_BLOCK_STATE_KEY: &str = "carriedBlockState";
const MAX_TELEPORT_ATTEMPTS: i32 = 64;
const TELEPORT_CHANCE_BOUND: i32 = 10;
const POSITION_PACK_RADIUS: i32 = 127;
const MIN_PERSISTENT_ANGER_TICKS: i64 = 20 * TICKS_PER_SECOND as i64;
const MAX_PERSISTENT_ANGER_TICKS: i64 = 39 * TICKS_PER_SECOND as i64;

/// An enderman.
#[entity_behavior(class = "Enderman", spawn_rule)]
#[derive(Entity)]
#[entity(save = Self::save_carried_block, load = Self::load_carried_block)]
pub struct EndermanEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    neutral_base: NeutralMobBase,
    entity_data: SyncMutex<EndermanEntityData>,
    target_change_time: SyncMutex<i32>,
}

impl FromEntityBase for EndermanEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = EndermanEntityData::new();
        let living_base = LivingEntityBase::new(entity_type, &mut entity_data);
        Self {
            base,
            entity_type,
            living_base,
            mob_base: MobBase::new(Self::construct),
            neutral_base: NeutralMobBase::new(),
            entity_data: SyncMutex::new(entity_data),
            target_change_time: SyncMutex::new(0),
        }
    }
}

impl Enemy for EndermanEntity {}

impl NeutralMob for EndermanEntity {
    fn neutral_mob_base(&self) -> &NeutralMobBase {
        &self.neutral_base
    }

    fn neutral_mob_view(&self) -> Mob<'_> {
        self.mob()
    }

    fn start_persistent_anger_timer(&self) {
        self.set_time_to_remain_angry(rand::random_range(
            MIN_PERSISTENT_ANGER_TICKS..=MAX_PERSISTENT_ANGER_TICKS,
        ));
    }
}

impl EntityTable for EndermanEntity {
    type Layer = MonsterLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        hurt: Self::enderman_hurt,
        projectile_receives_side_effects_on_hit: |_, was_hurt| was_hurt,
        ..monster::entity_props()
    };
}

impl MobTable for EndermanEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: Self::ambient_sound,
        custom_server_ai_step: Self::custom_server_ai_step,
        requires_custom_persistence: Self::requires_custom_persistence,
        set_target: Self::enderman_set_target,
        // `Enderman.getWalkTargetValue` opts out of `Monster`'s light-based value.
        walk_target_value: mob::walk_target_value,
        ..monster::mob_props()
    };
}

impl LivingTable for EndermanEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        hurt_sound: |_, _| Some(&sound_events::ENTITY_ENDERMAN_HURT),
        death_sound: |_| Some(&sound_events::ENTITY_ENDERMAN_DEATH),
        ai_step: Self::enderman_ai_step,
        drop_custom_death_loot: Self::enderman_drop_custom_death_loot,
        can_randomly_teleport_to: Self::can_randomly_teleport_to,
        ..monster::living_props()
    };
}

impl EndermanEntity {
    pub(crate) const SPAWN_RULE: SpawnRule = |entity_type, level, spawn_reason, pos, random| {
        monster::check_monster_spawn_rules(entity_type, level, spawn_reason, pos, random)
    };

    fn construct(mob_base: &MobBase) {
        monster::construct(mob_base);
        mob_base
            .pathfinding_malus()
            .lock()
            .set(PathType::Water, -1.0);
        Self::register_goals(mob_base);
    }

    fn register_goals(mob_base: &MobBase) {
        let goal_selector = mob_base.goal_selector();
        goal_selector.add_goal(0, FloatGoal::new(mob_base));
        goal_selector.add_goal(1, EndermanFreezeWhenLookedAt::new());
        goal_selector.add_goal(2, MeleeAttackGoal::new(1.0, false));
        goal_selector.add_goal(7, WaterAvoidingRandomStrollGoal::with_probability(1.0, 0.0));
        goal_selector.add_goal(8, LookAtPlayerGoal::new(8.0));
        goal_selector.add_goal(8, RandomLookAroundGoal::new());
        goal_selector.add_goal(10, EndermanLeaveBlockGoal::new());
        goal_selector.add_goal(11, EndermanTakeBlockGoal::new());

        let target_selector = mob_base.target_selector();
        target_selector.add_goal(1, EndermanLookForPlayerGoal::new());
        target_selector.add_goal(2, HurtByTargetGoal::new());
        target_selector.add_goal(
            3,
            NearestAttackableTargetGoal::new_with_interval(10, true, false, |target, _| {
                target.entity_type() == &vanilla_entities::ENDERMITE
            }),
        );
        target_selector.add_goal(4, ResetUniversalAngerTargetGoal::new(false));
    }

    /// Returns the block state carried by this enderman, if any.
    #[must_use]
    pub fn carried_block_state(&self) -> Option<BlockStateId> {
        *self.entity_data.lock().carry_state.get()
    }

    /// Sets or clears the carried block state.
    pub fn set_carried_block(&self, state: Option<BlockStateId>) {
        self.entity_data.lock().carry_state.set(state);
    }

    /// Returns whether this enderman is creepy (has a target).
    #[must_use]
    pub fn is_creepy(&self) -> bool {
        *self.entity_data.lock().creepy.get()
    }

    /// Marks this enderman as having been stared at.
    pub fn set_being_stared_at(&self) {
        self.entity_data.lock().stared_at.set(true);
    }

    fn target_change_time(&self) -> i32 {
        *self.target_change_time.lock()
    }

    /// Returns whether `entity` is a player looking at this enderman.
    #[must_use]
    pub fn is_being_stared_by(&self, entity: &dyn Entity) -> bool {
        if entity.cast::<Player>().is_none() {
            return false;
        }
        let Some(living) = entity.cast::<Living<'_>>() else {
            return false;
        };
        if living.is_wearing_gaze_disguise() {
            return false;
        }
        self.living()
            .is_looking_at_me(&living, GAZE_CONE_SIZE, true, false, &[self.eye_y()])
    }

    /// Teleports to an exact position and emits teleport effects.
    pub(crate) fn teleport(&self, x: f64, y: f64, z: f64) -> bool {
        if self.is_passenger() {
            return false;
        }
        let Some(world) = self.level() else {
            return false;
        };

        let old_pos = self.position();
        let invalid_position = |state: BlockStateId| {
            state
                .get_block()
                .has_tag(BlockTag::ENDERMAN_DOES_NOT_TELEPORT_TO)
        };
        if !self
            .living()
            .random_teleport_with_predicate(&world, x, y, z, true, &invalid_position)
        {
            return false;
        }

        world.game_event_at(
            &vanilla_game_events::TELEPORT,
            old_pos,
            &GameEventContext::new(Some(self.as_entity()), None),
        );
        if !self.is_silent() {
            let old_block_pos = BlockPos::containing(old_pos.x, old_pos.y, old_pos.z);
            let packed = pack_difference_in_position(old_block_pos, self.block_position());
            world.level_event(
                level_events::PARTICLES_ENDERMAN_TELEPORT,
                old_block_pos,
                packed,
                None,
            );
            let position = self.old_position();
            world.play_sound_at(
                &sound_events::ENTITY_ENDERMAN_TELEPORT,
                self.sound_source(),
                position,
                1.0,
                1.0,
                None,
            );
            self.play_sound(&sound_events::ENTITY_ENDERMAN_TELEPORT, 1.0, 1.0);
        }
        true
    }

    /// Teleports to a random position within the teleport diameter.
    pub(crate) fn teleport_randomly(&self) -> bool {
        if !self.is_alive() {
            return false;
        }
        let position = self.position();
        let x = position.x + (rand::random::<f64>() - 0.5) * MAX_TELEPORT_DIAMETER;
        let y = position.y
            + f64::from(rand::random_range(
                -MAX_TELEPORT_RADIUS..MAX_TELEPORT_RADIUS,
            ));
        let z = position.z + (rand::random::<f64>() - 0.5) * MAX_TELEPORT_DIAMETER;
        self.teleport(x, y, z)
    }

    /// Teleports away from `target`, biased in the opposite direction.
    pub(crate) fn teleport_towards(&self, target: &dyn Entity) -> bool {
        let position = self.position();
        let target_position = target.position();
        let from_y = position.y + self.bounding_box().height() * 0.5;
        let direction = normalize(DVec3::new(
            position.x - target_position.x,
            from_y - target.eye_y(),
            position.z - target_position.z,
        ));
        let x = position.x + (rand::random::<f64>() - 0.5) * TELEPORT_TOWARDS_SPREAD
            - direction.x * TELEPORT_TOWARDS_DISTANCE;
        let y = position.y
            + f64::from(rand::random_range(
                TELEPORT_TOWARDS_Y_OFFSET_MIN..TELEPORT_TOWARDS_Y_OFFSET_BOUND,
            ))
            - direction.y * TELEPORT_TOWARDS_DISTANCE;
        let z = position.z + (rand::random::<f64>() - 0.5) * TELEPORT_TOWARDS_SPREAD
            - direction.z * TELEPORT_TOWARDS_DISTANCE;
        self.teleport(x, y, z)
    }

    fn repeatedly_try_to_teleport(&self) {
        if self.is_passenger() {
            return;
        }
        for _ in 0..MAX_TELEPORT_ATTEMPTS {
            if self.teleport_randomly() {
                return;
            }
        }
    }

    fn hurt_with_clean_water(
        &self,
        world: &World,
        source: &DamageSource,
        potion_item: ItemStack,
        damage: f32,
    ) -> bool {
        let contents = potion_item.get_or_default(POTION_CONTENTS, PotionContents::empty());
        contents.is_in_tag(PotionTag::HURTS_WATER_SENSITIVE_ENTITIES)
            && living_entity::hurt(self, world, source, damage)
    }

    fn save_carried_block(&self, nbt: &mut NbtCompound) {
        if let Some(state) = self.carried_block_state() {
            nbt.insert(CARRIED_BLOCK_STATE_KEY, block_state_nbt::save(state));
        }
    }

    fn load_carried_block(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.set_carried_block(
            nbt.get(CARRIED_BLOCK_STATE_KEY)
                .and_then(block_state_nbt::load)
                .filter(|state| !state.is_air()),
        );
    }

    fn can_randomly_teleport_to(&self, x: f64, y: f64, z: f64) -> bool {
        let Some(world) = self.level() else {
            return false;
        };
        let below = BlockPos::containing(x, y, z).below();
        !get_fluid_state(&world, below)
            .fluid_id
            .has_tag(FluidTag::WATER)
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "the table entry fixes the signature"
    )]
    fn ambient_sound(&self) -> Option<SoundEventRef> {
        if self.is_creepy() {
            Some(&sound_events::ENTITY_ENDERMAN_SCREAM)
        } else {
            Some(&sound_events::ENTITY_ENDERMAN_AMBIENT)
        }
    }

    fn requires_custom_persistence(&self) -> bool {
        mob::requires_custom_persistence(self) || self.carried_block_state().is_some()
    }

    fn custom_server_ai_step(&self) {
        if let Some(world) = self.level()
            && world.is_bright_outside()
            && self.tick_count() >= self.target_change_time() + MIN_DEAGGRESSION_TIME
        {
            let brightness = self.light_level_dependent_magic_value();
            if brightness > DAYLIGHT_BRIGHTNESS_THRESHOLD
                && world.can_see_sky(self.block_position())
                && rand::random::<f32>() * DAYLIGHT_ROLL_SCALE
                    < (brightness - DAYLIGHT_BRIGHTNESS_BASE) * DAYLIGHT_BRIGHTNESS_SCALE
            {
                let _ = self.mob().set_target(None);
                let _ = self.teleport_randomly();
            }
        }
        mob::custom_server_ai_step(self);
    }

    fn enderman_set_target(&self, target: Option<&SharedEntity>) -> bool {
        let accepted = mob::set_target(self, target);
        let Some(_) = target else {
            *self.target_change_time.lock() = 0;
            {
                let mut data = self.entity_data.lock();
                data.creepy.set(false);
                data.stared_at.set(false);
            }
            self.living().attributes().lock().remove_modifier(
                vanilla_attributes::MOVEMENT_SPEED,
                &SPEED_MODIFIER_ATTACKING_ID,
            );
            return accepted;
        };

        *self.target_change_time.lock() = self.tick_count();
        self.entity_data.lock().creepy.set(true);
        let mut attributes = self.living().attributes().lock();
        if !attributes.has_modifier(
            vanilla_attributes::MOVEMENT_SPEED,
            &SPEED_MODIFIER_ATTACKING_ID,
        ) {
            attributes.add_modifier(
                vanilla_attributes::MOVEMENT_SPEED,
                AttributeModifier {
                    id: SPEED_MODIFIER_ATTACKING_ID,
                    amount: SPEED_MODIFIER_ATTACKING_AMOUNT,
                    operation: AttributeModifierOperation::AddValue,
                },
                false,
            );
        }
        accepted
    }

    fn enderman_ai_step(&self) -> Option<MoveResult> {
        if let Some(world) = self.level() {
            self.update_persistent_anger(world.as_ref(), true);
        }
        monster::ai_step(self)
    }

    fn enderman_drop_custom_death_loot(&self, _source: &DamageSource, _killed_by_player: bool) {
        let Some(carried) = self.carried_block_state() else {
            return;
        };
        let Some(world) = self.level() else {
            return;
        };

        let mut tool = ItemStack::new(&vanilla_items::DIAMOND_AXE);
        let _ = world.with_loot_random(None, 0, |random| {
            ENDERMAN_LOOT_DROP.enchant(&mut tool, random);
            Ok(())
        });
        let context = BlockLootContext::new(&world, self.block_position())
            .with_tool(&tool)
            .with_entity(Some(self.as_entity()))
            .with_origin(self.position());
        for item in context.get_drops(carried) {
            self.spawn_at_location(item, 0.0);
        }
    }

    fn enderman_hurt(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        if self.living().is_invulnerable_to(world, source) {
            return false;
        }

        let potion_item = source
            .direct_entity()
            .and_then(|entity| ThrowableItem::of(entity.as_ref()))
            .map(|thrown| thrown.item())
            .filter(|item| item.has(POTION_CONTENTS));

        if source.is(DamageTypeTag::IS_PROJECTILE) && !self.is_passenger() {
            self.repeatedly_try_to_teleport();
            return false;
        }

        if let Some(potion_item) = potion_item {
            let result = self.hurt_with_clean_water(world, source, potion_item, amount);
            self.repeatedly_try_to_teleport();
            return result;
        }

        let result = living_entity::hurt(self, world, source, amount);
        if source
            .causing_entity()
            .and_then(|entity| entity.cast::<Living<'_>>())
            .is_none()
            && rand::random_range(0..TELEPORT_CHANCE_BOUND) != 0
        {
            let _ = self.teleport_randomly();
        }
        result
    }
}

/// Packs the block offset between two positions into three 8-bit channels,
/// as the teleport particle level event expects.
fn pack_difference_in_position(pos: BlockPos, test_pos: BlockPos) -> i32 {
    let pack = |difference: i32| {
        (POSITION_PACK_RADIUS + difference.clamp(-POSITION_PACK_RADIUS, POSITION_PACK_RADIUS))
            & 0xFF
    };
    pack(test_pos.x() - pos.x()) << 16
        | pack(test_pos.y() - pos.y()) << 8
        | pack(test_pos.z() - pos.z())
}

struct EndermanFreezeWhenLookedAt;

impl EndermanFreezeWhenLookedAt {
    const fn new() -> Self {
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

struct EndermanLeaveBlockGoal;

impl EndermanLeaveBlockGoal {
    const fn new() -> Self {
        Self
    }

    fn can_place_block(
        world: &World,
        pos: BlockPos,
        carried: BlockStateId,
        target_state: BlockStateId,
        below_state: BlockStateId,
        below: BlockPos,
        mob: &dyn Entity,
    ) -> bool {
        if !target_state.is_air() || below_state.is_air() {
            return false;
        }
        if below_state.get_block() == &vanilla_blocks::BEDROCK {
            return false;
        }

        let below_behavior = BLOCK_BEHAVIORS.get_behavior(below_state.get_block());
        let below_shape = below_behavior.get_collision_shape(
            below_state,
            world,
            below,
            BlockCollisionContext::empty(),
        );
        if !is_shape_full_block(below_shape) {
            return false;
        }

        let carried_behavior = BLOCK_BEHAVIORS.get_behavior(carried.get_block());
        carried_behavior.can_survive(carried, world, pos)
            && world
                .get_entities_in_aabb_excluding(
                    &steel_utils::WorldAabb::single(pos.0),
                    mob,
                    |entity| !entity.is_spectator(),
                )
                .is_empty()
    }
}

impl Goal for EndermanLeaveBlockGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::EMPTY
    }

    fn can_use(&mut self, mob: &Mob<'_>) -> bool {
        let Some(enderman) = mob.downcast_ref::<EndermanEntity>() else {
            return false;
        };
        if enderman.carried_block_state().is_none() {
            return false;
        }
        let Some(world) = mob.level() else {
            return false;
        };
        world.get_game_rule(&MOB_GRIEFING)
            && rand::random_range(0..reduced_tick_delay(LEAVE_BLOCK_DELAY)) == 0
    }

    fn tick(&mut self, mob: &Mob<'_>) {
        let Some(enderman) = mob.downcast_ref::<EndermanEntity>() else {
            return;
        };
        let Some(carried) = enderman.carried_block_state() else {
            return;
        };
        let Some(world) = mob.level() else {
            return;
        };
        let position = mob.position();
        let x = (position.x + rand::random_range(-1.0..1.0)).floor() as i32;
        let y = (position.y + rand::random_range(0.0..2.0)).floor() as i32;
        let z = (position.z + rand::random_range(-1.0..1.0)).floor() as i32;
        let pos = BlockPos::new(x, y, z);
        let target_state = world.get_block_state(pos);
        let below = pos.below();
        let below_state = world.get_block_state(below);
        let carried = world.update_from_neighbor_shapes(carried, pos);

        if Self::can_place_block(
            world.as_ref(),
            pos,
            carried,
            target_state,
            below_state,
            below,
            mob.as_entity(),
        ) {
            world.set_block(pos, carried, UpdateFlags::UPDATE_ALL);
            world.game_event(
                &vanilla_game_events::BLOCK_PLACE,
                pos,
                &GameEventContext::new(Some(mob.as_entity()), Some(carried)),
            );
            enderman.set_carried_block(None);
        }
    }
}

struct EndermanTakeBlockGoal;

impl EndermanTakeBlockGoal {
    const fn new() -> Self {
        Self
    }
}

impl Goal for EndermanTakeBlockGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::EMPTY
    }

    fn can_use(&mut self, mob: &Mob<'_>) -> bool {
        let Some(enderman) = mob.downcast_ref::<EndermanEntity>() else {
            return false;
        };
        if enderman.carried_block_state().is_some() {
            return false;
        }
        let Some(world) = mob.level() else {
            return false;
        };
        world.get_game_rule(&MOB_GRIEFING)
            && rand::random_range(0..reduced_tick_delay(TAKE_BLOCK_DELAY)) == 0
    }

    fn tick(&mut self, mob: &Mob<'_>) {
        let Some(enderman) = mob.downcast_ref::<EndermanEntity>() else {
            return;
        };
        let Some(world) = mob.level() else {
            return;
        };
        let position = mob.position();
        let x = (position.x + rand::random_range(-2.0..2.0)).floor() as i32;
        let y = (position.y + rand::random_range(0.0..3.0)).floor() as i32;
        let z = (position.z + rand::random_range(-2.0..2.0)).floor() as i32;
        let pos = BlockPos::new(x, y, z);
        let state = world.get_block_state(pos);
        let block_pos = mob.block_position();
        let from = block_pos.get_center().with_y(f64::from(y) + 0.5);
        let to = pos.get_center();
        let reached = world
            .clip(
                from,
                to,
                ClipBlockShape::Outline,
                ClipFluid::None,
                BlockCollisionContext::entity(mob.position().y, mob.is_descending()),
            )
            .block_pos
            == pos;

        if state.get_block().has_tag(BlockTag::ENDERMAN_HOLDABLE) && reached {
            world.remove_block(pos, false);
            world.game_event(
                &vanilla_game_events::BLOCK_DESTROY,
                pos,
                &GameEventContext::new(Some(mob.as_entity()), Some(state)),
            );
            enderman.set_carried_block(Some(state.get_block().default_state()));
        }
    }
}
