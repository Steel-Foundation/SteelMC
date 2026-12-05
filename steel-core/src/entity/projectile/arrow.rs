//! Shared behavior for arrow-like projectiles (`AbstractArrow`).
//!
//! State lives in [`ArrowBase`]; concrete arrow types implement [`AbstractArrow`] and
//! build their tables on [`entity_props`] and [`projectile_props`].

use std::cmp::Ordering;
use std::sync::Arc;

use glam::DVec3;
use parking_lot::MappedMutexGuard;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use simdnbt::{FromNbtTag as _, ToNbtTag as _};
use steel_protocol::packets::game::{CGameEvent, GameEventType, SoundSource};
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_event::{SoundEventHolder, SoundEventRef};
use steel_registry::vanilla_entity_data::AbstractArrowEntityData;
use steel_registry::vanilla_entity_type_tags::EntityTypeTag;
use steel_registry::vanilla_game_rules::PVP;
use steel_registry::{REGISTRY, TaggedRegistryExt as _, sound_events, vanilla_damage_types};
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey, WorldAabb};

use crate::behavior::{BLOCK_BEHAVIORS, BlockCollisionContext};
use crate::block_entity::block_state_nbt;
use crate::enchantment_helper::{self, EnchantmentDamageContext, EnchantmentPostAttackContext};
use crate::entity::component::{Component, Has};
use crate::entity::damage::DamageSource;
use crate::entity::entity;
use crate::entity::prelude::*;
use crate::entity::{
    Entity, EntityHitResult, EntityProps, EntityTable, Living, RemovalReason, SharedEntity,
};
use crate::inventory::container::Container as _;
use crate::physics::collision::CollisionWorld as _;
use crate::physics::{MoveResult, MoverType, WorldCollisionProvider};
use crate::player::Player;
use crate::portal::PortalProcessor;
use crate::world::{ClipBlockShape, ClipFluid, ClipHitResult, World};

use super::{
    self as projectile, ProjectileDeflection, ProjectileHit, ProjectileProps, compute_margin,
    get_many_entity_hits, lerp_rotation,
};

pub(crate) const ARROW_AIR_DRAG: f64 = 0.99;

pub(crate) const ARROW_GRAVITY: f64 = 0.05;

/// Inertia applied while the arrow is in water.
const DEFAULT_WATER_INERTIA: f32 = 0.6;

/// Ticks before an arrow despawns.
const ARROW_LIFETIME_TICKS: i32 = 1200;

/// Shake duration after landing.
const HIT_SHAKE_TICKS: i32 = 7;

/// Ground offset applied against the hit direction.
const GROUND_HIT_OFFSET: f64 = 0.05;

/// Probe inflation used to check whether a landed arrow lost its support.
const FALL_PROBE_INFLATION: f64 = 0.06;

const DEFAULT_BASE_DAMAGE: f64 = 2.0;

/// Arrow damage is clamped to the `int` range before rounding.
const MAX_ARROW_DAMAGE: f64 = 2_147_483_647.0;

/// Ticks an entity burns when hit by a flaming arrow.
const FIRE_TICKS_ON_HIT: i32 = 100;

/// Horizontal knockback scale applied by the knockback enchantment.
const KNOCKBACK_VELOCITY_SCALE: f64 = 0.6;

/// Upward lift added to knockback.
const KNOCKBACK_LIFT: f64 = 0.1;

/// Velocity below this is treated as stopped.
const STOPPED_VELOCITY_SQUARED: f64 = 1.0e-7;

/// Deflection power applied when a hit does not hurt.
const HIT_DEFLECTION_POWER: f64 = 0.2;

/// Spread applied per axis when an unsupported arrow starts falling.
const FALL_SPREAD: f32 = 0.2;

/// Offset applied when dropping a stopped arrow as an item.
const PICKUP_SPAWN_OFFSET: DVec3 = DVec3::new(0.0, 0.1, 0.0);

/// Entity search box inflation.
const ENTITY_SEARCH_INFLATE: f64 = 1.0;

const CRIT_DAMAGE_DIVISOR: i32 = 2;
const CRIT_DAMAGE_BASE: i32 = 2;

const HIT_SOUND_PITCH_BASE: f32 = 1.2;
const HIT_SOUND_PITCH_RANDOM_RANGE: f32 = 0.2;
const HIT_SOUND_PITCH_OFFSET: f32 = 0.9;

fn hit_sound_pitch() -> f32 {
    HIT_SOUND_PITCH_BASE
        / (rand::random::<f32>() * HIT_SOUND_PITCH_RANDOM_RANGE + HIT_SOUND_PITCH_OFFSET)
}

const CRIT_FLAG: i8 = 1 << 0;
const NO_PHYSICS_FLAG: i8 = 1 << 1;

/// How this arrow can be picked up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArrowPickup {
    /// Cannot be picked up.
    Disallowed,
    /// Can be picked up by any player.
    Allowed,
    /// Can only be picked up in creative mode.
    CreativeOnly,
}

