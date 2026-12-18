use super::*;
use crate::test_support::{
    advance_test_game_time_to, fresh_test_world, insert_ready_full_chunk, insert_unready_full_chunk,
};

/// Snapshot block positions in publication order.
fn snapshot_positions(world: &Arc<World>) -> Vec<ChunkPos> {
    world
        .chunk_map
        .ticking_chunks
        .load()
        .block
        .iter()
        .map(|entry| entry.pos)
        .collect()
}

/// Snapshot membership as sorted `(pos, random, entity)` triples.
fn snapshot_membership(world: &Arc<World>) -> Vec<(ChunkPos, bool, bool)> {
    let snapshot = world.chunk_map.ticking_chunks.load();
    let mut entries = snapshot
        .block
        .iter()
        .map(|entry| (entry.pos, entry.random, entry.entity))
        .collect::<Vec<_>>();
    entries.sort_by_key(|(pos, _, _)| (pos.0.x, pos.0.y));
    entries
}

#[test]
fn incremental_update_preserves_survivor_order_and_appends_rejoined_members() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("incremental_snapshot_order");
    let world = &world_fixture.world;
    let first_pos = ChunkPos::new(0, 0);
    let second_pos = ChunkPos::new(1, 0);
    let third_pos = ChunkPos::new(2, 0);
    insert_ready_full_chunk(world, first_pos);
    let second = insert_ready_full_chunk(world, second_pos);
    insert_ready_full_chunk(world, third_pos);

    let before = snapshot_positions(world);
    assert_eq!(before.len(), 3);

    // Demoting a member removes it without reordering the survivors.
    assert_eq!(
        second.transition_ticking_readiness(TickingReadiness::Unready),
        Some(TickingReadiness::BlockTicking)
    );
    let count = world
        .chunk_map
        .apply_ticking_snapshot_updates(&[second_pos]);
    assert_eq!(count, 2);
    let survivors = before
        .iter()
        .copied()
        .filter(|pos| *pos != second_pos)
        .collect::<Vec<_>>();
    assert_eq!(
        snapshot_positions(world),
        survivors,
        "survivors must keep their relative order"
    );

    // Rejoining appends at the end of the published order.
    assert_eq!(
        second.transition_ticking_readiness(TickingReadiness::BlockTicking),
        Some(TickingReadiness::Unready)
    );
    world
        .chunk_map
        .apply_ticking_snapshot_updates(&[second_pos]);
    let mut expected = survivors;
    expected.push(second_pos);
    assert_eq!(
        snapshot_positions(world),
        expected,
        "rejoined members must append at the end"
    );
}

