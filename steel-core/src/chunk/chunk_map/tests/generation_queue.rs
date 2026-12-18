use std::{mem::take, thread};

use super::*;

/// Inserts a holder with explicit ticket levels so a task's sampled priority is
/// controlled by the test.
fn insert_holder(
    world: &Arc<World>,
    pos: ChunkPos,
    load_level: ChunkTicketLevel,
    simulation_level: Option<ChunkTicketLevel>,
) -> Arc<ChunkHolder> {
    let holder = Arc::new(ChunkHolder::new(
        pos,
        load_level,
        simulation_level,
        world.chunk_map.world_gen_context.min_y(),
        world.chunk_map.world_gen_context.height(),
    ));
    let _ = world.chunk_map.chunks.insert_sync(pos, Arc::clone(&holder));
    holder
}

/// Builds a generation task targeting `Empty` (dependency radius 0, so only the
/// center holder is required) without enqueuing it.
fn make_task(world: &Arc<World>, pos: ChunkPos) -> Arc<ChunkGenerationTask> {
    let mut batch = GenerationTaskBatch::new(&world.chunk_map);
    world
        .chunk_map
        .schedule_generation_task_b(ChunkStatus::Empty, pos, &mut batch)
}

/// Pops every live task and returns their positions in pop order.
fn pop_all_positions(world: &Arc<World>) -> Vec<ChunkPos> {
    let mut queue = world.chunk_map.pending_generation_tasks.lock();
    let mut positions = Vec::new();
    while let Some(task) = queue.pop() {
        positions.push(task.pos);
    }
    positions
}

#[test]
fn generation_queue_pops_most_urgent_first() {
    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_priority");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();

    let weak_normal_pos = ChunkPos::new(0, 0);
    let strong_normal_pos = ChunkPos::new(1, 0);
    let simulated_pos = ChunkPos::new(2, 0);
    insert_holder(world, weak_normal_pos, ChunkTicketLevel::MAX, None);
    insert_holder(world, strong_normal_pos, ChunkTicketLevel::STRONGEST, None);
    insert_holder(
        world,
        simulated_pos,
        ChunkTicketLevel::MAX,
        Some(ChunkTicketLevel::MAX),
    );

    {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        // Push in non-priority order; the queue must reorder by priority.
        queue.push(make_task(world, weak_normal_pos));
        queue.push(make_task(world, simulated_pos));
        queue.push(make_task(world, strong_normal_pos));
    }

    // A simulated chunk outranks any normal chunk; among normal chunks the
    // stronger (lower) load level wins.
    assert_eq!(
        pop_all_positions(world),
        vec![simulated_pos, strong_normal_pos, weak_normal_pos]
    );
    stop_chunk_tasks(world);
}

#[test]
fn generation_queue_preserves_fifo_at_equal_priority() {
    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_stability");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();

    let positions: Vec<ChunkPos> = (0..8).map(|i| ChunkPos::new(i, 0)).collect();
    {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        for &pos in &positions {
            insert_holder(world, pos, ChunkTicketLevel::FULL_CHUNK, None);
            queue.push(make_task(world, pos));
        }
    }

    assert_eq!(pop_all_positions(world), positions);
    stop_chunk_tasks(world);
}

#[test]
fn generation_queue_skips_cancelled_tasks() {
    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_cancellation");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();

    let first_pos = ChunkPos::new(0, 0);
    let cancelled_pos = ChunkPos::new(1, 0);
    let last_pos = ChunkPos::new(2, 0);
    for pos in [first_pos, cancelled_pos, last_pos] {
        insert_holder(world, pos, ChunkTicketLevel::FULL_CHUNK, None);
    }

    let cancelled_task = make_task(world, cancelled_pos);
    {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        queue.push(make_task(world, first_pos));
        queue.push(Arc::clone(&cancelled_task));
        queue.push(make_task(world, last_pos));
    }
    cancelled_task.cancel();

    assert_eq!(pop_all_positions(world), vec![first_pos, last_pos]);
    assert!(world.chunk_map.pending_generation_tasks.lock().is_empty());
    stop_chunk_tasks(world);
}

#[test]
fn generation_queue_remove_task_releases_cancelled_entry() {
    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_remove_task");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();

    let pos = ChunkPos::new(0, 0);
    insert_holder(world, pos, ChunkTicketLevel::FULL_CHUNK, None);
    let task = make_task(world, pos);
    {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        queue.push(Arc::clone(&task));
        assert_eq!(queue.len(), 1);
        task.cancel();
        queue.remove_task(&task);
        assert!(queue.is_empty());
    }

    // Removing a task that already started (no longer queued) is a no-op.
    {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        queue.remove_task(&task);
        assert!(queue.is_empty());
    }
    stop_chunk_tasks(world);
}