impl ArrowPickup {
    #[must_use]
    pub const fn from_legacy_byte(value: i8) -> Self {
        match value {
            1 => Self::Allowed,
            2 => Self::CreativeOnly,
            _ => Self::Disallowed,
        }
    }

    #[must_use]
    pub const fn legacy_byte(self) -> i8 {
        match self {
            Self::Disallowed => 0,
            Self::Allowed => 1,
            Self::CreativeOnly => 2,
        }
    }
}

struct ArrowState {
    last_state: Option<BlockStateId>,
    in_ground_time: i32,
    pickup: ArrowPickup,
    shake_time: i32,
    life: i32,
    base_damage: f64,
    sound_event: SoundEventRef,
    default_sound_event: SoundEventRef,
    default_pickup_item: ItemStack,
    ignored_entity_ids: Vec<i32>,
    pickup_item_stack: ItemStack,
    weapon: Option<ItemStack>,
}

/// Runtime state shared by arrow-like projectiles.
pub struct ArrowBase {
    state: SyncMutex<ArrowState>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `ArrowBase`.
unsafe impl DowncastType for ArrowBase {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/arrow");
}

impl Component for ArrowBase {
    fn save(&self, _owner: &dyn Entity, _nbt: &mut NbtCompound) {
        // Saved by `arrow::save` alongside synced arrow flags and pickup item hooks.
    }

    fn load(&self, _owner: &dyn Entity, _nbt: BorrowedNbtCompoundView<'_, '_>) {
        // Loaded by `arrow::load` so concrete arrows update synced data on pickup-item load.
    }
}

impl ArrowBase {
    #[must_use]
    pub(crate) fn new(default_sound_event: SoundEventRef, default_pickup_item: ItemStack) -> Self {
        Self {
            state: SyncMutex::new(ArrowState {
                last_state: None,
                in_ground_time: 0,
                pickup: ArrowPickup::Disallowed,
                shake_time: 0,
                life: 0,
                base_damage: DEFAULT_BASE_DAMAGE,
                sound_event: default_sound_event,
                default_sound_event,
                ignored_entity_ids: Vec::new(),
                pickup_item_stack: default_pickup_item.clone(),
                default_pickup_item,
                weapon: None,
            }),
        }
    }

    pub(crate) fn set_last_state(&self, last_state: Option<BlockStateId>) {
        self.state.lock().last_state = last_state;
    }

    #[must_use]
    pub(crate) fn last_state(&self) -> Option<BlockStateId> {
        self.state.lock().last_state
    }

    #[must_use]
    pub(crate) fn in_ground_time(&self) -> i32 {
        self.state.lock().in_ground_time
    }

    pub(crate) fn set_in_ground_time(&self, in_ground_time: i32) {
        self.state.lock().in_ground_time = in_ground_time;
    }

    pub(crate) fn increment_in_ground_time(&self) {
        self.state.lock().in_ground_time += 1;
    }

    #[must_use]
    pub(crate) fn pickup(&self) -> ArrowPickup {
        self.state.lock().pickup
    }

    pub(crate) fn set_pickup(&self, pickup: ArrowPickup) {
        self.state.lock().pickup = pickup;
    }

    #[must_use]
    pub(crate) fn shake_time(&self) -> i32 {
        self.state.lock().shake_time
    }

    pub(crate) fn set_shake_time(&self, shake_time: i32) {
        self.state.lock().shake_time = shake_time;
    }

    pub(crate) fn decrement_shake_time(&self) {
        let mut state = self.state.lock();
        if state.shake_time > 0 {
            state.shake_time -= 1;
        }
    }

    #[must_use]
    pub(crate) fn life(&self) -> i32 {
        self.state.lock().life
    }

    pub(crate) fn increment_life(&self) -> i32 {
        let mut state = self.state.lock();
        state.life += 1;
        state.life
    }

    pub(crate) fn set_life(&self, life: i32) {
        self.state.lock().life = life;
    }

    #[must_use]
    pub(crate) fn base_damage(&self) -> f64 {
        self.state.lock().base_damage
    }

    pub(crate) fn set_base_damage(&self, base_damage: f64) {
        self.state.lock().base_damage = base_damage;
    }

    #[must_use]
    pub(crate) fn sound_event(&self) -> SoundEventRef {
        self.state.lock().sound_event
    }

    pub(crate) fn set_sound_event(&self, sound_event: SoundEventRef) {
        self.state.lock().sound_event = sound_event;
    }

    #[must_use]
    pub(crate) fn default_sound_event(&self) -> SoundEventRef {
        self.state.lock().default_sound_event
    }

    #[must_use]
    pub(crate) fn default_pickup_item(&self) -> ItemStack {
        self.state.lock().default_pickup_item.clone()
    }

    pub(crate) fn ignore_entity(&self, entity_id: i32) {
        let mut state = self.state.lock();
        if !state.ignored_entity_ids.contains(&entity_id) {
            state.ignored_entity_ids.push(entity_id);
        }
    }

