use super::*;

#[test]
fn committed_move_updates_spatial_index_within_the_same_section() {
    let manager = WorldEntityManager::new();
    load_chunk(&manager, ChunkPos::new(0, 0));

    let entity = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&entity), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let old_bounds = entity.bounding_box();
    let new_position = DVec3::new(13.0, 64.0, 1.0);
    entity.base().set_position_local(new_position);
    let update = match manager.commit_move(entity.id(), new_position) {
        Ok(update) => update,
        Err(error) => panic!("same-section move should commit: {error}"),
    };

    assert!(!update.section_changed());
    assert!(manager.get_entities_in_aabb(&old_bounds).is_empty());
    let moved = manager.get_entities_in_aabb(&entity.bounding_box());
    assert_eq!(moved.len(), 1);
    assert!(Arc::ptr_eq(&moved[0], &entity));
}

#[test]
fn committed_move_updates_chunk_index_for_loaded_destination() {
    let manager = WorldEntityManager::new();
    load_chunk(&manager, ChunkPos::new(0, 0));
    load_chunk(&manager, ChunkPos::new(1, 0));

    let entity = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&entity), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let new_position = DVec3::new(17.0, 64.0, 1.0);
    assert!(manager.validate_move(entity.id(), new_position).is_ok());
    entity.base().set_position_local(new_position);
    let update = match manager.commit_move(entity.id(), new_position) {
        Ok(update) => update,
        Err(error) => panic!("move into unloaded chunk should commit: {error}"),
    };

    assert!(update.chunk_changed());
    assert!(
        manager
            .live_entities_in_chunk(ChunkPos::new(0, 0))
            .is_empty()
    );
    let new_chunk_entities = manager.live_entities_in_chunk(ChunkPos::new(1, 0));
    assert_eq!(new_chunk_entities.len(), 1);
    assert!(Arc::ptr_eq(&entity, &new_chunk_entities[0]));
}

#[test]
fn moving_into_hidden_chunk_transitions_entity_inaccessible_and_non_ticking() {
    let manager = WorldEntityManager::new();
    load_chunk(&manager, ChunkPos::new(0, 0));

    let entity = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&entity), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let new_position = DVec3::new(17.0, 64.0, 1.0);
    assert!(manager.validate_move(entity.id(), new_position).is_ok());
    entity.base().set_position_local(new_position);
    let update = manager
        .commit_move(entity.id(), new_position)
        .expect("manager-owned entity can move into hidden chunk");

    assert!(update.chunk_changed());
    assert!(update.became_inaccessible());
    assert!(update.became_non_ticking());
    assert!(manager.get_accessible_by_id(entity.id()).is_none());
    assert!(manager.get_by_id(entity.id()).is_some());
    assert_eq!(manager.live_entities_in_chunk(ChunkPos::new(1, 0)).len(), 1);
}

#[test]
fn hiding_and_reshowing_chunk_before_unload_keeps_same_entity_arc() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let entity = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&entity), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let hide = manager.update_chunk_visibility(chunk, EntityVisibility::Hidden);
    assert_eq!(hide.lifecycle.tracking_stopped.len(), 1);
    assert!(Arc::ptr_eq(&entity, &hide.lifecycle.tracking_stopped[0]));
    assert!(manager.get_accessible_by_id(entity.id()).is_none());
    assert!(manager.get_by_id(entity.id()).is_some());

    let show = manager.update_chunk_visibility(chunk, EntityVisibility::Ticking);
    assert!(!show.request_load);
    assert_eq!(show.lifecycle.tracking_started.len(), 1);
    assert!(Arc::ptr_eq(&entity, &show.lifecycle.tracking_started[0]));
    assert!(manager.chunks_to_unload().is_empty());

    let Some(live_entity) = manager.get_accessible_by_id(entity.id()) else {
        panic!("re-shown entity should be accessible again");
    };
    assert!(Arc::ptr_eq(&entity, &live_entity));
    assert!(!entity.is_removed());
}

#[test]
fn live_membership_excludes_removed_entities() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let entity = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&entity), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(manager.contains_live_entity(&entity));

    assert!(manager.remove_live_entity(entity.id()).is_some());
    assert!(!manager.contains_live_entity(&entity));
}

