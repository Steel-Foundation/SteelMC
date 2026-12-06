//! Vanilla `Projectile`: entities with an owner that resolve hits along
//! their movement.
//!
//! State lives in the [`ProjectileBase`] component and behavior on the
//! [`Projectile`] view; per-type properties are [`ProjectileProps`]. The
//! `ThrowableProjectile`, `ThrowableItemProjectile` and
//! `AbstractThrownPotion` layers are the [`throwable`], [`throwable_item`] and
//! [`thrown_potion`] modules.
//!
//! The block + entity move-vector raycast mirrors `ProjectileUtil`.

pub mod arrow;
pub mod fireball;
pub mod hurting;
pub mod throwable;
pub mod throwable_item;
pub mod thrown_potion;
pub mod wind_charge;

use crate::entity::entity;
use crate::entity::prelude::*;
use std::ops::Deref;
use std::sync::{Arc, Weak};
use steel_utils::nbt::NbtValueInput as _;

use glam::DVec3;
use parking_lot::MutexGuard;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use simdnbt::{FromNbtTag as _, ToNbtTag as _};
use steel_math::{DEG_TO_RAD, DEGREE_180, DEGREE_360};
use steel_math::{trig, vector};
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::data_components::{AdventureModePredicate, vanilla_components::CAN_BREAK};
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entity_type_tags::EntityTypeTag;
use steel_registry::vanilla_game_rules::{MOB_GRIEFING, PROJECTILES_CAN_BREAK_BLOCKS};
use steel_registry::{REGISTRY, TaggedRegistryExt as _, vanilla_damage_types, vanilla_game_events};
use steel_utils::locks::SyncMutex;
use steel_utils::types::GameType;
use steel_utils::{BlockPos, DowncastType, DowncastTypeKey, WorldAabb};
use uuid::Uuid;

use crate::behavior::{BLOCK_BEHAVIORS, BlockCollisionContext};
use crate::enchantment_helper;
use crate::entity::component::props::layer_props;
use crate::entity::component::{Component, Components as _, Has};
use crate::entity::damage::DamageSource;
use crate::entity::{Entity, EntityProps, EntityReference, EntityTable, Living, SharedEntity};
use crate::player::Player;
use crate::player::game_mode::predicate_matches;
use crate::world::game_event::GameEventContext;
use crate::world::{ClipBlockShape, ClipFluid, ClipHitResult, World};

use super::{
    BUBBLE_COLUMN_ABOVE_UP_ACCELERATION, BUBBLE_COLUMN_DOWN_ACCELERATION,
    BUBBLE_COLUMN_INSIDE_UP_ACCELERATION,
};

pub(crate) use arrow::{ArrowBase, ArrowPickup};
pub use hurting::{HurtingProjectileBase, INITIAL_ACCELERATION_POWER};
pub use thrown_potion::{SPLASH_HORIZONTAL_REACH, SPLASH_RANGE_SQ, SPLASH_VERTICAL_REACH};
pub use wind_charge::AbstractWindCharge;

const CAN_BREAK_TAG: &str = "can_break";
const WORLD_BORDER_REVERSE_POWER: DVec3 = DVec3::splat(0.2);
/// Per-axis spread scale in `Projectile.shoot` (`0.0172275 * uncertainty`).
const SHOOT_INACCURACY_SCALE: f64 = 0.0172_275;
/// Spawn offset below the shooter's eye for thrown item projectiles.
const THROWN_ITEM_SPAWN_EYE_OFFSET: f32 = 0.1;
const ROTATION_LERP_FACTOR: f32 = 0.2;
const NORMALIZE_EPSILON: f64 = 1.0e-5;

mod hit_margin {
    pub const START_TICKS: i32 = 2;
    pub const RAMP_TICKS: f32 = 20.0;
    pub const MAX: f32 = 0.3;
}

mod reverse_deflection {
    pub const MIN_ROTATION_DEGREES: f32 = 170.0;
    pub const MAX_ROTATION_DEGREES: f32 = 190.0;
    pub const VELOCITY_SCALE: f64 = -0.5;
}

/// Returns a triangle-distributed random value.
#[must_use]
pub fn triangle_random(mode: f64, deviation: f64) -> f64 {
    mode + deviation * (rand::random::<f64>() - rand::random::<f64>())
}

/// Result of a projectile move-vector raycast (vanilla `HitResult`).
pub enum ProjectileHit {
    /// Block or world border.
    Block {
        /// Exact entry location.
        location: DVec3,
        /// The underlying block clip result.
        hit: ClipHitResult,
    },
    /// Entity hit.
    Entity(EntityHitResult),
}

impl ProjectileHit {
    /// Returns the world-space hit location.
    #[must_use]
    pub const fn location(&self) -> DVec3 {
        match self {
            Self::Block { location, .. } => *location,
            Self::Entity(hit) => hit.location,
        }
    }
}

/// A projectile-versus-entity raycast hit (vanilla `EntityHitResult`).
pub struct EntityHitResult {
    /// The entity that was hit.
    pub entity: SharedEntity,
    /// The world-space location of the hit.
    pub location: DVec3,
}

/// Vanilla projectile deflection behaviors (`ProjectileDeflection`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectileDeflection {
    /// Continue with normal hit handling.
    None,
    /// Reverse the projectile with Vanilla's randomized yaw adjustment.
    Reverse,
    /// Redirect the projectile along the deflecting entity's look direction.
    AimDeflect,
    /// Redirect the projectile along the deflecting entity's movement direction.
    MomentumDeflect,
}