    #[must_use]
    pub(crate) fn is_ignored(&self, entity_id: i32) -> bool {
        self.state.lock().ignored_entity_ids.contains(&entity_id)
    }

    #[must_use]
    pub(crate) fn ignored_entity_count(&self) -> usize {
        self.state.lock().ignored_entity_ids.len()
    }

    pub(crate) fn clear_ignored(&self) {
        self.state.lock().ignored_entity_ids.clear();
    }

    #[must_use]
    pub(crate) fn pickup_item_stack(&self) -> ItemStack {
        self.state.lock().pickup_item_stack.clone()
    }

    pub(crate) fn set_pickup_item_stack(&self, item_stack: ItemStack) {
        let mut state = self.state.lock();
        state.pickup_item_stack = if item_stack.is_empty() {
            state.default_pickup_item.clone()
        } else {
            item_stack
        };
    }

    #[must_use]
    pub(crate) fn weapon(&self) -> Option<ItemStack> {
        self.state.lock().weapon.clone()
    }

    pub(crate) fn set_weapon(&self, weapon: Option<ItemStack>) {
        self.state.lock().weapon = weapon;
    }
}

/// A concrete type in the `AbstractArrow` hierarchy.
pub trait AbstractArrow:
    projectile::Parts + EntityTable<Layer: IsA<AbstractArrowLayer>> + Has<ArrowBase>
{
    /// Returns the synced `AbstractArrow` data layer.
    fn abstract_arrow_data(&self) -> MappedMutexGuard<'_, AbstractArrowEntityData>;

    /// Returns this arrow's shared state component.
    fn arrow_base(&self) -> &ArrowBase {
        self.component()
    }

    /// Updates the pickup item stack (concrete arrows may sync visuals from it).
    fn set_pickup_item_stack(&self, item_stack: ItemStack) {
        self.arrow_base().set_pickup_item_stack(item_stack);
    }

    /// Runs subclass post-hurt effects on a living target.
    fn do_post_hurt_effects(&self, _mob: &Living<'_>) {}

    /// Inertia applied while in water.
    fn water_inertia(&self) -> f32 {
        DEFAULT_WATER_INERTIA
    }

    /// Sets the crit arrow synced flag.
    fn set_crit_arrow(&self, crit_arrow: bool) {
        set_flag(self, CRIT_FLAG, crit_arrow);
    }

    /// Returns whether the crit arrow synced flag is set.
    fn is_crit_arrow(&self) -> bool {
        *self.abstract_arrow_data().id_flags.get() & CRIT_FLAG != 0
    }

    /// Sets the synced pierce level.
    fn set_pierce_level(&self, pierce_level: i8) {
        self.abstract_arrow_data().pierce_level.set(pierce_level);
    }

    /// Returns the synced pierce level.
    fn pierce_level(&self) -> i8 {
        *self.abstract_arrow_data().pierce_level.get()
    }

    /// Sets the synced in-ground flag.
    fn set_in_ground(&self, in_ground: bool) {
        self.abstract_arrow_data().in_ground.set(in_ground);
    }

    /// Returns whether this arrow is stuck in the ground.
    fn in_ground(&self) -> bool {
        *self.abstract_arrow_data().in_ground.get()
    }

    /// Returns the number of ticks this arrow has spent in the ground.
    fn in_ground_time(&self) -> i32 {
        self.arrow_base().in_ground_time()
    }

    /// Returns the owner when present, otherwise the arrow itself.
    fn effect_source(&self) -> Option<SharedEntity> {
        self.projectile().owner().or_else(|| self.shared())
    }
}

/// Property overrides shared by arrow-like projectiles.
#[must_use]
pub const fn entity_props<E: AbstractArrow>() -> EntityProps<E, AbstractArrowLayer> {
    EntityProps {
        tick: tick::<E>,
        default_gravity: |_| ARROW_GRAVITY,
        sound_source: |_| SoundSource::Neutral,
        is_pushed_by_fluid: is_pushed_by_fluid::<E>,
        push_impulse: push_impulse::<E>,
        on_above_bubble_column: on_above_bubble_column::<E>,
        on_inside_bubble_column: on_inside_bubble_column::<E>,
        is_pickable: is_pickable::<E>,
        attackable: attackable::<E>,
        set_no_physics: set_no_physics::<E>,
        move_entity: move_entity::<E>,
        player_touch: player_touch::<E>,
        with_weapon_item: with_weapon_item::<E>,
        ..projectile::entity_props().inherited()
    }
}

/// Projectile property overrides shared by arrow-like projectiles.
#[must_use]
pub const fn projectile_props<E: AbstractArrow>() -> ProjectileProps<E, AbstractArrowLayer> {
    ProjectileProps {
        shoot: shoot::<E>,
        set_owner: set_owner::<E>,
        apply_on_projectile_spawned: apply_on_projectile_spawned::<E>,
        can_hit_entity: can_hit_entity::<E>,
        on_hit_entity: on_hit_entity::<E>,
        on_hit_block: on_hit_block::<E>,
        should_bounce_on_world_border: |_| true,
        ..ProjectileProps::new().inherited()
    }
}

/// `AbstractArrow`'s [`EntityProps::tick`].
pub fn tick<E: AbstractArrow>(arrow: &E) {
    let physics_enabled = !arrow.no_physics();
    let movement = arrow.velocity();
    let block_pos = arrow.block_position();
    let Some(world) = arrow.level() else {
        projectile::tick(arrow);
        return;
    };

    let block_state = world.get_block_state(block_pos);
    if !block_state.is_air() && physics_enabled {
        let position = arrow.position();
        let boxes = BLOCK_BEHAVIORS
            .get_behavior(block_state.get_block())
            .get_collision_boxes(
                block_state,
                world.as_ref(),
                block_pos,
                BlockCollisionContext::empty(),
            );
        if boxes
            .iter()
            .any(|aabb| aabb.at_block(block_pos).contains(position))
        {
            arrow.set_velocity(DVec3::ZERO);
            arrow.set_in_ground(true);
        }
    }

    arrow.arrow_base().decrement_shake_time();

    if arrow.is_in_water_or_rain() {
        arrow.clear_fire();
    }

    if arrow.in_ground() && physics_enabled {
        if arrow.arrow_base().last_state() != Some(block_state) && should_fall(arrow) {
            start_falling(arrow);
        } else {
            tick_despawn(arrow);
        }

        arrow.arrow_base().increment_in_ground_time();
        if arrow.is_alive() {
            arrow.apply_effects_from_blocks();
        }
        if let Some(synced_data) = arrow.synced_data() {
            synced_data.set_base_on_fire_flag(arrow.remaining_fire_ticks() > 0);
        }
        return;
    }

    arrow.arrow_base().set_in_ground_time(0);
    let original_position = arrow.position();

    if arrow.is_in_water() {
        apply_inertia(arrow, arrow.water_inertia());
        // VANILLA CLIENT-LOCAL: `AbstractArrow.addBubbleParticles` only
        // spawns client-side bubble particles.
    }

    if arrow.is_crit_arrow() {
        // VANILLA CLIENT-LOCAL: `AbstractArrow.tick` only spawns client-side
        // crit particles.
    }

    let horizontal = (movement.x * movement.x + movement.z * movement.z).sqrt();
    let y_rot = if physics_enabled {
        movement.x.atan2(movement.z)
    } else {
        (-movement.x).atan2(-movement.z)
    }
    .to_degrees() as f32;
    let x_rot = movement.y.atan2(horizontal).to_degrees() as f32;
    let (yaw, pitch) = arrow.rotation();
    arrow.set_rotation((lerp_rotation(yaw, y_rot), lerp_rotation(pitch, x_rot)));

    arrow.projectile().check_left_owner();
    if physics_enabled {
        let block_hit = world.clip_including_border(
            original_position,
            original_position + movement,
            ClipBlockShape::Collider,
            ClipFluid::None,
            BlockCollisionContext::entity(arrow.position().y, arrow.is_descending()),
        );
        step_move_and_hit(arrow, block_hit);
    } else {
        if let Err(error) = arrow.try_set_position(original_position + movement) {
            log::debug!(
                "Rejected no-physics arrow movement for entity {}: {error}",
                arrow.id()
            );
        }
        arrow.apply_effects_from_blocks();
    }

    if !arrow.is_in_water() {
        apply_inertia(arrow, ARROW_AIR_DRAG as f32);
    }

    if physics_enabled && !arrow.in_ground() {
        arrow.apply_gravity();
    }

    projectile::tick(arrow);
}

/// `AbstractArrow`'s [`ProjectileProps::shoot`].
pub fn shoot<E: AbstractArrow>(arrow: &E, direction: DVec3, power: f32, uncertainty: f32) {
    projectile::shoot(arrow, direction, power, uncertainty);
    arrow.arrow_base().set_life(0);
}

/// Applies the pickup item's effects, then the firing weapon's effects when the
/// weapon is a different item (for example a bow firing an arrow).
pub fn apply_on_projectile_spawned<E: AbstractArrow>(
    arrow: &E,
    world: &World,
    pickup_item_stack: &mut ItemStack,
) {
    projectile::apply_on_projectile_spawned(arrow, world, pickup_item_stack);

    let Some(mut weapon) = arrow.arrow_base().weapon() else {
        return;
    };
    if weapon.is_empty() || pickup_item_stack.item == weapon.item {
        return;
    }
    if enchantment_helper::on_projectile_spawned(
        world,
        &mut weapon,
        arrow.as_entity(),
        arrow.projectile().owner().as_ref(),
    ) {
        arrow.projectile().on_item_break(&weapon);
    }
}

fn step_move_and_hit<E: AbstractArrow>(arrow: &E, block_hit: ClipHitResult) {
    while arrow.is_alive() {
        let initial_position = arrow.position();
        let mut entities_hit = find_hit_entities(arrow, initial_position, block_hit.location);
        entities_hit.sort_by(|a, b| {
            let a_distance = initial_position.distance_squared(a.entity.position());
            let b_distance = initial_position.distance_squared(b.entity.position());
            a_distance
                .partial_cmp(&b_distance)
                .unwrap_or(Ordering::Equal)
        });

        let next_location = entities_hit
            .first()
            .map_or(block_hit.location, |hit| hit.location);
        if let Err(error) = arrow.try_set_position(next_location) {
            log::debug!(
                "Rejected arrow step movement for entity {}: {error}",
                arrow.id()
            );
            return;
        }
        arrow.apply_effects_from_blocks_between(initial_position, next_location);
        if arrow
            .base()
            .portal_process()
            .is_some_and(PortalProcessor::is_inside_portal_this_tick)
        {
            arrow.handle_portal();
        }
        if arrow.is_world_change_pending() {
            return;
        }

        if entities_hit.is_empty() {
            if arrow.is_alive() && !block_hit.miss {
                arrow
                    .projectile()
                    .hit_target_or_deflect_self(&ProjectileHit::Block {
                        location: block_hit.location,
                        hit: block_hit,
                    });
                arrow.mark_velocity_sync();
            }
            return;
        }

        if arrow.is_alive() && !arrow.no_physics() {
            let deflection = hit_targets_or_deflect_self(arrow, entities_hit);
            arrow.mark_velocity_sync();
            if arrow.pierce_level() > 0 && deflection == ProjectileDeflection::None {
                continue;
            }
        }
        return;
    }
}

fn hit_targets_or_deflect_self<E: AbstractArrow>(
    arrow: &E,
    entities_hit: Vec<EntityHitResult>,
) -> ProjectileDeflection {
    for hit in entities_hit {
        let deflection = arrow
            .projectile()
            .hit_target_or_deflect_self(&ProjectileHit::Entity(hit));
        if !arrow.is_alive() || deflection != ProjectileDeflection::None {
            return deflection;
        }
    }

    ProjectileDeflection::None
}

fn apply_inertia<E: AbstractArrow>(arrow: &E, inertia: f32) {
    arrow.set_velocity(arrow.velocity() * f64::from(inertia));
}

fn should_fall<E: AbstractArrow>(arrow: &E) -> bool {
    if !arrow.in_ground() {
        return false;
    }
    let Some(world) = arrow.level() else {
        return false;
    };
    let position = arrow.position();
    let probe = WorldAabb::from_min_max(position, position).inflate(FALL_PROBE_INFLATION);
    !WorldCollisionProvider::new(&world)
        .has_collision_with_context(&probe, BlockCollisionContext::empty())
}

fn start_falling<E: AbstractArrow>(arrow: &E) {
    arrow.set_in_ground(false);
    let movement = arrow.velocity();
    let scale = DVec3::new(
        f64::from(rand::random::<f32>() * FALL_SPREAD),
        f64::from(rand::random::<f32>() * FALL_SPREAD),
        f64::from(rand::random::<f32>() * FALL_SPREAD),
    );
    arrow.set_velocity(movement * scale);
    arrow.arrow_base().set_life(0);
}

/// An external mover that leaves the arrow unsupported makes it start falling.
pub fn move_entity<E: AbstractArrow>(
    arrow: &E,
    mover_type: MoverType,
    delta: DVec3,
) -> Option<MoveResult> {
    let result = entity::move_entity(arrow, mover_type, delta);
    if mover_type != MoverType::SelfMovement && should_fall(arrow) {
        start_falling(arrow);
    }
    result
}

/// Arrows stuck in a block ignore impulses.
pub fn push_impulse<E: AbstractArrow>(arrow: &E, impulse: DVec3) {
    if !arrow.in_ground() {
        entity::push_impulse(arrow, impulse);
    }
}

/// Stuck arrows ignore bubble columns.
pub fn on_above_bubble_column<E: AbstractArrow>(arrow: &E, drag_down: bool, pos: BlockPos) {
    if !arrow.in_ground() {
        projectile::on_above_bubble_column(arrow, drag_down, pos);
    }
}

/// Stuck arrows ignore bubble columns.
pub fn on_inside_bubble_column<E: AbstractArrow>(arrow: &E, drag_down: bool) {
    if !arrow.in_ground() {
        projectile::on_inside_bubble_column(arrow, drag_down);
    }
}

fn tick_despawn<E: AbstractArrow>(arrow: &E) {
    if arrow.arrow_base().increment_life() >= ARROW_LIFETIME_TICKS {
        arrow.set_removed(RemovalReason::Discarded);
    }
}

/// `piercedAndKilledEntities` is not tracked because it only feeds the
/// `killed_by_arrow` advancement trigger, which is not implemented.
fn reset_pierced_entities<E: AbstractArrow>(arrow: &E) {
    arrow.arrow_base().clear_ignored();
}

/// `AbstractArrow`'s [`ProjectileProps::on_hit_entity`].
#[expect(
    clippy::too_many_lines,
    reason = "mirrors vanilla AbstractArrow.onHitEntity"
)]
pub fn on_hit_entity<E: AbstractArrow>(arrow: &E, entity: &SharedEntity, _location: DVec3) {
    let Some(world) = entity.level() else {
        return;
    };

    let power = arrow.velocity().length() as f32;
    let mut arrow_damage = arrow.arrow_base().base_damage();
    let owner = arrow.projectile().owner();
    let Some(direct_entity) = arrow.shared() else {
        return;
    };
    let causing_entity = owner.clone().unwrap_or_else(|| Arc::clone(&direct_entity));
    let damage_source = DamageSource::environment(&vanilla_damage_types::ARROW)
        .with_direct_entity(direct_entity)
        .with_causing_entity(causing_entity);

    let weapon_item = arrow.arrow_base().weapon();
    if let Some(weapon_item) = weapon_item.as_ref() {
        let context = EnchantmentDamageContext::new(
            entity.entity_type(),
            owner.as_ref().map(|owner| owner.entity_type()),
            Some(arrow.entity_type()),
            &damage_source,
        );
        arrow_damage = f64::from(enchantment_helper::modify_damage(
            weapon_item,
            &context,
            arrow_damage as f32,
        ));
    }

    let mut damage = (f64::from(power) * arrow_damage)
        .clamp(0.0, MAX_ARROW_DAMAGE)
        .ceil() as i32;

    let pierce_level = arrow.pierce_level();
    if pierce_level > 0 {
        if arrow.arrow_base().ignored_entity_count() > usize::from(pierce_level as u8) {
            arrow.set_removed(RemovalReason::Discarded);
            return;
        }
        arrow.arrow_base().ignore_entity(entity.id());
    }

    if arrow.is_crit_arrow() {
        let bonus = rand::random_range(0..(damage / CRIT_DAMAGE_DIVISOR + CRIT_DAMAGE_BASE));
        damage = (i64::from(damage) + i64::from(bonus)).min(i64::from(i32::MAX)) as i32;
    }

    if let Some(owner) = owner.as_ref()
        && let Some(living_owner) = owner.as_living_entity()
    {
        living_owner.set_last_hurt_mob(Some(entity));
    }

    let remaining_fire_ticks = entity.remaining_fire_ticks();
    if arrow.is_on_fire() {
        entity.ignite_for_ticks(FIRE_TICKS_ON_HIT);
    }

    if entity.hurt(&world, &damage_source, damage as f32) {
        if let Some(mob) = entity.as_living_entity() {
            if arrow.pierce_level() <= 0 {
                mob.set_arrow_count(mob.arrow_count() + 1);
            }

            do_knockback(arrow, &mob, &damage_source);

            let context = EnchantmentPostAttackContext::new(entity, &damage_source);
            enchantment_helper::do_post_attack_effects_with_item_source(
                &world,
                entity.as_ref(),
                weapon_item,
                &context,
            );

            arrow.do_post_hurt_effects(&mob);
            if entity.as_player().is_some()
                && !arrow.is_silent()
                && let Some(owner) = owner.as_ref()
                && let Some(owner_player) = owner.as_player()
                && !Arc::ptr_eq(entity, owner)
            {
                owner_player.send_packet(CGameEvent {
                    event: GameEventType::PlayArrowHitSound,
                    data: 0.0,
                });
            }
        }

        // TODO: vanilla tracks killed entities and triggers the
        // `killed_by_arrow` advancement for player owners.

        arrow.play_sound(arrow.arrow_base().sound_event(), 1.0, hit_sound_pitch());
        if arrow.pierce_level() <= 0 {
            arrow.set_removed(RemovalReason::Discarded);
        }
    } else if entity.projectile_receives_side_effects_on_hit(false) {
        entity.set_remaining_fire_ticks(remaining_fire_ticks);
        let owner_reference = arrow.projectile().owner_reference();
        let _ = arrow.projectile().deflect_with_power(
            ProjectileDeflection::Reverse,
            Some(entity.as_ref()),
            owner_reference,
            false,
            DVec3::splat(HIT_DEFLECTION_POWER),
        );
        if arrow.velocity().length_squared() < STOPPED_VELOCITY_SQUARED {
            if arrow.arrow_base().pickup() == ArrowPickup::Allowed {
                let _ = arrow.spawn_at_location_with_offset(
                    arrow.arrow_base().pickup_item_stack(),
                    PICKUP_SPAWN_OFFSET,
                );
            }
            arrow.set_removed(RemovalReason::Discarded);
        }
    }
}