#[test]
fn incremental_update_keeps_scheduled_tick_tie_order_coherent() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("incremental_snapshot_tick_order");
    let world = &world_fixture.world;
    let first_pos = ChunkPos::new(0, 0);
    let second_pos = ChunkPos::new(1, 0);
    let first = insert_ready_full_chunk(world, first_pos);
    let second = insert_ready_full_chunk(world, second_pos);
    let first_tick_pos = BlockPos::new(1, 64, 1);
    let second_tick_pos = BlockPos::new(17, 64, 1);

    // Identical priority and sub-tick order: the snapshot rank breaks the tie.
    for (holder, tick_pos) in [(&first, first_tick_pos), (&second, second_tick_pos)] {
        let Some(chunk) = holder.try_full_chunk() else {
            panic!("inserted test chunk must remain Full");
        };
        chunk.schedule_block_tick(tick_pos, &vanilla_blocks::STONE, 1, TickPriority::Normal, 0);
    }
    let before = snapshot_positions(world);
    advance_test_game_time_to(world, 1);
    let batch = world.begin_scheduled_tick_phase(1, MAX_SCHEDULED_TICKS_PER_TICK);
    let expected = before
        .iter()
        .map(|pos| {
            if *pos == first_pos {
                first_tick_pos
            } else {
                second_tick_pos
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(
        batch.ticks.iter().map(|tick| tick.pos).collect::<Vec<_>>(),
        expected,
        "exact ties must drain in published snapshot order"
    );

    // Demote one member: its tick stays pending while inactive, and the
    // survivor keeps draining.
    assert_eq!(
        second.transition_ticking_readiness(TickingReadiness::Unready),
        Some(TickingReadiness::BlockTicking)
    );
    world
        .chunk_map
        .apply_ticking_snapshot_updates(&[second_pos]);
    let Some(second_chunk) = second.try_full_chunk() else {
        panic!("inserted test chunk must remain Full");
    };
    second_chunk.schedule_block_tick(
        second_tick_pos,
        &vanilla_blocks::STONE,
        2,
        TickPriority::Normal,
        0,
    );
    let Some(first_chunk) = first.try_full_chunk() else {
        panic!("inserted test chunk must remain Full");
    };
    first_chunk.schedule_block_tick(
        first_tick_pos,
        &vanilla_blocks::STONE,
        2,
        TickPriority::Normal,
        0,
    );
    advance_test_game_time_to(world, 2);
    let batch = world.begin_scheduled_tick_phase(2, MAX_SCHEDULED_TICKS_PER_TICK);
    assert_eq!(
        batch.ticks.iter().map(|tick| tick.pos).collect::<Vec<_>>(),
        [first_tick_pos],
        "an inactive chunk's deadline must not drain"
    );

    // Rejoining appends: on exact ties the survivor drains first.
    assert_eq!(
        second.transition_ticking_readiness(TickingReadiness::BlockTicking),
        Some(TickingReadiness::Unready)
    );
    world
        .chunk_map
        .apply_ticking_snapshot_updates(&[second_pos]);
    second_chunk.schedule_block_tick(
        second_tick_pos,
        &vanilla_blocks::STONE,
        3,
        TickPriority::Normal,
        0,
    );
    first_chunk.schedule_block_tick(
        first_tick_pos,
        &vanilla_blocks::STONE,
        3,
        TickPriority::Normal,
        0,
    );
    advance_test_game_time_to(world, 3);
    let batch = world.begin_scheduled_tick_phase(3, MAX_SCHEDULED_TICKS_PER_TICK);
    assert_eq!(
        batch.ticks.iter().map(|tick| tick.pos).collect::<Vec<_>>(),
        [first_tick_pos, second_tick_pos],
        "a rejoined chunk must lose exact ties against surviving chunks"
    );
}

#[test]
fn incremental_update_matches_full_rebuild_membership() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("incremental_snapshot_equivalence");
    let world = &world_fixture.world;
    let block_only_pos = ChunkPos::new(0, 0);
    let entity_pos = ChunkPos::new(1, 0);
    let unready_pos = ChunkPos::new(2, 0);
    let simulated_out_pos = ChunkPos::new(3, 0);
    let block_only = insert_ready_full_chunk(world, block_only_pos);
    let entity = insert_ready_full_chunk(world, entity_pos);
    entity.set_simulation_level(Some(ChunkTicketLevel::ENTITY_TICKING_CHUNK));
    entity.transition_ticking_readiness(TickingReadiness::EntityTicking);
    let unready = insert_unready_full_chunk(world, unready_pos);
    let simulated_out = insert_ready_full_chunk(world, simulated_out_pos);
    simulated_out.set_simulation_level(None);
    world.chunk_map.rebuild_ticking_chunk_snapshot();

    let before = snapshot_membership(world);

    // Perturb every membership input at once: readiness in both directions,
    // simulation level in both directions, and flag-only changes.
    block_only.transition_ticking_readiness(TickingReadiness::Unready);
    unready.transition_ticking_readiness(TickingReadiness::BlockTicking);
    simulated_out.set_simulation_level(Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK));
    entity.set_simulation_level(Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK));
    let dirty = [block_only_pos, entity_pos, unready_pos, simulated_out_pos];
    world.chunk_map.apply_ticking_snapshot_updates(&dirty);
    let incremental = snapshot_membership(world);

    world.chunk_map.rebuild_ticking_chunk_snapshot();
    let full = snapshot_membership(world);

    assert_ne!(
        before, incremental,
        "the perturbation must change membership"
    );
    assert_eq!(
        incremental, full,
        "incremental and full publishes must agree on membership"
    );
}