impl ProjectileDeflection {
    fn apply(
        self,
        projectile: &Projectile<'_>,
        deflecting_entity: Option<&dyn Entity>,
        power: DVec3,
    ) {
        match self {
            Self::None => {}
            Self::Reverse => {
                let rotation = rand::random_range(
                    reverse_deflection::MIN_ROTATION_DEGREES
                        ..reverse_deflection::MAX_ROTATION_DEGREES,
                );
                projectile.set_velocity(
                    projectile.velocity() * (power * reverse_deflection::VELOCITY_SCALE),
                );
                projectile
                    .base()
                    .set_y_rot(projectile.rotation().0 + rotation);
                let (old_yaw, old_pitch) = projectile.base().old_rotation();
                projectile
                    .base()
                    .set_old_rotation((old_yaw + rotation, old_pitch));
                projectile.mark_velocity_sync();
            }
            Self::AimDeflect => {
                let Some(entity) = deflecting_entity else {
                    return;
                };
                projectile.set_velocity(entity.look_angle() * power);
                projectile.mark_velocity_sync();
            }
            Self::MomentumDeflect => {
                let Some(entity) = deflecting_entity else {
                    return;
                };
                let movement = entity.known_speed();
                let length = movement.length();
                let normalized = if length < NORMALIZE_EPSILON {
                    DVec3::ZERO
                } else {
                    movement / length
                };
                projectile.set_velocity(normalized * power);
                projectile.mark_velocity_sync();
            }
        }
    }
}

struct ProjectileState {
    owner: Option<EntityReference>,
    left_owner: bool,
    left_owner_checked: bool,
    has_been_shot: bool,
    last_deflected_by: Option<Weak<dyn Entity>>,
    /// Blocks an adventure-restricted projectile may still break.
    can_break: Option<AdventureModePredicate>,
}

/// State of a vanilla `Projectile`: its owner and whether it has been shot
/// and has left its owner.
pub struct ProjectileBase {
    state: SyncMutex<ProjectileState>,
}

impl ProjectileBase {
    /// A projectile with no owner that has not been shot.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: SyncMutex::new(ProjectileState {
                owner: None,
                left_owner: false,
                left_owner_checked: false,
                has_been_shot: false,
                last_deflected_by: None,
                can_break: None,
            }),
        }
    }
}

impl Default for ProjectileBase {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: This key is owned by Steel and uniquely identifies `ProjectileBase`.
unsafe impl DowncastType for ProjectileBase {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/projectile");
}

impl Component for ProjectileBase {
    fn save(&self, _owner: &dyn Entity, nbt: &mut NbtCompound) {
        let state = self.state.lock();
        if let Some(owner) = &state.owner {
            owner.store(nbt, "Owner");
        }
        if state.left_owner {
            nbt.insert("LeftOwner", 1i8);
        }
        nbt.insert("HasBeenShot", i8::from(state.has_been_shot));
        if let Some(can_break) = &state.can_break {
            nbt.insert(CAN_BREAK_TAG, can_break.clone().to_nbt_tag());
        }
    }

    fn load(&self, _owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let mut state = self.state.lock();
        state.owner = EntityReference::read(&nbt, "Owner");
        state.left_owner = nbt.byte_value("LeftOwner").is_some_and(|value| value != 0);
        state.has_been_shot = nbt
            .byte_value("HasBeenShot")
            .is_some_and(|value| value != 0);
        state.can_break = nbt
            .get(CAN_BREAK_TAG)
            .and_then(AdventureModePredicate::from_nbt_tag);
    }
}

layer_props! {
    /// Per-type properties of a vanilla `Projectile`.
    pub struct ProjectileProps<E>: ProjectileMethods for Projectile
    where E: Parts,
    layer ProjectileLayer,
    table ProjectileTable::PROJECTILE,
    component ProjectileBase {
        /// `Projectile.deflect` with the strength of the deflection on each axis.
        fn deflect_with_power(
            deflection: ProjectileDeflection,
            deflecting_entity: Option<&dyn Entity>,
            new_owner: Option<EntityReference>,
            by_attack: bool,
            power: DVec3,
        ) -> bool;
        /// `Projectile.onDeflection`.
        fn on_deflection(by_attack: bool);
        /// `Projectile.shouldBounceOnWorldBorder`.
        fn should_bounce_on_world_border() -> bool;
        /// `Projectile.calculateHorizontalHurtKnockbackDirection`.
        fn horizontal_hurt_knockback_direction(hurt_entity: &Living<'_>, source: &DamageSource) -> (f64, f64);
        /// `Projectile.onHit`: dispatches to the entity or block hit.
        fn on_hit(hit: &ProjectileHit);
        /// `Projectile.onHitEntity`.
        fn on_hit_entity(target: &SharedEntity, location: DVec3);
        /// `Projectile.onHitBlock`: the block's projectile reaction.
        fn on_hit_block(hit: &ClipHitResult);
        /// `Projectile.canHitEntity`.
        fn can_hit_entity(target: &dyn Entity) -> bool;
        /// `Projectile.setOwner`.
        fn set_owner(owner: Option<&SharedEntity>);
        /// `Projectile.shoot`.
        fn shoot(direction: DVec3, power: f32, uncertainty: f32);
        /// `Projectile.applyOnProjectileSpawned`.
        fn apply_on_projectile_spawned(world: &World, pickup_item_stack: &mut ItemStack);
        /// `Projectile.onItemBreak`.
        fn on_item_break(item: &ItemStack);
    }
}

/// An entity seen as a vanilla `Projectile`.
#[derive(Clone, Copy)]
pub struct Projectile<'a> {
    entity: &'a (dyn Entity + 'static),
    base: &'a ProjectileBase,
    methods: &'a dyn ProjectileMethods,
}

