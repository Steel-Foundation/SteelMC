use std::{
    future::Future as _,
    task::{Context, Poll, Waker},
    thread,
};

use tokio::{runtime::Builder, time::timeout};

use steel_registry::data_components::vanilla_components::SeededContainerLoot;

use super::*;
use crate::chunk::chunk_holder::ChunkSavePreparationGuard;
use crate::chunk::chunk_pyramid::GENERATION_PYRAMID;
use crate::chunk::chunk_request::{ChunkRequest, ChunkTicketKind};
use crate::save::SaveDurability;
use crate::{
    bootstrap::init_globals,
    inventory::lock::ContainerLockGuard,
    loot::{OperationError, vanilla_loot_tables},
    server::jobs::ServerJobQueue,
};

/// Unloads a ready Full holder at `pos` and reserves its save preparation.
fn unloading_holder_with_save_preparation(
    world: &Arc<World>,
    pos: ChunkPos,
) -> (Arc<ChunkHolder>, ChunkSavePreparationGuard) {
    let holder = insert_ready_full_chunk(world, pos);
    world.chunk_map.update_chunk_level(pos, None);
    let preparation = holder
        .try_begin_save_preparation()
        .expect("the unloading holder should reserve save preparation");
    (holder, preparation)
}

fn revive_at_full(world: &Arc<World>, pos: ChunkPos) -> Arc<ChunkHolder> {
    world
        .chunk_map
        .update_chunk_level(pos, Some(ChunkTicketLevel::FULL_CHUNK));
    world
        .chunk_map
        .chunks
        .read_sync(&pos, |_, holder| Arc::clone(holder))
        .expect("revival must win the race against an in-flight save preparation")
}

fn assert_snapshot_discarded(preparation: ChunkSavePreparationGuard) {
    assert!(
        preparation.finish(()).is_none(),
        "the preparation that lost the race must discard its snapshot"
    );
}

#[test]
fn unload_saves_loot_completed_after_the_chunk_leaves_the_active_map() {
    const BARREL_POS: BlockPos = BlockPos::new(8, 64, 8);
    init_globals();
    let fixture = fresh_test_world("loot_container_unload");
    Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let world = &fixture.world;
            let jobs = Arc::new(ServerJobQueue::new());
            *world.loot_jobs.write() = Arc::downgrade(&jobs);
            let map = &world.chunk_map;
            map.stop_generation_scheduler();
            let pos = ChunkPos::from_block_pos(BARREL_POS);
            let holder = insert_ready_full_chunk(world, pos);
            assert!(world.set_block(
                BARREL_POS,
                vanilla_blocks::BARREL.default_state(),
                UpdateFlags::UPDATE_NONE,
            ));
            let owner = world.get_block_entity(BARREL_POS).expect("barrel");
            let loot = owner.as_randomizable_container().expect("loot capability");
            let table = &vanilla_loot_tables::CHESTS_SPAWN_BONUS_CHEST;
            loot.set_loot_table(Some(SeededContainerLoot::new(table.key.clone(), 0)));
            map.save_all_chunks(SaveDurability::Synced)
                .await
                .expect("save unopened barrel");
            assert!(
                !holder
                    .try_chunk(ChunkStatus::Full)
                    .expect("full chunk")
                    .is_dirty()
            );
            drop(holder);

            let random = world
                .request_loot_random(Some(table), 0)
                .await
                .expect("reserve stream");
            let Err(OperationError::Pending(completion)) = loot.unpack_loot_table(None) else {
                panic!("loot should wait for the stream");
            };
            map.update_chunk_level(pos, None);
            map.rebuild_ticking_chunk_snapshot();
            map.broadcast_changed_chunks();
            map.process_unloads();
            assert!(map.unloading_chunks.contains_sync(&pos));
            assert!(world.get_block_entity(BARREL_POS).is_none());

            drop(random);
            jobs.tick(Weak::new(), 1, false);
            assert!(matches!(completion.poll_result(), Poll::Ready(Ok(()))));
            map.process_unloads();
            map.task_tracker.close();
            map.task_tracker.wait().await;
            map.process_unloads();
            assert!(!map.unloading_chunks.contains_sync(&pos));

            let loaded = map
                .storage
                .load_chunk(
                    pos,
                    world.get_min_y(),
                    world.get_height(),
                    Arc::downgrade(world),
                    &map.chunk_encoding_pool,
                )
                .await
                .expect("load chunk")
                .expect("saved chunk");
            let barrel = loaded
                .chunk
                .get_block_entity(BARREL_POS)
                .expect("saved barrel");
            assert!(
                barrel
                    .as_randomizable_container()
                    .expect("loot capability")
                    .loot_table()
                    .is_none(),
                "reloaded barrel still has its unopened loot table"
            );
            let container = barrel.container_ref().expect("inventory");
            let guard = ContainerLockGuard::lock_all(&[&container]).expect("saved inventory");
            assert!(
                !guard
                    .get(container.container_id())
                    .expect("barrel container")
                    .is_empty()
            );
        });
}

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
fn save_retry_marks_same_unloading_holder_dirty() {
    let _chunk_map = test_chunk_map();
    let pos = ChunkPos::new(2, 3);
    let holder = unloaded_light_holder(pos);
    let chunk = holder
        .try_chunk(ChunkStatus::Light)
        .expect("test holder should contain a light-status chunk");
    chunk.clear_dirty();

    ChunkMap::mark_chunk_dirty_for_save_retry(&holder);

    let chunk = holder
        .try_chunk(ChunkStatus::Light)
        .expect("test holder should still contain a light-status chunk");
    assert!(chunk.is_dirty());
}

