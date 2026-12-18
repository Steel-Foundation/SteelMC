//! Entity tracking system for managing which players can see which entities.
//!
//! Keeps the vanilla visibility predicate in block space. Vanilla stores an
//! entity tracking range as client chunks, multiplies it by 16, caps it by the
//! player's view distance, and then checks horizontal squared distance.

use std::{mem, sync::Arc};

use glam::DVec3;
use rustc_hash::{FxHashMap, FxHashSet};
use scc::hash_map::Entry;

use steel_protocol::packets::game::{
    AttributeSnapshot, CAddEntity, CRemoveEntities, CSetEntityData, CSetEntityLink,
    CSetEntityMotion, CSetEquipment, CSetPassengers, CUpdateAttributes, EquipmentSlotItem,
    to_angle_byte,
};
use steel_registry::entity_data::DataValue;
use steel_registry::{RegistryEntry, vanilla_entities};
use steel_utils::locks::{SyncMutex, SyncRwLock};
use steel_utils::{ChunkPos, SectionPos};

use crate::chunk::player_chunk_view::PlayerChunkView;
use crate::entity::Living;
use crate::entity::PartEntity;
use crate::entity::component::Components as _;
use crate::entity::leash::Leashable;
use crate::entity::prelude::*;
use crate::entity::{
    Entity, EntityMovementSyncPacket, HurtingProjectileBase, ItemFrame, MobEffectSyncPacket,
    ServerEntityMovementSyncState, ServerEntityMovementSyncUpdate, SharedEntity, WeakEntity,
};
use crate::maps::MapItemSavedData;
use crate::player::Player;

const BLOCKS_PER_CHUNK: f64 = 16.0;
const FRAMED_MAP_SYNC_INTERVAL_TICKS: i32 = 10;

/// World-level entity tracker.
///
/// Lock hierarchy (never reversed, leaf locks never nest or invoke callbacks):
/// 1. `entities` entry/read/update
/// 2. `TrackedEntity::seen_by`
/// 3. `entities_by_chunk` or `player_seen_entities` (leaf locks)
pub struct EntityTracker {
    /// Maps entity ID to its tracking data.
    entities: scc::HashMap<i32, TrackedEntity>,
    /// Spatial index mapping each chunk to the entity IDs currently registered in it.
    entities_by_chunk: SyncRwLock<FxHashMap<ChunkPos, FxHashSet<i32>>>,
    /// Reverse index mapping each player entity ID to the entity IDs currently tracking them.
    player_seen_entities: SyncRwLock<FxHashMap<i32, FxHashSet<i32>>>,
}

/// Packet sinks used by [`EntityTracker::send_changes`].
pub struct EntityChangeSenders<
    Movement,
    SelfMovement,
    EntityData,
    Attributes,
    MobEffects,
    Equipment,
    Passengers,
    EntityLink,
> {
    /// Broadcasts movement and velocity sync packets.
    pub movement: Movement,
    /// Sends vanilla self-inclusive hurt motion sync to one player.
    pub self_movement: SelfMovement,
    /// Broadcasts entity data watcher changes.
    pub entity_data: EntityData,
    /// Broadcasts dirty syncable attributes.
    pub attributes: Attributes,
    /// Sends mob-effect add/remove packets to a specific player.
    pub mob_effects: MobEffects,
    /// Broadcasts dirty equipment slots.
    pub equipment: Equipment,
    /// Sends passenger updates to a specific player.
    pub passengers: Passengers,
    /// Broadcasts leash/link holder updates.
    pub entity_link: EntityLink,
}

/// Tracking data for a single entity.
struct TrackedEntity {
    /// Weak reference to the entity. When this fails to upgrade, entity is dead.
    entity: WeakEntity,
    /// Vanilla `ServerEntity` movement sync state owned by the tracker.
    server_entity: SyncMutex<ServerEntityMovementSyncState>,
    /// Last direct passenger ids sent to tracking clients.
    last_passenger_ids: SyncMutex<Vec<i32>>,
    /// Last leash holder id sent to tracking clients.
    last_leash_holder_id: SyncMutex<Option<i32>>,
    /// Vanilla client tracking range converted to blocks.
    tracking_range: EntityTrackingRange,
    /// Current chunk used by the player-view predicate.
    registered_chunk: ChunkPos,
    /// The section seen by the previous tracker pass for an item frame.
    last_frame_section: SyncMutex<SectionPos>,
    /// Players currently tracking this entity (interior mutable for concurrent access).
    seen_by: SyncRwLock<FxHashSet<i32>>,
}

impl TrackedEntity {
    fn should_sync_frame(&self, frame: &dyn ItemFrame) -> bool {
        let section = SectionPos::from_entity_pos(frame.position());
        let section_changed =
            mem::replace(&mut *self.last_frame_section.lock(), section) != section;
        section_changed
            || frame.needs_velocity_sync()
            || frame.level().is_some_and(|world| {
                world
                    .chunk_map
                    .in_entity_ticking_range(ChunkPos::new(section.x(), section.z()))
            })
    }
}