fn do_knockback<E: AbstractArrow>(arrow: &E, mob: &Living<'_>, damage_source: &DamageSource) {
    let Some(weapon_item) = arrow.arrow_base().weapon() else {
        return;
    };
    let owner = arrow.projectile().owner();
    let context = EnchantmentDamageContext::new(
        mob.entity_type(),
        owner.as_ref().map(|owner| owner.entity_type()),
        Some(arrow.entity_type()),
        damage_source,
    );
    let knockback = enchantment_helper::modify_knockback(&weapon_item, &context, 0.0);
    if knockback <= 0.0 {
        return;
    }

    let knockback_resistance = (1.0 - mob.knockback_resistance()).max(0.0);
    let scale = f64::from(knockback) * KNOCKBACK_VELOCITY_SCALE * knockback_resistance;
    let velocity = arrow.velocity();
    let horizontal = DVec3::new(velocity.x, 0.0, velocity.z);
    let length = horizontal.length();
    if length < f64::from(1.0e-5_f32) {
        return;
    }

    let movement = horizontal / length * scale;
    if movement.length_squared() > 0.0 {
        mob.push_impulse(DVec3::new(movement.x, KNOCKBACK_LIFT, movement.z));
    }
}

/// `AbstractArrow`'s [`ProjectileProps::on_hit_block`].
pub fn on_hit_block<E: AbstractArrow>(arrow: &E, hit: &ClipHitResult) {
    if let Some(world) = arrow.level() {
        arrow
            .arrow_base()
            .set_last_state(Some(world.get_block_state(hit.block_pos)));
    }
    projectile::on_hit_block(arrow, hit);
    // TODO: vanilla applies weapon block-hit enchantment effects here once
    // `EnchantmentHelper.onHitBlock` is ported.

    let movement = arrow.velocity();
    let offset =
        movement.map(|axis| if axis == 0.0 { axis } else { axis.signum() }) * GROUND_HIT_OFFSET;
    if let Err(error) = arrow.try_set_position(arrow.position() - offset) {
        log::debug!(
            "Rejected arrow ground placement for entity {}: {error}",
            arrow.id()
        );
    }
    arrow.set_velocity(DVec3::ZERO);
    arrow.play_sound(arrow.arrow_base().sound_event(), 1.0, hit_sound_pitch());
    arrow.set_in_ground(true);
    arrow.arrow_base().set_shake_time(HIT_SHAKE_TICKS);
    arrow.set_crit_arrow(false);
    arrow.set_pierce_level(0);
    arrow
        .arrow_base()
        .set_sound_event(&sound_events::ENTITY_ARROW_HIT);
    reset_pierced_entities(arrow);
}

