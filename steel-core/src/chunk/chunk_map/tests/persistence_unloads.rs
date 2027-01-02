use std::{env::temp_dir, fs, thread};

use uuid::Uuid;

use super::*;
use crate::chunk::chunk_request::{ChunkRequest, ChunkTicketKind};
use crate::save::SaveDurability;
use crate::test_support::{fresh_disk_test_world, save_and_close_world};

#[test]
fn world_tick_spawns_dirty_unload_save_on_the_chunk_runtime() {
    let world_fixture = fresh_test_world("world_tick_dirty_unload");
    let world = &world_fixture.world;
    let pos = ChunkPos::new(2, 3);
    let holder = unloaded_light_holder(pos);
    let Some(chunk) = holder.try_chunk(ChunkStatus::Light) else {
        panic!("test holder should contain a light-status chunk");
    };
    chunk.mark_dirty();
    let _ = world
        .chunk_map
        .unloading_chunks
        .insert_sync(pos, Arc::clone(&holder));
    drop(holder);

    let tick_world = Arc::clone(world);
    let tick = thread::spawn(move || tick_world.tick_game(1, false));
    assert!(
        tick.join().is_ok(),
        "a world tick outside Tokio must still enqueue unload saves"
    );

    stop_chunk_tasks(world);
}

#[test]
fn a_live_save_leaves_generating_chunks_for_their_unload() {
    let world_fixture = fresh_test_world("live_save_generating_chunk");
    let map = &world_fixture.world.chunk_map;
    let full = insert_ready_full_chunk(&world_fixture.world, ChunkPos::new(0, 0));
    let generating = unloaded_light_holder(ChunkPos::new(2, 3));
    let full_chunk = full.try_chunk(ChunkStatus::Full).expect("full chunk");
    let generating_chunk = generating
        .try_chunk(ChunkStatus::Light)
        .expect("light-status chunk");
    full_chunk.mark_dirty();
    generating_chunk.mark_dirty();
    assert!(
        map.chunks
            .insert_sync(generating.get_pos(), Arc::clone(&generating))
            .is_ok()
    );

    assert_eq!(map.queue_modified_full_chunks(), 1);
    assert!(!full_chunk.is_dirty());
    assert!(generating_chunk.is_dirty());
    stop_chunk_tasks(&world_fixture.world);
}

#[test]
fn final_full_chunk_unload_finalizes_chunk_owned_tick_queues() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("chunk_owned_tick_unload");
    let world = &world_fixture.world;
    let chunk_pos = ChunkPos::new(0, 0);
    let holder = insert_ready_full_chunk(world, chunk_pos);
    let Some(chunk) = holder.try_full_chunk() else {
        panic!("inserted test chunk must remain Full");
    };
    let block_entity_pos = BlockPos::new(1, 64, 1);
    let block_entity = add_test_comparator(chunk, block_entity_pos);
    let sign_pos = BlockPos::new(2, 64, 1);
    let sign = add_test_sign(chunk, sign_pos);
    chunk.schedule_block_tick(
        BlockPos::new(3, 64, 1),
        &vanilla_blocks::STONE,
        10,
        TickPriority::Normal,
        0,
    );
    chunk.common().take_dirty();
    assert!(world.has_registered_full_chunk_ticks(chunk_pos));
    assert!(world.has_indexed_scheduled_tick_head(chunk_pos));
    assert_eq!(world.block_entity_tickers().registered_len(), 1);

    world.chunk_map.update_chunk_level(chunk_pos, None);
    world.chunk_map.rebuild_ticking_chunk_snapshot();
    drop(holder);
    let _runtime_guard = world.chunk_map.chunk_runtime.enter();
    world.chunk_map.process_unloads();

    assert!(!world.chunk_map.unloading_chunks.contains_sync(&chunk_pos));
    assert!(!world.has_registered_full_chunk_ticks(chunk_pos));
    assert!(!world.has_indexed_scheduled_tick_head(chunk_pos));
    assert!(block_entity.is_removed());
    assert!(sign.is_removed());
    assert_eq!(world.block_entity_tickers().registered_len(), 1);

    world.chunk_map.finish_block_entity_unloads();
    assert_eq!(world.block_entity_tickers().registered_len(), 0);
}