#[test]
fn chunk_unload_removes_manager_owned_passenger_tree_across_chunks() {
    let manager = WorldEntityManager::new();
    let vehicle_chunk = ChunkPos::new(0, 0);
    let passenger_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, vehicle_chunk);
    load_chunk(&manager, passenger_chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let passenger = entity(2, 2, DVec3::new(17.0, 64.0, 1.0));
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);

    assert!(
        manager
            .add_live_entity(Arc::clone(&vehicle), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&passenger), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let hide = manager.update_chunk_visibility(vehicle_chunk, EntityVisibility::Hidden);
    assert_eq!(hide.lifecycle.tracking_stopped.len(), 1);
    assert!(Arc::ptr_eq(&vehicle, &hide.lifecycle.tracking_stopped[0]));

    match manager.prepare_chunk_unload(vehicle_chunk) {
        EntityChunkSaveAction::Store {
            saveable_roots,
            unloaded_entities,
            tracking_stopped,
        } => {
            assert_eq!(saveable_roots.len(), 1);
            assert!(Arc::ptr_eq(&vehicle, &saveable_roots[0]));
            let mut unloaded_ids: Vec<i32> = unloaded_entities.iter().map(|e| e.id()).collect();
            unloaded_ids.sort_unstable();
            assert_eq!(unloaded_ids, vec![1, 2]);
            // Passenger was still accessible in `passenger_chunk`, so unload stops tracking it.
            assert_eq!(tracking_stopped.len(), 1);
            assert!(Arc::ptr_eq(&passenger, &tracking_stopped[0]));
        }
        _ => panic!("vehicle chunk unload should store root and unload passenger tree"),
    }

    assert!(manager.get_by_id(vehicle.id()).is_none());
    assert!(manager.get_by_id(passenger.id()).is_none());
    assert!(manager.live_entities_in_chunk(passenger_chunk).is_empty());
}

#[test]
fn passenger_chunk_unload_hides_passenger_without_unloading_vehicle_tree() {
    let manager = WorldEntityManager::new();
    let vehicle_chunk = ChunkPos::new(0, 0);
    let passenger_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, vehicle_chunk);
    load_chunk(&manager, passenger_chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let passenger = entity(2, 2, DVec3::new(17.0, 64.0, 1.0));
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);

    assert!(
        manager
            .add_live_entity(Arc::clone(&vehicle), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&passenger), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let passenger_aabb = WorldAabb::new(16.5, 63.0, 0.5, 17.5, 65.0, 1.5);
    assert_eq!(manager.get_entities_in_aabb(&passenger_aabb).len(), 1);

    let hide = manager.update_chunk_visibility(passenger_chunk, EntityVisibility::Hidden);
    assert_eq!(hide.lifecycle.tracking_stopped.len(), 1);
    assert!(Arc::ptr_eq(&passenger, &hide.lifecycle.tracking_stopped[0]));
    assert!(matches!(
        manager.prepare_chunk_unload(passenger_chunk),
        EntityChunkSaveAction::Store {
            ref saveable_roots,
            ref unloaded_entities,
            ..
        } if saveable_roots.is_empty() && unloaded_entities.is_empty()
    ));
    assert!(manager.get_by_id(vehicle.id()).is_some());
    assert!(manager.get_by_id(passenger.id()).is_some());
    assert!(manager.get_accessible_by_id(vehicle.id()).is_some());
    assert!(manager.get_accessible_by_id(passenger.id()).is_none());
    assert_eq!(manager.live_entities_in_chunk(passenger_chunk).len(), 1);
    assert!(manager.get_entities_in_aabb(&passenger_aabb).is_empty());
    assert!(
        manager
            .get_saveable_entities_for_chunk(passenger_chunk)
            .is_empty()
    );

    let saveable = manager.get_saveable_entities_for_chunk(vehicle_chunk);
    assert_eq!(saveable.len(), 1);
    assert!(Arc::ptr_eq(&vehicle, &saveable[0]));

    let changes = manager.update_chunk_visibility(passenger_chunk, EntityVisibility::Ticking);
    assert_eq!(changes.lifecycle.tracking_started.len(), 1);
    assert!(Arc::ptr_eq(
        &passenger,
        &changes.lifecycle.tracking_started[0]
    ));
    assert_eq!(manager.get_entities_in_aabb(&passenger_aabb).len(), 1);
}