fn find_hit_entities<E: AbstractArrow>(arrow: &E, from: DVec3, to: DVec3) -> Vec<EntityHitResult> {
    let Some(world) = arrow.level() else {
        return Vec::new();
    };
    let search_box = arrow
        .bounding_box()
        .expand_towards(arrow.velocity())
        .inflate(ENTITY_SEARCH_INFLATE);
    get_many_entity_hits(
        world.as_ref(),
        arrow.id(),
        from,
        to,
        search_box,
        compute_margin(arrow.tick_count()),
        |entity| arrow.projectile().can_hit_entity(entity),
        BlockCollisionContext::entity(arrow.position().y, arrow.is_descending()),
        false,
        false,
    )
}

/// `AbstractArrow`'s [`ProjectileProps::can_hit_entity`].
pub fn can_hit_entity<E: AbstractArrow>(arrow: &E, entity: &dyn Entity) -> bool {
    // TODO: respect team friendly fire once scoreboard teams are supported
    if entity.as_player().is_some()
        && let Some(owner) = arrow.projectile().owner()
        && let Some(owner_player) = owner.as_player()
        && !owner_player.get_world().get_game_rule(&PVP)
    {
        return false;
    }

    projectile::can_hit_entity(arrow, entity) && !arrow.arrow_base().is_ignored(entity.id())
}

