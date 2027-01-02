use super::*;

#[test]
fn prepare_chunk_unload_removes_loaded_entities_and_resets_load_status() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    let uuid = Uuid::from_u128(9);
    load_chunk(&manager, chunk);

    let original = ManagerTestEntity::shared(1, uuid, DVec3::new(1.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&original), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let hide = manager.update_chunk_visibility(chunk, EntityVisibility::Hidden);
    assert!(!hide.request_load);
    assert_eq!(hide.lifecycle.tracking_stopped.len(), 1);
    assert_eq!(hide.lifecycle.ticking_stopped.len(), 1);
    assert!(manager.chunks_to_unload().contains(&chunk));

    match manager.prepare_chunk_unload(chunk) {
        EntityChunkSaveAction::Store {
            saveable_roots,
            unloaded_entities,
            tracking_stopped,
        } => {
            assert_eq!(saveable_roots.len(), 1);
            assert!(Arc::ptr_eq(&saveable_roots[0], &original));
            assert_eq!(unloaded_entities.len(), 1);
            assert!(Arc::ptr_eq(&unloaded_entities[0], &original));
            assert!(tracking_stopped.is_empty());
        }
        _ => panic!("loaded hidden chunk should produce a Store unload action"),
    }

    assert!(!manager.is_chunk_loaded(chunk));
    assert!(manager.chunks_to_unload().is_empty());
    assert!(manager.get_by_id(original.id()).is_none());

    // Re-showing the chunk requests a fresh load and allows the same UUID to reload.
    let show = manager.update_chunk_visibility(chunk, EntityVisibility::Ticking);
    assert!(show.request_load);
    manager.mark_chunk_loaded(chunk);
    let reloaded = ManagerTestEntity::shared(1, uuid, DVec3::new(1.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&reloaded), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(manager.contains_live_entity(&reloaded));
}

#[test]
fn prepare_chunk_save_requests_load_for_fresh_chunk_with_dormant_entities() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(3, -1);

    let dormant = entity(1, 1, DVec3::new(49.0, 64.0, -15.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&dormant), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(manager.chunks_to_save().contains(&chunk));

    // Must load unread disk entities before persisting to avoid overwriting them.
    assert!(matches!(
        manager.prepare_chunk_save(chunk),
        EntityChunkSaveAction::RequestLoad
    ));
    assert!(matches!(
        manager.prepare_chunk_save(chunk),
        EntityChunkSaveAction::PendingLoad
    ));

    // Once disk entities are merged and chunk is marked loaded, hidden save stores & unloads.
    let from_disk = entity(2, 2, DVec3::new(50.0, 64.0, -15.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&from_disk), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    manager.mark_chunk_loaded(chunk);

    match manager.prepare_chunk_save(chunk) {
        EntityChunkSaveAction::Store {
            saveable_roots,
            unloaded_entities,
            ..
        } => {
            let mut ids: Vec<i32> = saveable_roots.iter().map(|e| e.id()).collect();
            ids.sort_unstable();
            assert_eq!(ids, vec![1, 2]);
            assert_eq!(unloaded_entities.len(), 2);
        }
        _ => panic!("loaded hidden chunk should store merged entities and unload"),
    }
    assert_eq!(manager.count(), 0);
}

#[test]
fn saveable_entities_exclude_external_and_passengers() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let root = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let passenger = entity(2, 2, DVec3::new(1.0, 65.0, 1.0));
    let external = entity(3, 3, DVec3::new(2.0, 64.0, 1.0));
    EntityBase::restore_passenger_relationship(&root, &passenger);

    assert!(
        manager
            .add_live_entity(Arc::clone(&root), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(passenger, EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(external, EntityOwnership::External)
            .is_ok()
    );

    let saveable = manager.get_saveable_entities_for_chunk(chunk);
    assert_eq!(saveable.len(), 1);
    assert!(Arc::ptr_eq(&root, &saveable[0]));
}

#[test]
fn live_save_of_visible_chunk_stores_without_unloading() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let live = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&live), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    match manager.prepare_chunk_save(chunk) {
        EntityChunkSaveAction::Store {
            saveable_roots,
            unloaded_entities,
            tracking_stopped,
        } => {
            assert_eq!(saveable_roots.len(), 1);
            assert!(Arc::ptr_eq(&saveable_roots[0], &live));
            assert!(unloaded_entities.is_empty());
            assert!(tracking_stopped.is_empty());
        }
        _ => panic!("visible loaded chunk should store without unloading"),
    }

    assert!(manager.is_chunk_loaded(chunk));
    assert!(manager.contains_live_entity(&live));
}

#[test]
fn unloading_empty_loaded_chunk_stores_empty_to_clear_disk_column() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let _ = manager.update_chunk_visibility(chunk, EntityVisibility::Hidden);
    match manager.prepare_chunk_unload(chunk) {
        EntityChunkSaveAction::Store {
            saveable_roots,
            unloaded_entities,
            tracking_stopped,
        } => {
            assert!(saveable_roots.is_empty());
            assert!(unloaded_entities.is_empty());
            assert!(tracking_stopped.is_empty());
        }
        _ => panic!("empty loaded chunk must still emit Store([]) to clear disk column"),
    }

    assert!(!manager.is_chunk_loaded(chunk));
    assert!(manager.chunks_to_unload().is_empty());
}