#[test]
fn revival_during_save_preparation_activates_the_holder_immediately() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("save_preparation_revival");
    let world = &world_fixture.world;
    let chunk_pos = ChunkPos::new(0, 0);
    let (original, preparation) = unloading_holder_with_save_preparation(world, chunk_pos);

    let revived = revive_at_full(world, chunk_pos);

    assert!(Arc::ptr_eq(&original, &revived));
    assert!(world.chunk_map.chunks.contains_sync(&chunk_pos));
    assert!(!world.chunk_map.unloading_chunks.contains_sync(&chunk_pos));
    assert_snapshot_discarded(preparation);
}

#[test]
fn ticket_receipt_commits_while_the_holder_is_still_preparing_a_save() {
    let world_fixture = fresh_test_world("save_preparation_receipt");
    let world = &world_fixture.world;
    let pos = ChunkPos::new(0, 0);
    let (holder, preparation) = unloading_holder_with_save_preparation(world, pos);

    let receipt = world
        .chunk_map
        .acquire_chunk_request_leases(&[pos], ChunkTicketLevel::MAX)
        .expect("one request lease should produce a receipt");
    world.chunk_map.advance_scheduling();

    assert!(world.chunk_map.is_ticket_receipt_committed(receipt));
    assert!(
        world
            .chunk_map
            .chunks
            .read_sync(&pos, |_, active| Arc::ptr_eq(active, &holder))
            .unwrap_or(false),
        "the original holder must be active again without waiting for the save"
    );
    assert_snapshot_discarded(preparation);

    stop_chunk_tasks(world);
}

#[test]
fn revival_during_save_preparation_keeps_the_generation_neighborhood_complete() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("save_preparation_revival_neighborhood");
    let world = &world_fixture.world;
    let pinned = ChunkPos::new(0, 0);
    let neighbor = ChunkPos::new(1, 0);
    let target_status = ChunkStatus::Biomes;
    let radius = GENERATION_PYRAMID
        .get_step_to(target_status)
        .accumulated_dependencies
        .get_radius_of(ChunkStatus::Empty) as i32;

    // Every position in the neighbor's dependency square needs a live holder.
    for x in (neighbor.0.x - radius)..=(neighbor.0.x + radius) {
        for z in (neighbor.0.y - radius)..=(neighbor.0.y + radius) {
            let pos = ChunkPos::new(x, z);
            if pos != pinned {
                world
                    .chunk_map
                    .update_chunk_level(pos, Some(ChunkTicketLevel::MAX));
            }
        }
    }

    let (holder, preparation) = unloading_holder_with_save_preparation(world, pinned);
    let revived = revive_at_full(world, pinned);
    assert!(Arc::ptr_eq(&holder, &revived));

    let neighbor_holder = world
        .chunk_map
        .chunks
        .read_sync(&neighbor, |_, holder| Arc::clone(holder))
        .expect("neighbor holder must be active");
    let cache = world
        .chunk_map
        .generation_scheduler
        .build_cache(neighbor, ChunkStatus::StructureReferences, &neighbor_holder)
        .expect("revived holder must keep the generation neighborhood complete");
    assert!(Arc::ptr_eq(cache.get(pinned.0.x, pinned.0.y), &holder));

    drop(cache);
    assert_snapshot_discarded(preparation);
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

#[test]
fn save_all_chunks_waits_for_earlier_unload_batches_without_starving_on_later_ones() {
    let world_fixture = fresh_test_world("save_all_unload_batch_barrier");
    let world = &world_fixture.world;
    let runtime = Arc::clone(&world.chunk_map.chunk_runtime);

    runtime.block_on(async {
        let earlier = world.chunk_map.in_flight_unload_saves.begin();
        let save_fut = world.chunk_map.save_all_chunks(SaveDurability::Written);
        tokio::pin!(save_fut);

        // First poll advances save_all_chunks through cutoff capture and registers it waiting on
        // `earlier`.
        let mut cx = Context::from_waker(Waker::noop());
        assert!(
            matches!(save_fut.as_mut().poll(&mut cx), Poll::Pending),
            "save_all_chunks must wait while an earlier unload save batch is still in flight"
        );

        // `earlier` may still need the loot barrier for its fallback saves, so waiting loot must
        // not be stuck behind this save.
        let lifecycle = Arc::clone(&world.loot_lifecycle.read());
        {
            let loot = lifecycle.enter();
            tokio::pin!(loot);
            assert!(
                loot.as_mut().poll(&mut cx).is_ready(),
                "save_all_chunks must not hold the loot barrier while it waits for unload saves"
            );
        }

        let later = world.chunk_map.in_flight_unload_saves.begin();

        // Dropping only the earlier batch must allow save_all_chunks to finish even while a
        // newer unload batch remains active (proving cutoff non-starvation).
        drop(earlier);
        let result = timeout(Duration::from_secs(5), save_fut)
            .await
            .expect("save_all_chunks should not starve on unload batches started after cutoff");
        assert!(result.is_ok(), "save_all_chunks should succeed: {result:?}");
        drop(later);
    });

    stop_chunk_tasks(world);
}
