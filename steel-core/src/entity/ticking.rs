//! Shared vanilla entity tick helpers.

use smallvec::SmallVec;

use super::{Entity, SharedEntity};
use crate::entity::prelude::*;

/// Cycle-detection stack sized for the shallow passenger chains vanilla produces.
const INLINE_VEHICLE_CHAIN_LENGTH: usize = 8;

pub(crate) type VehicleChain = SmallVec<i32, INLINE_VEHICLE_CHAIN_LENGTH>;

/// Snapshots vanilla old position and rotation before an entity tick.
pub(crate) fn snapshot_old_pos_and_rot_for_tick(entity: &dyn Entity) {
    entity.set_old_position_to_current();
    entity.base().set_old_rotation_to_current();
}

/// Recursively ticks vehicle passengers that are eligible in the caller's tick context.
///
/// Mirrors vanilla `ServerLevel.tickPassenger`: invalid vehicle links are detached, and
/// passengers only recurse when the server-level entity tick list says they may tick.
pub(crate) fn tick_vehicle_passengers_if(
    vehicle: &dyn Entity,
    can_tick: &mut impl FnMut(&SharedEntity) -> bool,
) {
    let passengers = vehicle.passengers();
    if passengers.is_empty() {
        return;
    }

    let mut visited = VehicleChain::new();
    visited.push(vehicle.id());

    for passenger in passengers {
        tick_passenger(vehicle, &passenger, can_tick, &mut visited);
    }
}

fn tick_passenger(
    vehicle: &dyn Entity,
    entity: &SharedEntity,
    can_tick: &mut impl FnMut(&SharedEntity) -> bool,
    visited: &mut VehicleChain,
) {
    let entity_id = entity.id();
    assert!(
        !visited.contains(&entity_id),
        "cyclic passenger relationship involving entity {entity_id}"
    );
    visited.push(entity_id);

    if entity.is_removed()
        || entity
            .vehicle()
            .is_none_or(|current_vehicle| current_vehicle.id() != vehicle.id())
    {
        entity.stop_riding();
        visited.pop();
        return;
    }

    if can_tick(entity) {
        snapshot_old_pos_and_rot_for_tick(entity.as_ref());
        entity.advance_tick_count();
        entity.ride_tick();

        for passenger in entity.passengers() {
            tick_passenger(entity.as_ref(), &passenger, can_tick, visited);
        }
    }

    visited.pop();
}
