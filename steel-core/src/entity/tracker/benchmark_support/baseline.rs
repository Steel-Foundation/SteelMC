//! Reproductions of the pre-index HEAD tracker algorithms for before/after benchmarking.
//!
//! These are verbatim copies of the full-scan methods HEAD used before the spatial
//! (`entities_by_chunk`) and reverse-player (`player_seen_entities`) indexes existed:
//!
//! - `baseline_add` mirrors HEAD `add`, without index maintenance.
//! - `baseline_update_player_full_scan` mirrors HEAD `update_player`, which HEAD's run
//!   loop also called after every committed chunk batch (the post-batch path).
//! - `baseline_on_player_leave_full_scan` mirrors HEAD `on_player_leave`.
//!
//! Static equivalence with the indexed paths, verified against HEAD:
//!
//! - The visibility predicate is identical to the one in
//!   `evaluate_candidates_for_player`, and the `seen_by` insert/remove transitions gate
//!   spawn/despawn packets on the same insert/remove return values. The indexed paths
//!   only add a read fast-path and index maintenance around the same transitions.
//! - `update_player_with_sent_chunks` collects exactly the entities whose registered
//!   chunk is inside the view and sent, plus the player's seen set; any other entity
//!   fails `view.contains` or `is_chunk_sent`, so no transition is missed.
//! - The post-batch path uses `update_player_with_sent_chunks`, just like the movement
//!   path, so entity-side visibility changes outside the newly sent chunks are still
//!   re-evaluated as they were by HEAD's full scan.
//!
//! Baseline fixtures must only be driven through `baseline_*` methods: these routines
//! deliberately never maintain the indexes, so indexed methods would read stale state.

use std::sync::Arc;

use steel_protocol::packets::game::CRemoveEntities;
use steel_utils::locks::{SyncMutex, SyncRwLock};
use steel_utils::{ChunkPos, SectionPos};

use crate::chunk::player_chunk_view::PlayerChunkView;
use crate::entity::prelude::*;
use crate::entity::tracker::{
    EntityTracker, EntityTrackingRange, TrackedEntity, effective_tracking_range,
    is_within_tracking_distance, leash_holder_id,
};
use crate::entity::{PartEntity, ServerEntityMovementSyncState, SharedEntity};
use crate::player::Player;

impl EntityTracker {
    /// HEAD `add`: inserts the tracked entity without maintaining the indexes that
    /// the indexed tracker added later.
    ///
    /// # Panics
    /// Panics if the entity is removed or is already tracked.
    pub fn baseline_add(
        &self,
        entity: &SharedEntity,
        get_players_in_chunk: impl Fn(ChunkPos) -> Vec<i32>,
        get_player: impl Fn(i32) -> Option<Arc<Player>>,
    ) {
        // A part reports its parent's type and would get a live tracking range, so skip it
        // as vanilla's `ChunkMap.addEntity` does.
        if entity.is_type::<dyn PartEntity>() {
            return;
        }

        assert!(
            !entity.is_removed(),
            "cannot add removed entity {} to tracker",
            entity.id()
        );

        let entity_id = entity.id();
        let tracking_range = EntityTrackingRange::from_client_chunk_range(
            entity.entity_type().client_tracking_range,
        );
        if tracking_range.is_disabled() {
            return;
        }

        let pos = entity.position();
        let registered_chunk = ChunkPos::from_entity_pos(pos);

        let players_to_notify = Self::visible_players_for_entity(
            entity_id,
            entity.as_ref(),
            registered_chunk,
            tracking_range,
            &get_players_in_chunk,
            &get_player,
        );
        let player_ids_to_notify: Vec<i32> = players_to_notify.iter().copied().collect();

        let tracked_entity = TrackedEntity {
            entity: Arc::downgrade(entity),
            server_entity: SyncMutex::new(ServerEntityMovementSyncState::new(
                pos,
                entity.velocity(),
                entity.on_ground(),
                entity.rotation(),
                entity.y_head_rot(),
                entity.entity_type().update_interval,
                entity.entity_type().track_deltas,
            )),
            last_passenger_ids: SyncMutex::new(self.direct_tracked_passenger_ids(entity.as_ref())),
            last_leash_holder_id: SyncMutex::new(leash_holder_id(entity.as_ref())),
            tracking_range,
            registered_chunk,
            last_frame_section: SyncMutex::new(SectionPos::from_entity_pos(pos)),
            seen_by: SyncRwLock::new(players_to_notify),
        };

        assert!(
            self.entities.insert_sync(entity_id, tracked_entity).is_ok(),
            "entity {entity_id} is already tracked"
        );

        // Send spawn packets to all nearby players
        for player_id in player_ids_to_notify {
            if let Some(player) = get_player(player_id) {
                self.send_spawn_packets(entity, &player);
            }
        }
    }