#[test]
fn generation_queue_reprioritize_tracks_level_changes() {
    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_reprioritize");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();

    let normal_pos = ChunkPos::new(0, 0);
    let promoted_pos = ChunkPos::new(1, 0);
    insert_holder(world, normal_pos, ChunkTicketLevel::STRONGEST, None);
    let promoted_holder = insert_holder(world, promoted_pos, ChunkTicketLevel::MAX, None);

    {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        queue.push(make_task(world, normal_pos));
        queue.push(make_task(world, promoted_pos));
    }

    // Initially the stronger normal chunk is more urgent.
    // Promote the other chunk to a simulation ticket; re-prioritization must
    // move it ahead of the normal chunk.
    promoted_holder.set_simulation_level(Some(ChunkTicketLevel::MAX));
    world
        .chunk_map
        .pending_generation_tasks
        .lock()
        .reprioritize(promoted_pos);

    assert_eq!(pop_all_positions(world), vec![promoted_pos, normal_pos]);
    stop_chunk_tasks(world);
}

#[test]
fn generation_queue_reprioritize_preserves_equal_priority_order() {
    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_reprioritize_stability");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();

    let first_pos = ChunkPos::new(0, 0);
    let second_pos = ChunkPos::new(1, 0);
    let first_holder = insert_holder(world, first_pos, ChunkTicketLevel::MAX, None);
    insert_holder(world, second_pos, ChunkTicketLevel::MAX, None);

    {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        queue.push(make_task(world, first_pos));
        queue.push(make_task(world, second_pos));
    }

    // Give the later-enqueued chunk a simulation ticket, then revoke it so both
    // return to the same normal priority. The original enqueue order must win.
    first_holder.set_simulation_level(Some(ChunkTicketLevel::MAX));
    world
        .chunk_map
        .pending_generation_tasks
        .lock()
        .reprioritize(first_pos);
    first_holder.set_simulation_level(None);
    world
        .chunk_map
        .pending_generation_tasks
        .lock()
        .reprioritize(first_pos);

    assert_eq!(pop_all_positions(world), vec![first_pos, second_pos]);
    stop_chunk_tasks(world);
}

#[test]
fn generation_queue_concurrent_push_pop_conserves_tasks() {
    const TASK_COUNT: i32 = 64;

    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_concurrent");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();
    let tasks: Vec<Arc<ChunkGenerationTask>> = (0..TASK_COUNT)
        .map(|i| {
            let pos = ChunkPos::new(i, 0);
            insert_holder(world, pos, ChunkTicketLevel::FULL_CHUNK, None);
            make_task(world, pos)
        })
        .collect();

    thread::scope(|scope| {
        for chunk in tasks.chunks(8) {
            scope.spawn(move || {
                let mut queue = world.chunk_map.pending_generation_tasks.lock();
                for task in chunk {
                    queue.push(Arc::clone(task));
                }
            });
        }
    });
    assert_eq!(
        world.chunk_map.pending_generation_tasks.lock().len(),
        TASK_COUNT as usize
    );

    let popped = SyncMutex::new(Vec::new());
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let task = world.chunk_map.pending_generation_tasks.lock().pop();
                    match task {
                        Some(task) => popped.lock().push(task.pos),
                        None => break,
                    }
                }
            });
        }
    });

    let mut popped = take(&mut *popped.lock());
    popped.sort_by_key(|pos| (pos.0.x, pos.0.y));
    let mut expected: Vec<ChunkPos> = (0..TASK_COUNT).map(|i| ChunkPos::new(i, 0)).collect();
    expected.sort_by_key(|pos| (pos.0.x, pos.0.y));
    assert_eq!(popped, expected);
    assert!(world.chunk_map.pending_generation_tasks.lock().is_empty());
    stop_chunk_tasks(world);
}