#[test]
fn unloading_loaded_chunk_also_unloads_non_serializable_entities() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let bobber = ManagerTestEntity::shared_with_type(
        1,
        Uuid::from_u128(1),
        DVec3::new(1.0, 64.0, 1.0),
        &vanilla_entities::FISHING_BOBBER,
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&bobber), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    let _ = manager.update_chunk_visibility(chunk, EntityVisibility::Hidden);
    match manager.prepare_chunk_unload(chunk) {
        EntityChunkSaveAction::Store {
            saveable_roots,
            unloaded_entities,
            ..
        } => {
            assert!(saveable_roots.is_empty());
            assert_eq!(unloaded_entities.len(), 1);
            assert!(Arc::ptr_eq(&unloaded_entities[0], &bobber));
        }
        _ => panic!("loaded hidden chunk should store nothing and unload the bobber"),
    }

    assert!(manager.get_by_id(bobber.id()).is_none());
    assert!(manager.live_entities_in_chunk(chunk).is_empty());
}

#[test]
fn unloading_fresh_chunk_unloads_non_serializable_entities_without_storing() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);

    let bobber = ManagerTestEntity::shared_with_type(
        1,
        Uuid::from_u128(1),
        DVec3::new(1.0, 64.0, 1.0),
        &vanilla_entities::FISHING_BOBBER,
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&bobber), EntityOwnership::ManagerOwned)
            .is_ok()
    );

    // The column was never read from disk, so it must not be overwritten.
    match manager.prepare_chunk_unload(chunk) {
        EntityChunkSaveAction::UnloadOnly {
            unloaded_entities, ..
        } => {
            assert_eq!(unloaded_entities.len(), 1);
            assert!(Arc::ptr_eq(&unloaded_entities[0], &bobber));
        }
        _ => panic!("fresh hidden chunk should unload the bobber without storing"),
    }

    assert!(manager.get_by_id(bobber.id()).is_none());
    assert!(manager.live_entities_in_chunk(chunk).is_empty());
}

#[test]
fn moving_manager_owned_entity_into_hidden_chunk_queues_chunk_for_unload() {
    let manager = WorldEntityManager::new();
    let visible_chunk = ChunkPos::new(0, 0);
    let hidden_chunk = ChunkPos::new(1, 0);
    load_chunk(&manager, visible_chunk);

    let pig = entity(1, 1, DVec3::new(15.0, 64.0, 1.0));
    assert!(
        manager
            .add_live_entity(Arc::clone(&pig), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(manager.chunks_to_unload().is_empty());

    let new_pos = DVec3::new(17.0, 64.0, 1.0);
    pig.base().set_position_local(new_pos);
    let update = manager
        .commit_move(pig.id(), new_pos)
        .expect("move into hidden chunk should commit");
    assert_eq!(update.new_chunk, hidden_chunk);
    assert!(
        manager.chunks_to_unload().contains(&hidden_chunk),
        "entering a hidden chunk must schedule it for entity unload"
    );
}

#[test]
fn prepare_loaded_chunk_save_does_not_strand_fresh_chunk_in_pending() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(5, 5);

    let dormant = entity(1, 1, DVec3::new(81.0, 64.0, 81.0));
    assert!(
        manager
            .add_live_entity(dormant, EntityOwnership::ManagerOwned)
            .is_ok()
    );

    assert!(matches!(
        manager.prepare_loaded_chunk_save(chunk),
        EntityChunkSaveAction::RequestLoad
    ));
    assert!(
        !manager.is_chunk_pending(chunk),
        "non-mutating capture must not leave a fresh chunk wedged in Pending"
    );
}

#[test]
fn unloading_hidden_chunk_preserves_vehicle_carrying_a_player() {
    let manager = WorldEntityManager::new();
    let chunk = ChunkPos::new(0, 0);
    load_chunk(&manager, chunk);

    let vehicle = entity(1, 1, DVec3::new(1.0, 64.0, 1.0));
    let player = ManagerTestEntity::shared_with_type(
        2,
        Uuid::from_u128(2),
        DVec3::new(1.0, 65.0, 1.0),
        &vanilla_entities::PLAYER,
    );
    EntityBase::restore_passenger_relationship(&vehicle, &player);

    assert!(
        manager
            .add_live_entity(Arc::clone(&vehicle), EntityOwnership::ManagerOwned)
            .is_ok()
    );
    assert!(
        manager
            .add_live_entity(Arc::clone(&player), EntityOwnership::External)
            .is_ok()
    );

    let _ = manager.update_chunk_visibility(chunk, EntityVisibility::Hidden);
    match manager.prepare_chunk_unload(chunk) {
        EntityChunkSaveAction::Store {
            saveable_roots,
            unloaded_entities,
            ..
        } => {
            assert!(saveable_roots.is_empty());
            assert!(
                unloaded_entities.is_empty(),
                "a vehicle with a live player passenger must not be unloaded from under the player"
            );
        }
        _ => panic!("loaded hidden chunk should produce a Store unload action"),
    }
    assert!(manager.contains_live_entity(&vehicle));
    assert!(manager.contains_live_entity(&player));
}