    /// HEAD `update_player`: full scan over every tracked entity. HEAD's run loop
    /// also called this after each committed chunk batch, so this single method
    /// reproduces both the HEAD player-movement and post-batch refresh paths.
    pub fn baseline_update_player_full_scan(
        &self,
        player: &Player,
        view: &PlayerChunkView,
        is_chunk_sent: impl Fn(ChunkPos) -> bool,
    ) {
        let player_id = player.id();
        let player_pos = player.position();
        let player_view_distance = view.view_distance;

        let mut entities_to_despawn = Vec::new();
        let mut entities_to_spawn = Vec::new();
        let mut dead_entities = Vec::new();

        self.entities.iter_sync(|entity_id, tracked| {
            let entity_id = *entity_id;
            let Some(entity) = tracked.entity.upgrade() else {
                dead_entities.push(entity_id);
                return true;
            };

            let visible = !entity.is_removed()
                && entity_id != player_id
                && view.contains(tracked.registered_chunk)
                && is_chunk_sent(tracked.registered_chunk)
                && entity.broadcast_to_player(player)
                && is_within_tracking_distance(
                    entity.position(),
                    player_pos,
                    effective_tracking_range(entity.as_ref(), tracked.tracking_range),
                    player_view_distance,
                );

            let mut despawn = false;
            {
                let mut seen_by = tracked.seen_by.write();
                if visible {
                    if seen_by.insert(player_id) {
                        entities_to_spawn.push(Arc::clone(&entity));
                    }
                } else if seen_by.remove(&player_id) {
                    despawn = true;
                }
            }

            if despawn {
                let vehicle_packet =
                    self.vehicle_passenger_packet_for_player(entity.as_ref(), player_id);
                entities_to_despawn.push((entity_id, vehicle_packet));
            }

            true
        });

        for (entity_id, vehicle_packet) in entities_to_despawn {
            if let Some(packet) = vehicle_packet {
                player.send_packet(packet);
            }
            player.send_packet(CRemoveEntities::single(entity_id));
        }

        for entity in entities_to_spawn {
            self.send_spawn_packets(&entity, player);
        }

        // Clean up dead entities we encountered
        for entity_id in dead_entities {
            self.baseline_remove_dead_entity(entity_id);
        }
    }

    /// HEAD `on_player_leave`: full scan over every tracked entity.
    pub fn baseline_on_player_leave_full_scan(&self, player: &Player) {
        let player_id = player.id();
        let mut entities_to_despawn = Vec::new();
        let mut dead_entities = Vec::new();

        self.entities.iter_sync(|entity_id, tracked| {
            if tracked.seen_by.write().remove(&player_id) {
                entities_to_despawn.push(*entity_id);
            }
            if tracked.entity.strong_count() == 0 {
                dead_entities.push(*entity_id);
            }
            true
        });

        for entity_id in entities_to_despawn {
            player.send_packet(CRemoveEntities::single(entity_id));
        }

        for entity_id in dead_entities {
            self.baseline_remove_dead_entity(entity_id);
        }
    }

    /// HEAD `remove_dead_entity`: plain removal without index maintenance.
    fn baseline_remove_dead_entity(&self, entity_id: i32) {
        // Note: We don't send despawn packets here because the players
        // will get updated via player view changes or explicit removals.
        let _ = self.entities.remove_sync(&entity_id);
    }
}