#[test]
fn loaded_entity_tree_can_restore_passenger_in_hidden_chunk() {
    let manager = WorldEntityManager::new();
    let vehicle_chunk = ChunkPos::new(0, 0);
    let passenger_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, vehicle_chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let passenger = entity(2, 2, DVec3::new(17.0, 64.0, 1.0));
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);

    let changes = manager
        .add_live_entity_tree(
            &[Arc::clone(&vehicle), Arc::clone(&passenger)],
            EntityOwnership::ManagerOwned,
        )
        .expect("persisted tree should restore even when passenger chunk is hidden");

    assert_eq!(changes.tracking_started.len(), 1);
    assert!(Arc::ptr_eq(&vehicle, &changes.tracking_started[0]));
    assert!(manager.get_by_id(passenger.id()).is_some());
    assert!(manager.get_accessible_by_id(passenger.id()).is_none());
    assert_eq!(manager.live_entities_in_chunk(passenger_chunk).len(), 1);
}

#[test]
fn attached_passenger_can_move_while_its_own_chunk_is_hidden() {
    let manager = WorldEntityManager::new();
    let vehicle_chunk = ChunkPos::new(0, 0);
    let passenger_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, vehicle_chunk);
    load_chunk(&manager, passenger_chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let passenger = entity(2, 2, DVec3::new(17.0, 64.0, 1.0));
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);

    assert!(
        manager
            .add_live_entity(Arc::clone(&vehicle), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&passenger), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let _ = manager.update_chunk_visibility(passenger_chunk, EntityVisibility::Hidden);
    let _ = manager.prepare_chunk_unload(passenger_chunk);

    let new_position = DVec3::new(18.0, 64.0, 1.0);
    assert!(manager.validate_move(passenger.id(), new_position).is_ok());
    passenger.base().set_position_local(new_position);
    let update = match manager.commit_move(passenger.id(), new_position) {
        Ok(update) => update,
        Err(error) => panic!("attached passenger move should commit: {error}"),
    };
    assert_eq!(update.new_chunk, passenger_chunk);
    assert!(!update.old_accessible);
    assert!(!update.new_accessible);
    assert!(!update.accessibility_changed());
    assert_eq!(manager.live_entities_in_chunk(passenger_chunk).len(), 1);
}

#[test]
fn passenger_move_from_hidden_to_loaded_chunk_becomes_accessible() {
    let manager = WorldEntityManager::new();
    let vehicle_chunk = ChunkPos::new(0, 0);
    let passenger_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, vehicle_chunk);
    load_chunk(&manager, passenger_chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let passenger = entity(2, 2, DVec3::new(17.0, 64.0, 1.0));
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);

    assert!(
        manager
            .add_live_entity(Arc::clone(&vehicle), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&passenger), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let _ = manager.update_chunk_visibility(passenger_chunk, EntityVisibility::Hidden);
    let _ = manager.prepare_chunk_unload(passenger_chunk);

    let new_position = DVec3::new(2.0, 64.0, 1.0);
    assert!(manager.validate_move(passenger.id(), new_position).is_ok());
    passenger.base().set_position_local(new_position);
    let update = match manager.commit_move(passenger.id(), new_position) {
        Ok(update) => update,
        Err(error) => panic!("attached passenger move should commit: {error}"),
    };

    assert_eq!(update.old_chunk, passenger_chunk);
    assert_eq!(update.new_chunk, vehicle_chunk);
    assert!(!update.old_accessible);
    assert!(update.new_accessible);
    assert!(update.became_accessible());
}

