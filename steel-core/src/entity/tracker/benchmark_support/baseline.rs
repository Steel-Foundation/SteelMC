//! Full scans from before spatial indexing, isolated from the production path.

use std::sync::Arc;

use rustc_hash::FxHashSet;

use steel_protocol::packets::game::CRemoveEntities;
use steel_utils::ChunkPos;

use crate::chunk::player_chunk_view::PlayerChunkView;
use crate::entity::prelude::*;
use crate::entity::tracker::{
    EntityTracker, EntityTrackingRange, add_passenger_tracking_ranges, is_within_tracking_distance,
};
use crate::player::Player;

// The original traversal allocated its cycle guard even for empty passenger lists.
fn effective_tracking_range(
    entity: &dyn Entity,
    mut range: EntityTrackingRange,
) -> EntityTrackingRange {
    let mut visited = FxHashSet::default();
    visited.insert(entity.id());
    add_passenger_tracking_ranges(entity.passengers(), &mut range, &mut visited);
    range
}

impl EntityTracker {
    pub(super) fn baseline_update_player_full_scan(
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
            let _ = self.entities.remove_sync(&entity_id);
        }
    }

    pub(super) fn baseline_on_player_leave_full_scan(&self, player: &Player) {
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
            let _ = self.entities.remove_sync(&entity_id);
        }
    }
}
