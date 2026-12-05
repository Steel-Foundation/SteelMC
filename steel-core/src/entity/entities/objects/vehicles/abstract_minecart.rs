//! Shared vanilla `AbstractMinecart` state and behavior.
use std::sync::Arc;

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_math::trig;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::{Direction, RailShape};
use steel_registry::entity_data::EntityPose;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::{vanilla_blocks, vanilla_entities};
use steel_utils::axis::Axis;
use steel_utils::block_util::FoundRectangle;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtNumeric;
use steel_utils::{BlockPos, BlockStateId, WorldAabb};

use super::minecart_behavior::MinecartBehavior;
use super::vehicle_entity::VehicleEntity;
use crate::block_entity::block_state_nbt;
use crate::entity::reset_forward_direction_of_relative_portal_position;
use crate::entity::{Entity, EntityMovementEmission, dismount_helper};
use crate::entity::{
    EntitySpawnError, SharedEntity, apply_item_stack_components, create_entity_instance,
};
use crate::physics::{MoveResult, MoverType};
use crate::player::Player;
use crate::portal::portal_shape::PortalShape;
use crate::world::{SignalGetter as _, World};

const LOWERED_PASSENGER_ATTACHMENT: DVec3 = DVec3::ZERO;
const WATER_SLOWDOWN_FACTOR: f32 = 0.95;
const LAVA_FALL_DISTANCE_FACTOR: f64 = 0.5;
const MIN_PUSH_DISTANCE_SQUARED: f32 = 1.0e-4;
const MIN_COLLISION_ALIGNMENT: f32 = 0.8;
const GRAVITY_IN_WATER: f64 = 0.005;
const DEFAULT_GRAVITY: f64 = 0.04;
const OFF_TRACK_GROUND_SLOWDOWN_FACTOR: f64 = 0.5;
const PUSH_FORCE: f32 = 0.1;
const COLLISION_VELOCITY_RETENTION: f64 = 0.2;
const COLLISION_PUSH_SCALE: f64 = 0.5;
const FURNACE_COLLISION_VELOCITY_RETENTION: f64 = 0.95;
const NON_MINECART_PUSH_DIVISOR: f64 = 4.0;

/// The two vanilla `AbstractMinecart` fields with no `SynchedEntityData`
/// backing (`onRails`, `flipped`).
#[derive(Debug, Default)]
pub struct AbstractMinecartBase {
    state: SyncMutex<AbstractMinecartState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct AbstractMinecartState {
    on_rails: bool,
    flipped: bool,
}

impl AbstractMinecartBase {
    /// Creates a new [`AbstractMinecartBase`] with default values.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether the minecart is on rails.
    #[must_use]
    pub fn on_rails(&self) -> bool {
        self.state.lock().on_rails
    }

    /// Sets whether the minecart is on rails.
    pub fn set_on_rails(&self, value: bool) {
        self.state.lock().on_rails = value;
    }

    fn flipped(&self) -> bool {
        self.state.lock().flipped
    }

    /// Sets whether the minecart's movement-facing rotation is flipped.
    pub fn set_flipped(&self, flipped: bool) {
        self.state.lock().flipped = flipped;
    }

    /// Toggles whether the minecart's movement-facing rotation is flipped.
    pub fn toggle_flipped(&self) {
        let mut state = self.state.lock();
        state.flipped = !state.flipped;
    }
}

/// Object-safe access to an abstract minecart trait object from default [`AbstractMinecart`] methods.
pub trait AbstractMinecartEventSource {
    /// Returns this entity as an abstract minecart.
    fn as_abstract_minecart_event_source(&self) -> &dyn AbstractMinecart;
}

impl<T: AbstractMinecart> AbstractMinecartEventSource for T {
    fn as_abstract_minecart_event_source(&self) -> &dyn AbstractMinecart {
        self
    }
}

/// Shared behavior for every minecart variant entity.
pub trait AbstractMinecart: VehicleEntity + AbstractMinecartEventSource {
    /// Returns the minecart's shared non-synchronized minecart state.
    fn minecart_base(&self) -> &AbstractMinecartBase;

    /// Returns the custom display block, if any.
    fn custom_display_block(&self) -> Option<BlockStateId>;

    /// Sets the custom display block.
    fn set_custom_display_block(&self, value: Option<BlockStateId>);

    /// Returns the default vertical display-block offset, in sixteenths of a block.
    fn default_display_offset(&self) -> i32 {
        6
    }