#[derive(Debug, Clone, Copy)]
struct EntityTrackingRange {
    block_radius: f64,
}

impl EntityTrackingRange {
    fn from_client_chunk_range(client_chunk_range: i32) -> Self {
        Self {
            block_radius: f64::from(client_chunk_range) * BLOCKS_PER_CHUNK,
        }
    }

    fn is_disabled(self) -> bool {
        self.block_radius <= 0.0
    }

    fn visible_radius(self, player_view_distance: u8) -> f64 {
        self.block_radius
            .min(f64::from(player_view_distance) * BLOCKS_PER_CHUNK)
    }
}

impl Default for EntityTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl EntityTracker {
    /// Creates a new empty entity tracker.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entities: scc::HashMap::new(),
            entities_by_chunk: SyncRwLock::new(FxHashMap::default()),
            player_seen_entities: SyncRwLock::new(FxHashMap::default()),
        }
    }

    /// Starts tracking an entity.
    ///
    /// Sends spawn packets to players already watching the entity chunk and
    /// inside the vanilla tracking range.
    ///
    /// The `get_players_in_chunk` callback should return player IDs in a given chunk
    /// (typically from `PlayerAreaMap::get_tracking_players`).
    /// The `get_player` callback should resolve a player ID to a `Player` reference.
    ///
    /// # Panics
    /// Panics if the entity is removed or is already tracked.
    pub fn add(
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

        match self.entities.entry_sync(entity_id) {
            Entry::Vacant(vacant) => {
                let occupied = vacant.insert_entry(tracked_entity);
                self.index_entity_chunk(registered_chunk, entity_id);
                self.index_players_seen(&player_ids_to_notify, entity_id);
                drop(occupied);
            }
            Entry::Occupied(_) => panic!("entity {entity_id} is already tracked"),
        }

        // Send spawn packets to all nearby players
        for player_id in player_ids_to_notify {
            if let Some(player) = get_player(player_id) {
                self.send_spawn_packets(entity, &player);
            }
        }
    }

    /// Stops tracking an entity and sends despawn to all tracking players.
    pub fn remove(&self, entity_id: i32, get_player: impl Fn(i32) -> Option<Arc<Player>>) {
        let removed = match self.entities.entry_sync(entity_id) {
            Entry::Occupied(entry) => {
                let registered_chunk = entry.get().registered_chunk;
                self.unindex_entity_chunk(registered_chunk, entity_id);
                let seen_by_players: Vec<i32> = {
                    let seen_by = entry.get().seen_by.read();
                    self.unindex_players_seen(&seen_by, entity_id);
                    seen_by.iter().copied().collect()
                };
                let (_, tracked) = entry.remove_entry();
                Some((tracked, seen_by_players))
            }
            Entry::Vacant(_) => None,
        };

        if let Some((tracked, seen_by_players)) = removed {
            let entity = tracked.entity.upgrade();
            // Send despawn to all tracking players
            for player_id in seen_by_players {
                if let Some(player) = get_player(player_id) {
                    if let Some(entity) = &entity
                        && let Some(packet) =
                            self.vehicle_passenger_packet_for_player(entity.as_ref(), player_id)
                    {
                        player.send_packet(packet);
                    }
                    player.send_packet(CRemoveEntities::single(entity_id));
                }
            }
        }
    }

    /// Refreshes the tracked-entity set for one player using a known sent-chunk set.
    ///
    /// Chooses the smallest iteration domain among the player's sent chunks,
    /// chunks containing tracked entities, and the player's chunk view.
    pub fn update_player_with_sent_chunks(
        &self,
        player: &Player,
        view: &PlayerChunkView,
        sent_chunks: &FxHashSet<ChunkPos>,
    ) {
        let player_id = player.id();
        let mut candidates = self.player_seen_snapshot(player_id);

        {
            let by_chunk = self.entities_by_chunk.read();
            let indexed_len = by_chunk.len();
            let sent_len = sent_chunks.len();
            let view_len = view.bounding_box_len();

            if sent_len <= indexed_len && sent_len <= view_len {
                for &chunk in sent_chunks {
                    if view.contains(chunk)
                        && let Some(ids) = by_chunk.get(&chunk)
                    {
                        candidates.extend(ids.iter().copied());
                    }
                }
            } else if indexed_len <= view_len {
                for (&chunk, ids) in by_chunk.iter() {
                    if view.contains(chunk) && sent_chunks.contains(&chunk) {
                        candidates.extend(ids.iter().copied());
                    }
                }
            } else {
                view.for_each(|chunk| {
                    if sent_chunks.contains(&chunk)
                        && let Some(ids) = by_chunk.get(&chunk)
                    {
                        candidates.extend(ids.iter().copied());
                    }
                });
            }
        }

        if candidates.is_empty() {
            return;
        }

        self.evaluate_candidates_for_player(
            player,
            view,
            |chunk| sent_chunks.contains(&chunk),
            candidates,
        );
    }

    fn evaluate_candidates_for_player(
        &self,
        player: &Player,
        view: &PlayerChunkView,
        is_chunk_sent: impl Fn(ChunkPos) -> bool,
        candidates: FxHashSet<i32>,
    ) {
        let player_id = player.id();
        let player_pos = player.position();
        let player_view_distance = view.view_distance;

        let mut entities_to_despawn = Vec::new();
        let mut entities_to_spawn = Vec::new();
        let mut dead_entities = Vec::new();

        for entity_id in candidates {
            let despawned_entity = self.entities.read_sync(&entity_id, |_, tracked| {
                let Some(entity) = tracked.entity.upgrade() else {
                    dead_entities.push(entity_id);
                    return None;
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

                // Steady-state movement rarely changes visibility; avoid taking a write lock.
                if tracked.seen_by.read().contains(&player_id) == visible {
                    return None;
                }

                let mut seen_by = tracked.seen_by.write();
                if visible {
                    if seen_by.insert(player_id) {
                        self.index_player_seen(player_id, entity_id);
                        entities_to_spawn.push(Arc::clone(&entity));
                    }
                    None
                } else if seen_by.remove(&player_id) {
                    self.unindex_player_seen(player_id, entity_id);
                    Some(entity)
                } else {
                    None
                }
            });

            if let Some(Some(entity)) = despawned_entity {
                let vehicle_packet =
                    self.vehicle_passenger_packet_for_player(entity.as_ref(), player_id);
                entities_to_despawn.push((entity_id, vehicle_packet));
            }
        }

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
            self.remove_dead_entity(entity_id);
        }
    }

    /// Sends tracker-owned movement changes for all tracked entities.
    ///
    /// Mirrors vanilla `ChunkMap.tick` driving `ServerEntity.sendChanges`.
    #[expect(
        clippy::too_many_lines,
        reason = "entity tracker fanout mirrors vanilla sendChanges ordering"
    )]
    pub fn send_changes<
        Movement,
        SelfMovement,
        EntityData,
        Attributes,
        MobEffects,
        Equipment,
        Passengers,
        EntityLink,
    >(
        &self,
        get_players_in_chunk: impl Fn(ChunkPos) -> Vec<i32>,
        get_player: impl Fn(i32) -> Option<Arc<Player>>,
        mut senders: EntityChangeSenders<
            Movement,
            SelfMovement,
            EntityData,
            Attributes,
            MobEffects,
            Equipment,
            Passengers,
            EntityLink,
        >,
    ) where
        Movement: FnMut(i32, EntityMovementSyncPacket),
        SelfMovement: FnMut(i32, EntityMovementSyncPacket),
        EntityData: FnMut(i32, Vec<DataValue>),
        Attributes: FnMut(i32, Vec<AttributeSnapshot>),
        MobEffects: FnMut(i32, MobEffectSyncPacket),
        Equipment: FnMut(i32, CSetEquipment),
        Passengers: FnMut(i32, CSetPassengers),
        EntityLink: FnMut(i32, CSetEntityLink),
    {
        let mut dead_entities = Vec::new();
        let mut entities_to_refresh = Vec::new();
        let mut passenger_packets_to_send = Vec::new();
        let mut packets_to_broadcast = Vec::new();
        let mut self_movement_packets = Vec::new();
        let mut entity_data_to_broadcast = Vec::new();
        let mut attributes_to_broadcast = Vec::new();
        let mut mob_effect_packets_to_send = Vec::new();
        let mut equipment_to_broadcast = Vec::new();
        let mut entity_links_to_broadcast = Vec::new();

        self.entities.iter_sync(|entity_id, tracked| {
            let entity_id = *entity_id;
            let Some(entity) = tracked.entity.upgrade() else {
                dead_entities.push(entity_id);
                return true;
            };

            if entity.is_removed() {
                return true;
            }

            let frame = entity.cast::<dyn ItemFrame>();
            if frame.is_some_and(|frame| !tracked.should_sync_frame(frame)) {
                return true;
            }

            entity.update_data_before_sync();

            if let Some(frame) = frame
                && tracked.server_entity.lock().tick_count() % FRAMED_MAP_SYNC_INTERVAL_TICKS == 0
            {
                MapItemSavedData::synchronize_frame(frame);
            }

            let passenger_ids = self.direct_tracked_passenger_ids(entity.as_ref());
            {
                let mut last_passenger_ids = tracked.last_passenger_ids.lock();
                if *last_passenger_ids != passenger_ids {
                    let changed_player_passenger_ids = direct_player_passenger_delta(
                        &last_passenger_ids,
                        &passenger_ids,
                        &get_player,
                    );
                    let seen_by = tracked.seen_by.read();
                    for player_id in seen_by.iter() {
                        if changed_player_passenger_ids.contains(player_id) {
                            continue;
                        }
                        passenger_packets_to_send.push((
                            *player_id,
                            CSetPassengers::new(
                                entity_id,
                                self.direct_passenger_ids_seen_by_player(
                                    entity.as_ref(),
                                    *player_id,
                                ),
                            ),
                        ));
                    }
                    *last_passenger_ids = passenger_ids;
                    entities_to_refresh.push(entity_id);
                }
            }

            let dirty_entity_data = entity.pack_dirty_entity_data();
            let has_dirty_entity_data = dirty_entity_data.is_some();
            let base = entity.base().take_tracker_snapshot();
            let result =
                tracked
                    .server_entity
                    .lock()
                    .record_send_changes(ServerEntityMovementSyncUpdate {
                        entity_type: entity.entity_type(),
                        vertical_collision: base.movement_flags.vertical_collision(),
                        horizontal_collision: base.movement_flags.horizontal_collision(),
                        requires_precise_position: base.requires_precise_position,
                        entity_id,
                        is_passenger: entity.is_passenger(),
                        position: base.position,
                        velocity: base.velocity,
                        body_rotation: base.rotation,
                        head_yaw: entity.y_head_rot(),
                        on_ground: base.movement_flags.on_ground(),
                        uses_stepped_interpolation: entity.uses_stepped_interpolation(),
                        predicted_movement: base.predicted_movement,
                        sync_position: base.sync_position,
                        needs_velocity_sync: base.needs_velocity_sync,
                        has_dirty_entity_data,
                        force_velocity_sync: entity.forces_fall_flying_velocity_sync(),
                        projectile_acceleration_power: entity
                            .query::<HurtingProjectileBase>()
                            .map(HurtingProjectileBase::acceleration_power),
                    });
            if result.should_clear_velocity_sync() {
                entity.clear_velocity_sync();
            }
            result.for_each_packet(|packet| packets_to_broadcast.push((entity_id, packet)));
            if base.hurt_marked {
                let velocity = base.velocity;
                packets_to_broadcast.push((
                    entity_id,
                    EntityMovementSyncPacket::from(CSetEntityMotion::new(entity_id, velocity)),
                ));
                if entity.entity_type() == &vanilla_entities::PLAYER {
                    self_movement_packets.push((
                        entity_id,
                        EntityMovementSyncPacket::from(CSetEntityMotion::new(entity_id, velocity)),
                    ));
                }
                entity.clear_hurt_mark();
            }
            if let Some(dirty_entity_data) = dirty_entity_data {
                entity_data_to_broadcast.push((entity_id, dirty_entity_data));
            }
            if let Some(living) = entity.cast::<Living<'_>>() {
                let dirty_attributes = living.drain_dirty_syncable_attributes();
                if !dirty_attributes.is_empty() {
                    attributes_to_broadcast.push((entity_id, dirty_attributes));
                }
                let dirty_mob_effects = living.drain_dirty_mob_effects();
                if !dirty_mob_effects.is_empty() {
                    let mut recipient_ids = FxHashSet::default();
                    if entity.entity_type() == &vanilla_entities::PLAYER
                        && get_player(entity_id).is_some()
                    {
                        recipient_ids.insert(entity_id);
                    }
                    for passenger in entity.passengers() {
                        let passenger_id = passenger.id();
                        if passenger.entity_type() == &vanilla_entities::PLAYER
                            && get_player(passenger_id).is_some()
                        {
                            recipient_ids.insert(passenger_id);
                        }
                    }
                    for recipient_id in recipient_ids {
                        for change in &dirty_mob_effects {
                            mob_effect_packets_to_send.push((
                                recipient_id,
                                change.packet(entity_id, recipient_id == entity_id),
                            ));
                        }
                    }
                }
                let dirty_equipment = living.drain_dirty_equipment();
                if !dirty_equipment.is_empty() {
                    equipment_to_broadcast.push((entity_id, dirty_equipment));
                }
            }

            let leash_holder_id = leash_holder_id(entity.as_ref());
            {
                let mut last_leash_holder_id = tracked.last_leash_holder_id.lock();
                if *last_leash_holder_id != leash_holder_id {
                    entity_links_to_broadcast.push((
                        entity_id,
                        CSetEntityLink::new(entity_id, leash_holder_id.unwrap_or_default()),
                    ));
                    *last_leash_holder_id = leash_holder_id;
                }
            }

            true
        });

        for entity_id in dead_entities {
            self.remove_dead_entity(entity_id);
        }

        for (player_id, packet) in passenger_packets_to_send {
            (senders.passengers)(player_id, packet);
        }

        for entity_id in entities_to_refresh {
            self.refresh_entity_players(entity_id, &get_players_in_chunk, &get_player);
        }

        for (entity_id, packet) in packets_to_broadcast {
            (senders.movement)(entity_id, packet);
        }

        for (player_id, packet) in self_movement_packets {
            (senders.self_movement)(player_id, packet);
        }

        // Vanilla sends equipment packets from `LivingEntity.tick` before
        // `ServerEntity.sendChanges` packs dirty entity data, so observers must
        // see a newly held item before flags such as `USING_ITEM`.
        for (entity_id, dirty_equipment) in equipment_to_broadcast {
            (senders.equipment)(entity_id, CSetEquipment::new(entity_id, dirty_equipment));
        }

        for (entity_id, dirty_entity_data) in entity_data_to_broadcast {
            (senders.entity_data)(entity_id, dirty_entity_data);
        }

        for (entity_id, dirty_attributes) in attributes_to_broadcast {
            (senders.attributes)(entity_id, dirty_attributes);
        }

        for (player_id, packet) in mob_effect_packets_to_send {
            (senders.mob_effects)(player_id, packet);
        }

        for (entity_id, packet) in entity_links_to_broadcast {
            (senders.entity_link)(entity_id, packet);
        }
    }

    /// Removes a player from every entity pairing and despawns those entities from their client.
    ///
    /// Mirrors vanilla `ChunkMap.removeEntity` calling `TrackedEntity.removePlayer` for each
    /// tracked entity before the player leaves the world.
    ///
    /// A player with no seen entity returns early via the reverse index without scanning
    /// tracked entities. Dead entities are still pruned by [`EntityTracker::send_changes`]
    /// on its regular full pass, so this early return does not reintroduce a global scan.
    pub fn on_player_leave(&self, player: &Player) {
        let player_id = player.id();
        let Some(seen_entities) = self.player_seen_entities.write().remove(&player_id) else {
            return;
        };

        let mut entities_to_despawn = Vec::with_capacity(seen_entities.len());
        let mut dead_entities = Vec::new();

        for entity_id in seen_entities {
            self.entities.read_sync(&entity_id, |_, tracked| {
                if tracked.seen_by.write().remove(&player_id) {
                    entities_to_despawn.push(entity_id);
                }
                if tracked.entity.strong_count() == 0 {
                    dead_entities.push(entity_id);
                }
            });
        }

        for entity_id in entities_to_despawn {
            player.send_packet(CRemoveEntities::single(entity_id));
        }

        for entity_id in dead_entities {
            self.remove_dead_entity(entity_id);
        }
    }

    /// Updates an entity's current chunk and visible players after a section move.
    ///
    /// Vanilla refreshes tracked players when an entity's section position changes.
    /// The old and new chunks may be the same for purely vertical section moves.
    pub fn on_entity_section_change(
        &self,
        entity_id: i32,
        new_chunk: ChunkPos,
        get_players_in_chunk: impl Fn(ChunkPos) -> Vec<i32>,
        get_player: impl Fn(i32) -> Option<Arc<Player>>,
    ) {
        let mut players_to_remove = Vec::new();
        let mut players_to_add = Vec::new();
        let mut entity_to_spawn = None;

        self.entities.update_sync(&entity_id, |_, tracked| {
            let prev_chunk = tracked.registered_chunk;
            if prev_chunk != new_chunk {
                tracked.registered_chunk = new_chunk;
                self.move_entity_chunk(prev_chunk, new_chunk, entity_id);
            }

            let Some(entity) = tracked.entity.upgrade() else {
                return;
            };

            let new_seen_by = Self::visible_players_for_entity(
                entity_id,
                entity.as_ref(),
                new_chunk,
                tracked.tracking_range,
                &get_players_in_chunk,
                &get_player,
            );

            let mut seen_by = tracked.seen_by.write();
            players_to_remove.extend(seen_by.difference(&new_seen_by).copied());
            players_to_add.extend(new_seen_by.difference(&seen_by).copied());
            self.update_players_seen(&players_to_remove, &players_to_add, entity_id);
            *seen_by = new_seen_by;
            entity_to_spawn = Some(entity);
        });

        let Some(entity) = entity_to_spawn else {
            return;
        };

        for player_id in players_to_remove {
            if let Some(player) = get_player(player_id) {
                if let Some(packet) =
                    self.vehicle_passenger_packet_for_player(entity.as_ref(), player_id)
                {
                    player.send_packet(packet);
                }
                player.send_packet(CRemoveEntities::single(entity_id));
            }
        }

        for player_id in players_to_add {
            if let Some(player) = get_player(player_id) {
                self.send_spawn_packets(&entity, &player);
            }
        }
    }

    fn refresh_entity_players(
        &self,
        entity_id: i32,
        get_players_in_chunk: &impl Fn(ChunkPos) -> Vec<i32>,
        get_player: &impl Fn(i32) -> Option<Arc<Player>>,
    ) {
        let mut players_to_remove = Vec::new();
        let mut players_to_add = Vec::new();
        let mut entity_to_spawn = None;

        self.entities.update_sync(&entity_id, |_, tracked| {
            let Some(entity) = tracked.entity.upgrade() else {
                return;
            };

            let new_seen_by = Self::visible_players_for_entity(
                entity_id,
                entity.as_ref(),
                tracked.registered_chunk,
                tracked.tracking_range,
                get_players_in_chunk,
                get_player,
            );

            let mut seen_by = tracked.seen_by.write();
            players_to_remove.extend(seen_by.difference(&new_seen_by).copied());
            players_to_add.extend(new_seen_by.difference(&seen_by).copied());
            self.update_players_seen(&players_to_remove, &players_to_add, entity_id);
            *seen_by = new_seen_by;
            entity_to_spawn = Some(entity);
        });

        let Some(entity) = entity_to_spawn else {
            return;
        };

        for player_id in players_to_remove {
            if let Some(player) = get_player(player_id) {
                if let Some(packet) =
                    self.vehicle_passenger_packet_for_player(entity.as_ref(), player_id)
                {
                    player.send_packet(packet);
                }
                player.send_packet(CRemoveEntities::single(entity_id));
            }
        }

        for player_id in players_to_add {
            if let Some(player) = get_player(player_id) {
                self.send_spawn_packets(&entity, &player);
            }
        }
    }

    /// Gets the number of tracked entities.
    #[must_use]
    pub fn count(&self) -> usize {
        self.entities.len()
    }

    /// Returns players currently tracking an entity.
    #[must_use]
    pub fn tracking_player_ids(&self, entity_id: i32) -> Vec<i32> {
        self.entities
            .read_sync(&entity_id, |_, tracked| {
                tracked.seen_by.read().iter().copied().collect()
            })
            .unwrap_or_default()
    }

    fn remove_dead_entity(&self, entity_id: i32) {
        // Note: We don't send despawn packets here because the players
        // will get updated via player view changes or explicit removals.
        if let Entry::Occupied(entry) = self.entities.entry_sync(entity_id)
            && entry.get().entity.strong_count() == 0
        {
            let registered_chunk = entry.get().registered_chunk;
            self.unindex_entity_chunk(registered_chunk, entity_id);
            {
                let seen_by = entry.get().seen_by.read();
                self.unindex_players_seen(&seen_by, entity_id);
            }
            let _ = entry.remove_entry();
        }
    }

    fn index_entity_chunk(&self, chunk: ChunkPos, entity_id: i32) {
        self.entities_by_chunk
            .write()
            .entry(chunk)
            .or_default()
            .insert(entity_id);
    }

    fn unindex_entity_chunk(&self, chunk: ChunkPos, entity_id: i32) {
        let mut by_chunk = self.entities_by_chunk.write();
        if let Some(ids) = by_chunk.get_mut(&chunk) {
            ids.remove(&entity_id);
            if ids.is_empty() {
                by_chunk.remove(&chunk);
            }
        }
    }

    fn move_entity_chunk(&self, old_chunk: ChunkPos, new_chunk: ChunkPos, entity_id: i32) {
        let mut by_chunk = self.entities_by_chunk.write();
        if let Some(ids) = by_chunk.get_mut(&old_chunk) {
            ids.remove(&entity_id);
            if ids.is_empty() {
                by_chunk.remove(&old_chunk);
            }
        }
        by_chunk.entry(new_chunk).or_default().insert(entity_id);
    }

    fn player_seen_snapshot(&self, player_id: i32) -> FxHashSet<i32> {
        self.player_seen_entities
            .read()
            .get(&player_id)
            .cloned()
            .unwrap_or_default()
    }

    fn index_player_seen(&self, player_id: i32, entity_id: i32) {
        self.player_seen_entities
            .write()
            .entry(player_id)
            .or_default()
            .insert(entity_id);
    }

    fn unindex_player_seen(&self, player_id: i32, entity_id: i32) {
        let mut seen = self.player_seen_entities.write();
        if let Some(ids) = seen.get_mut(&player_id) {
            ids.remove(&entity_id);
            if ids.is_empty() {
                seen.remove(&player_id);
            }
        }
    }

    fn index_players_seen(&self, player_ids: &[i32], entity_id: i32) {
        if player_ids.is_empty() {
            return;
        }
        let mut seen = self.player_seen_entities.write();
        for &player_id in player_ids {
            seen.entry(player_id).or_default().insert(entity_id);
        }
    }

    fn unindex_players_seen(&self, player_ids: &FxHashSet<i32>, entity_id: i32) {
        if player_ids.is_empty() {
            return;
        }
        let mut seen = self.player_seen_entities.write();
        for &player_id in player_ids {
            if let Some(ids) = seen.get_mut(&player_id) {
                ids.remove(&entity_id);
                if ids.is_empty() {
                    seen.remove(&player_id);
                }
            }
        }
    }

    fn update_players_seen(&self, removed: &[i32], added: &[i32], entity_id: i32) {
        if removed.is_empty() && added.is_empty() {
            return;
        }
        let mut seen = self.player_seen_entities.write();
        for &player_id in removed {
            if let Some(ids) = seen.get_mut(&player_id) {
                ids.remove(&entity_id);
                if ids.is_empty() {
                    seen.remove(&player_id);
                }
            }
        }
        for &player_id in added {
            seen.entry(player_id).or_default().insert(entity_id);
        }
    }

    fn visible_players_for_entity(
        entity_id: i32,
        entity: &dyn Entity,
        entity_chunk: ChunkPos,
        tracking_range: EntityTrackingRange,
        get_players_in_chunk: &impl Fn(ChunkPos) -> Vec<i32>,
        get_player: &impl Fn(i32) -> Option<Arc<Player>>,
    ) -> FxHashSet<i32> {
        let entity_pos = entity.position();
        let tracking_range = effective_tracking_range(entity, tracking_range);
        let mut players = FxHashSet::default();
        if entity.is_removed() {
            return players;
        }

        for player_id in get_players_in_chunk(entity_chunk) {
            if player_id == entity_id {
                continue;
            }

            let Some(player) = get_player(player_id) else {
                continue;
            };

            if entity.broadcast_to_player(&player)
                && is_within_tracking_distance(
                    entity_pos,
                    player.position(),
                    tracking_range,
                    player.view_distance(),
                )
            {
                players.insert(player_id);
            }
        }

        players
    }

    fn send_spawn_packets(&self, entity: &SharedEntity, player: &Player) {
        let entity_id = entity.id();
        self.spawn_pairing(entity, player.id())
            .send_to(entity_id, player);
    }

    fn spawn_pairing(&self, entity: &SharedEntity, player_id: i32) -> EntitySpawnPairing {
        EntitySpawnPairing::from_entity(
            entity,
            self.passenger_pairing_packets_for_player(entity.as_ref(), player_id),
        )
    }

    fn passenger_pairing_packets_for_player(
        &self,
        entity: &dyn Entity,
        player_id: i32,
    ) -> Vec<CSetPassengers> {
        let mut packets = Vec::new();
        let passenger_ids = self.direct_passenger_ids_seen_by_player(entity, player_id);
        if !passenger_ids.is_empty() {
            packets.push(CSetPassengers::new(entity.id(), passenger_ids));
        }

        if let Some(vehicle) = entity.vehicle()
            && self.entity_seen_by_player(vehicle.id(), player_id)
        {
            packets.push(CSetPassengers::new(
                vehicle.id(),
                self.direct_passenger_ids_seen_by_player(vehicle.as_ref(), player_id),
            ));
        }

        packets
    }

    fn vehicle_passenger_packet_for_player(
        &self,
        entity: &dyn Entity,
        player_id: i32,
    ) -> Option<CSetPassengers> {
        let vehicle = entity.vehicle()?;
        if !self.entity_seen_by_player(vehicle.id(), player_id) {
            return None;
        }
        Some(CSetPassengers::new(
            vehicle.id(),
            self.direct_passenger_ids_seen_by_player(vehicle.as_ref(), player_id),
        ))
    }

    fn direct_tracked_passenger_ids(&self, entity: &dyn Entity) -> Vec<i32> {
        entity
            .passengers()
            .into_iter()
            .filter(|passenger| self.is_entity_tracked(passenger.id()))
            .map(|passenger| passenger.id())
            .collect()
    }

    fn direct_passenger_ids_seen_by_player(&self, entity: &dyn Entity, player_id: i32) -> Vec<i32> {
        entity
            .passengers()
            .into_iter()
            .filter(|passenger| {
                passenger.id() == player_id || self.entity_seen_by_player(passenger.id(), player_id)
            })
            .map(|passenger| passenger.id())
            .collect()
    }

    fn is_entity_tracked(&self, entity_id: i32) -> bool {
        self.entities.read_sync(&entity_id, |_, _| ()).is_some()
    }

    fn entity_seen_by_player(&self, entity_id: i32, player_id: i32) -> bool {
        self.entities
            .read_sync(&entity_id, |_, tracked| {
                tracked.seen_by.read().contains(&player_id)
            })
            .unwrap_or(false)
    }
}