#[test]
fn incremental_update_without_membership_change_keeps_the_published_snapshot() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("incremental_snapshot_noop");
    let world = &world_fixture.world;
    let pos = ChunkPos::new(0, 0);
    insert_ready_full_chunk(world, pos);

    let before = world.chunk_map.ticking_chunks.load();
    let count = world
        .chunk_map
        .apply_ticking_snapshot_updates(&[pos, ChunkPos::new(99, 99)]);
    assert_eq!(count, 1);
    let after = world.chunk_map.ticking_chunks.load();
    assert!(
        Arc::ptr_eq(&before, &after),
        "a no-op update must not republish the snapshot"
    );
}

#[test]
fn incremental_update_removes_unloaded_chunks_and_resumes_aged_deadlines_on_reentry() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("incremental_snapshot_unload");
    let world = &world_fixture.world;
    let kept_pos = ChunkPos::new(0, 0);
    let unloaded_pos = ChunkPos::new(1, 0);
    let kept = insert_ready_full_chunk(world, kept_pos);
    let unloaded = insert_ready_full_chunk(world, unloaded_pos);
    let kept_tick_pos = BlockPos::new(1, 64, 1);
    let unloaded_tick_pos = BlockPos::new(17, 64, 1);
    for (holder, tick_pos) in [(&kept, kept_tick_pos), (&unloaded, unloaded_tick_pos)] {
        let Some(chunk) = holder.try_full_chunk() else {
            panic!("inserted test chunk must remain Full");
        };
        chunk.schedule_block_tick(tick_pos, &vanilla_blocks::STONE, 1, TickPriority::Normal, 0);
    }

    world.chunk_map.update_chunk_level(unloaded_pos, None);
    world
        .chunk_map
        .apply_ticking_snapshot_updates(&[unloaded_pos]);
    assert_eq!(snapshot_positions(world), [kept_pos]);

    advance_test_game_time_to(world, 1);
    let batch = world.begin_scheduled_tick_phase(1, MAX_SCHEDULED_TICKS_PER_TICK);
    assert_eq!(
        batch.ticks.iter().map(|tick| tick.pos).collect::<Vec<_>>(),
        [kept_tick_pos],
        "an unloaded chunk's deadline must leave the active index"
    );

    // Reentry appends the chunk and resumes its aged deadline.
    world
        .chunk_map
        .update_chunk_level(unloaded_pos, Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK));
    unloaded.set_simulation_level(Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK));
    unloaded.transition_ticking_readiness(TickingReadiness::BlockTicking);
    world
        .chunk_map
        .apply_ticking_snapshot_updates(&[unloaded_pos]);
    assert_eq!(snapshot_positions(world), [kept_pos, unloaded_pos]);

    advance_test_game_time_to(world, 2);
    let batch = world.begin_scheduled_tick_phase(2, MAX_SCHEDULED_TICKS_PER_TICK);
    assert_eq!(
        batch.ticks.iter().map(|tick| tick.pos).collect::<Vec<_>>(),
        [unloaded_tick_pos],
        "a rejoined chunk must resume its aged deadline"
    );
}