    /// Returns the minecart's max speed.
    fn max_speed(&self, world: &World) -> f64 {
        MinecartBehavior::max_speed(self.as_abstract_minecart_event_source(), world)
    }

    /// Returns the default gravity of this minecart.
    fn minecart_default_gravity(&self) -> f64 {
        if self.is_in_water() {
            GRAVITY_IN_WATER
        } else {
            DEFAULT_GRAVITY
        }
    }

    /// Returns the default air drag of this minecart.
    fn minecart_air_drag(&self) -> f64 {
        f64::from(0.95_f32)
    }

    /// Returns whether this minecart can be targeted by picking.
    fn minecart_is_pickable(&self) -> bool {
        !self.is_removed()
    }

    /// Returns whether this minecart can be pushed.
    fn minecart_is_pushable(&self) -> bool {
        true
    }

    /// Returns the movement side effects emitted by this minecart.
    fn minecart_movement_emission(&self) -> EntityMovementEmission {
        EntityMovementEmission::Events
    }

    /// Returns whether this minecart obstructs block placement.
    fn minecart_blocks_building(&self) -> bool {
        true
    }

    /// Returns whether this minecart can collide with `other`.
    fn minecart_can_collide_with(&self, other: &dyn Entity) -> bool {
        (other.can_be_collided_with(Some(self.as_entity_event_source())) || other.is_pushable())
            && !self.is_passenger_of_same_vehicle(other)
    }

    /// Returns the vertical offset of the minecart's display block.
    fn display_offset(&self) -> i32;

    /// Sets the vertical offset of the minecart's display block.
    fn set_display_offset(&self, value: i32);

    /// Returns the custom display block, or the default block state if none is set.
    fn display_block_state(&self) -> BlockStateId {
        self.custom_display_block()
            .unwrap_or_else(|| self.default_display_block_state())
    }

    /// Returns air as the default display block.
    fn default_display_block_state(&self) -> BlockStateId {
        vanilla_blocks::AIR.default_state()
    }

    /// Handles contact with an activator rail. Default does nothing.
    fn activate_minecart(&self, _world: &World, _pos: BlockPos, _powered: bool) {}

    /// Returns whether this minecart is rideable.
    fn is_rideable(&self) -> bool {
        false
    }

    /// Returns whether this minecart's movement-facing rotation is flipped.
    fn is_flipped(&self) -> bool {
        self.minecart_base().flipped()
    }

    /// Returns whether the block at `pos` is a redstone conductor.
    fn is_redstone_conductor(&self, world: &World, pos: BlockPos) -> bool {
        let state = world.get_block_state(pos);
        world.is_redstone_conductor(state, pos)
    }

    /// Returns whether this minecart is a furnace minecart.
    fn is_furnace(&self) -> bool {
        false
    }

    /// Returns the block below when it contains rails, otherwise the minecart's current block position.
    fn current_block_pos_or_rail_below(&self, world: &World) -> BlockPos {
        let pos = self.position();
        let (xt, yt, zt) = (
            pos.x.floor() as i32,
            pos.y.floor() as i32,
            pos.z.floor() as i32,
        );
        let below = BlockPos::new(xt, yt - 1, zt);
        if world
            .get_block_state(below)
            .get_block()
            .has_tag(&BlockTag::RAILS)
        {
            below
        } else {
            BlockPos::new(xt, yt, zt)
        }
    }

    /// Returns 1.0 on rails, otherwise the default block speed factor.
    fn minecart_block_speed_factor(&self) -> f32 {
        let Some(world) = self.level() else {
            return 1.0;
        };

        let state = world.get_block_state(self.block_position());
        if state.get_block().has_tag(&BlockTag::RAILS) {
            1.0
        } else {
            self.default_block_speed_factor()
        }
    }

    /// Applies block-contact effects at the current position and clears movement.
    fn minecart_apply_effects_from_blocks(&self) {
        let position = self.position();
        self.apply_effects_from_blocks_between(position, position);
        self.base().clear_movement_this_tick();
    }

    /// Moves this minecart using default entity movement, then applies block-contact effects.
    fn minecart_move_entity(
        self: Arc<Self>,
        mover_type: MoverType,
        delta: DVec3,
    ) -> Option<MoveResult> {
        let result = Arc::clone(&self).default_move_entity(mover_type, delta);
        self.minecart_apply_effects_from_blocks();
        result
    }

