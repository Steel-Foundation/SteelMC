use std::sync::Arc;

use glam::DVec3;
use rustc_hash::FxHashSet;

use steel_registry::init_vanilla_registry;
use steel_utils::ChunkPos;

use super::*;
use crate::chunk::player_chunk_view::PlayerChunkView;
use crate::entity::RemovalReason;
use crate::test_support::{TestPlayerBuilder, fresh_test_world};

fn entity_at(id: i32, pos: DVec3) -> SharedEntity {
    let entity = PairingTestEntity::new(id, Vec::new());
    entity.base().set_position_local(pos);
    entity
}

#[test]
fn spatial_update_player_handles_visibility_transitions_and_chunk_moves() {
    init_vanilla_registry();
    let world_fixture = fresh_test_world("tracker_spatial_transitions");
    let player = TestPlayerBuilder::new(Arc::clone(&world_fixture.world), "Viewer", 1).build();
    let tracker = EntityTracker::new();

    let near = entity_at(10, DVec3::new(8.0, 64.0, 8.0));
    let far = entity_at(11, DVec3::new(800.0, 64.0, 800.0));
    tracker.add(&near, |_| Vec::new(), |_| None);
    tracker.add(&far, |_| Vec::new(), |_| None);

    let view = PlayerChunkView::new(ChunkPos::new(0, 0), 6);
    let mut sent = FxHashSet::default();
    sent.insert(ChunkPos::new(0, 0));

    tracker.update_player_with_sent_chunks(&player, &view, &sent);
    assert_eq!(tracker.tracking_player_ids(10), [1]);
    assert!(tracker.tracking_player_ids(11).is_empty());

    // Moving the player's view away despawns previously seen entities via the reverse index.
    let far_view = PlayerChunkView::new(ChunkPos::new(20, 20), 6);
    tracker.update_player_with_sent_chunks(&player, &far_view, &sent);
    assert!(tracker.tracking_player_ids(10).is_empty());
    assert!(tracker.player_seen_entities.read().is_empty());

    // Re-entering view re-tracks the entity.
    tracker.update_player_with_sent_chunks(&player, &view, &sent);
    assert_eq!(tracker.tracking_player_ids(10), [1]);

    // Section move updates entities_by_chunk and prunes the old empty chunk.
    let new_pos = DVec3::new(24.0, 64.0, 8.0);
    near.base().set_position_local(new_pos);
    let new_chunk = ChunkPos::from_entity_pos(new_pos);
    sent.insert(new_chunk);
    tracker.on_entity_section_change(
        10,
        new_chunk,
        |chunk| {
            if chunk == new_chunk {
                vec![player.id()]
            } else {
                Vec::new()
            }
        },
        |id| (id == player.id()).then(|| Arc::clone(&player)),
    );
    assert!(
        !tracker
            .entities_by_chunk
            .read()
            .contains_key(&ChunkPos::new(0, 0))
    );
    assert!(
        tracker
            .entities_by_chunk
            .read()
            .get(&new_chunk)
            .is_some_and(|ids| ids.contains(&10))
    );
    assert_eq!(tracker.tracking_player_ids(10), [1]);
}

#[test]
fn post_batch_refresh_rechecks_seen_entities_outside_newly_sent_chunks() {
    init_vanilla_registry();
    let world_fixture = fresh_test_world("tracker_newly_sent");
    let player = TestPlayerBuilder::new(Arc::clone(&world_fixture.world), "BatchViewer", 1).build();
    let tracker = EntityTracker::new();

    let chunk_a = ChunkPos::new(0, 0);
    let chunk_b = ChunkPos::new(1, 0);
    let entity_a = entity_at(20, DVec3::new(4.0, 64.0, 4.0));
    let entity_b = entity_at(21, DVec3::new(20.0, 64.0, 4.0));
    tracker.add(&entity_a, |_| Vec::new(), |_| None);
    tracker.add(&entity_b, |_| Vec::new(), |_| None);

    let view = PlayerChunkView::new(chunk_a, 6);
    let mut sent = FxHashSet::default();
    sent.insert(chunk_a);
    tracker.update_player_with_sent_chunks(&player, &view, &sent);
    assert_eq!(tracker.tracking_player_ids(20), [1]);
    assert!(tracker.tracking_player_ids(21).is_empty());

    sent.insert(chunk_b);
    tracker.update_player_with_sent_chunks(&player, &view, &sent);
    assert_eq!(tracker.tracking_player_ids(20), [1]);
    assert_eq!(tracker.tracking_player_ids(21), [1]);

    // A later batch must still recheck entities outside that batch.
    entity_a.set_removed(RemovalReason::Discarded);
    tracker.update_player_with_sent_chunks(&player, &view, &sent);
    assert!(tracker.tracking_player_ids(20).is_empty());
    assert_eq!(tracker.tracking_player_ids(21), [1]);
}