impl<'a> Projectile<'a> {
    /// Pairs a concrete projectile with its state.
    #[must_use]
    pub fn new<E: ProjectileTable>(entity: &'a E) -> Self {
        Self {
            entity,
            base: entity.get::<ProjectileBase>(),
            methods: entity,
        }
    }

    /// Returns `entity` as a projectile, if it is one.
    #[must_use]
    pub fn of(entity: &'a (dyn Entity + 'static)) -> Option<Self> {
        let methods = entity.as_projectile_methods()?;
        Some(Self {
            entity,
            base: methods.layer_component(),
            methods,
        })
    }

    /// Returns the entity this view belongs to.
    #[must_use]
    pub const fn entity(&self) -> &'a (dyn Entity + 'static) {
        self.entity
    }
}

impl Deref for Projectile<'_> {
    type Target = dyn Entity;

    fn deref(&self) -> &Self::Target {
        self.entity
    }
}

/// A concrete projectile type: its component and its property table.
pub trait ProjectileTable: EntityTable<Layer: IsA<ProjectileLayer>> + Has<ProjectileBase> {
    /// The `Projectile` properties this type runs, built on its layer's preset.
    const PROJECTILE: ProjectileProps<Self>;
}

/// Every projectile type; keeps generic bounds short.
pub trait Parts: ProjectileTable {
    /// Returns this entity as a projectile.
    fn projectile(&self) -> Projectile<'_>;
}

impl<E: ProjectileTable> Parts for E {
    fn projectile(&self) -> Projectile<'_> {
        Projectile::new(self)
    }
}

/// `Projectile`'s [`EntityProps::tick`].
///
/// `Projectile.tick` around its `super.tick()`: announces the shot once
/// and tracks leaving the owner.
pub fn tick<E: Parts>(entity: &E) {
    let projectile = &entity.projectile();
    if !projectile.has_been_shot() {
        let owner = projectile.owner();
        projectile.game_event_with_source_entity(
            &vanilla_game_events::PROJECTILE_SHOOT,
            owner.as_deref(),
        );
        projectile.state().has_been_shot = true;
    }
    projectile.check_left_owner();
    entity::tick(entity);
    projectile.state().left_owner_checked = false;
}

/// `Projectile`'s [`EntityProps::hurt`].
///
/// `Projectile.hurtServer`: marks hurt unless invulnerable to the base
/// checks, but never takes damage.
pub fn hurt<E: Parts>(entity: &E, _: &World, source: &DamageSource, _: f32) -> bool {
    let projectile = &entity.projectile();
    if !projectile.is_invulnerable_to_base(source) {
        projectile.mark_hurt();
    }
    false
}

/// `Projectile`'s [`EntityProps::is_pickable`].
pub fn is_pickable<E: Parts>(projectile: &E) -> bool {
    REGISTRY.entity_types.is_in_tag(
        projectile.entity_type(),
        EntityTypeTag::REDIRECTABLE_PROJECTILE,
    )
}

/// `Projectile`'s [`EntityProps::dimension_changing_delay`].
#[must_use]
pub const fn dimension_changing_delay<E: Parts>(_: &E) -> i32 {
    2
}

/// `Projectile`'s [`EntityProps::may_interact`].
pub fn may_interact<E: Parts>(projectile: &E, world: &World, pos: BlockPos) -> bool {
    projectile.projectile().may_interact(world, pos)
}

/// `Projectile`'s [`EntityProps::on_above_bubble_column`].
pub fn on_above_bubble_column<E: Parts>(projectile: &E, drag_down: bool, pos: BlockPos) {
    projectile
        .projectile()
        .on_above_bubble_column(drag_down, pos);
}

/// `Projectile`'s [`EntityProps::on_inside_bubble_column`].
pub fn on_inside_bubble_column<E: Parts>(projectile: &E, drag_down: bool) {
    projectile.projectile().on_inside_bubble_column(drag_down);
}

/// `Projectile`'s [`EntityProps::spawn_data`].
pub fn spawn_data<E: Parts>(projectile: &E) -> i32 {
    projectile
        .projectile()
        .owner()
        .map_or(0, |owner| owner.id())
}

/// `Projectile`'s [`EntityProps::restore_owner_reference`].
pub fn restore_owner_reference<E: Parts>(projectile: &E, owner: &SharedEntity) {
    projectile.projectile().cache_owner(owner);
}

/// Copies the item's adventure block-breaking predicate when the item creates a projectile.
pub fn apply_implicit_item_components<E: Parts>(projectile: &E, item_stack: &ItemStack) {
    if let Some(can_break) = item_stack.get(CAN_BREAK) {
        projectile.projectile().state().can_break = Some(can_break.clone());
    }
    entity::apply_implicit_item_components(projectile, item_stack);
}