    /// Advances minecart movement, damage decay, portal handling, and fluid effects.
    fn tick_minecart(&self, entity: &SharedEntity) {
        let Some(world) = self.level() else {
            return;
        };

        if self.hurt_time() > 0 {
            self.set_hurt_time(self.hurt_time() - 1);
        }
        if self.damage() > 0.0 {
            self.set_damage(self.damage() - 1.0);
        }

        self.check_below_world();
        self.base().compute_known_speed();
        self.handle_portal();
        MinecartBehavior::tick(self.as_abstract_minecart_event_source(), entity, &world);
        self.update_fluid_interaction();

        if self.is_in_lava() {
            self.lava_ignite();
            self.lava_hurt();
            self.set_fall_distance(self.fall_distance() * LAVA_FALL_DISTANCE_FACTOR);
        }

        self.set_first_tick(false);
    }

    /// Applies natural slowdown to the minecart movement.
    fn apply_natural_slowdown(&self, movement: DVec3) -> DVec3 {
        let slowdown = MinecartBehavior::slowdown_factor(self.as_abstract_minecart_event_source());
        let mut result = movement * DVec3::new(slowdown, 0.0, slowdown);
        if self.is_in_water() {
            result *= f64::from(WATER_SLOWDOWN_FACTOR);
        }
        result
    }

    /// Slows down the minecart when it comes off the track.
    fn come_off_track(&self, entity: &SharedEntity, world: &World) {
        let max_speed = self.max_speed(world);
        let velocity = self.velocity();
        let mut velocity = DVec3::new(
            velocity.x.clamp(-max_speed, max_speed),
            velocity.y,
            velocity.z.clamp(-max_speed, max_speed),
        );
        if self.on_ground() {
            velocity *= OFF_TRACK_GROUND_SLOWDOWN_FACTOR;
        }
        self.set_velocity(velocity);
        if Arc::clone(entity)
            .move_entity(MoverType::SelfMovement, self.velocity())
            .is_none()
        {
            return;
        }

        if !self.on_ground() {
            self.set_velocity(self.velocity() * self.get_air_drag());
        }
    }