#[test]
fn generation_queue_drain_insertion_order_preserves_enqueue_order() {
    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_drain_insertion");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();

    let weak_pos = ChunkPos::new(0, 0);
    let strong_pos = ChunkPos::new(1, 0);
    let simulated_pos = ChunkPos::new(2, 0);
    insert_holder(world, weak_pos, ChunkTicketLevel::MAX, None);
    insert_holder(world, strong_pos, ChunkTicketLevel::STRONGEST, None);
    insert_holder(
        world,
        simulated_pos,
        ChunkTicketLevel::MAX,
        Some(ChunkTicketLevel::MAX),
    );

    {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        // Insertion order differs from priority order (priority would pop
        // simulated, then strong, then weak).
        queue.push(make_task(world, weak_pos));
        queue.push(make_task(world, strong_pos));
        queue.push(make_task(world, simulated_pos));
    }

    let drained = world
        .chunk_map
        .pending_generation_tasks
        .lock()
        .drain_insertion_order();
    let positions: Vec<ChunkPos> = drained.iter().map(|task| task.pos).collect();
    assert_eq!(positions, vec![weak_pos, strong_pos, simulated_pos]);
    assert!(world.chunk_map.pending_generation_tasks.lock().is_empty());
    stop_chunk_tasks(world);
}

#[test]
fn generation_queue_pop_skips_superseded_entry() {
    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_superseded_pop");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();

    let pos = ChunkPos::new(0, 0);
    insert_holder(world, pos, ChunkTicketLevel::FULL_CHUNK, None);
    let superseded = make_task(world, pos);
    let latest = make_task(world, pos);

    {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        queue.push(Arc::clone(&superseded));
        queue.push(Arc::clone(&latest));
        let Some(popped) = queue.pop() else {
            panic!("the latest entry must remain poppable");
        };
        assert!(Arc::ptr_eq(&popped, &latest));
        assert!(queue.is_empty());
    }
    stop_chunk_tasks(world);
}

#[test]
fn generation_queue_insertion_drain_skips_superseded_entry() {
    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_superseded_insertion_drain");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();

    let pos = ChunkPos::new(0, 0);
    let other_pos = ChunkPos::new(1, 0);
    insert_holder(world, pos, ChunkTicketLevel::FULL_CHUNK, None);
    insert_holder(world, other_pos, ChunkTicketLevel::FULL_CHUNK, None);
    let superseded = make_task(world, pos);
    let other = make_task(world, other_pos);
    let latest = make_task(world, pos);

    let drained = {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        queue.push(Arc::clone(&superseded));
        queue.push(Arc::clone(&other));
        queue.push(Arc::clone(&latest));
        queue.drain_insertion_order()
    };

    assert_eq!(drained.len(), 2);
    assert!(Arc::ptr_eq(&drained[0], &other));
    assert!(Arc::ptr_eq(&drained[1], &latest));
    assert!(!drained.iter().any(|task| Arc::ptr_eq(task, &superseded)));
    stop_chunk_tasks(world);
}

#[test]
fn generation_queue_drain_cleans_up_superseded_and_latest_entries() {
    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_superseded_drain");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();

    let pos = ChunkPos::new(0, 0);
    insert_holder(world, pos, ChunkTicketLevel::FULL_CHUNK, None);
    let superseded = make_task(world, pos);
    let latest = make_task(world, pos);
    {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        queue.push(Arc::clone(&superseded));
        queue.push(Arc::clone(&latest));
    }

    world.chunk_map.stop_generation_refill_loop();

    assert!(superseded.is_cancelled());
    assert!(latest.is_cancelled());
    assert!(world.chunk_map.pending_generation_tasks.lock().is_empty());
    stop_chunk_tasks(world);
}

#[test]
fn generation_queue_update_chunk_level_reprioritizes_pending_task() {
    init_vanilla_registry();
    let fixture = fresh_test_world("generation_queue_level_hook");
    let world = &fixture.world;
    world.chunk_map.stop_generation_refill_loop();

    let normal_pos = ChunkPos::new(0, 0);
    let promoted_pos = ChunkPos::new(1, 0);
    insert_holder(world, normal_pos, ChunkTicketLevel::MAX, None);
    insert_holder(world, promoted_pos, ChunkTicketLevel::MAX, None);

    {
        let mut queue = world.chunk_map.pending_generation_tasks.lock();
        queue.push(make_task(world, normal_pos));
        queue.push(make_task(world, promoted_pos));
    }
    // Both tasks share one priority, so without re-prioritization the FIFO
    // order would pop normal_pos first.

    // Production level-change path: update_chunk_level fires the
    // re-prioritization hook for the pending task at promoted_pos.
    world
        .chunk_map
        .update_chunk_level(promoted_pos, Some(ChunkTicketLevel::STRONGEST));

    assert_eq!(pop_all_positions(world), vec![promoted_pos, normal_pos]);
    stop_chunk_tasks(world);
}