/// Saves `AbstractArrow`'s additional NBT fields.
pub fn save<E: AbstractArrow>(arrow: &E, nbt: &mut NbtCompound) {
    let arrow_base = arrow.arrow_base();
    nbt.insert("life", arrow_base.life() as i16);
    if let Some(last_state) = arrow_base.last_state() {
        nbt.insert("inBlockState", block_state_nbt::save(last_state));
    }
    nbt.insert("shake", arrow_base.shake_time() as i8);
    nbt.insert("inGround", i8::from(arrow.in_ground()));
    nbt.insert("pickup", arrow_base.pickup().legacy_byte());
    nbt.insert("damage", arrow_base.base_damage());
    nbt.insert("crit", i8::from(arrow.is_crit_arrow()));
    nbt.insert("PierceLevel", arrow.pierce_level());
    nbt.insert(
        "SoundEvent",
        SoundEventHolder::Registry(arrow_base.sound_event()).to_nbt_tag(),
    );
    nbt.insert("item", arrow_base.pickup_item_stack().to_nbt_tag_ref());
    if let Some(weapon) = arrow_base.weapon() {
        nbt.insert("weapon", weapon.to_nbt_tag_ref());
    }
}

/// Loads `AbstractArrow`'s additional NBT fields.
pub fn load<E: AbstractArrow>(arrow: &E, nbt: BorrowedNbtCompoundView<'_, '_>) {
    let arrow_base = arrow.arrow_base();
    arrow_base.set_last_state(nbt.get("inBlockState").and_then(block_state_nbt::load));
    arrow_base.set_shake_time(i32::from(nbt.byte_value("shake").unwrap_or(0)) & 255);
    arrow_base.set_base_damage(nbt.double_value("damage").unwrap_or(DEFAULT_BASE_DAMAGE));
    arrow_base.set_pickup(
        nbt.byte_value("pickup")
            .map_or(ArrowPickup::Disallowed, ArrowPickup::from_legacy_byte),
    );
    arrow_base.set_sound_event(
        nbt.get("SoundEvent")
            .and_then(SoundEventHolder::from_nbt_tag)
            .and_then(|holder| holder.registry_ref())
            .unwrap_or_else(|| arrow_base.default_sound_event()),
    );
    arrow.set_pickup_item_stack(
        nbt.compound("item")
            .and_then(|compound| ItemStack::from_borrowed_compound(&compound))
            .unwrap_or_else(|| arrow_base.default_pickup_item()),
    );
    arrow_base.set_weapon(
        nbt.compound("weapon")
            .and_then(|compound| ItemStack::from_borrowed_compound(&compound)),
    );

    arrow.set_in_ground(nbt.byte_value("inGround").is_some_and(|value| value != 0));
    arrow.set_crit_arrow(nbt.byte_value("crit").is_some_and(|value| value != 0));
    arrow.set_pierce_level(nbt.byte_value("PierceLevel").unwrap_or(0));
    arrow_base.set_life(i32::from(nbt.short_value("life").unwrap_or(0)));
}