fn leash_holder_id(entity: &dyn Entity) -> Option<i32> {
    entity
        .cast::<dyn Leashable>()
        .and_then(Leashable::leash_holder)
        .map(|holder| holder.id())
}

fn is_within_tracking_distance(
    entity_pos: DVec3,
    player_pos: DVec3,
    tracking_range: EntityTrackingRange,
    player_view_distance: u8,
) -> bool {
    let visible_radius = tracking_range.visible_radius(player_view_distance);
    let x = player_pos.x - entity_pos.x;
    let z = player_pos.z - entity_pos.z;
    x * x + z * z <= visible_radius * visible_radius
}

fn effective_tracking_range(
    entity: &dyn Entity,
    base_range: EntityTrackingRange,
) -> EntityTrackingRange {
    let mut range = base_range;
    let mut visited = FxHashSet::default();
    visited.insert(entity.id());
    add_passenger_tracking_ranges(entity, &mut range, &mut visited);
    range
}

fn add_passenger_tracking_ranges(
    entity: &dyn Entity,
    range: &mut EntityTrackingRange,
    visited: &mut FxHashSet<i32>,
) {
    for passenger in entity.passengers() {
        if !visited.insert(passenger.id()) {
            continue;
        }
        let passenger_range = EntityTrackingRange::from_client_chunk_range(
            passenger.entity_type().client_tracking_range,
        );
        range.block_radius = range.block_radius.max(passenger_range.block_radius);
        add_passenger_tracking_ranges(passenger.as_ref(), range, visited);
    }
}