/// `Projectile`'s overrides of the entity properties.
#[must_use]
pub const fn entity_props<E: Parts>() -> EntityProps<E, ProjectileLayer> {
    EntityProps {
        tick: tick::<E>,
        hurt: hurt::<E>,
        is_pickable: is_pickable::<E>,
        dimension_changing_delay: dimension_changing_delay::<E>,
        may_interact: may_interact::<E>,
        on_above_bubble_column: on_above_bubble_column::<E>,
        on_inside_bubble_column: on_inside_bubble_column::<E>,
        spawn_data: spawn_data::<E>,
        restore_owner_reference: restore_owner_reference::<E>,
        apply_implicit_item_components: apply_implicit_item_components::<E>,
        ..EntityProps::new().inherited()
    }
}

impl<'a> Projectile<'a> {
    fn state(&self) -> MutexGuard<'a, ProjectileState> {
        self.base.state.lock()
    }

    /// Sets the owner from a saved UUID, clearing any cached live owner.
    pub fn set_owner_uuid(&self, owner: Option<Uuid>) {
        self.state().owner = owner.map(EntityReference::from_uuid);
    }

    /// Caches a live owner when it matches the saved owner UUID.
    pub fn cache_owner(&self, owner: &SharedEntity) {
        if let Some(reference) = &self.state().owner {
            reference.cache_entity(owner);
        }
    }

    /// The owner's UUID, if any.
    #[must_use]
    pub fn owner_uuid(&self) -> Option<Uuid> {
        self.state().owner.as_ref().map(EntityReference::uuid)
    }

    /// Returns the stored owner reference without resolving it to a live entity.
    #[must_use]
    pub fn owner_reference(&self) -> Option<EntityReference> {
        self.state().owner.clone()
    }

    /// The live owner: the cached entity, or the owner UUID looked up in the
    /// current domain.
    #[must_use]
    pub fn owner(&self) -> Option<SharedEntity> {
        let world = self.level()?;
        let owner = self.state().owner.clone()?;
        owner.get_entity(&world)
    }

    /// `DamageSources.thrown`: damage from this projectile, caused by its
    /// owner.
    #[must_use]
    pub fn thrown_damage(&self) -> Option<DamageSource> {
        let damage = DamageSource::environment(&vanilla_damage_types::THROWN)
            .with_direct_entity(self.shared()?);
        Some(match self.owner() {
            Some(owner) => damage.with_causing_entity(owner),
            None => damage,
        })
    }

    /// `Projectile.mayInteract`: the owning player's build permission, or the
    /// mobGriefing rule for a non-player owner.
    #[must_use]
    pub fn may_interact(&self, world: &World, pos: BlockPos) -> bool {
        let Some(owner) = self.owner() else {
            return true;
        };
        if owner.as_player().is_some() {
            return owner.may_interact(world, pos);
        }
        world.get_game_rule(&MOB_GRIEFING)
    }

    /// Returns whether this projectile may break the block at `pos`: it must be an
    /// impact projectile, `projectilesCanBreakBlocks` must be on, and adventure
    /// rules must allow it.
    #[must_use]
    pub fn may_break(&self, world: &World, pos: BlockPos) -> bool {
        REGISTRY
            .entity_types
            .is_in_tag(self.entity_type(), EntityTypeTag::IMPACT_PROJECTILES)
            && world.get_game_rule(&PROJECTILES_CAN_BREAK_BLOCKS)
            && self.can_break_block_in_adventure_mode(world, pos)
    }

    /// Projectiles owned by an adventure player or a non-player, or ownerless in an
    /// adventure-default world, only break blocks matched by their `can_break` predicate.
    fn can_break_block_in_adventure_mode(&self, world: &World, pos: BlockPos) -> bool {
        let owner = self.owner();
        let restricted = (owner.is_some() || world.default_gamemode() == GameType::Adventure)
            && owner
                .as_ref()
                .and_then(|owner| owner.as_player())
                .is_none_or(|player| player.game_mode() == GameType::Adventure);
        !restricted || self.can_break_block(world, pos)
    }

    /// Tests only the `can_break` predicate copied from the spawn stack,
    /// mirroring `ItemStack.canBreakBlockInAdventureMode`.
    #[must_use]
    pub fn can_break_block(&self, world: &World, pos: BlockPos) -> bool {
        self.state()
            .can_break
            .as_ref()
            .is_some_and(|predicate| predicate_matches(predicate, world, pos))
    }

    /// Returns whether `entity` is this projectile's owner.
    #[must_use]
    pub fn owned_by(&self, entity: &dyn Entity) -> bool {
        self.owner_uuid() == Some(entity.uuid())
    }

    /// Whether this projectile has been shot, as opposed to just spawned.
    #[must_use]
    pub fn has_been_shot(&self) -> bool {
        self.state().has_been_shot
    }

    /// Whether this projectile has moved out of its owner's collision range.
    #[must_use]
    pub fn left_owner(&self) -> bool {
        self.state().left_owner
    }

    /// Updates [`Self::left_owner`], at most once per tick.
    pub(super) fn check_left_owner(&self) {
        {
            let mut state = self.state();
            if state.left_owner || state.left_owner_checked {
                return;
            }
            state.left_owner_checked = true;
        }
        let left = self.is_outside_owner_collision_range();
        self.state().left_owner = left;
    }

    /// Returns whether this projectile's expanded bounding box no longer
    /// overlaps its owner or any entity riding the same vehicle tree.
    #[must_use]
    pub fn is_outside_owner_collision_range(&self) -> bool {
        let Some(owner) = self.owner() else {
            return true;
        };
        let aabb = self
            .bounding_box()
            .expand_towards(self.velocity())
            .inflate(1.0);
        let root_vehicle = owner.root_vehicle().unwrap_or_else(|| Arc::clone(&owner));
        let mut to_check = vec![root_vehicle];
        let mut visited = Vec::new();

        while let Some(entity) = to_check.pop() {
            let entity_id = entity.id();
            if visited.contains(&entity_id) {
                continue;
            }
            visited.push(entity_id);

            if entity.is_pickable() && aabb.intersects(entity.bounding_box()) {
                return false;
            }
            to_check.extend(entity.passengers());
        }

        true
    }

    /// The velocity for shooting toward `direction` at `power`, with random
    /// spread scaled by `uncertainty`.
    #[must_use]
    pub fn movement_to_shoot(direction: DVec3, power: f32, uncertainty: f32) -> DVec3 {
        let deviation = SHOOT_INACCURACY_SCALE * f64::from(uncertainty);
        let jitter = DVec3::new(
            triangle_random(0.0, deviation),
            triangle_random(0.0, deviation),
            triangle_random(0.0, deviation),
        );
        (vector::normalize(direction) + jitter) * f64::from(power)
    }

    /// Shoots this projectile at `(x, y, z)`.
    pub fn shoot_at(&self, x: f64, y: f64, z: f64, power: f32, uncertainty: f32) {
        self.shoot(DVec3::new(x, y, z), power, uncertainty);
    }

    /// Shoots this projectile from `source`'s rotation (offset by `y_offset`),
    /// adding the source's own movement on top.
    pub fn shoot_from_rotation(
        &self,
        source: &dyn Entity,
        x_rot: f32,
        y_rot: f32,
        y_offset: f32,
        power: f32,
        uncertainty: f32,
    ) {
        let yaw = y_rot * DEG_TO_RAD;
        let pitch = x_rot * DEG_TO_RAD;
        let pitch_offset = (x_rot + y_offset) * DEG_TO_RAD;
        let direction = DVec3::new(
            f64::from(-trig::sin(yaw) * trig::cos(pitch)),
            f64::from(-trig::sin(pitch_offset)),
            f64::from(trig::cos(yaw) * trig::cos(pitch)),
        );
        self.shoot(direction, power, uncertainty);

        let source_movement = source.known_movement();
        let added_y = if source.on_ground() {
            0.0
        } else {
            source_movement.y
        };
        self.set_velocity(
            self.velocity() + DVec3::new(source_movement.x, added_y, source_movement.z),
        );
    }

    /// `Projectile.updateRotation`: lerps the rotation toward the movement.
    pub fn update_rotation(&self) {
        let movement = self.velocity();
        let horizontal = (movement.x * movement.x + movement.z * movement.z).sqrt();
        let (yaw_old, pitch_old) = self.base().old_rotation();
        let yaw = lerp_rotation(yaw_old, trig::atan2_degrees(movement.x, movement.z));
        let pitch = lerp_rotation(pitch_old, trig::atan2_degrees(movement.y, horizontal));
        self.base().set_y_rot(yaw);
        self.base().set_x_rot(pitch);
    }

    /// Deflects with unit power and hands the projectile to `new_owner` when accepted.
    #[must_use]
    pub fn deflect(
        &self,
        deflection: ProjectileDeflection,
        deflecting_entity: Option<&dyn Entity>,
        new_owner: Option<EntityReference>,
        by_attack: bool,
    ) -> bool {
        self.deflect_with_power(
            deflection,
            deflecting_entity,
            new_owner,
            by_attack,
            DVec3::ONE,
        )
    }

    /// `ProjectileUtil.getHitResultOnMoveVector` with this projectile's
    /// `canHitEntity`: the nearest block or entity on the move vector.
    #[must_use]
    pub fn hit_result_on_move_vector(&self) -> Option<ProjectileHit> {
        let world = self.level()?;
        hit_result_on_segment(
            &world,
            self.entity(),
            self.position(),
            self.velocity(),
            compute_margin(self.tick_count()),
            |entity| self.can_hit_entity(entity),
        )
    }

    /// `Projectile.hitTargetOrDeflectSelf`: deflects this projectile off an
    /// entity or the world border, or resolves the hit.
    pub fn hit_target_or_deflect_self(&self, hit: &ProjectileHit) -> ProjectileDeflection {
        if let ProjectileHit::Entity(entity_hit) = hit {
            let deflection = entity_hit.entity.deflection(self);
            if deflection != ProjectileDeflection::None {
                let already_deflected = self
                    .state()
                    .last_deflected_by
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .is_some_and(|last| Arc::ptr_eq(&last, &entity_hit.entity));
                let owner = self.state().owner.clone();
                if !already_deflected
                    && self.deflect(deflection, Some(entity_hit.entity.as_ref()), owner, false)
                {
                    self.state().last_deflected_by = Some(Arc::downgrade(&entity_hit.entity));
                }
                return deflection;
            }
        } else if let ProjectileHit::Block { hit, .. } = hit {
            if !hit.world_border_hit {
                if self
                    .level()
                    .is_some_and(|world| world.get_block_state(hit.block_pos).is_air())
                {
                    return ProjectileDeflection::None;
                }
            } else if self.should_bounce_on_world_border() {
                let deflection = ProjectileDeflection::Reverse;
                let owner = self.state().owner.clone();
                if self.deflect_with_power(
                    deflection,
                    None,
                    owner,
                    false,
                    WORLD_BORDER_REVERSE_POWER,
                ) {
                    return deflection;
                }
            }
        }

        self.on_hit(hit);
        ProjectileDeflection::None
    }

    /// `Projectile.onAboveBubbleColumn`: unlike other entities, projectiles
    /// accelerate without a speed cap.
    fn on_above_bubble_column(&self, drag_down: bool, pos: BlockPos) {
        let acceleration = if drag_down {
            -BUBBLE_COLUMN_DOWN_ACCELERATION
        } else {
            BUBBLE_COLUMN_ABOVE_UP_ACCELERATION
        };
        self.set_velocity(self.velocity() + DVec3::new(0.0, acceleration, 0.0));

        if let Some(world) = self.level() {
            world.send_bubble_column_particles(pos);
        }
    }

    /// `Projectile.onInsideBubbleColumn`: accelerates without a speed cap.
    fn on_inside_bubble_column(&self, drag_down: bool) {
        let acceleration = if drag_down {
            -BUBBLE_COLUMN_DOWN_ACCELERATION
        } else {
            BUBBLE_COLUMN_INSIDE_UP_ACCELERATION
        };
        self.set_velocity(self.velocity() + DVec3::new(0.0, acceleration, 0.0));
        self.reset_fall_distance();
    }
}

