//! Vanilla dismount location helper

use std::sync::Arc;

use glam::DVec3;
use steel_registry::blocks::{
    block_state_ext::BlockStateExt,
    properties::BlockStateProperties,
    shapes::{OffsetVoxelShape, VoxelShape},
};
use steel_registry::entity_data::EntityPose;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::{vanilla_blocks, vanilla_entities};
use steel_utils::{BlockPos, BlockStateId, WorldAabb, axis::Axis};

use crate::behavior::{BLOCK_BEHAVIORS, BlockCollisionContext};
use crate::entity::Entity;
use crate::entity::ai::walk::WalkPathEvaluator;
use crate::physics::{CollisionWorld, WorldCollisionProvider};
use crate::world::World;

/// Vanilla `LivingEntity.dismountVehicle` only searches free space for
/// passengers at most this wide and tall.
const SMALL_ENTITY_DIMENSION_LIMIT: f32 = 4.0;

#[must_use]
pub(crate) const fn offsets_for_direction(forward: steel_utils::Direction) -> [(i32, i32); 8] {
    let right = forward.rotate_y_clockwise();
    let left = right.opposite();
    let back = forward.opposite();
    let (right_x, right_z) = right.offset_xz();
    let (left_x, left_z) = left.offset_xz();
    let (back_x, back_z) = back.offset_xz();
    let (forward_x, forward_z) = forward.offset_xz();

    [
        (right_x, right_z),
        (left_x, left_z),
        (back_x + right_x, back_z + right_z),
        (back_x + left_x, back_z + left_z),
        (forward_x + right_x, forward_z + right_z),
        (forward_x + left_x, forward_z + left_z),
        (back_x, back_z),
        (forward_x, forward_z),
    ]
}

#[must_use]
pub(crate) fn can_dismount_to(world: &Arc<World>, aabb: &WorldAabb) -> bool {
    let collision_world = WorldCollisionProvider::new(world);
    !collision_world.has_block_collision_with_context(aabb, BlockCollisionContext::empty())
        && world.world_border_snapshot().is_within_bounds(*aabb)
}

#[must_use]
#[expect(
    dead_code,
    reason = "vanilla DismountHelper foundation; vehicle dismounts use this next"
)]
pub(crate) fn can_dismount_to_pose(
    world: &Arc<World>,
    location: DVec3,
    passenger: &dyn Entity,
    dismount_pose: EntityPose,
) -> bool {
    let dimensions = passenger.dimensions_for_pose(dismount_pose);
    let aabb = WorldAabb::entity_box(
        location.x,
        location.y,
        location.z,
        f64::from(dimensions.half_width()),
        f64::from(dimensions.height),
    );
    can_dismount_to(world, &aabb)
}

#[must_use]
pub(crate) fn find_ceiling_from(
    pos: BlockPos,
    blocks: i32,
    mut shape_getter: impl FnMut(BlockPos) -> OffsetVoxelShape,
) -> f64 {
    let mut y = 0;
    while y < blocks {
        let cursor = BlockPos::new(pos.x(), pos.y() + y, pos.z());
        let collision_shape = shape_getter(cursor);
        if !collision_shape.is_empty() {
            return f64::from(pos.y() + y) + collision_shape.min(Axis::Y);
        }
        y += 1;
    }

    f64::INFINITY
}

#[must_use]
pub(crate) fn find_safe_dismount_location(
    world: &Arc<World>,
    entity: &dyn Entity,
    block_pos: BlockPos,
    check_dangerous: bool,
) -> Option<DVec3> {
    if check_dangerous && is_block_dangerous(entity, world.get_block_state(block_pos)) {
        return None;
    }

    let floor_height = non_climbable_floor_height(world, block_pos);
    if !is_block_floor_valid(floor_height) {
        return None;
    }

    if check_dangerous
        && floor_height <= 0.0
        && is_block_dangerous(entity, world.get_block_state(block_pos.below()))
    {
        return None;
    }

    let position = DVec3::new(
        f64::from(block_pos.x()) + 0.5,
        f64::from(block_pos.y()) + floor_height,
        f64::from(block_pos.z()) + 0.5,
    );
    let dimensions = entity.dimensions_for_pose(EntityPose::Standing);
    let aabb = WorldAabb::entity_box(
        position.x,
        position.y,
        position.z,
        f64::from(dimensions.half_width()),
        f64::from(dimensions.height),
    );
    if !can_dismount_to(world, &aabb) {
        return None;
    }

    if entity.entity_type() == &vanilla_entities::PLAYER
        && (world
            .get_block_state(block_pos)
            .get_block()
            .has_tag(&BlockTag::INVALID_SPAWN_INSIDE)
            || world
                .get_block_state(block_pos.above())
                .get_block()
                .has_tag(&BlockTag::INVALID_SPAWN_INSIDE))
    {
        return None;
    }

    Some(position)
}

fn non_climbable_shape(world: &Arc<World>, pos: BlockPos) -> OffsetVoxelShape {
    let state = world.get_block_state(pos);
    let block = state.get_block();
    let is_open_trapdoor = block.has_tag(&BlockTag::TRAPDOORS)
        && state.try_get_value(&BlockStateProperties::OPEN) == Some(true);

    if block.has_tag(&BlockTag::CLIMBABLE) || is_open_trapdoor {
        return OffsetVoxelShape::without_offset(VoxelShape::EMPTY);
    }

    collision_shape_of(world, state, pos)
}

/// Vanilla `BlockState.getCollisionShape(level, pos)` with an empty context.
pub(crate) fn collision_shape(world: &Arc<World>, pos: BlockPos) -> OffsetVoxelShape {
    collision_shape_of(world, world.get_block_state(pos), pos)
}