#[test]
fn leave_remove_and_dead_cleanup_keep_secondary_indices_empty() {
    init_vanilla_registry();
    let world_fixture = fresh_test_world("tracker_index_cleanup");
    let player = TestPlayerBuilder::new(Arc::clone(&world_fixture.world), "Leaver", 1).build();
    let tracker = EntityTracker::new();

    let live = entity_at(30, DVec3::new(4.0, 64.0, 4.0));
    let ephemeral = entity_at(31, DVec3::new(6.0, 64.0, 4.0));
    tracker.add(&live, |_| Vec::new(), |_| None);
    tracker.add(&ephemeral, |_| Vec::new(), |_| None);

    let view = PlayerChunkView::new(ChunkPos::new(0, 0), 6);
    let mut sent = FxHashSet::default();
    view.for_each(|chunk| {
        sent.insert(chunk);
    });
    tracker.update_player_with_sent_chunks(&player, &view, &sent);
    assert_eq!(tracker.tracking_player_ids(30), [1]);
    assert_eq!(tracker.tracking_player_ids(31), [1]);

    // Drop strong reference before player leaves so on_player_leave prunes the dead entity too.
    drop(ephemeral);
    tracker.on_player_leave(&player);

    assert!(tracker.tracking_player_ids(30).is_empty());
    assert!(tracker.player_seen_entities.read().is_empty());
    assert_eq!(tracker.count(), 1);
    assert!(
        tracker
            .entities_by_chunk
            .read()
            .get(&ChunkPos::new(0, 0))
            .is_some_and(|ids| ids.len() == 1 && ids.contains(&30))
    );

    tracker.remove(30, |_| None);
    assert_eq!(tracker.count(), 0);
    assert!(tracker.entities_by_chunk.read().is_empty());
    assert!(tracker.player_seen_entities.read().is_empty());
}

#[test]
fn initial_viewer_lookup_happens_after_chunk_index_publication() {
    init_vanilla_registry();
    let tracker = EntityTracker::new();
    let entity = entity_at(10, DVec3::ZERO);
    tracker.add(
        &entity,
        |pos| {
            // A batch committed after this lookup must already find the entity.
            assert!(tracker.entities_by_chunk.read()[&pos].contains(&entity.id()));
            Vec::new()
        },
        |_| None,
    );
}

#[test]
fn fully_sent_view_still_checks_exact_range_and_tracks_departures() {
    init_vanilla_registry();
    let fixture = fresh_test_world("tracker_dense_range");
    let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Viewer", 1).build();
    let tracker = EntityTracker::new();
    let view = PlayerChunkView::new(ChunkPos::new(0, 0), 2);
    let radius = f64::from(view.view_distance) * BLOCKS_PER_CHUNK;
    let at_limit = entity_at(10, DVec3::new(radius, 64.0, 0.0));
    let beyond = entity_at(11, DVec3::new(radius + 1.0, 64.0, 0.0));
    tracker.add(&at_limit, |_| Vec::new(), |_| None);
    tracker.add(&beyond, |_| Vec::new(), |_| None);
    let mut sent = FxHashSet::default();
    sent.insert(ChunkPos::from_entity_pos(at_limit.position()));

    tracker.update_player_with_sent_chunks(&player, &view, &sent);
    assert_eq!(tracker.tracking_player_ids(10), [player.id()]);
    assert!(tracker.tracking_player_ids(11).is_empty());

    sent.clear();
    tracker.update_player_with_sent_chunks(&player, &view, &sent);
    assert!(tracker.tracking_player_ids(10).is_empty());
    assert!(tracker.player_seen_entities.read().is_empty());
}