    #[expect(
        clippy::neg_cmp_op_on_partial_ord,
        reason = "negated comparisons preserve Vanilla's NaN branch behavior"
    )]
    /// Applies collision impulses between this minecart and another entity.
    fn minecart_push_entity(&self, other: &dyn Entity) {
        if other.no_physics() || self.no_physics() || self.has_passenger(other) {
            return;
        }

        let mut xa = other.position().x - self.position().x;
        let mut za = other.position().z - self.position().z;
        let dd = xa * xa + za * za;
        if !(dd >= f64::from(MIN_PUSH_DISTANCE_SQUARED)) {
            return;
        }

        let dd = dd.sqrt();
        xa /= dd;
        za /= dd;
        let pow = (1.0 / dd).min(1.0);
        xa *= pow;
        za *= pow;
        xa *= f64::from(PUSH_FORCE);
        za *= f64::from(PUSH_FORCE);
        xa *= COLLISION_PUSH_SCALE;
        za *= COLLISION_PUSH_SCALE;

        if let Some(other_minecart) = other.as_abstract_minecart() {
            self.push_other_minecart(other_minecart, xa, za);
        } else {
            self.push_impulse(DVec3::new(-xa, 0.0, -za));
            other.push_impulse(DVec3::new(
                xa / NON_MINECART_PUSH_DIVISOR,
                0.0,
                za / NON_MINECART_PUSH_DIVISOR,
            ));
        }
    }

    #[expect(
        clippy::manual_midpoint,
        reason = "midpoint would change overflow vs vanilla"
    )]
    /// Updates both cart's horizontal velocities after an aligned collision, handling
    /// special cases for furnace minecarts.
    fn push_other_minecart(&self, other_minecart: &dyn AbstractMinecart, xa: f64, za: f64) {
        let xo = other_minecart.position().x - self.position().x;
        let zo = other_minecart.position().z - self.position().z;

        let dir = DVec3::new(xo, 0.0, zo).normalize_or_zero();
        let yaw = f64::from(self.rotation().0.to_radians());
        let facing = DVec3::new(f64::from(trig::cos(yaw)), 0.0, f64::from(trig::sin(yaw)))
            .normalize_or_zero();
        let dot = dir.dot(facing).abs();

        if dot < f64::from(MIN_COLLISION_ALIGNMENT) {
            return;
        }

        let movement = self.velocity();
        let other_movement = other_minecart.velocity();
        let normal_scale = DVec3::new(
            COLLISION_VELOCITY_RETENTION,
            1.0,
            COLLISION_VELOCITY_RETENTION,
        );
        let furnace_scale = DVec3::new(
            FURNACE_COLLISION_VELOCITY_RETENTION,
            1.0,
            FURNACE_COLLISION_VELOCITY_RETENTION,
        );

        if other_minecart.is_furnace() && !self.is_furnace() {
            self.set_velocity(movement * normal_scale);
            self.push_impulse(DVec3::new(
                other_movement.x - xa,
                0.0,
                other_movement.z - za,
            ));
            other_minecart.set_velocity(other_movement * furnace_scale);
        } else if !other_minecart.is_furnace() && self.is_furnace() {
            other_minecart.set_velocity(other_movement * normal_scale);
            other_minecart.push_impulse(DVec3::new(movement.x + xa, 0.0, movement.z + za));
            self.set_velocity(movement * furnace_scale);
        } else {
            let xdd = (other_movement.x + movement.x) / 2.0;
            let zdd = (other_movement.z + movement.z) / 2.0;
            self.set_velocity(movement * normal_scale);
            self.push_impulse(DVec3::new(xdd - xa, 0.0, zdd - za));
            other_minecart.set_velocity(other_movement * normal_scale);
            other_minecart.push_impulse(DVec3::new(xdd + xa, 0.0, zdd + za));
        }
    }

    /// Returns the passenger attachment point used by this minecart.
    ///
    /// Villagers and wandering traders use vanilla's lowered attachment point.
    fn minecart_passenger_attachment_point(&self, passenger: &dyn Entity) -> DVec3 {
        let passenger_type = passenger.entity_type();

        if passenger_type == &vanilla_entities::VILLAGER
            || passenger_type == &vanilla_entities::WANDERING_TRADER
        {
            LOWERED_PASSENGER_ATTACHMENT
        } else {
            self.default_passenger_attachment_point(passenger)
        }
    }

    /// Vanilla `AbstractMinecart.getDismountLocationForPassenger`: the first
    /// free floor beside the cart, trying each dismount pose in turn, else on
    /// top of the cart.
    fn minecart_dismount_location_for_passenger(&self, passenger: &dyn Entity) -> DVec3 {
        let forward = self.motion_direction();
        let Some(world) = self.level() else {
            return self.default_dismount_location_for_passenger(passenger);
        };
        if forward.get_axis() == Axis::Y {
            return self.default_dismount_location_for_passenger(passenger);
        }

        let offsets = dismount_helper::offsets_for_direction(forward);
        let vehicle_pos = self.block_position();
        let dismount_poses = passenger.dismount_poses();
        for &pose in dismount_poses {
            let dimensions = passenger.dimensions_for_pose(pose);
            let dismount_area_reach = f64::from(dimensions.width.min(1.0) / 2.0);
            for &offset_y in pose_dismount_heights(pose) {
                for (offset_x, offset_z) in offsets {
                    let target = vehicle_pos.offset(offset_x, offset_y, offset_z);
                    let floor_height = dismount_helper::non_climbable_floor_height(&world, target);
                    if !dismount_helper::is_block_floor_valid(floor_height) {
                        continue;
                    }
                    let location = DVec3::new(
                        f64::from(target.x()) + 0.5,
                        f64::from(target.y()) + floor_height,
                        f64::from(target.z()) + 0.5,
                    );
                    let dismount_box = WorldAabb::entity_box(
                        location.x,
                        location.y,
                        location.z,
                        dismount_area_reach,
                        f64::from(dimensions.height),
                    );
                    if dismount_helper::can_passenger_dismount_to(&world, passenger, &dismount_box)
                    {
                        passenger.set_pose(pose);
                        return location;
                    }
                }
            }
        }

        let vehicle_top = self.bounding_box().max_y();
        let ceiling_search_start =
            BlockPos::new(vehicle_pos.x(), vehicle_top.floor() as i32, vehicle_pos.z());
        for &pose in dismount_poses {
            let pose_height = f64::from(passenger.dimensions_for_pose(pose).height);
            let block_coverage_y =
                (vehicle_top - f64::from(ceiling_search_start.y()) + pose_height).ceil() as i32;
            let ceiling_above_vehicle =
                dismount_helper::find_ceiling_from(ceiling_search_start, block_coverage_y, |pos| {
                    dismount_helper::collision_shape(&world, pos)
                });
            if vehicle_top + pose_height <= ceiling_above_vehicle {
                passenger.set_pose(pose);
                break;
            }
        }

        self.default_dismount_location_for_passenger(passenger)
    }

    /// Saves display settings, flipped rotation, and first-tick state to NBT.
    fn save_abstract_minecart_data(&self, nbt: &mut NbtCompound) {
        if let Some(display_state) = self.custom_display_block() {
            nbt.insert("DisplayState", block_state_nbt::save(display_state));
        }
        if self.display_offset() != self.default_display_offset() {
            nbt.insert("DisplayOffset", self.display_offset());
        }
        nbt.insert("FlippedRotation", i8::from(self.minecart_base().flipped()));
        nbt.insert("HasTicked", i8::from(self.is_first_tick()));
    }

    /// Loads display settings, flipped rotation, and first-tick state from NBT.
    fn load_abstract_minecart_data(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.set_custom_display_block(nbt.get("DisplayState").and_then(block_state_nbt::load));
        self.set_display_offset(
            nbt.get("DisplayOffset")
                .and_then(|tag| tag.int_value())
                .unwrap_or_else(|| self.default_display_offset()),
        );

        let flipped = nbt
            .get("FlippedRotation")
            .and_then(|tag| tag.byte_value())
            .is_some_and(|value| value != 0);
        self.minecart_base().set_flipped(flipped);
        self.set_first_tick(
            nbt.get("HasTicked")
                .and_then(|tag| tag.byte_value())
                .is_some_and(|value| value != 0),
        );
    }
}