#[test]
fn incremental_update_tracks_random_and_entity_index_membership() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("incremental_snapshot_flags");
    let world = &world_fixture.world;
    let pos = ChunkPos::new(0, 0);
    let holder = insert_ready_full_chunk(world, pos);
    assert_eq!(world.chunk_map.tickable_full_chunk_positions(), []);

    holder.set_simulation_level(Some(ChunkTicketLevel::ENTITY_TICKING_CHUNK));
    holder.transition_ticking_readiness(TickingReadiness::EntityTicking);
    world.chunk_map.apply_ticking_snapshot_updates(&[pos]);
    assert_eq!(world.chunk_map.tickable_full_chunk_positions(), [pos]);
    {
        let snapshot = world.chunk_map.ticking_chunks.load();
        assert_eq!(snapshot.random_chunk_indices.len(), 1);
        assert_eq!(snapshot.entity_indices.len(), 1);
    }

    // Readiness demotion drops only the entity view.
    holder.transition_ticking_readiness(TickingReadiness::BlockTicking);
    world.chunk_map.apply_ticking_snapshot_updates(&[pos]);
    assert_eq!(world.chunk_map.tickable_full_chunk_positions(), []);
    {
        let snapshot = world.chunk_map.ticking_chunks.load();
        assert_eq!(snapshot.random_chunk_indices.len(), 1);
        assert!(snapshot.entity_indices.is_empty());
    }

    // Leaving the entity-ticking simulation level drops both views but keeps
    // block membership.
    holder.set_simulation_level(Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK));
    world.chunk_map.apply_ticking_snapshot_updates(&[pos]);
    {
        let snapshot = world.chunk_map.ticking_chunks.load();
        assert_eq!(snapshot.block.len(), 1);
        assert!(snapshot.random_chunk_indices.is_empty());
        assert!(snapshot.entity_indices.is_empty());
    }
}

#[test]
fn tick_game_after_incremental_update_drains_with_coherent_ranks() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("incremental_snapshot_tick_game");
    let world = &world_fixture.world;
    let first_pos = ChunkPos::new(0, 0);
    let second_pos = ChunkPos::new(1, 0);
    let third_pos = ChunkPos::new(2, 0);
    let first = insert_ready_full_chunk(world, first_pos);
    let second = insert_ready_full_chunk(world, second_pos);
    let third = insert_ready_full_chunk(world, third_pos);
    let chunks = [
        (first_pos, &first, BlockPos::new(1, 64, 1)),
        (second_pos, &second, BlockPos::new(17, 64, 1)),
        (third_pos, &third, BlockPos::new(33, 64, 1)),
    ];
    for (_, holder, tick_pos) in &chunks {
        let Some(chunk) = holder.try_full_chunk() else {
            panic!("inserted test chunk must remain Full");
        };
        chunk.schedule_block_tick(
            *tick_pos,
            &vanilla_blocks::STONE,
            1,
            TickPriority::Normal,
            0,
        );
    }

    // Remove the middle member of the published order, then run a real game
    // tick: changed-container ranks must index the republished snapshot.
    let before = snapshot_positions(world);
    let removed_pos = before[1];
    let (_, removed_holder, removed_tick_pos) = chunks
        .iter()
        .find(|(pos, _, _)| *pos == removed_pos)
        .expect("published member must have a fixture holder");
    removed_holder.transition_ticking_readiness(TickingReadiness::Unready);
    world
        .chunk_map
        .apply_ticking_snapshot_updates(&[removed_pos]);

    advance_test_game_time_to(world, 1);
    world.chunk_map.tick_game(world, 1, 0, true);

    for (pos, _, tick_pos) in &chunks {
        let scheduled = world.has_scheduled_block_tick(*tick_pos, &vanilla_blocks::STONE);
        if *pos == removed_pos {
            assert!(
                scheduled,
                "the removed member's tick must stay pending while inactive"
            );
            assert_eq!(*tick_pos, *removed_tick_pos);
        } else {
            assert!(!scheduled, "surviving members' ticks must have drained");
        }
    }
}