#[test]
fn passenger_move_from_loaded_to_hidden_chunk_becomes_inaccessible() {
    let manager = WorldEntityManager::new();
    let vehicle_chunk = ChunkPos::new(0, 0);
    let passenger_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, vehicle_chunk);
    load_chunk(&manager, passenger_chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let passenger = entity(2, 2, DVec3::new(2.0, 64.0, 1.0));
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);

    assert!(
        manager
            .add_live_entity(Arc::clone(&vehicle), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&passenger), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let hide = manager.update_chunk_visibility(passenger_chunk, EntityVisibility::Hidden);
    assert!(hide.lifecycle.tracking_stopped.is_empty());
    let _ = manager.prepare_chunk_unload(passenger_chunk);

    let new_position = DVec3::new(17.0, 64.0, 1.0);
    assert!(manager.validate_move(passenger.id(), new_position).is_ok());
    passenger.base().set_position_local(new_position);
    let update = match manager.commit_move(passenger.id(), new_position) {
        Ok(update) => update,
        Err(error) => panic!("attached passenger move should commit: {error}"),
    };

    assert_eq!(update.old_chunk, vehicle_chunk);
    assert_eq!(update.new_chunk, passenger_chunk);
    assert!(update.old_accessible);
    assert!(!update.new_accessible);
    assert!(update.became_inaccessible());
}

#[test]
fn hidden_chunk_passenger_is_not_ticked_by_loaded_vehicle() {
    let manager = WorldEntityManager::new();
    let vehicle_chunk = ChunkPos::new(0, 0);
    let passenger_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, vehicle_chunk);
    load_chunk(&manager, passenger_chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let passenger = entity(2, 2, DVec3::new(17.0, 64.0, 1.0));
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);

    assert!(
        manager
            .add_live_entity(Arc::clone(&vehicle), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&passenger), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let _ = manager.update_chunk_visibility(passenger_chunk, EntityVisibility::Hidden);
    let _ = manager.prepare_chunk_unload(passenger_chunk);

    manager.tick_entities(true, |_| true);
    assert_eq!(vehicle.tick_count(), 1);
    assert_eq!(passenger.tick_count(), 0);

    let changes = manager.update_chunk_visibility(passenger_chunk, EntityVisibility::Ticking);
    assert_eq!(changes.lifecycle.tracking_started.len(), 1);
    assert_eq!(changes.lifecycle.ticking_started.len(), 1);
    manager.tick_entities(true, |_| true);
    assert_eq!(vehicle.tick_count(), 2);
    assert_eq!(passenger.tick_count(), 1);
}

#[test]
fn non_passenger_tick_snapshots_old_position_and_rotation_before_tick() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let start = DVec3::new(1.0, 64.0, 1.0);
    let entity = MovingTickTestEntity::shared(
        1,
        Uuid::from_u128(1),
        start,
        DVec3::new(2.0, 64.0, 1.0),
        (90.0, 20.0),
    );
    entity.set_rotation((45.0, 10.0));
    entity.set_old_position(DVec3::new(-1.0, 64.0, -1.0));
    entity.base().set_old_rotation((-30.0, -10.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&entity), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    manager.tick_entities(true, |_| true);

    assert_eq!(entity.old_position(), start);
    assert_eq!(entity.base().old_rotation(), (45.0, 10.0));
    assert_eq!(entity.position(), DVec3::new(2.0, 64.0, 1.0));
    assert_eq!(entity.rotation(), (90.0, 20.0));
}

#[test]
fn passenger_tick_snapshots_old_position_and_rotation_before_ride_tick() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let start = DVec3::new(1.0, 65.0, 1.0);
    let passenger = MovingTickTestEntity::shared(
        2,
        Uuid::from_u128(2),
        start,
        DVec3::new(2.0, 65.0, 1.0),
        (135.0, 15.0),
    );
    passenger.set_rotation((60.0, 5.0));
    passenger.set_old_position(DVec3::new(-1.0, 65.0, -1.0));
    passenger.base().set_old_rotation((-60.0, -5.0));
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);
    assert!(
        manager
            .add_live_entity(Arc::clone(&vehicle), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&passenger), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    manager.tick_entities(true, |_| true);

    assert_eq!(passenger.tick_count(), 1);
    assert_eq!(passenger.old_position(), start);
    assert_eq!(passenger.base().old_rotation(), (60.0, 5.0));
    assert_eq!(passenger.rotation(), (135.0, 15.0));
}