/// Returns the block-relative exit offsets connected by the rail shape.
#[must_use]
pub const fn rail_exits(shape: RailShape) -> ((i32, i32, i32), (i32, i32, i32)) {
    const fn below((x, y, z): (i32, i32, i32)) -> (i32, i32, i32) {
        (x, y - 1, z)
    }

    let north = Direction::North.offset();
    let south = Direction::South.offset();
    let west = Direction::West.offset();
    let east = Direction::East.offset();
    match shape {
        RailShape::NorthSouth => (north, south),
        RailShape::EastWest => (west, east),
        RailShape::AscendingEast => (below(west), east),
        RailShape::AscendingWest => (west, below(east)),
        RailShape::AscendingNorth => (north, below(south)),
        RailShape::AscendingSouth => (below(north), south),
        RailShape::SouthEast => (south, east),
        RailShape::SouthWest => (south, west),
        RailShape::NorthWest => (north, west),
        RailShape::NorthEast => (north, east),
    }
}

/// Vanilla `AbstractMinecart.getRelativePortalPosition`.
pub(crate) fn minecart_relative_portal_position(
    minecart: &dyn Entity,
    axis: Axis,
    portal_area: FoundRectangle,
) -> DVec3 {
    reset_forward_direction_of_relative_portal_position(PortalShape::get_relative_position(
        portal_area,
        axis,
        minecart.position(),
        minecart.dimensions_for_pose(minecart.pose()),
    ))
}

/// Why [`create_minecart`] produced no minecart.
#[derive(Debug)]
pub(crate) enum CreateMinecartError {
    /// This minecart variant has no [`AbstractMinecart`] implementation yet.
    Unsupported,
    /// Creating the entity or applying the item's components failed.
    Spawn(EntitySpawnError),
}

/// Creates and configures a minecart without adding it to the world.
pub(crate) fn create_minecart(
    world: &Arc<World>,
    position: DVec3,
    entity_type: EntityTypeRef,
    item_stack: &ItemStack,
    player: Option<&Player>,
) -> Result<SharedEntity, CreateMinecartError> {
    let cart =
        create_entity_instance(world, entity_type, position).map_err(|error| match error {
            EntitySpawnError::MissingFactory => CreateMinecartError::Unsupported,
            error => CreateMinecartError::Spawn(error),
        })?;

    if cart.as_abstract_minecart().is_none() {
        return Err(CreateMinecartError::Unsupported);
    }

    cart.base().set_position_local(position);
    cart.set_old_position_to_current();

    apply_item_stack_components(&cart, item_stack, player.is_some_and(Player::is_operator))
        .map_err(CreateMinecartError::Spawn)?;

    Ok(cart)
}

#[cfg(test)]
#[path = "tests/abstract_minecart.rs"]
mod tests;

/// Vertical block offsets tried for each dismount pose.
///
/// Vanilla parity: `AbstractMinecart.POSE_DISMOUNT_HEIGHTS`.
const fn pose_dismount_heights(pose: EntityPose) -> &'static [i32] {
    match pose {
        EntityPose::Standing | EntityPose::Sneaking => &[0, 1, -1],
        EntityPose::Swimming => &[0, 1],
        _ => &[],
    }
}
