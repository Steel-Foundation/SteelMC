use std::{
    env, fs,
    path::PathBuf,
    process,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use glam::DVec3;

use steel_registry::{init_vanilla_registry, vanilla_entities};
use steel_utils::ChunkPos;

use super::{ChunkStatus, EntityVisibility, RemovalReason, SharedEntity, World};
use crate::behavior::init_behaviors;
use crate::entity::prelude::*;
use crate::entity::{entities::PigEntity, init_entities, next_entity_id};
use crate::test_support::{
    fresh_disk_test_world, fresh_loaded_test_world, insert_ready_full_chunk, tick_test_world,
};

static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

fn temp_world_dir(name: &str) -> PathBuf {
    let seq = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!(
        "steel-world-entity-persistence-{name}-{}-{seq}",
        process::id()
    ))
}

fn init_test_globals() {
    init_vanilla_registry();
    init_behaviors();
    init_entities();
}

fn spawn_pig(world: &Arc<World>, pos: DVec3) -> SharedEntity {
    let pig: SharedEntity = PigEntity::new(
        &vanilla_entities::PIG,
        next_entity_id(),
        pos,
        Arc::downgrade(world),
    );
    world
        .try_add_entity(Arc::clone(&pig))
        .expect("pig should register");
    pig
}

fn wait_for_entity_chunk_loaded(world: &Arc<World>, pos: ChunkPos) {
    for _ in 0..5_000 {
        world.process_pending_entity_loads();
        if world.entity_manager().is_chunk_loaded(pos) {
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("entity column for {pos:?} did not finish loading");
}

#[test]
fn entity_movement_and_ticking_do_not_dirty_terrain_chunks() {
    init_test_globals();
    let fixture = fresh_loaded_test_world("entity_no_chunk_dirty");
    let world = &fixture.world;
    let pos = ChunkPos::new(0, 0);
    let holder = world
        .chunk_map
        .chunks
        .read_sync(&pos, |_, holder| Arc::clone(holder))
        .expect("chunk should exist");
    let chunk = holder.try_chunk(ChunkStatus::Full).expect("full chunk");
    let _ = chunk.take_dirty();
    assert!(!chunk.is_dirty());

    let pig = spawn_pig(world, DVec3::new(4.5, 64.0, 4.5));
    assert!(
        !chunk.is_dirty(),
        "spawning an entity must not dirty the terrain chunk"
    );

    pig.try_set_position(DVec3::new(6.5, 64.0, 4.5))
        .expect("entity move should succeed");
    assert!(
        !chunk.is_dirty(),
        "moving an entity must not dirty the terrain chunk"
    );

    tick_test_world(world, 1, true);
    assert!(
        !chunk.is_dirty(),
        "ticking an entity must not dirty the terrain chunk"
    );

    pig.set_removed(RemovalReason::Discarded);
    assert!(
        !chunk.is_dirty(),
        "removing an entity must not dirty the terrain chunk"
    );
}

#[test]
fn full_chunk_entities_round_trip_through_dedicated_entity_store() {
    init_test_globals();
    let dir = temp_world_dir("roundtrip");
    let path = dir.to_string_lossy().into_owned();
    let pos = ChunkPos::new(0, 0);

    let saved_uuid = {
        let world = fresh_disk_test_world("entity_roundtrip_write", path.clone());
        let holder = insert_ready_full_chunk(&world, pos);
        wait_for_entity_chunk_loaded(&world, pos);

        let pig = spawn_pig(&world, DVec3::new(3.5, 64.0, 5.5));
        let uuid = pig.uuid();

        let chunk = holder.try_chunk(ChunkStatus::Full).expect("full chunk");
        chunk.mark_dirty();
        let mut total_saved = 0;
        world
            .chunk_map
            .chunk_runtime
            .block_on(world.cleanup(&mut total_saved));
        uuid
    };

    assert!(
        dir.join("entities").exists(),
        "dedicated entities/ region directory should be created on disk"
    );

    let reopened = fresh_disk_test_world("entity_roundtrip_read", path);
    let _holder = insert_ready_full_chunk(&reopened, pos);
    wait_for_entity_chunk_loaded(&reopened, pos);

    let restored = reopened
        .get_entity_by_uuid(&saved_uuid)
        .expect("saved pig should reload from dedicated entity region storage");
    assert_eq!(restored.position(), DVec3::new(3.5, 64.0, 5.5));

    let mut total_saved = 0;
    reopened
        .chunk_map
        .chunk_runtime
        .block_on(reopened.cleanup(&mut total_saved));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unload_and_immediate_reload_reads_queued_entity_snapshot() {
    init_test_globals();
    let dir = temp_world_dir("ryow");
    let path = dir.to_string_lossy().into_owned();
    let pos = ChunkPos::new(1, -2);

    let world = fresh_disk_test_world("entity_ryow", path);
    let _holder = insert_ready_full_chunk(&world, pos);
    wait_for_entity_chunk_loaded(&world, pos);

    let pig = spawn_pig(&world, DVec3::new(19.5, 64.0, -28.5));
    let uuid = pig.uuid();

    // Hide and process unload (queues write to entity_store and removes live pig).
    world.update_entity_chunk_visibility(pos, EntityVisibility::Hidden);
    world.process_entity_unloads();
    assert!(pig.is_removed());
    assert_eq!(pig.removal_reason(), Some(RemovalReason::UnloadedToChunk));
    assert!(world.get_entity_by_uuid(&uuid).is_none());

    // Immediately re-show before awaiting any flush: must read our queued snapshot.
    world.update_entity_chunk_visibility(pos, EntityVisibility::Ticking);
    wait_for_entity_chunk_loaded(&world, pos);

    let reloaded = world
        .get_entity_by_uuid(&uuid)
        .expect("reloading immediately after unload must observe queued write");
    assert_eq!(reloaded.position(), DVec3::new(19.5, 64.0, -28.5));

    let mut total_saved = 0;
    world
        .chunk_map
        .chunk_runtime
        .block_on(world.cleanup(&mut total_saved));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn removing_last_entity_clears_persisted_entity_column() {
    init_test_globals();
    let dir = temp_world_dir("clear_empty");
    let path = dir.to_string_lossy().into_owned();
    let pos = ChunkPos::new(2, 0);

    let uuid = {
        let world = fresh_disk_test_world("entity_clear_1", path.clone());
        let _holder = insert_ready_full_chunk(&world, pos);
        wait_for_entity_chunk_loaded(&world, pos);
        let pig = spawn_pig(&world, DVec3::new(35.5, 64.0, 2.5));
        let uuid = pig.uuid();
        let mut total_saved = 0;
        world
            .chunk_map
            .chunk_runtime
            .block_on(world.cleanup(&mut total_saved));
        uuid
    };

    {
        let world = fresh_disk_test_world("entity_clear_2", path.clone());
        let _holder = insert_ready_full_chunk(&world, pos);
        wait_for_entity_chunk_loaded(&world, pos);
        let pig = world
            .get_entity_by_uuid(&uuid)
            .expect("pig should be present before removal");
        pig.set_removed(RemovalReason::Killed);

        let mut total_saved = 0;
        world
            .chunk_map
            .chunk_runtime
            .block_on(world.cleanup(&mut total_saved));
    }

    let reopened = fresh_disk_test_world("entity_clear_3", path);
    let _holder = insert_ready_full_chunk(&reopened, pos);
    wait_for_entity_chunk_loaded(&reopened, pos);
    assert!(reopened.get_entity_by_uuid(&uuid).is_none());
    assert!(
        reopened
            .entity_manager()
            .live_entities_in_chunk(pos)
            .is_empty()
    );

    let mut total_saved = 0;
    reopened
        .chunk_map
        .chunk_runtime
        .block_on(reopened.cleanup(&mut total_saved));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dormant_entity_in_hidden_chunk_merges_with_unread_disk_entities_on_save() {
    init_test_globals();
    let dir = temp_world_dir("dormant_merge");
    let path = dir.to_string_lossy().into_owned();
    let pos = ChunkPos::new(0, 3);

    let first_uuid = {
        let world = fresh_disk_test_world("entity_merge_1", path.clone());
        let _holder = insert_ready_full_chunk(&world, pos);
        wait_for_entity_chunk_loaded(&world, pos);
        let pig = spawn_pig(&world, DVec3::new(4.5, 64.0, 52.5));
        let uuid = pig.uuid();
        let mut total_saved = 0;
        world
            .chunk_map
            .chunk_runtime
            .block_on(world.cleanup(&mut total_saved));
        uuid
    };

    // Reopen WITHOUT loading or showing `pos`: add a dormant second pig in `pos`,
    // then save_all_entities. It must load & merge the first pig instead of clobbering it.
    let second_uuid = {
        let world = fresh_disk_test_world("entity_merge_2", path.clone());
        assert!(!world.entity_manager().is_chunk_loaded(pos));
        let second = spawn_pig(&world, DVec3::new(6.5, 64.0, 52.5));
        let second_uuid = second.uuid();

        world
            .chunk_map
            .chunk_runtime
            .block_on(world.save_all_entities(true))
            .expect("save_all_entities should merge unread disk entities");
        world
            .chunk_map
            .chunk_runtime
            .block_on(world.entity_store.close_all())
            .expect("entity store should close");
        second_uuid
    };

    let reopened = fresh_disk_test_world("entity_merge_3", path);
    let _holder = insert_ready_full_chunk(&reopened, pos);
    wait_for_entity_chunk_loaded(&reopened, pos);

    assert!(
        reopened.get_entity_by_uuid(&first_uuid).is_some(),
        "original disk entity must survive dormant-chunk save"
    );
    assert!(
        reopened.get_entity_by_uuid(&second_uuid).is_some(),
        "dormant entity added to hidden chunk must also persist"
    );

    let mut total_saved = 0;
    reopened
        .chunk_map
        .chunk_runtime
        .block_on(reopened.cleanup(&mut total_saved));
    let _ = fs::remove_dir_all(&dir);
}
