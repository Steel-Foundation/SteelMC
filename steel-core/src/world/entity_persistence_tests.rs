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
use crate::chunk_saver::RegionPos;
use crate::entity::persistence::EntityColumnStorage;
use crate::entity::prelude::*;
use crate::entity::{entities::PigEntity, init_entities, next_entity_id};
use crate::save::SaveDurability;
use crate::test_support::{
    fresh_disk_test_world, fresh_loaded_test_world, insert_ready_full_chunk, save_and_close_world,
    tick_test_world,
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
        world
            .chunk_map
            .chunk_runtime
            .block_on(save_and_close_world(&world));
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

    reopened
        .chunk_map
        .chunk_runtime
        .block_on(save_and_close_world(&reopened));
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

    world
        .chunk_map
        .chunk_runtime
        .block_on(save_and_close_world(&world));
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
        world
            .chunk_map
            .chunk_runtime
            .block_on(save_and_close_world(&world));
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

        world
            .chunk_map
            .chunk_runtime
            .block_on(save_and_close_world(&world));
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

    reopened
        .chunk_map
        .chunk_runtime
        .block_on(save_and_close_world(&reopened));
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
        world
            .chunk_map
            .chunk_runtime
            .block_on(save_and_close_world(&world));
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
            .block_on(world.save_all_entities(SaveDurability::Synced))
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

    reopened
        .chunk_map
        .chunk_runtime
        .block_on(save_and_close_world(&reopened));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn failed_entity_column_load_during_save_does_not_overwrite_disk_or_strand_pending() {
    let dir = temp_world_dir("entity_load_fail_preserves_disk");
    let path = dir.to_string_lossy().into_owned();
    let pos = ChunkPos::new(0, 3);
    let entities_dir = dir.join("entities");
    let region_path = entities_dir.join(RegionPos::from_chunk(0, 3).filename());

    fs::create_dir_all(&entities_dir).expect("entities dir should create");
    let sentinel = b"corrupt-region-must-not-be-clobbered";
    fs::write(&region_path, sentinel).expect("corrupt region sentinel should write");

    let world = fresh_disk_test_world("entity_load_fail_1", path);
    let _ = spawn_pig(&world, DVec3::new(4.5, 64.0, 52.5));

    let save_result = world
        .chunk_map
        .chunk_runtime
        .block_on(world.save_all_entities(SaveDurability::Synced));
    assert!(
        save_result.is_err(),
        "save_all_entities must report the unreadable entity region"
    );
    assert!(
        !world.entity_manager().is_chunk_pending(pos),
        "failed load must not leave the chunk stuck in Pending"
    );
    assert_eq!(
        fs::read(&region_path).expect("region sentinel should still be readable"),
        sentinel,
        "failed load must not overwrite or truncate the unreadable region file"
    );

    world
        .chunk_map
        .chunk_runtime
        .block_on(world.entity_store.close_all())
        .expect("entity store should close");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn failed_normal_entity_chunk_load_does_not_mark_loaded_or_overwrite_disk() {
    let dir = temp_world_dir("normal_entity_load_fail_preserves_disk");
    let path = dir.to_string_lossy().into_owned();
    let pos = ChunkPos::new(0, 3);
    let entities_dir = dir.join("entities");
    let region_path = entities_dir.join(RegionPos::from_chunk(0, 3).filename());

    fs::create_dir_all(&entities_dir).expect("entities dir should create");
    let sentinel = b"corrupt-region-normal-load-must-preserve";
    fs::write(&region_path, sentinel).expect("corrupt region sentinel should write");

    let world = fresh_disk_test_world("normal_entity_load_fail", path);
    let _holder = insert_ready_full_chunk(&world, pos);
    world.chunk_map.task_tracker.close();
    world
        .chunk_map
        .chunk_runtime
        .block_on(world.chunk_map.task_tracker.wait());
    world.process_pending_entity_loads();

    assert!(
        !world.entity_manager().is_chunk_loaded(pos),
        "failed async entity load must not mark the chunk Loaded as empty"
    );
    assert!(
        !world.entity_manager().is_chunk_pending(pos),
        "failed async entity load must clear Pending so future retries can run"
    );

    world.update_entity_chunk_visibility(pos, EntityVisibility::Hidden);
    world.process_entity_unloads();
    world
        .chunk_map
        .chunk_runtime
        .block_on(world.entity_store.close_all())
        .expect("entity store should close");
    assert_eq!(
        fs::read(&region_path).expect("region sentinel should still be readable"),
        sentinel,
        "unloading after a failed normal load must not overwrite disk data"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn failed_entity_unload_load_clears_unload_queue_instead_of_retrying_every_tick() {
    init_test_globals();
    let dir = temp_world_dir("corrupt_unload_no_spin");
    let path = dir.to_string_lossy().into_owned();
    let pos = ChunkPos::new(0, 3);
    let entities_dir = dir.join("entities");
    let region_path = entities_dir.join(RegionPos::from_chunk(0, 3).filename());

    fs::create_dir_all(&entities_dir).expect("entities dir should create");
    fs::write(&region_path, b"corrupt-region-no-spin").expect("corrupt region should write");

    let world = fresh_disk_test_world("corrupt_unload_no_spin", path);
    let _pig = spawn_pig(&world, DVec3::new(4.5, 64.0, 52.5));
    assert!(world.entity_manager().chunks_to_unload().contains(&pos));

    // First unload tick attempts the disk read; once it fails, the chunk leaves `chunks_to_unload`.
    world.process_entity_unloads();
    world.chunk_map.task_tracker.close();
    world
        .chunk_map
        .chunk_runtime
        .block_on(world.chunk_map.task_tracker.wait());

    assert!(!world.entity_manager().is_chunk_pending(pos));
    assert!(
        !world.entity_manager().chunks_to_unload().contains(&pos),
        "failed unload read must clear chunks_to_unload so later ticks do not spin"
    );

    world
        .chunk_map
        .chunk_runtime
        .block_on(world.entity_store.close_all())
        .expect("entity store should close");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_entity_unload_write_is_retried_by_a_later_unload_pass() {
    init_test_globals();
    let dir = temp_world_dir("unload_write_retry");
    let pos = ChunkPos::new(0, 3);
    let entities_dir = dir.join("entities");
    let region_path = entities_dir.join(RegionPos::from_chunk(0, 3).filename());
    let world = fresh_disk_test_world("unload_write_retry", dir.to_string_lossy().into_owned());
    let _holder = insert_ready_full_chunk(&world, pos);
    wait_for_entity_chunk_loaded(&world, pos);
    let pig = spawn_pig(&world, DVec3::new(4.5, 64.0, 52.5));
    let run_unload_pass = || {
        world.process_entity_unloads();
        world.chunk_map.task_tracker.close();
        world
            .chunk_map
            .chunk_runtime
            .block_on(world.chunk_map.task_tracker.wait());
    };

    // A directory at the region path makes the write fail.
    fs::create_dir_all(&region_path).expect("block the region path");
    world.update_entity_chunk_visibility(pos, EntityVisibility::Hidden);
    run_unload_pass();
    assert!(world.get_entity_by_uuid(&pig.uuid()).is_none());
    fs::remove_dir(&region_path).expect("the failed write should leave the path alone");

    world.entity_store.make_retries_due();
    run_unload_pass();
    let stored = EntityColumnStorage::disk(&entities_dir)
        .load_column_sync(pos)
        .expect("retried column should load");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].uuid, *pig.uuid().as_bytes());

    world
        .chunk_map
        .chunk_runtime
        .block_on(save_and_close_world(&world));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn upgrade_to_full_stages_proto_entities_until_tick_activation() {
    use rustc_hash::FxHashSet;

    use crate::chunk::{
        Chunk,
        chunk_holder::ChunkHolder,
        chunk_ticket_manager::ChunkTicketLevel,
        section::{ChunkSection, Sections},
    };

    init_test_globals();
    let fixture = fresh_loaded_test_world("upgrade_to_full_staging");
    let world = &fixture.world;
    let pos = ChunkPos::new(4, 4);
    let min_y = world.get_min_y();
    let height = world.get_height();
    let sections = (0..height / 16)
        .map(|_| ChunkSection::new_empty())
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let proto = Chunk::new(
        Sections::from_owned(sections),
        pos,
        min_y,
        height,
        Arc::downgrade(world),
    );
    let pig: SharedEntity = PigEntity::new(
        &vanilla_entities::PIG,
        next_entity_id(),
        DVec3::new(
            f64::from(pos.middle_block_x()),
            64.0,
            f64::from(pos.middle_block_z()),
        ),
        Arc::downgrade(world),
    );
    let pig_uuid = pig.uuid();
    proto.add_entity(pig);

    let holder = Arc::new(ChunkHolder::new(
        pos,
        ChunkTicketLevel::FULL_CHUNK,
        Some(ChunkTicketLevel::FULL_CHUNK),
        min_y,
        height,
    ));
    let _ = world.chunk_map.chunks.insert_sync(pos, Arc::clone(&holder));
    holder.insert_chunk(proto, ChunkStatus::Spawn);
    holder.upgrade_to_full();
    holder.finish_generation_status_for_test(ChunkStatus::Full);

    // Background promotion must not have pushed entities into the world manager yet,
    // and live save capture must neither panic nor save the unactivated Full chunk without them.
    assert!(world.get_entity_by_uuid(&pig_uuid).is_none());
    world.capture_entities_for_save(&FxHashSet::default());
    assert!(!world.entity_manager().is_chunk_pending(pos));
    assert!(
        holder
            .try_full_chunk()
            .expect("full chunk")
            .has_pending_promotion_entities()
    );
    let _ = world.chunk_map.queue_modified_full_chunks();
    assert!(
        holder
            .try_chunk(ChunkStatus::Full)
            .expect("full chunk")
            .is_dirty(),
        "live save must skip a Full chunk whose promoted entities are not yet activated"
    );

    // Draining during shutdown/save registers the staged entities so they are persisted.
    world
        .chunk_map
        .chunk_runtime
        .block_on(world.chunk_map.save_all_chunks(SaveDurability::Written))
        .expect("shutdown chunk save should succeed");
    assert!(
        world.get_entity_by_uuid(&pig_uuid).is_some(),
        "promoted worldgen entities must be registered when drained on the tick/shutdown path"
    );
}