/// `Projectile`'s [`ProjectileProps::horizontal_hurt_knockback_direction`].
pub fn horizontal_hurt_knockback_direction<E: Parts>(
    entity: &E,
    _hurt_entity: &Living<'_>,
    _source: &DamageSource,
) -> (f64, f64) {
    let projectile = &entity.projectile();
    let movement = projectile.velocity();
    (movement.x, movement.z)
}

/// `Projectile`'s [`ProjectileProps::on_hit_entity`]: vanilla's does nothing.
pub const fn on_hit_entity<E: Parts>(_entity: &E, _target: &SharedEntity, _location: DVec3) {}

/// `Projectile`'s [`ProjectileProps::can_hit_entity`].
pub fn can_hit_entity<E: Parts>(entity: &E, target: &dyn Entity) -> bool {
    let projectile = &entity.projectile();
    if !target.can_be_hit_by_projectile() {
        return false;
    }
    let Some(owner) = projectile.owner() else {
        return true;
    };
    projectile.left_owner() || !owner.is_passenger_of_same_vehicle(target)
}

/// Applies the deflection and updates the owner before running the subclass hook.
pub fn deflect_with_power<E: Parts>(
    entity: &E,
    deflection: ProjectileDeflection,
    deflecting_entity: Option<&dyn Entity>,
    new_owner: Option<EntityReference>,
    by_attack: bool,
    power: DVec3,
) -> bool {
    let projectile = entity.projectile();
    deflection.apply(&projectile, deflecting_entity, power);
    projectile.state().owner = new_owner;
    projectile.on_deflection(by_attack);
    true
}