/// `AbstractArrow`'s [`EntityProps::player_touch`].
pub fn player_touch<E: AbstractArrow>(arrow: &E, player: &Arc<Player>) {
    if (arrow.in_ground() || arrow.no_physics())
        && arrow.arrow_base().shake_time() <= 0
        && try_pickup(arrow, player)
    {
        player.take(arrow, 1);
        arrow.set_removed(RemovalReason::Discarded);
    }
}

fn try_pickup<E: AbstractArrow>(arrow: &E, player: &Arc<Player>) -> bool {
    match arrow.arrow_base().pickup() {
        ArrowPickup::Disallowed => false,
        ArrowPickup::Allowed => {
            let mut item = arrow.arrow_base().pickup_item_stack();
            !item.is_empty()
                && (player.inventory.lock().add(&mut item) || player.has_infinite_materials())
        }
        ArrowPickup::CreativeOnly => player.has_infinite_materials(),
    }
}

/// `AbstractArrow`'s [`EntityProps::is_pushed_by_fluid`].
pub fn is_pushed_by_fluid<E: AbstractArrow>(arrow: &E) -> bool {
    !arrow.in_ground()
}

/// `AbstractArrow`'s [`EntityProps::set_no_physics`]: mirrors the flag into synced data.
pub fn set_no_physics<E: AbstractArrow>(arrow: &E, no_physics: bool) {
    entity::set_no_physics(arrow, no_physics);
    set_flag(arrow, NO_PHYSICS_FLAG, no_physics);
}