#[test]
fn incremental_update_from_empty_snapshot_uses_full_traversal_order() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("incremental_snapshot_empty_publish");
    let world = &world_fixture.world;
    let first_pos = ChunkPos::new(0, 0);
    let second_pos = ChunkPos::new(1, 0);
    let third_pos = ChunkPos::new(2, 0);
    insert_ready_full_chunk(world, first_pos);
    insert_ready_full_chunk(world, second_pos);
    insert_ready_full_chunk(world, third_pos);
    let expected = snapshot_positions(world);

    world
        .chunk_map
        .ticking_chunks
        .store(Arc::new(TickingChunkSnapshot::default()));
    let count = world
        .chunk_map
        .apply_ticking_snapshot_updates(&[third_pos, first_pos, second_pos]);

    assert_eq!(count, 3);
    assert_eq!(
        snapshot_positions(world),
        expected,
        "publishing from empty must use the full traversal, not dirty-append order"
    );
}

#[test]
fn incremental_update_appends_multiple_members_in_dirty_order() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("incremental_snapshot_dual_append");
    let world = &world_fixture.world;
    let first_pos = ChunkPos::new(0, 0);
    let second_pos = ChunkPos::new(1, 0);
    let third_pos = ChunkPos::new(2, 0);
    insert_ready_full_chunk(world, first_pos);
    let second = insert_ready_full_chunk(world, second_pos);
    let third = insert_ready_full_chunk(world, third_pos);
    let survivors = snapshot_positions(world)
        .into_iter()
        .filter(|pos| *pos != second_pos && *pos != third_pos)
        .collect::<Vec<_>>();

    second.transition_ticking_readiness(TickingReadiness::Unready);
    third.transition_ticking_readiness(TickingReadiness::Unready);
    world
        .chunk_map
        .apply_ticking_snapshot_updates(&[second_pos, third_pos]);
    assert_eq!(snapshot_positions(world), survivors);

    third.transition_ticking_readiness(TickingReadiness::BlockTicking);
    second.transition_ticking_readiness(TickingReadiness::BlockTicking);
    world
        .chunk_map
        .apply_ticking_snapshot_updates(&[third_pos, second_pos]);

    let mut expected = survivors;
    expected.extend([third_pos, second_pos]);
    assert_eq!(snapshot_positions(world), expected);
}

#[test]
fn incremental_update_rebuilds_when_holder_identity_changes() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("incremental_snapshot_holder_identity");
    let world = &world_fixture.world;
    let replaced_pos = ChunkPos::new(0, 0);
    let other_pos = ChunkPos::new(1, 0);
    let original = insert_ready_full_chunk(world, replaced_pos);
    insert_ready_full_chunk(world, other_pos);
    let expected = snapshot_positions(world);
    let old_snapshot = world.chunk_map.ticking_chunks.load();
    let replacement = Arc::new(ChunkHolder::new(
        replaced_pos,
        ChunkTicketLevel::BLOCK_TICKING_CHUNK,
        Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK),
        world.get_min_y(),
        world.get_height(),
    ));

    // Inject the identity mismatch directly. Registering another Full chunk at
    // the same position would correctly panic in the scheduler before this
    // defensive fallback could be reached.
    let mut block = old_snapshot.block.to_vec();
    let entry = block
        .iter_mut()
        .find(|entry| entry.pos == replaced_pos)
        .expect("replaced position must be a snapshot member");
    entry.holder = Arc::clone(&replacement);
    let mismatched = TickingChunkSnapshot {
        block: block.into_boxed_slice(),
        random_chunk_indices: old_snapshot.random_chunk_indices.clone(),
        entity_indices: old_snapshot.entity_indices.clone(),
    };
    drop(old_snapshot);
    world.chunk_map.ticking_chunks.store(Arc::new(mismatched));
    world
        .chunk_map
        .apply_ticking_snapshot_updates(&[replaced_pos]);

    assert_eq!(snapshot_positions(world), expected);
    let snapshot = world.chunk_map.ticking_chunks.load();
    let replaced = snapshot
        .block
        .iter()
        .find(|entry| entry.pos == replaced_pos)
        .expect("replaced position must remain a snapshot member");
    assert!(Arc::ptr_eq(&replaced.holder, &original));
    assert!(!Arc::ptr_eq(&replaced.holder, &replacement));
}