/// `Projectile`'s [`ProjectileProps::on_deflection`].
pub const fn on_deflection<E: Parts>(_entity: &E, _by_attack: bool) {}

/// `Projectile`'s [`ProjectileProps::should_bounce_on_world_border`].
pub const fn should_bounce_on_world_border<E: Parts>(_entity: &E) -> bool {
    false
}

/// `Projectile`'s [`ProjectileProps::on_hit`].
pub fn on_hit<E: Parts>(this: &E, hit: &ProjectileHit) {
    let projectile = &this.projectile();
    let world = projectile.level();
    match hit {
        ProjectileHit::Entity(entity_hit) => {
            if REGISTRY.entity_types.is_in_tag(
                entity_hit.entity.entity_type(),
                EntityTypeTag::REDIRECTABLE_PROJECTILE,
            ) && let Some(target) = Projectile::of(entity_hit.entity.as_ref())
            {
                let owner_entity = projectile.owner();
                let owner = projectile.state().owner.clone();
                let _ = target.deflect(
                    ProjectileDeflection::AimDeflect,
                    owner_entity.as_deref(),
                    owner,
                    true,
                );
            }
            projectile.on_hit_entity(&entity_hit.entity, entity_hit.location);
            if let Some(world) = world {
                world.game_event_at(
                    &vanilla_game_events::PROJECTILE_LAND,
                    entity_hit.location,
                    &GameEventContext::new(Some(projectile.entity), None),
                );
            }
        }
        ProjectileHit::Block { hit, .. } => {
            projectile.on_hit_block(hit);
            if let Some(world) = world {
                let state = world.get_block_state(hit.block_pos);
                world.game_event(
                    &vanilla_game_events::PROJECTILE_LAND,
                    hit.block_pos,
                    &GameEventContext::new(Some(projectile.entity), Some(state)),
                );
            }
        }
    }
}

/// `Projectile`'s [`ProjectileProps::on_hit_block`].
pub fn on_hit_block<E: Parts>(entity: &E, hit: &ClipHitResult) {
    let projectile = &entity.projectile();
    let Some(world) = projectile.level() else {
        return;
    };
    let state = world.get_block_state(hit.block_pos);
    BLOCK_BEHAVIORS
        .get_behavior(state.get_block())
        .on_projectile_hit(state, &world, hit, projectile);
}

/// `Projectile`'s [`ProjectileProps::set_owner`].
pub fn set_owner<E: Parts>(entity: &E, owner: Option<&SharedEntity>) {
    entity.projectile().state().owner = owner.map(EntityReference::from_entity);
}