/// `AbstractArrow`'s [`ProjectileProps::set_owner`]: a player owner makes an
/// otherwise disallowed arrow pickable.
pub fn set_owner<E: AbstractArrow>(arrow: &E, owner: Option<&SharedEntity>) {
    projectile::set_owner(arrow, owner);
    if arrow.arrow_base().pickup() == ArrowPickup::Disallowed
        && owner.is_some_and(|owner| owner.as_player().is_some())
    {
        arrow.arrow_base().set_pickup(ArrowPickup::Allowed);
    }
}

/// `AbstractArrow`'s [`EntityProps::is_pickable`]: inherits redirectable-only
/// and refuses while in ground.
pub fn is_pickable<E: AbstractArrow>(arrow: &E) -> bool {
    attackable(arrow) && !arrow.in_ground()
}

/// `AbstractArrow`'s [`EntityProps::with_weapon_item`].
pub fn with_weapon_item<E: AbstractArrow>(arrow: &E, visitor: &mut dyn FnMut(Option<&ItemStack>)) {
    let weapon = arrow.arrow_base().weapon();
    visitor(weapon.as_ref());
}

/// `AbstractArrow`'s [`EntityProps::attackable`].
pub fn attackable<E: AbstractArrow>(arrow: &E) -> bool {
    REGISTRY
        .entity_types
        .is_in_tag(arrow.entity_type(), EntityTypeTag::REDIRECTABLE_PROJECTILE)
}

fn set_flag<E: AbstractArrow>(arrow: &E, flag: i8, value: bool) {
    let mut data = arrow.abstract_arrow_data();
    let flags = *data.id_flags.get();
    data.id_flags
        .set(if value { flags | flag } else { flags & !flag });
}