#[test]
fn unloading_full_chunk_revival_keeps_chunk_owned_tick_queues() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("chunk_owned_tick_revival");
    let world = &world_fixture.world;
    let chunk_pos = ChunkPos::new(0, 0);
    let block_pos = BlockPos::new(1, 64, 1);
    let original = insert_ready_full_chunk(world, chunk_pos);
    world.schedule_block_tick(block_pos, &vanilla_blocks::STONE, 3, TickPriority::Normal);
    assert!(world.has_indexed_scheduled_tick_head(chunk_pos));
    let Some(chunk) = original.try_full_chunk() else {
        panic!("inserted test chunk must remain Full");
    };
    let block_entity = add_test_comparator(chunk, block_pos);

    world.chunk_map.update_chunk_level(chunk_pos, None);
    assert!(world.has_registered_full_chunk_ticks(chunk_pos));
    world
        .chunk_map
        .update_chunk_level(chunk_pos, Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK));
    let Some(revived) = world
        .chunk_map
        .chunks
        .read_sync(&chunk_pos, |_, holder| Arc::clone(holder))
    else {
        panic!("restored ticket level must revive the unloading holder");
    };
    world.chunk_map.rebuild_ticking_chunk_snapshot();

    assert!(Arc::ptr_eq(&original, &revived));
    assert!(world.has_scheduled_block_tick(block_pos, &vanilla_blocks::STONE));
    assert!(world.has_indexed_scheduled_tick_head(chunk_pos));
    let Some(revived_chunk) = revived.try_full_chunk() else {
        panic!("revived chunk must remain Full");
    };
    let Some(revived_block_entity) = revived_chunk.get_block_entity(block_pos) else {
        panic!("revival should preserve the block entity");
    };
    assert!(Arc::ptr_eq(&block_entity, &revived_block_entity));
    assert!(!block_entity.is_removed());
}

#[test]
fn weak_revival_stays_dormant_until_the_same_holder_returns_to_full() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("weak_full_chunk_revival");
    let world = &world_fixture.world;
    let chunk_pos = ChunkPos::new(0, 0);
    let sign_pos = BlockPos::new(1, 64, 1);
    let original = insert_ready_full_chunk(world, chunk_pos);

    world.chunk_map.update_chunk_level(chunk_pos, None);
    world
        .chunk_map
        .update_chunk_level(chunk_pos, Some(ChunkTicketLevel::MAX));
    let Some(revived) = world
        .chunk_map
        .chunks
        .read_sync(&chunk_pos, |_, holder| Arc::clone(holder))
    else {
        panic!("a weak load level should revive the unloading holder");
    };
    assert!(Arc::ptr_eq(&original, &revived));

    let Some(chunk) = revived.try_full_chunk() else {
        panic!("weak revival should preserve the serialized Full chunk");
    };
    let _sign = add_test_sign(chunk, sign_pos);
    assert_eq!(world.block_entity_tickers().registered_len(), 0);

    insert_active_full_holder(
        world,
        ChunkPos::new(8, 8),
        ChunkTicketLevel::FULL_CHUNK,
        Vec::new(),
    );
    let snapshot_changed = world
        .chunk_map
        .reconcile_ticking_readiness(&[])
        .expect("the unrelated Full publication should reconcile");
    assert!(
        !snapshot_changed,
        "a Full publication without a readiness transition must keep the snapshot"
    );
    assert_eq!(
        world.block_entity_tickers().registered_len(),
        0,
        "another holder's publication must not activate a weakly loaded chunk"
    );

    world
        .chunk_map
        .update_chunk_level(chunk_pos, Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK));
    revived.set_simulation_level(Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK));
    world
        .chunk_map
        .reconcile_ticking_readiness(&[])
        .expect("the promoted holder's Full publication should reconcile");
    assert_eq!(
        world.block_entity_tickers().registered_len(),
        1,
        "promotion back to Full must activate the holder's staged ticker"
    );
}

#[test]
fn gameplay_cache_scopes_observe_a_full_holder_revived_between_phases() {
    let world_fixture = fresh_test_world("cache_scope_revival");
    let world = &world_fixture.world;
    let pos = ChunkPos::new(0, 0);
    let holder = insert_ready_full_chunk(world, pos);
    world.chunk_map.update_chunk_level(pos, None);

    let scheduled_scope = GameplayChunkLookupCacheScope::enter(&world.chunk_map);
    assert!(world.chunk_map.active_full_chunk_holder(pos).is_none());
    assert!(world.chunk_map.active_full_chunk_holder(pos).is_none());
    assert_eq!(scheduled_scope.finish().missing_hits, 1);

    let request = world.chunk_map.request_chunks(ChunkRequest {
        positions: vec![pos],
        status: ChunkStatus::Full,
        ticket_kind: ChunkTicketKind::Player,
    });
    // Includes the nested readiness cache and the later gameplay scopes.
    world.tick_game(1, false);

    let gameplay_scope = GameplayChunkLookupCacheScope::enter(&world.chunk_map);
    let revived = world
        .chunk_map
        .active_full_chunk_holder(pos)
        .expect("later gameplay must see the revived Full holder");
    assert!(Arc::ptr_eq(&holder, &revived));
    assert_eq!(gameplay_scope.finish().missing_hits, 0);
    drop(request);
    stop_chunk_tasks(world);
}