struct EntitySpawnPairing {
    spawn_packet: CAddEntity,
    entity_data: Vec<DataValue>,
    attributes: Vec<AttributeSnapshot>,
    equipment: Vec<EquipmentSlotItem>,
    passenger_packets: Vec<CSetPassengers>,
    entity_link_packet: Option<CSetEntityLink>,
}

impl EntitySpawnPairing {
    fn from_entity(entity: &SharedEntity, passenger_packets: Vec<CSetPassengers>) -> Self {
        entity.update_data_before_sync();

        let pos = entity.spawn_position();
        let vel = entity.velocity();
        let (yaw, pitch) = entity.rotation();
        let head_yaw = entity.y_head_rot();
        let entity_type_id = entity.entity_type().id() as i32;

        // Convert rotation from degrees to protocol byte format (256th of a full rotation)
        // Uses to_angle_byte which matches vanilla's Mth.packDegrees
        let x_rot = to_angle_byte(pitch);
        let y_rot = to_angle_byte(yaw);
        let head_y_rot = to_angle_byte(head_yaw);

        let (attributes, equipment) = entity.cast::<Living<'_>>().map_or_else(
            || (Vec::new(), Vec::new()),
            |living| {
                (
                    living.pack_syncable_attributes(),
                    living.pack_all_equipment(),
                )
            },
        );