/// `Projectile`'s [`ProjectileProps::shoot`].
pub fn shoot<E: Parts>(entity: &E, direction: DVec3, power: f32, uncertainty: f32) {
    let projectile = &entity.projectile();
    let movement = Projectile::movement_to_shoot(direction, power, uncertainty);
    projectile.set_velocity(movement);
    projectile.mark_velocity_sync();

    let horizontal = (movement.x * movement.x + movement.z * movement.z).sqrt();
    let yaw = trig::atan2_degrees(movement.x, movement.z);
    let pitch = trig::atan2_degrees(movement.y, horizontal);
    projectile.set_rotation((yaw, pitch));
    projectile.base().set_old_rotation_to_current();
}

/// `Projectile`'s [`ProjectileProps::apply_on_projectile_spawned`].
pub fn apply_on_projectile_spawned<E: Parts>(
    entity: &E,
    world: &World,
    pickup_item_stack: &mut ItemStack,
) {
    let owner = entity.projectile().owner();
    let _ = enchantment_helper::on_projectile_spawned(
        world,
        pickup_item_stack,
        entity.as_entity(),
        owner.as_ref(),
    );
}

/// `Projectile`'s [`ProjectileProps::on_item_break`].
pub const fn on_item_break<E: Parts>(_entity: &E, _item: &ItemStack) {}

/// Spawns a throwable-item projectile from the source's eye along its look
/// direction and registers it in the world.
///
/// Mirrors vanilla `Projectile.spawnProjectileFromRotation` + `spawnProjectile`:
/// create the projectile at the eye minus 0.1, set its owner and item, shoot it
/// with `shootFromRotation`, add it to the world, then run
/// `applyOnProjectileSpawned` (the `minecraft:projectile_spawned` enchantment
/// effects). Returns `None` when the world rejects the projectile so the caller
/// can fail the use.
#[must_use]
pub fn spawn_throwable_item_projectile<E: throwable_item::Parts>(
    world: &Arc<World>,
    player: &Arc<Player>,
    item_stack: &mut ItemStack,
    pitch_offset: f32,
    power: f32,
    uncertainty: f32,
    create: impl FnOnce(DVec3) -> Arc<E>,
) -> Option<SharedEntity> {
    let player_pos = player.position();
    let spawn_pos = DVec3::new(
        player_pos.x,
        player.eye_y() - f64::from(THROWN_ITEM_SPAWN_EYE_OFFSET),
        player_pos.z,
    );

    let entity = create(spawn_pos);
    let owner: SharedEntity = Arc::<Player>::clone(player);
    let projectile = entity.projectile();
    projectile.set_owner(Some(&owner));
    entity.throwable_item().set_item(item_stack);

    spawn_projectile_from_rotation(
        world,
        player,
        item_stack,
        pitch_offset,
        power,
        uncertainty,
        entity,
    )
}

/// Shoots an already-created projectile from the source's rotation, adds it to
/// the world, then runs the `minecraft:projectile_spawned` enchantment effects.
/// The caller sets the spawn position and owner. Returns `None` when the world
/// rejects the projectile.
#[must_use]
pub fn spawn_projectile_from_rotation<E>(
    world: &Arc<World>,
    source: &Arc<Player>,
    item_stack: &mut ItemStack,
    pitch_offset: f32,
    power: f32,
    uncertainty: f32,
    entity: Arc<E>,
) -> Option<SharedEntity>
where
    E: Parts,
{
    let projectile = entity.projectile();
    let (yaw, pitch) = source.rotation();
    projectile.shoot_from_rotation(
        source.as_ref(),
        pitch,
        yaw,
        pitch_offset,
        power,
        uncertainty,
    );
    let entity: SharedEntity = entity;
    if let Err(error) = world.try_add_entity(Arc::clone(&entity)) {
        log::debug!("failed to spawn projectile: {error}");
        return None;
    }
    if let Some(projectile) = entity.as_projectile() {
        projectile.apply_on_projectile_spawned(world, item_stack);
    }

    Some(entity)
}