fn collision_shape_of(world: &Arc<World>, state: BlockStateId, pos: BlockPos) -> OffsetVoxelShape {
    let behavior = BLOCK_BEHAVIORS.get_behavior(state.get_block());
    let shape =
        behavior.get_collision_shape(state, world.as_ref(), pos, BlockCollisionContext::empty());
    if shape.is_empty() {
        return OffsetVoxelShape::without_offset(shape);
    }

    OffsetVoxelShape::new(
        shape,
        behavior.get_collision_shape_offset(
            state,
            world.as_ref(),
            pos,
            BlockCollisionContext::empty(),
        ),
    )
}

/// Floor height a passenger would stand on at `pos`, relative to the block.
///
/// Vanilla parity: `BlockGetter.getBlockFloorHeight` over
/// `DismountHelper.nonClimbableShape` of `pos` and, lazily, the block below.
pub(crate) fn non_climbable_floor_height(world: &Arc<World>, pos: BlockPos) -> f64 {
    block_floor_height(non_climbable_shape(world, pos), || {
        non_climbable_shape(world, pos.below())
    })
}

fn block_floor_height(
    block_shape: OffsetVoxelShape,
    below_block_shape: impl FnOnce() -> OffsetVoxelShape,
) -> f64 {
    if !block_shape.is_empty() {
        return block_shape.max(Axis::Y);
    }

    let below_floor = below_block_shape().max(Axis::Y);
    if below_floor >= 1.0 {
        below_floor - 1.0
    } else {
        f64::NEG_INFINITY
    }
}

pub(crate) fn is_block_floor_valid(block_floor_height: f64) -> bool {
    !block_floor_height.is_infinite() && block_floor_height < 1.0
}

/// Whether `passenger` fits in `aabb` without hitting blocks or leaving the
/// world border.
///
/// Vanilla parity: `DismountHelper.canDismountTo(level, passenger, box)`, which
/// collides using the passenger's own collision context.
#[must_use]
pub(crate) fn can_passenger_dismount_to(
    world: &Arc<World>,
    passenger: &dyn Entity,
    aabb: &WorldAabb,
) -> bool {
    !WorldCollisionProvider::for_entity(world, passenger).has_source_block_collision(aabb)
        && world.world_border_snapshot().is_within_bounds(*aabb)
}

/// Moves a living passenger off `vehicle` once it has stopped riding it.
///
/// Vanilla parity: `LivingEntity.dismountVehicle`.
pub(crate) fn dismount_vehicle(passenger: &dyn Entity, vehicle: &dyn Entity) {
    // Vanilla teleports a removed passenger to its own position, a no-op.
    if passenger.is_removed() {
        return;
    }
    let Some(world) = passenger.level() else {
        return;
    };
    let vehicle_in_portal = world
        .get_block_state(vehicle.block_position())
        .get_block()
        .has_tag(&BlockTag::PORTALS);
    let target = if !vehicle.is_removed() && !vehicle_in_portal {
        vehicle.dismount_location_for_passenger(passenger)
    } else {
        free_dismount_location(&world, passenger, vehicle.position().y)
    };
    dismount_to(passenger, target);
}

/// [`dismount_vehicle`] for a living passenger of a destroyed vehicle, after
/// the passenger relationship has already been cleared.
pub(crate) fn dismount_removed_vehicle(passenger: &dyn Entity, vehicle_y: f64) {
    if passenger.is_removed() || !passenger.is_living_entity() {
        return;
    }
    let Some(world) = passenger.level() else {
        return;
    };
    dismount_to(
        passenger,
        free_dismount_location(&world, passenger, vehicle_y),
    );
}

/// Vanilla `LivingEntity.dismountVehicle` fallback for removed vehicles and
/// vehicles inside portals: the nearest free spot around the passenger, raised
/// to at least the vehicle's height.
fn free_dismount_location(world: &Arc<World>, passenger: &dyn Entity, vehicle_y: f64) -> DVec3 {
    let position = passenger.position();
    let target = DVec3::new(position.x, position.y.max(vehicle_y), position.z);
    let dimensions = passenger.base().dimensions();
    if dimensions.width > SMALL_ENTITY_DIMENSION_LIMIT
        || dimensions.height > SMALL_ENTITY_DIMENSION_LIMIT
    {
        return target;
    }

    let width = f64::from(dimensions.width);
    let height = f64::from(dimensions.height);
    let half_height = height / 2.0;
    let center = target + DVec3::new(0.0, half_height, 0.0);
    let allowed_centers = [WorldAabb::of_size(center, width, height, width)];
    WorldCollisionProvider::for_entity(world, passenger)
        .find_free_position(&allowed_centers, center, width, height, width)
        .map_or(target, |free_center| {
            free_center - DVec3::new(0.0, half_height, 0.0)
        })
}

/// Vanilla `Entity.dismountTo`.
fn dismount_to(passenger: &dyn Entity, target: DVec3) {
    if let Err(error) = passenger.teleport_to(target) {
        log::warn!(
            "Failed to move entity {} to its dismount location {target:?}: {error}",
            passenger.id()
        );
    }
}

fn is_block_dangerous(entity: &dyn Entity, state: BlockStateId) -> bool {
    // TODO: mirror vanilla entitytype.immuneto when the entity types carry entity specific immune block tag
    if !entity.fire_immune() && WalkPathEvaluator::is_burning_block(state) {
        return true;
    }

    let block = state.get_block();
    block == &vanilla_blocks::WITHER_ROSE
        || block == &vanilla_blocks::SWEET_BERRY_BUSH
        || block == &vanilla_blocks::CACTUS
        || block == &vanilla_blocks::POWDER_SNOW
}