/// Drives chunk phases until `done` returns a value, as repeated ticks would.
fn advance_until<T>(world: &Arc<World>, mut done: impl FnMut() -> Option<T>) -> T {
    for _ in 0..10_000 {
        world.chunk_map.advance_scheduling();
        if let Some(value) = done() {
            return value;
        }
        thread::sleep(Duration::from_micros(200));
    }
    panic!("chunk phases should reach the expected state");
}

#[test]
fn chunks_keep_their_latest_change_across_overlapping_unloads_loads_and_saves() {
    const ROUNDS: usize = 200;
    init_vanilla_registry();
    init_behaviors();
    let path = temp_dir().join(format!("steel-unload-queue-{}", Uuid::new_v4()));
    let world_path = path.to_string_lossy().into_owned();
    let world = fresh_disk_test_world("unload_queue", world_path.clone());
    let map = &world.chunk_map;
    let markers = [
        vanilla_blocks::STONE.default_state(),
        vanilla_blocks::DIRT.default_state(),
        vanilla_blocks::OAK_PLANKS.default_state(),
    ];
    let positions = [ChunkPos::new(0, 0), ChunkPos::new(9, 0)];
    let read = |chunk: &Chunk| {
        chunk.sections().sections[64 / 16]
            .read()
            .states()
            .get(1, 0, 1)
    };
    let mut flushes = Vec::new();

    for round in 0..ROUNDS {
        // One chunk often reloads before its write ends, the other shares the region file.
        for &pos in &positions {
            let request = map.request_chunk(pos, ChunkStatus::Full, ChunkTicketKind::Player);
            let holder = advance_until(&world, || {
                map.chunks
                    .read_sync(&pos, |_, holder| Arc::clone(holder))
                    .filter(|holder| holder.try_chunk(ChunkStatus::Full).is_some())
            });
            let chunk = holder.try_chunk(ChunkStatus::Full).expect("full chunk");
            if round > 0 {
                assert_eq!(
                    read(chunk),
                    markers[(round - 1) % markers.len()],
                    "round {round} loaded an old version of {pos:?}"
                );
            }
            chunk
                .sections()
                .set_relative_block(1, 64, 1, markers[round % markers.len()]);
            chunk.mark_dirty();
            if round % 5 == 0 {
                map.queue_modified_full_chunks();
                let map = Arc::clone(map);
                flushes.push(
                    world.chunk_map.chunk_runtime.spawn(async move {
                        map.flush_queued_chunks(SaveDurability::Written).await
                    }),
                );
            }
            drop(holder);
            drop(request);
            advance_until(&world, || {
                (!map.chunks.contains_sync(&pos) && !map.unloading_chunks.contains_sync(&pos))
                    .then_some(())
            });
        }
    }

    for flush in flushes {
        map.chunk_runtime
            .block_on(flush)
            .expect("flush task")
            .expect("overlapping flushes should succeed");
    }
    stop_chunk_tasks(&world);
    let runtime = Arc::clone(&map.chunk_runtime);
    runtime.block_on(save_and_close_world(&world));

    let reopened = fresh_disk_test_world("unload_queue", world_path);
    let storage = &reopened.chunk_map.storage;
    for pos in positions {
        assert!(storage.acquire_chunk_sync(pos).expect("region should open"));
        let loaded = storage
            .load_chunk_sync(
                pos,
                reopened.get_min_y(),
                reopened.get_height(),
                Arc::downgrade(&reopened),
            )
            .expect("chunk should load")
            .expect("chunk should be on disk");
        assert_eq!(read(&loaded.chunk), markers[(ROUNDS - 1) % markers.len()]);
        storage.release_chunk_sync(pos).expect("release region");
    }
    stop_chunk_tasks(&reopened);
    fs::remove_dir_all(path).expect("test directory should be removable");
}