/// Shoots the projectile, adds it to the world, then applies the spawn
/// enchantment effects to `pickup_item_stack`.
///
/// Returns `None` when the world rejects the projectile so the caller can fail
/// the attack.
#[must_use]
pub fn spawn_projectile(
    world: &Arc<World>,
    projectile: SharedEntity,
    pickup_item_stack: &mut ItemStack,
    shoot: impl FnOnce(Projectile<'_>),
) -> Option<SharedEntity> {
    let Some(projectile_capability) = projectile.as_projectile() else {
        log::debug!("spawn_projectile called with a non-projectile entity");
        return None;
    };
    shoot(projectile_capability);

    if let Err(error) = world.try_add_entity_or_defer(Arc::clone(&projectile)) {
        log::debug!("failed to spawn projectile: {error}");
        return None;
    }
    if let Some(projectile_capability) = projectile.as_projectile() {
        projectile_capability.apply_on_projectile_spawned(world, pickup_item_stack);
    }

    Some(projectile)
}

/// Vanilla `ProjectileUtil.computeMargin`: ramps the entity hit margin from 0 to
/// 0.3 over the first ticks of flight.
#[must_use]
pub fn compute_margin(tick_count: i32) -> f64 {
    f64::from(
        ((tick_count - hit_margin::START_TICKS) as f32 / hit_margin::RAMP_TICKS)
            .clamp(0.0, hit_margin::MAX),
    )
}

/// Outcome of casting a projectile-style ray along an entity's view vector.
pub enum ViewVectorHitResult {
    /// No block or matching entity was hit within range.
    Miss,
    /// Nearest hit was a block collider (or world border).
    Block(ClipHitResult),
    /// Nearest hit was a matching entity, closer than any block along the ray.
    Entity(EntityHitResult),
}

/// Casts from the source eye along the look vector for `distance` blocks using
/// collider shapes, then prefers a matching entity hit over the block hit.
#[must_use]
pub fn get_hit_result_on_view_vector(
    world: &World,
    source: &dyn Entity,
    distance: f64,
    matching: impl Fn(&dyn Entity) -> bool,
) -> ViewVectorHitResult {
    let (yaw, pitch) = source.base().old_rotation();
    let view_yaw = source
        .as_living_entity()
        .map_or(yaw, |living| living.living_rotation_state().y_head_rot_o());
    let delta = source.calculate_view_vector(pitch, view_yaw) * distance;
    let eye = source.position().with_y(source.eye_y());

    match hit_result_on_segment(world, source, eye, delta, 0.0, matching) {
        Some(ProjectileHit::Block { hit, .. }) => ViewVectorHitResult::Block(hit),
        Some(ProjectileHit::Entity(hit)) => ViewVectorHitResult::Entity(hit),
        None => ViewVectorHitResult::Miss,
    }
}

fn hit_result_on_segment(
    world: &World,
    source: &dyn Entity,
    from: DVec3,
    delta: DVec3,
    margin: f64,
    matching: impl Fn(&dyn Entity) -> bool,
) -> Option<ProjectileHit> {
    let to = from + delta;
    let hit = world.clip_including_border(
        from,
        to,
        ClipBlockShape::Collider,
        ClipFluid::None,
        BlockCollisionContext::entity(source.position().y, source.is_descending()),
    );

    let search_box = source.bounding_box().expand_towards(delta).inflate(1.0);
    if let Some(entity_hit) = get_entity_hit_result(
        world,
        source,
        from,
        hit.location,
        search_box,
        margin,
        matching,
    ) {
        return Some(ProjectileHit::Entity(entity_hit));
    }

    (!hit.is_miss()).then_some(ProjectileHit::Block {
        location: hit.location,
        hit,
    })
}

fn get_entity_hit_result(
    world: &World,
    source: &dyn Entity,
    from: DVec3,
    to: DVec3,
    search_box: WorldAabb,
    margin: f64,
    predicate: impl Fn(&dyn Entity) -> bool,
) -> Option<EntityHitResult> {
    let mut nearest: Option<EntityHitResult> = None;
    let mut nearest_dist_sq = f64::MAX;

    for entity in world.get_entities_in_aabb_excluding(&search_box, source, predicate) {
        let target_box = entity.bounding_box().inflate(margin);
        let Some(location) = World::clip_entity_box(target_box, from, to) else {
            continue;
        };
        let dist_sq = from.distance_squared(location);
        if dist_sq < nearest_dist_sq {
            nearest_dist_sq = dist_sq;
            nearest = Some(EntityHitResult { entity, location });
        }
    }

    nearest
}

/// Returns every entity whose inflated box the segment `from -> to` enters.
///
/// Unlike [`get_entity_hit_result`], this returns all matching entities and
/// re-clips against the entity's surface when only the margin box was hit.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the getManyEntityHitResult parameters"
)]
pub(crate) fn get_many_entity_hits(
    world: &World,
    source_id: i32,
    from: DVec3,
    to: DVec3,
    search_box: WorldAabb,
    margin: f64,
    predicate: impl Fn(&dyn Entity) -> bool,
    collision_context: BlockCollisionContext,
    include_from_entity: bool,
    project_surface_hit_location: bool,
) -> Vec<EntityHitResult> {
    let mut hits = Vec::new();

    for entity in world.get_entities_in_aabb(&search_box) {
        if entity.id() == source_id || !predicate(entity.as_ref()) {
            continue;
        }

        let entity_box = entity.bounding_box();
        if include_from_entity && entity_box.contains(from) {
            hits.push(EntityHitResult {
                entity,
                location: from,
            });
            continue;
        }
        if let Some(location) = World::clip_entity_box(entity_box, from, to) {
            hits.push(EntityHitResult { entity, location });
            continue;
        }
        if margin <= 0.0 {
            continue;
        }

        let Some(outside_hit_position) =
            World::clip_entity_box(entity_box.inflate(margin), from, to)
        else {
            continue;
        };
        let mut towards_target = entity_box.center();
        let block_hit = world.clip_including_border(
            outside_hit_position,
            towards_target,
            ClipBlockShape::Collider,
            ClipFluid::None,
            collision_context,
        );
        if !block_hit.is_miss() {
            towards_target = block_hit.location;
        }

        if let Some(surface_hit) =
            World::clip_entity_box(entity_box, outside_hit_position, towards_target)
        {
            hits.push(EntityHitResult {
                entity,
                location: if project_surface_hit_location {
                    surface_hit
                } else {
                    outside_hit_position
                },
            });
        }
    }

    hits
}

pub(crate) fn lerp_rotation(mut rot_old: f32, rot: f32) -> f32 {
    while rot - rot_old < -DEGREE_180 {
        rot_old -= DEGREE_360;
    }
    while rot - rot_old >= DEGREE_180 {
        rot_old += DEGREE_360;
    }
    rot_old + ROTATION_LERP_FACTOR * (rot - rot_old)
}

#[cfg(test)]
mod owner_tests;

#[cfg(test)]
mod tests;