        Self {
            spawn_packet: CAddEntity {
                id: entity.id(),
                uuid: entity.uuid(),
                entity_type: entity_type_id,
                position: pos,
                velocity: vel,
                x_rot,
                y_rot,
                head_y_rot,
                data: entity.spawn_data(),
            },
            entity_data: entity.pack_all_entity_data(),
            attributes,
            equipment,
            passenger_packets,
            entity_link_packet: leash_holder_id(entity.as_ref())
                .map(|holder_id| CSetEntityLink::new(entity.id(), holder_id)),
        }
    }

    fn send_to(self, entity_id: i32, player: &Player) {
        player.send_bundle(|bundle| {
            bundle.add(self.spawn_packet);

            if !self.entity_data.is_empty() {
                bundle.add(CSetEntityData::new(entity_id, self.entity_data));
            }

            if !self.attributes.is_empty() {
                bundle.add(CUpdateAttributes::new(entity_id, self.attributes));
            }

            if !self.equipment.is_empty() {
                bundle.add(CSetEquipment::new(entity_id, self.equipment));
            }

            for packet in self.passenger_packets {
                bundle.add(packet);
            }

            if let Some(packet) = self.entity_link_packet {
                bundle.add(packet);
            }
        });
    }
}

fn direct_player_passenger_delta(
    old_passenger_ids: &[i32],
    new_passenger_ids: &[i32],
    get_player: &impl Fn(i32) -> Option<Arc<Player>>,
) -> Vec<i32> {
    let old_passenger_ids = old_passenger_ids.iter().copied().collect::<FxHashSet<_>>();
    let new_passenger_ids = new_passenger_ids.iter().copied().collect::<FxHashSet<_>>();
    old_passenger_ids
        .symmetric_difference(&new_passenger_ids)
        .copied()
        .filter(|entity_id| get_player(*entity_id).is_some())
        .collect()
}

#[cfg(feature = "benchmark-support")]
pub mod benchmark_support;

#[cfg(test)]
mod tests;
