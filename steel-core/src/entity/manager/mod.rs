//! World-level entity ownership, chunk visibility, and spatial lookup.
//!
//! Entities are owned per chunk column and persisted in dedicated entity region
//! files rather than terrain chunks. Only full chunks are visible (`Tracked` or
//! `Ticking`); entities in `Hidden` chunks remain dormant until their chunk
//! becomes visible or unloads.

use std::{
    collections::{BTreeMap, hash_map::Entry},
    error::Error,
    fmt,
    iter::FusedIterator,
    mem, slice,
    sync::Arc,
};

use glam::DVec3;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use uuid::Uuid;

use steel_registry::vanilla_entities;
use steel_utils::locks::SyncRwLock;
use steel_utils::{BlockPos, ChunkPos, PackedSectionPos, SectionPos, WorldAabb};

use self::entries::{EntityEntries, EntitySlot};
use self::spatial_query::EntityQueryEntries;
use super::ticking::VehicleChain;
use super::{
    Entity, RemovalReason, SharedEntity, snapshot_old_pos_and_rot_for_tick,
    tick_vehicle_passengers_if,
};
use crate::entity::prelude::*;

// Vanilla treats four blocks as the largest ordinary entity search extent.
const ENTITY_SPATIAL_CELL_SIZE: f64 = 4.0;

// Center common integer positions inside cells instead of on cell boundaries.
const ENTITY_SPATIAL_CELL_OFFSET: f64 = ENTITY_SPATIAL_CELL_SIZE / 2.0;

// Large queries scan occupied cells instead of materializing an enormous cell range.
const MAX_DIRECT_SPATIAL_CELL_PROBES: i128 = 4_096;
const INLINE_QUERY_CAPACITY: usize = 32;
const INLINE_ENTITY_SPATIAL_CELLS: usize = 8;
const INLINE_MOVEMENT_COLLISION_ENTITIES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct EntitySpatialCell {
    x: i32,
    y: i32,
    z: i32,
}

impl EntitySpatialCell {
    fn containing(x: f64, y: f64, z: f64) -> Self {
        Self {
            x: ((x + ENTITY_SPATIAL_CELL_OFFSET) / ENTITY_SPATIAL_CELL_SIZE).floor() as i32,
            y: ((y + ENTITY_SPATIAL_CELL_OFFSET) / ENTITY_SPATIAL_CELL_SIZE).floor() as i32,
            z: ((z + ENTITY_SPATIAL_CELL_OFFSET) / ENTITY_SPATIAL_CELL_SIZE).floor() as i32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct EntityQueryOrder {
    section: PackedSectionPos,
    insertion: u64,
}

/// Candidate set used by vanilla movement's entity-shape collision query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntityCollisionCandidates {
    /// Scan every spatially indexed entity because the source may broaden the default rule.
    All,
    /// Scan only entities that may be hard-collision targets.
    HardCollisionRelevant,
}

impl EntityCollisionCandidates {
    /// Selects the exact-safe broad phase for an optional movement source.
    #[must_use]
    pub(crate) fn for_source(source: Option<&dyn Entity>) -> Self {
        if source.is_some_and(EntityMethods::is_hard_collision_relevant) {
            Self::All
        } else {
            Self::HardCollisionRelevant
        }
    }
}

/// Bounds an index update can leave in place when an entity's old and new cells overlap.
#[derive(Debug, Clone, Copy)]
struct RetainedSpatialCells {
    /// Bounds of the old cells; new cells inside them are already indexed.
    previous: Option<EntitySpatialCellBounds>,
    /// Bounds of the new cells; old cells inside them stay indexed.
    current: Option<EntitySpatialCellBounds>,
}

impl RetainedSpatialCells {
    const NONE: Self = Self {
        previous: None,
        current: None,
    };

    const fn between(previous: &[EntitySpatialCell], current: &[EntitySpatialCell]) -> Self {
        if !EntitySpatialCellBounds::cells_overlap(previous, current) {
            return Self::NONE;
        }

        Self {
            previous: EntitySpatialCellBounds::from_cells(previous),
            current: EntitySpatialCellBounds::from_cells(current),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct EntitySpatialCellBounds {
    minimum: EntitySpatialCell,
    maximum: EntitySpatialCell,
}

impl EntitySpatialCellBounds {
    fn from_aabb(aabb: &WorldAabb) -> Self {
        Self {
            minimum: EntitySpatialCell::containing(aabb.min_x(), aabb.min_y(), aabb.min_z()),
            maximum: EntitySpatialCell::containing(aabb.max_x(), aabb.max_y(), aabb.max_z()),
        }
    }

    const fn from_cells(cells: &[EntitySpatialCell]) -> Option<Self> {
        // `cells` is a complete rectangular range in x/y/z order, so its endpoints are the bounds.
        let (Some(&minimum), Some(&maximum)) = (cells.first(), cells.last()) else {
            return None;
        };

        Some(Self { minimum, maximum })
    }

    const fn cells_overlap(first: &[EntitySpatialCell], second: &[EntitySpatialCell]) -> bool {
        let (Some(first), Some(second)) = (Self::from_cells(first), Self::from_cells(second))
        else {
            return false;
        };

        first.minimum.x <= second.maximum.x
            && second.minimum.x <= first.maximum.x
            && first.minimum.y <= second.maximum.y
            && second.minimum.y <= first.maximum.y
            && first.minimum.z <= second.maximum.z
            && second.minimum.z <= first.maximum.z
    }

    const fn contains(self, cell: EntitySpatialCell) -> bool {
        cell.x >= self.minimum.x
            && cell.x <= self.maximum.x
            && cell.y >= self.minimum.y
            && cell.y <= self.maximum.y
            && cell.z >= self.minimum.z
            && cell.z <= self.maximum.z
    }

    fn direct_probe_count(self) -> i128 {
        let width = i128::from(self.maximum.x) - i128::from(self.minimum.x) + 1;
        let height = i128::from(self.maximum.y) - i128::from(self.minimum.y) + 1;
        let depth = i128::from(self.maximum.z) - i128::from(self.minimum.z) + 1;
        width * height * depth
    }

    fn cells(self) -> SmallVec<EntitySpatialCell, INLINE_ENTITY_SPATIAL_CELLS> {
        let mut cells = SmallVec::new();
        for x in self.minimum.x..=self.maximum.x {
            for y in self.minimum.y..=self.maximum.y {
                for z in self.minimum.z..=self.maximum.z {
                    cells.push(EntitySpatialCell { x, y, z });
                }
            }
        }
        cells
    }
}

/// Error returned when adding an entity to the runtime world fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddEntityError {
    /// Another live entity with the same persistent UUID is already registered.
    DuplicateUuid {
        /// Entity network ID.
        entity_id: i32,
        /// Duplicate persistent UUID.
        uuid: Uuid,
    },
    /// Another live entity with the same runtime network ID is already registered.
    DuplicateId {
        /// Duplicate entity network ID.
        entity_id: i32,
    },
    /// The entity is already removed and cannot be added to the live world.
    RemovedEntity {
        /// Entity network ID.
        entity_id: i32,
    },
}

impl fmt::Display for AddEntityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateUuid { entity_id, uuid } => {
                write!(f, "entity {entity_id} has duplicate UUID {uuid}")
            }
            Self::DuplicateId { entity_id } => {
                write!(f, "entity {entity_id} has a duplicate runtime ID")
            }
            Self::RemovedEntity { entity_id } => {
                write!(f, "entity {entity_id} is already removed")
            }
        }
    }
}

impl Error for AddEntityError {}

/// Error returned when a live entity move cannot be committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityMoveError {
    /// The entity is no longer managed as live world state.
    NotLive {
        /// Entity network ID.
        entity_id: i32,
    },
    /// invalid sleep block
    InvalidSleepPosition {
        /// entity id
        entity_id: i32,
        /// bed position
        bed_position: BlockPos,
    },
}

impl fmt::Display for EntityMoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotLive { entity_id } => {
                write!(f, "entity {entity_id} is not live in the world")
            }
            Self::InvalidSleepPosition {
                entity_id,
                bed_position,
            } => {
                write!(
                    f,
                    "entity {entity_id} cannot sleep at invalid bed position {bed_position:?}"
                )
            }
        }
    }
}

impl Error for EntityMoveError {}

/// Whether the manager owns persistence for an entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityOwnership {
    /// Normal non-player entity owned by the world entity manager.
    ManagerOwned,
    /// Entity whose lifetime is owned elsewhere, such as a player.
    External,
}

/// Entity visibility for a chunk column.
///
/// Ticking visibility is determined by load readiness. The simulation range
/// separately gates regular ticks for entities on the tick list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityVisibility {
    /// Not accessible to entity lookup/tracking and not ticking.
    Hidden,
    /// Accessible to entity lookup/tracking but not ticking.
    Tracked,
    /// Accessible to entity lookup/tracking and part of the entity tick list.
    Ticking,
}

impl EntityVisibility {
    /// Returns whether entities in this visibility are accessible to queries and tracking.
    #[must_use]
    pub const fn is_accessible(self) -> bool {
        matches!(self, Self::Tracked | Self::Ticking)
    }

    /// Returns whether entities in this visibility are eligible for ticking.
    #[must_use]
    pub const fn is_ticking(self) -> bool {
        matches!(self, Self::Ticking)
    }
}

/// Entity lifecycle changes caused by manager membership or visibility updates.
#[derive(Default)]
pub struct EntityLifecycleChanges {
    /// Entities that became tracked.
    pub tracking_started: Vec<SharedEntity>,
    /// Entities that stopped being tracked.
    pub tracking_stopped: Vec<SharedEntity>,
    /// Entities that entered the world entity tick list.
    pub ticking_started: Vec<SharedEntity>,
    /// Entities that left the world entity tick list.
    pub ticking_stopped: Vec<SharedEntity>,
}

impl fmt::Debug for EntityLifecycleChanges {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntityLifecycleChanges")
            .field("tracking_started", &self.tracking_started.len())
            .field("tracking_stopped", &self.tracking_stopped.len())
            .field("ticking_started", &self.ticking_started.len())
            .field("ticking_stopped", &self.ticking_stopped.len())
            .finish()
    }
}

impl EntityLifecycleChanges {
    fn extend(&mut self, other: Self) {
        self.tracking_started.extend(other.tracking_started);
        self.tracking_stopped.extend(other.tracking_stopped);
        self.ticking_started.extend(other.ticking_started);
        self.ticking_stopped.extend(other.ticking_stopped);
    }
}

/// Section/chunk membership update caused by a committed entity move.
#[derive(Debug, Clone)]
pub struct EntityMoveUpdate {
    /// Entity network ID.
    pub entity_id: i32,
    /// Previous section membership.
    pub old_section: SectionPos,
    /// New section membership.
    pub new_section: SectionPos,
    /// Previous chunk membership.
    pub old_chunk: ChunkPos,
    /// New chunk membership.
    pub new_chunk: ChunkPos,
    /// Whether the entity was visible to normal world/tracker queries before the move.
    pub old_accessible: bool,
    /// Whether the entity is visible to normal world/tracker queries after the move.
    pub new_accessible: bool,
    /// Whether the manager-owned entity was in the tick list before the move.
    pub old_ticking: bool,
    /// Whether the manager-owned entity is in the tick list after the move.
    pub new_ticking: bool,
}

impl EntityMoveUpdate {
    /// Returns whether the entity changed sections.
    #[must_use]
    pub fn section_changed(&self) -> bool {
        self.old_section != self.new_section
    }

    /// Returns whether the entity changed chunks.
    #[must_use]
    pub fn chunk_changed(&self) -> bool {
        self.old_chunk != self.new_chunk
    }

    /// Returns whether the entity crossed an accessibility boundary.
    #[must_use]
    pub const fn accessibility_changed(&self) -> bool {
        self.old_accessible != self.new_accessible
    }

    /// Returns whether this move made a previously hidden entity accessible.
    #[must_use]
    pub const fn became_accessible(&self) -> bool {
        !self.old_accessible && self.new_accessible
    }

    /// Returns whether this move made a previously accessible entity hidden.
    #[must_use]
    pub const fn became_inaccessible(&self) -> bool {
        self.old_accessible && !self.new_accessible
    }

    /// Returns whether this move made a previously non-ticking entity tick.
    #[must_use]
    pub const fn became_ticking(&self) -> bool {
        !self.old_ticking && self.new_ticking
    }

    /// Returns whether this move made a previously ticking entity stop ticking.
    #[must_use]
    pub const fn became_non_ticking(&self) -> bool {
        self.old_ticking && !self.new_ticking
    }
}

/// Storage load state for a chunk column's entities (absent = fresh/unloaded).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntityChunkLoadStatus {
    Pending,
    Loaded,
}

/// Outcome of updating a chunk column's entity visibility.
#[derive(Default)]
pub struct ChunkVisibilityUpdate {
    /// Tracker and tick-list changes caused by the visibility change.
    pub lifecycle: EntityLifecycleChanges,
    /// True when the chunk transitioned from fresh to pending and needs its
    /// persisted entity column loaded from storage.
    pub request_load: bool,
}

/// Outcome of preparing one chunk column's entity save or unload step.
pub(crate) enum EntityChunkSaveAction {
    /// A disk load for this column is already in flight; retry after it completes.
    PendingLoad,
    /// The column was fresh with in-memory entities; the manager transitioned it
    /// to pending so the caller can load and merge disk entities before saving.
    RequestLoad,
    /// Ready to write `saveable_roots` (empty clears any existing stored column).
    /// When unloading, `unloaded_entities` have already been removed from the
    /// manager and must be detached after serialization.
    Store {
        saveable_roots: Vec<SharedEntity>,
        unloaded_entities: Vec<SharedEntity>,
        tracking_stopped: Vec<SharedEntity>,
    },
    /// Nothing to write, but `unloaded_entities` (none of which are saved) have already
    /// been removed from the manager on unload and must be detached.
    UnloadOnly {
        unloaded_entities: Vec<SharedEntity>,
        tracking_stopped: Vec<SharedEntity>,
    },
    /// Nothing to write (chunk is fresh and empty, or no longer hidden on unload).
    NoOp,
}

#[derive(Clone)]
struct EntityEntry {
    entity: SharedEntity,
    _damage_history_owner: Arc<()>,
    uuid: Uuid,
    section: SectionPos,
    chunk: ChunkPos,
    bounding_box: WorldAabb,
    spatial_cells: SmallVec<EntitySpatialCell, INLINE_ENTITY_SPATIAL_CELLS>,
    hard_collision_relevant: bool,
    query_order: EntityQueryOrder,
    accessible: bool,
    ownership: EntityOwnership,
}

impl EntityEntry {
    fn new(entity: SharedEntity, ownership: EntityOwnership) -> Self {
        let section = SectionPos::from_entity_pos(entity.position());
        let chunk = ChunkPos::new(section.x(), section.z());
        let bounding_box = entity.bounding_box();
        let hard_collision_relevant = entity.is_hard_collision_relevant();
        Self {
            _damage_history_owner: entity.base().damage_history().retain_owner(),
            uuid: entity.uuid(),
            entity,
            section,
            chunk,
            bounding_box,
            spatial_cells: EntitySpatialCellBounds::from_aabb(&bounding_box).cells(),
            hard_collision_relevant,
            query_order: EntityQueryOrder {
                section: PackedSectionPos::from(section),
                insertion: 0,
            },
            accessible: false,
            ownership,
        }
    }

    #[must_use]
    fn should_save(&self) -> bool {
        self.ownership == EntityOwnership::ManagerOwned
            && (!self.entity.is_removed()
                || self
                    .entity
                    .removal_reason()
                    .is_some_and(RemovalReason::should_save))
            && !self.entity.is_passenger()
            && !self.entity.has_exactly_one_player_passenger()
            && self.entity.entity_type().can_serialize
    }
}

#[derive(Default)]
struct ManagerState {
    chunk_visibility: FxHashMap<ChunkPos, EntityVisibility>,
    chunk_load_status: FxHashMap<ChunkPos, EntityChunkLoadStatus>,
    chunks_to_unload: FxHashSet<ChunkPos>,
    live_by_id: EntityEntries,
    live_by_uuid: FxHashMap<Uuid, i32>,
    accessible_order: IndexedOrderedEntityIds,
    by_section: BTreeMap<PackedSectionPos, OrderedEntityIds>,
    by_spatial_cell: FxHashMap<EntitySpatialCell, SpatialCellEntities>,
    by_hard_collision_cell: FxHashMap<EntitySpatialCell, SpatialCellEntities>,
    by_chunk: FxHashMap<ChunkPos, FxHashSet<i32>>,
    tick_list: EntityTickList,
    next_section_order: u64,
}

#[derive(Default)]
struct OrderedEntityIds {
    ids: Vec<i32>,
}

#[derive(Default)]
struct SpatialCellEntities {
    entities: Vec<EntitySlot>,
}

impl OrderedEntityIds {
    fn insert(&mut self, entity_id: i32) -> bool {
        if self.ids.contains(&entity_id) {
            return false;
        }
        self.ids.push(entity_id);
        true
    }

    fn remove(&mut self, entity_id: i32) -> bool {
        let Some(index) = self.ids.iter().position(|id| *id == entity_id) else {
            return false;
        };
        self.ids.remove(index);

        true
    }

    const fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    fn iter(&self) -> slice::Iter<'_, i32> {
        self.ids.iter()
    }
}

/// Append-ordered IDs with indexed unlinking for large lifecycle lists.
///
/// Free nodes are reused, and geometric compaction keeps removals amortized constant-time.
#[derive(Default)]
struct IndexedOrderedEntityIds {
    nodes: Vec<OrderedEntityIdNode>,
    node_by_id: FxHashMap<i32, usize>,
    first: Option<usize>,
    last: Option<usize>,
    free: Option<usize>,
}

struct OrderedEntityIdNode {
    entity_id: i32,
    previous: Option<usize>,
    next: Option<usize>,
}

impl IndexedOrderedEntityIds {
    const MIN_COMPACTION_SIZE: usize = 64;

    fn insert(&mut self, entity_id: i32) -> bool {
        if self.node_by_id.contains_key(&entity_id) {
            return false;
        }
        let previous = self.last;
        let index = if let Some(free) = self.free {
            self.free = self.nodes[free].next;
            free
        } else {
            let index = self.nodes.len();
            self.nodes.push(OrderedEntityIdNode {
                entity_id,
                previous: None,
                next: None,
            });
            index
        };

        self.nodes[index] = OrderedEntityIdNode {
            entity_id,
            previous,
            next: None,
        };
        let replaced = self.node_by_id.insert(entity_id, index);
        debug_assert!(replaced.is_none());

        if let Some(previous) = previous {
            self.nodes[previous].next = Some(index);
        } else {
            self.first = Some(index);
        }
        self.last = Some(index);
        true
    }

    fn remove(&mut self, entity_id: i32) -> bool {
        let Some(index) = self.node_by_id.remove(&entity_id) else {
            return false;
        };

        let previous = self.nodes[index].previous;
        let next = self.nodes[index].next;
        if let Some(previous) = previous {
            self.nodes[previous].next = next;
        } else {
            self.first = next;
        }
        if let Some(next) = next {
            self.nodes[next].previous = previous;
        } else {
            self.last = previous;
        }

        self.nodes[index] = OrderedEntityIdNode {
            entity_id,
            previous: None,
            next: self.free,
        };
        self.free = Some(index);
        self.compact_if_sparse();
        true
    }

    fn len(&self) -> usize {
        self.node_by_id.len()
    }

    fn iter(&self) -> IndexedOrderedEntityIdsIter<'_> {
        IndexedOrderedEntityIdsIter {
            nodes: &self.nodes,
            next: self.first,
            remaining: self.len(),
        }
    }

    fn compact_if_sparse(&mut self) {
        let live_len = self.len();
        if self.nodes.len() < Self::MIN_COMPACTION_SIZE || live_len > self.nodes.len() / 2 {
            return;
        }

        let mut compacted_nodes: Vec<OrderedEntityIdNode> = Vec::with_capacity(live_len);
        let mut compacted_node_by_id = FxHashMap::default();
        compacted_node_by_id.reserve(live_len);
        let mut current = self.first;
        while let Some(index) = current {
            let node = &self.nodes[index];
            let compacted_index = compacted_nodes.len();
            let previous = compacted_index.checked_sub(1);
            if let Some(previous) = previous {
                compacted_nodes[previous].next = Some(compacted_index);
            }
            compacted_nodes.push(OrderedEntityIdNode {
                entity_id: node.entity_id,
                previous,
                next: None,
            });
            compacted_node_by_id.insert(node.entity_id, compacted_index);
            current = node.next;
        }
        debug_assert_eq!(compacted_nodes.len(), live_len);

        self.nodes = compacted_nodes;
        self.node_by_id = compacted_node_by_id;
        self.first = (!self.nodes.is_empty()).then_some(0);
        self.last = self.nodes.len().checked_sub(1);
        self.free = None;
    }
}

struct IndexedOrderedEntityIdsIter<'a> {
    nodes: &'a [OrderedEntityIdNode],
    next: Option<usize>,
    remaining: usize,
}

impl<'a> Iterator for IndexedOrderedEntityIdsIter<'a> {
    type Item = &'a i32;

    fn next(&mut self) -> Option<Self::Item> {
        let index = self.next?;
        let node = &self.nodes[index];
        self.next = node.next;
        self.remaining -= 1;
        Some(&node.entity_id)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for IndexedOrderedEntityIdsIter<'_> {}
impl FusedIterator for IndexedOrderedEntityIdsIter<'_> {}

#[derive(Default)]
struct EntityTickList {
    active: FxHashMap<i32, SharedEntity>,
    order: IndexedOrderedEntityIds,
}

impl EntityTickList {
    fn add(&mut self, entity: &SharedEntity) -> bool {
        let entity_id = entity.id();
        if self.active.insert(entity_id, Arc::clone(entity)).is_some() {
            return false;
        }
        self.order.insert(entity_id);
        true
    }

    fn remove(&mut self, entity_id: i32) -> Option<SharedEntity> {
        let removed = self.active.remove(&entity_id)?;
        let removed_from_order = self.order.remove(entity_id);
        debug_assert!(removed_from_order);
        Some(removed)
    }

    fn contains(&self, entity_id: i32) -> bool {
        self.active.contains_key(&entity_id)
    }

    /// Snapshots tick order as IDs instead of `Arc`s.
    ///
    /// The entity handles are resolved immediately before each tick so the
    /// pending-world-change check observes mutations made by earlier ticks in
    /// the same pass, matching vanilla's in-order iteration.
    fn snapshot_ids(&self) -> Vec<i32> {
        self.order.iter().copied().collect()
    }
}

/// Central world entity manager.
pub struct WorldEntityManager {
    state: SyncRwLock<ManagerState>,
}

impl fmt::Debug for WorldEntityManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.read();
        f.debug_struct("WorldEntityManager")
            .field("chunk_visibility", &state.chunk_visibility.len())
            .field("chunk_load_status", &state.chunk_load_status.len())
            .field("chunks_to_unload", &state.chunks_to_unload.len())
            .field("live_entities", &state.live_by_id.len())
            .finish()
    }
}

impl WorldEntityManager {
    /// Creates an empty manager.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: SyncRwLock::new(ManagerState::default()),
        }
    }

    /// Returns whether persisted entities for `pos` have finished loading.
    ///
    /// Mirrors vanilla `areEntitiesLoaded` used by block-entity ticking; it is
    /// intentionally not the stricter entity-ticking visibility.
    #[must_use]
    pub(crate) fn is_chunk_loaded(&self, pos: ChunkPos) -> bool {
        self.state.read().chunk_load_status.get(&pos) == Some(&EntityChunkLoadStatus::Loaded)
    }

    /// Returns whether `pos` currently has an entity column load in flight.
    #[must_use]
    pub(crate) fn is_chunk_pending(&self, pos: ChunkPos) -> bool {
        self.state.read().chunk_load_status.get(&pos) == Some(&EntityChunkLoadStatus::Pending)
    }

    /// Marks `pos` as having finished loading its persisted entity column.
    pub fn mark_chunk_loaded(&self, pos: ChunkPos) {
        self.state
            .write()
            .chunk_load_status
            .insert(pos, EntityChunkLoadStatus::Loaded);
    }

    /// Clears a `Pending` load marker back to absent after a failed disk read so the chunk
    /// is neither stuck in `Pending` nor falsely marked `Loaded`.
    ///
    /// Also drops any pending unload request for `pos` so `process_entity_unloads` does not
    /// spin retrying an unreadable column every tick; `/save-all`, shutdown, or a later
    /// visibility cycle will retry it.
    pub(crate) fn clear_pending_chunk_load(&self, pos: ChunkPos) {
        let mut state = self.state.write();
        if state.chunk_load_status.get(&pos) == Some(&EntityChunkLoadStatus::Pending) {
            state.chunk_load_status.remove(&pos);
        }
        state.chunks_to_unload.remove(&pos);
    }

    /// Updates the entity visibility for a chunk column.
    pub fn update_chunk_visibility(
        &self,
        pos: ChunkPos,
        visibility: EntityVisibility,
    ) -> ChunkVisibilityUpdate {
        let mut state = self.state.write();

        if visibility == EntityVisibility::Hidden {
            let previous = state
                .chunk_visibility
                .remove(&pos)
                .unwrap_or(EntityVisibility::Hidden);
            if state.chunk_load_status.contains_key(&pos) || state.by_chunk.contains_key(&pos) {
                state.chunks_to_unload.insert(pos);
            }
            let lifecycle = if previous == EntityVisibility::Hidden {
                EntityLifecycleChanges::default()
            } else {
                Self::apply_chunk_visibility_change(
                    &mut state,
                    pos,
                    previous,
                    EntityVisibility::Hidden,
                )
            };
            return ChunkVisibilityUpdate {
                lifecycle,
                request_load: false,
            };
        }

        state.chunks_to_unload.remove(&pos);
        let previous = state
            .chunk_visibility
            .insert(pos, visibility)
            .unwrap_or(EntityVisibility::Hidden);
        let lifecycle = if previous == visibility {
            EntityLifecycleChanges::default()
        } else {
            Self::apply_chunk_visibility_change(&mut state, pos, previous, visibility)
        };
        let request_load = if let Entry::Vacant(entry) = state.chunk_load_status.entry(pos) {
            entry.insert(EntityChunkLoadStatus::Pending);
            true
        } else {
            false
        };

        ChunkVisibilityUpdate {
            lifecycle,
            request_load,
        }
    }

    /// Returns chunk columns queued for entity unload.
    #[must_use]
    pub(crate) fn chunks_to_unload(&self) -> Vec<ChunkPos> {
        self.state.read().chunks_to_unload.iter().copied().collect()
    }

    /// Returns how many chunk columns are queued for entity unload.
    #[must_use]
    pub(crate) fn chunks_to_unload_len(&self) -> usize {
        self.state.read().chunks_to_unload.len()
    }

    /// Returns all chunk columns that either hold live entities or have a
    /// loaded/pending entity-storage state.
    #[must_use]
    pub(crate) fn chunks_to_save(&self) -> Vec<ChunkPos> {
        let state = self.state.read();
        let mut chunks = FxHashSet::default();
        chunks.extend(state.by_chunk.keys().copied());
        chunks.extend(state.chunk_load_status.keys().copied());
        chunks.into_iter().collect()
    }

    /// Finds columns whose live entities cannot be saved until their stored column is loaded,
    /// ignoring `skipped`.
    ///
    /// Marks columns nobody is loading yet as pending and returns them as the first value, which
    /// the caller must load. The second value holds every column still being loaded.
    pub(crate) fn request_loads_for_save(
        &self,
        skipped: &FxHashSet<ChunkPos>,
    ) -> (Vec<ChunkPos>, FxHashSet<ChunkPos>) {
        let mut state = self.state.write();
        let mut needs_load = Vec::new();
        let mut pending = FxHashSet::default();
        let candidates: Vec<ChunkPos> = state
            .by_chunk
            .keys()
            .copied()
            .filter(|pos| {
                !skipped.contains(pos)
                    && state.chunk_load_status.get(pos) != Some(&EntityChunkLoadStatus::Loaded)
            })
            .collect();
        for pos in candidates {
            let has_saveable = Self::entity_ids_in_chunk_order(&state, pos)
                .into_iter()
                .any(|id| {
                    state
                        .live_by_id
                        .get(id)
                        .is_some_and(EntityEntry::should_save)
                });
            if !has_saveable {
                continue;
            }
            pending.insert(pos);
            if let Entry::Vacant(entry) = state.chunk_load_status.entry(pos) {
                entry.insert(EntityChunkLoadStatus::Pending);
                needs_load.push(pos);
            }
        }
        (needs_load, pending)
    }

    /// Prepares one hidden chunk column for entity unload and persistence.
    pub(crate) fn prepare_chunk_unload(&self, pos: ChunkPos) -> EntityChunkSaveAction {
        let mut state = self.state.write();
        if Self::chunk_visibility(&state, pos) != EntityVisibility::Hidden {
            state.chunks_to_unload.remove(&pos);
            return EntityChunkSaveAction::NoOp;
        }
        Self::prepare_chunk_store_locked(&mut state, pos, true, true)
    }

    /// Prepares one chunk column for a live save (and unloads it if hidden), transitioning
    /// fresh columns with saveable entities to `Pending` so the caller can load them.
    pub(crate) fn prepare_chunk_save(&self, pos: ChunkPos) -> EntityChunkSaveAction {
        let mut state = self.state.write();
        let is_hidden = Self::chunk_visibility(&state, pos) == EntityVisibility::Hidden;
        Self::prepare_chunk_store_locked(&mut state, pos, is_hidden, true)
    }

    /// Prepares one already-loaded chunk column for a live capture pass without transitioning
    /// fresh columns to `Pending` (for callers that cannot spawn a load if one appeared).
    pub(crate) fn prepare_loaded_chunk_save(&self, pos: ChunkPos) -> EntityChunkSaveAction {
        let mut state = self.state.write();
        let is_hidden = Self::chunk_visibility(&state, pos) == EntityVisibility::Hidden;
        Self::prepare_chunk_store_locked(&mut state, pos, is_hidden, false)
    }

    fn prepare_chunk_store_locked(
        state: &mut ManagerState,
        pos: ChunkPos,
        unload: bool,
        request_load_if_fresh: bool,
    ) -> EntityChunkSaveAction {
        let load_status = state.chunk_load_status.get(&pos).copied();
        if load_status == Some(EntityChunkLoadStatus::Pending) {
            return EntityChunkSaveAction::PendingLoad;
        }

        let chunk_entity_ids = Self::entity_ids_in_chunk_order(state, pos);
        let mut saveable_roots = Vec::new();
        for &entity_id in &chunk_entity_ids {
            if let Some(entry) = state.live_by_id.get(entity_id)
                && entry.should_save()
            {
                saveable_roots.push(Arc::clone(&entry.entity));
            }
        }

        if saveable_roots.is_empty() {
            let (unloaded_entities, tracking_stopped) = if unload {
                state.chunks_to_unload.remove(&pos);
                Self::unload_chunk_entity_trees(state, &saveable_roots, &chunk_entity_ids)
            } else {
                (Vec::new(), Vec::new())
            };
            if load_status == Some(EntityChunkLoadStatus::Loaded) {
                if unload {
                    state.chunk_load_status.remove(&pos);
                }
                return EntityChunkSaveAction::Store {
                    saveable_roots: Vec::new(),
                    unloaded_entities,
                    tracking_stopped,
                };
            }
            if !unloaded_entities.is_empty() {
                return EntityChunkSaveAction::UnloadOnly {
                    unloaded_entities,
                    tracking_stopped,
                };
            }
            return EntityChunkSaveAction::NoOp;
        }

        if load_status.is_none() {
            if request_load_if_fresh {
                state
                    .chunk_load_status
                    .insert(pos, EntityChunkLoadStatus::Pending);
            }
            return EntityChunkSaveAction::RequestLoad;
        }

        if !unload {
            return EntityChunkSaveAction::Store {
                saveable_roots,
                unloaded_entities: Vec::new(),
                tracking_stopped: Vec::new(),
            };
        }

        let (unloaded_entities, tracking_stopped) =
            Self::unload_chunk_entity_trees(state, &saveable_roots, &chunk_entity_ids);

        state.chunk_load_status.remove(&pos);
        state.chunks_to_unload.remove(&pos);

        EntityChunkSaveAction::Store {
            saveable_roots,
            unloaded_entities,
            tracking_stopped,
        }
    }

    /// Unloads the trees of `saveable_roots` and of every other non-passenger entity in the
    /// chunk, so entities that are not saved do not stay live in a hidden chunk.
    ///
    /// Returns `(unloaded_entities, tracking_stopped)`.
    fn unload_chunk_entity_trees(
        state: &mut ManagerState,
        saveable_roots: &[SharedEntity],
        chunk_entity_ids: &[i32],
    ) -> (Vec<SharedEntity>, Vec<SharedEntity>) {
        let mut unloaded_entities = Vec::new();
        let mut tracking_stopped = Vec::new();
        let mut visited = FxHashSet::default();
        for root in saveable_roots {
            Self::unload_entity_tree(
                state,
                root.id(),
                &mut visited,
                &mut unloaded_entities,
                &mut tracking_stopped,
            );
        }
        for &entity_id in chunk_entity_ids {
            // Passengers unload with their vehicle's tree (which may live in another chunk),
            // and a vehicle carrying a live player belongs to that player's `RootVehicle`.
            let unload_root = state.live_by_id.get(entity_id).is_some_and(|entry| {
                !entry.entity.is_passenger() && !entry.entity.has_exactly_one_player_passenger()
            });
            if unload_root {
                Self::unload_entity_tree(
                    state,
                    entity_id,
                    &mut visited,
                    &mut unloaded_entities,
                    &mut tracking_stopped,
                );
            }
        }
        (unloaded_entities, tracking_stopped)
    }

    fn unload_entity_tree(
        state: &mut ManagerState,
        entity_id: i32,
        visited: &mut FxHashSet<i32>,
        unloaded_entities: &mut Vec<SharedEntity>,
        tracking_stopped: &mut Vec<SharedEntity>,
    ) {
        if !visited.insert(entity_id) {
            return;
        }

        let Some(existing) = state.live_by_id.get(entity_id) else {
            return;
        };
        if existing.ownership != EntityOwnership::ManagerOwned {
            return;
        }
        let was_accessible = existing.accessible;

        let Some(entry) = Self::remove_live_entry(state, entity_id) else {
            return;
        };

        if was_accessible {
            tracking_stopped.push(Arc::clone(&entry.entity));
        }
        let passengers = entry.entity.passengers();
        unloaded_entities.push(entry.entity);

        for passenger in passengers {
            Self::unload_entity_tree(
                state,
                passenger.id(),
                visited,
                unloaded_entities,
                tracking_stopped,
            );
        }
    }

    /// Registers a live runtime entity.
    ///
    /// # Panics
    ///
    /// Panics if an entity with the same session network ID is already present. Duplicate runtime
    /// IDs indicate corrupted manager ownership and cannot be recovered without losing identity.
    pub fn add_live_entity(
        &self,
        entity: SharedEntity,
        ownership: EntityOwnership,
    ) -> Result<EntityLifecycleChanges, AddEntityError> {
        let entry = Self::checked_live_entry(entity, ownership)?;
        let entity_id = entry.entity.id();
        let mut state = self.state.write();
        assert!(
            !state.live_by_id.contains_key(entity_id),
            "entity id {entity_id} is already registered in the world entity manager"
        );
        Self::validate_live_entries(&state, slice::from_ref(&entry))?;
        Self::insert_live_entry(&mut state, entry);
        Ok(Self::apply_entity_lifecycle_after_insert(
            &mut state, entity_id,
        ))
    }

    /// Adds a related group of live entities atomically.
    ///
    /// Use this for persisted vehicle/passenger trees so registration either
    /// publishes the whole tree or leaves world indexes unchanged.
    pub fn add_live_entity_tree(
        &self,
        entities: &[SharedEntity],
        ownership: EntityOwnership,
    ) -> Result<EntityLifecycleChanges, AddEntityError> {
        let mut entries = Vec::with_capacity(entities.len());
        for entity in entities {
            entries.push(Self::checked_live_entry(Arc::clone(entity), ownership)?);
        }

        let mut seen_ids = FxHashSet::default();
        let mut seen_uuids = FxHashSet::default();
        for entry in &entries {
            let entity_id = entry.entity.id();
            if !seen_ids.insert(entity_id) {
                return Err(AddEntityError::DuplicateId { entity_id });
            }
            if !seen_uuids.insert(entry.uuid) {
                return Err(AddEntityError::DuplicateUuid {
                    entity_id,
                    uuid: entry.uuid,
                });
            }
        }

        let mut state = self.state.write();
        Self::validate_live_entries(&state, &entries)?;
        let entity_ids = entries
            .iter()
            .map(|entry| entry.entity.id())
            .collect::<Vec<_>>();
        for entry in entries {
            Self::insert_live_entry(&mut state, entry);
        }
        let mut lifecycle = EntityLifecycleChanges::default();
        for entity_id in entity_ids {
            lifecycle.extend(Self::apply_entity_lifecycle_after_insert(
                &mut state, entity_id,
            ));
        }
        Ok(lifecycle)
    }

    fn checked_live_entry(
        entity: SharedEntity,
        ownership: EntityOwnership,
    ) -> Result<EntityEntry, AddEntityError> {
        if entity.is_removed() {
            return Err(AddEntityError::RemovedEntity {
                entity_id: entity.id(),
            });
        }

        Ok(EntityEntry::new(entity, ownership))
    }

    fn validate_live_entries(
        state: &ManagerState,
        entries: &[EntityEntry],
    ) -> Result<(), AddEntityError> {
        for entry in entries {
            let entity_id = entry.entity.id();
            if state.live_by_id.contains_key(entity_id) {
                return Err(AddEntityError::DuplicateId { entity_id });
            }
            if state.live_by_uuid.contains_key(&entry.uuid) {
                return Err(AddEntityError::DuplicateUuid {
                    entity_id,
                    uuid: entry.uuid,
                });
            }
        }
        Ok(())
    }

    /// Removes a live entity from the manager.
    pub fn remove_live_entity(&self, entity_id: i32) -> Option<SharedEntity> {
        let mut state = self.state.write();
        Self::remove_live_entry(&mut state, entity_id).map(|entry| entry.entity)
    }

    /// Validates that a live entity can move to `new_pos`.
    pub fn validate_move(&self, entity_id: i32, _new_pos: DVec3) -> Result<(), EntityMoveError> {
        let state = self.state.read();
        if !state.live_by_id.contains_key(entity_id) {
            return Err(EntityMoveError::NotLive { entity_id });
        }
        Ok(())
    }

    /// Commits manager indexes after a live entity position change.
    #[expect(
        clippy::too_many_lines,
        reason = "keeps movement index updates atomic under one manager write lock"
    )]
    pub fn commit_move(
        &self,
        entity_id: i32,
        new_pos: DVec3,
    ) -> Result<EntityMoveUpdate, EntityMoveError> {
        let mut state = self.state.write();

        let Some(current) = state.live_by_id.get(entity_id) else {
            return Err(EntityMoveError::NotLive { entity_id });
        };

        let new_section = SectionPos::from_entity_pos(new_pos);
        let new_chunk = ChunkPos::new(new_section.x(), new_section.z());

        let old_section = current.section;
        let old_chunk = current.chunk;
        let old_accessible = Self::is_accessible(&state, current);
        let new_accessible = Self::is_accessible_at(&state, current.ownership, new_chunk);
        let old_visibility =
            Self::lifecycle_visibility_for(current, Self::chunk_visibility(&state, old_chunk));
        let new_visibility =
            Self::lifecycle_visibility_for(current, Self::chunk_visibility(&state, new_chunk));
        let old_ticking = old_visibility.is_ticking();
        let new_ticking = new_visibility.is_ticking();

        let new_bounding_box = current.entity.bounding_box();
        let new_spatial_cells = EntitySpatialCellBounds::from_aabb(&new_bounding_box).cells();
        let spatial_cells_changed = current.spatial_cells != new_spatial_cells;
        let section_changed = old_section != new_section;
        let spatial_index_changed = spatial_cells_changed || section_changed;
        let current_section_order = current.query_order.insertion;
        let hard_collision_relevant = current.hard_collision_relevant;

        let Some(entity_slot) = state.live_by_id.slot(entity_id) else {
            return Err(EntityMoveError::NotLive { entity_id });
        };

        if !section_changed && !spatial_cells_changed {
            if let Some(entry) = state.live_by_id.get_mut(entity_id) {
                entry.bounding_box = new_bounding_box;
            }

            return Ok(EntityMoveUpdate {
                entity_id,
                old_section,
                new_section,
                old_chunk,
                new_chunk,
                old_accessible,
                new_accessible,
                old_ticking,
                new_ticking,
            });
        }

        // A new section changes the query order, so every cell has to be re-sorted.
        let retained = if section_changed {
            RetainedSpatialCells::NONE
        } else {
            RetainedSpatialCells::between(&current.spatial_cells, &new_spatial_cells)
        };

        if section_changed {
            Self::remove_from_section(&mut state, old_section, entity_id);
            Self::remove_from_chunk(&mut state, old_chunk, entity_id);
        }

        let new_section_order = if section_changed {
            Self::next_section_order(&mut state)
        } else {
            current_section_order
        };

        if spatial_index_changed {
            let Some(entry) = state.live_by_id.get_mut(entity_id) else {
                return Err(EntityMoveError::NotLive { entity_id });
            };

            let previous_cells = mem::take(&mut entry.spatial_cells);
            Self::remove_from_spatial_indexes(
                &mut state,
                &previous_cells,
                entity_slot,
                hard_collision_relevant,
                retained.current,
            );
        }

        if let Some(entry) = state.live_by_id.get_mut(entity_id) {
            entry.section = new_section;
            entry.chunk = new_chunk;
            entry.bounding_box = new_bounding_box;
            entry.accessible = new_accessible;

            if spatial_index_changed {
                entry.spatial_cells = new_spatial_cells;
            }

            if section_changed {
                entry.query_order = EntityQueryOrder {
                    section: PackedSectionPos::from(new_section),
                    insertion: new_section_order,
                };
            }
        }

        if spatial_index_changed {
            Self::insert_into_spatial_indexes(
                &mut state,
                entity_slot,
                hard_collision_relevant,
                retained.previous,
            );
        }

        if section_changed {
            state
                .by_section
                .entry(PackedSectionPos::from(new_section))
                .or_default()
                .insert(entity_id);
            state
                .by_chunk
                .entry(new_chunk)
                .or_default()
                .insert(entity_id);
            if old_chunk != new_chunk
                && state
                    .live_by_id
                    .get(entity_id)
                    .is_some_and(|entry| entry.ownership == EntityOwnership::ManagerOwned)
                && Self::chunk_visibility(&state, new_chunk) == EntityVisibility::Hidden
            {
                state.chunks_to_unload.insert(new_chunk);
            }
        }

        if old_accessible && !new_accessible {
            state.accessible_order.remove(entity_id);
        } else if !old_accessible && new_accessible {
            state.accessible_order.insert(entity_id);
        }

        if old_ticking && !new_ticking {
            state.tick_list.remove(entity_id);
        } else if !old_ticking && new_ticking {
            let ManagerState {
                live_by_id,
                tick_list,
                ..
            } = &mut *state;

            if let Some(entry) = live_by_id.get(entity_id) {
                tick_list.add(&entry.entity);
            }
        }

        Ok(EntityMoveUpdate {
            entity_id,
            old_section,
            new_section,
            old_chunk,
            new_chunk,
            old_accessible,
            new_accessible,
            old_ticking,
            new_ticking,
        })
    }

    /// Commits a live entity bounding-box change to the spatial query index.
    ///
    /// Reads the current bounds after acquiring the manager lock so concurrent
    /// callbacks may complete in either order without restoring stale bounds.
    pub fn commit_bounding_box_change(&self, entity_id: i32) {
        let mut state = self.state.write();

        let Some(current) = state.live_by_id.get(entity_id) else {
            return;
        };

        let bounding_box = current.entity.bounding_box();
        let new_spatial_cells = EntitySpatialCellBounds::from_aabb(&bounding_box).cells();
        let hard_collision_relevant = current.hard_collision_relevant;

        if current.spatial_cells == new_spatial_cells {
            if let Some(entry) = state.live_by_id.get_mut(entity_id) {
                entry.bounding_box = bounding_box;
            }

            return;
        }

        let retained = RetainedSpatialCells::between(&current.spatial_cells, &new_spatial_cells);

        let Some(entry) = state.live_by_id.get_mut(entity_id) else {
            return;
        };

        let previous_cells = mem::take(&mut entry.spatial_cells);

        let Some(entity_slot) = state.live_by_id.slot(entity_id) else {
            return;
        };

        Self::remove_from_spatial_indexes(
            &mut state,
            &previous_cells,
            entity_slot,
            hard_collision_relevant,
            retained.current,
        );

        if let Some(entry) = state.live_by_id.get_mut(entity_id) {
            entry.bounding_box = bounding_box;
            entry.spatial_cells = new_spatial_cells;
        }

        Self::insert_into_spatial_indexes(
            &mut state,
            entity_slot,
            hard_collision_relevant,
            retained.previous,
        );
    }

    #[must_use]
    /// Gets a live entity by session network ID.
    pub fn get_by_id(&self, entity_id: i32) -> Option<SharedEntity> {
        self.state
            .read()
            .live_by_id
            .get(entity_id)
            .map(|entry| Arc::clone(&entry.entity))
    }

    /// Returns true if this exact entity is live in the world manager.
    #[must_use]
    pub fn contains_live_entity(&self, entity: &SharedEntity) -> bool {
        self.state
            .read()
            .live_by_id
            .get(entity.id())
            .is_some_and(|entry| Arc::ptr_eq(&entry.entity, entity))
    }

    #[must_use]
    /// Gets a live entity by session network ID if it is visible to vanilla gameplay lookups.
    pub fn get_accessible_by_id(&self, entity_id: i32) -> Option<SharedEntity> {
        let state = self.state.read();
        let entry = state.live_by_id.get(entity_id)?;
        entry.accessible.then(|| Arc::clone(&entry.entity))
    }

    #[must_use]
    /// Gets a live entity by persistent UUID.
    pub fn get_by_uuid(&self, uuid: &Uuid) -> Option<SharedEntity> {
        let state = self.state.read();
        let entity_id = state.live_by_uuid.get(uuid)?;
        state
            .live_by_id
            .get(*entity_id)
            .map(|entry| Arc::clone(&entry.entity))
    }

    #[must_use]
    /// Gets live entities whose bounding boxes intersect `aabb` and match `predicate`.
    pub fn get_entities_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> Vec<SharedEntity> {
        self.get_entities_in_aabb(aabb)
            .into_iter()
            .filter(|entity| predicate(entity.as_ref()))
            .collect()
    }

    /// Returns whether any live entity intersects `aabb` and matches `predicate`.
    #[must_use]
    pub fn has_entity_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> bool {
        let state = self.state.read();

        for entry in Self::entity_query_entries(&state, aabb) {
            if entry.accessible && predicate(entry.entity.as_ref()) {
                return true;
            }
        }

        false
    }

    /// Gets matching live entity bounding boxes that intersect `aabb`.
    #[must_use]
    pub fn get_entity_bounding_boxes_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> Vec<WorldAabb> {
        let state = self.state.read();
        let mut result = Vec::new();

        for entry in Self::entity_query_entries(&state, aabb) {
            if entry.accessible && predicate(entry.entity.as_ref()) {
                result.push(entry.bounding_box);
            }
        }

        result
    }

    /// Gets movement-collision bounding boxes from the selected conservative broad phase.
    ///
    /// Entity callbacks run after the manager read lock is released. This permits plugin-defined
    /// collision rules to perform ordinary entity-manager lookups without lock reentrancy.
    #[must_use]
    pub(crate) fn get_movement_collision_boxes_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        candidates: EntityCollisionCandidates,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> Vec<WorldAabb> {
        let colliding_entities = self
            .movement_collision_candidate_snapshot(aabb, candidates)
            .into_iter()
            .filter(|entity| entity.bounding_box().intersects(*aabb) && predicate(entity.as_ref()))
            .collect::<SmallVec<SharedEntity, INLINE_MOVEMENT_COLLISION_ENTITIES>>();

        // Vanilla first completes `getEntities`, including every selector callback, and only then
        // reads the accepted entities' boxes. Keep those phases separate so a plugin callback that
        // moves an entity cannot leave a stale collision shape in the result.
        colliding_entities
            .into_iter()
            .map(|entity| entity.bounding_box())
            .collect()
    }

    /// Returns whether a movement-collision candidate matches after the broad phase.
    #[must_use]
    pub(crate) fn has_movement_collision_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        candidates: EntityCollisionCandidates,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> bool {
        self.movement_collision_candidate_snapshot(aabb, candidates)
            .into_iter()
            .any(|entity| entity.bounding_box().intersects(*aabb) && predicate(entity.as_ref()))
    }

    fn movement_collision_candidate_snapshot(
        &self,
        aabb: &WorldAabb,
        candidates: EntityCollisionCandidates,
    ) -> SmallVec<SharedEntity, INLINE_MOVEMENT_COLLISION_ENTITIES> {
        let state = self.state.read();
        let mut snapshot = SmallVec::new();

        Self::query_entries(&state, aabb, candidates, None).for_each(|entry| {
            if entry.accessible {
                snapshot.push(Arc::clone(&entry.entity));
            }
        });

        snapshot
    }

    #[must_use]
    /// Gets the nearest live entity whose bounding box intersects `aabb` and matches `predicate`.
    pub fn nearest_entity_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        origin: DVec3,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> Option<SharedEntity> {
        self.get_entities_in_aabb(aabb)
            .into_iter()
            .filter(|entity| predicate(entity.as_ref()))
            .min_by(|first, second| {
                first
                    .position()
                    .distance_squared(origin)
                    .total_cmp(&second.position().distance_squared(origin))
            })
    }

    #[must_use]
    /// Gets live entities whose bounding boxes intersect `aabb`.
    pub fn get_entities_in_aabb(&self, aabb: &WorldAabb) -> Vec<SharedEntity> {
        let state = self.state.read();
        let mut result = Vec::new();

        Self::entity_query_entries(&state, aabb).for_each(|entry| {
            if entry.accessible {
                result.push(Arc::clone(&entry.entity));
            }
        });

        result
    }

    /// Runs `action` on the ordered hits borrowed under the read lock, returning `None` when
    /// it handled them. Returns the hits as owned entities when `action` declines or more
    /// than `borrow_limit` entities match.
    /// `action` must not re-enter the manager or write spatial or lifecycle state.
    pub(crate) fn try_with_entities_in_aabb(
        &self,
        aabb: &WorldAabb,
        borrow_limit: Option<usize>,
        action: impl FnOnce(&[&SharedEntity]) -> bool,
    ) -> Option<Vec<SharedEntity>> {
        let state = self.state.read();
        let mut entries = Self::entity_query_entries(&state, aabb).filter(|entry| entry.accessible);
        let mut entities = SmallVec::<&SharedEntity, INLINE_QUERY_CAPACITY>::new();

        if let Some(limit) = borrow_limit {
            entries
                .by_ref()
                .take(limit)
                .for_each(|entry| entities.push(&entry.entity));

            if let Some(next) = entries.next() {
                let mut snapshot = Vec::with_capacity(entities.capacity());
                snapshot.extend(entities.iter().map(|entity| Arc::clone(entity)));
                snapshot.push(Arc::clone(&next.entity));
                entries.for_each(|entry| snapshot.push(Arc::clone(&entry.entity)));

                return Some(snapshot);
            }
        } else {
            entries.for_each(|entry| entities.push(&entry.entity));
        }

        if action(&entities) {
            None
        } else {
            Some(entities.into_iter().map(Arc::clone).collect())
        }
    }

    /// Gets all live entities visible to vanilla gameplay lookups.
    #[must_use]
    pub fn get_accessible_entities(&self) -> Vec<SharedEntity> {
        let state = self.state.read();
        state
            .accessible_order
            .iter()
            .filter_map(|entity_id| state.live_by_id.get(*entity_id))
            .filter(|entry| entry.accessible)
            .map(|entry| Arc::clone(&entry.entity))
            .collect()
    }

    fn entity_query_entries<'a>(
        state: &'a ManagerState,
        aabb: &WorldAabb,
    ) -> EntityQueryEntries<'a> {
        Self::query_entries(state, aabb, EntityCollisionCandidates::All, Some(aabb))
    }

    fn query_entries<'a>(
        state: &'a ManagerState,
        aabb: &WorldAabb,
        candidates: EntityCollisionCandidates,
        entry_bounds: Option<&WorldAabb>,
    ) -> EntityQueryEntries<'a> {
        let spatial_index = match candidates {
            EntityCollisionCandidates::All => &state.by_spatial_cell,
            EntityCollisionCandidates::HardCollisionRelevant => &state.by_hard_collision_cell,
        };

        let bounds = EntitySpatialCellBounds::from_aabb(aabb);
        let mut populated_cells = SmallVec::new();
        let direct_probe_limit =
            MAX_DIRECT_SPATIAL_CELL_PROBES.min(spatial_index.capacity() as i128);

        if bounds.direct_probe_count() <= direct_probe_limit {
            for x in bounds.minimum.x..=bounds.maximum.x {
                for y in bounds.minimum.y..=bounds.maximum.y {
                    for z in bounds.minimum.z..=bounds.maximum.z {
                        if let Some(cell) = spatial_index.get(&EntitySpatialCell { x, y, z }) {
                            populated_cells.push(cell.entities.as_slice());
                        }
                    }
                }
            }
        } else {
            for (cell, entries) in spatial_index {
                if bounds.contains(*cell) {
                    populated_cells.push(entries.entities.as_slice());
                }
            }
        }

        EntityQueryEntries::new(state, entry_bounds, populated_cells)
    }

    fn entity_ids_in_chunk_order(state: &ManagerState, chunk: ChunkPos) -> Vec<i32> {
        let first = PackedSectionPos::from(SectionPos::new(chunk.0.x, 0, chunk.0.y));
        let last = PackedSectionPos::from(SectionPos::new(chunk.0.x, -1, chunk.0.y));
        state
            .by_section
            .range(first..=last)
            .flat_map(|(_, entity_ids)| entity_ids.iter().copied())
            .collect()
    }

    #[must_use]
    /// Gets entities that should be serialized for `chunk`.
    pub fn get_saveable_entities_for_chunk(&self, chunk: ChunkPos) -> Vec<SharedEntity> {
        let state = self.state.read();
        let mut result = Vec::new();
        let mut seen_ids = FxHashSet::default();
        let mut seen_uuids = FxHashSet::default();

        for entity_id in Self::entity_ids_in_chunk_order(&state, chunk) {
            let Some(entry) = state.live_by_id.get(entity_id) else {
                continue;
            };
            Self::push_saveable_entity(&mut result, &mut seen_ids, &mut seen_uuids, entry);
        }

        result
    }

    #[must_use]
    /// Gets live entities currently indexed in `chunk`.
    pub fn live_entities_in_chunk(&self, chunk: ChunkPos) -> Vec<SharedEntity> {
        let state = self.state.read();
        Self::entity_ids_in_chunk_order(&state, chunk)
            .into_iter()
            .filter_map(|entity_id| state.live_by_id.get(entity_id))
            .map(|entry| Arc::clone(&entry.entity))
            .collect()
    }

    #[must_use]
    /// Returns the number of live indexed entities.
    pub fn count(&self) -> usize {
        self.state.read().live_by_id.len()
    }

    /// Checks despawn for entities on the tick list and runs regular ticks in simulation range.
    pub fn tick_entities(
        &self,
        runs_normally: bool,
        in_entity_ticking_range: impl Fn(ChunkPos) -> bool,
    ) {
        let tick_candidates = self.ticking_entity_ids();
        for entity_id in tick_candidates {
            let Some(entity) = self.tickable_entity(entity_id) else {
                continue;
            };

            if entity.is_removed() {
                continue;
            }

            if Self::is_entity_frozen_by_tick_rate(entity.as_ref(), runs_normally) {
                continue;
            }

            entity.check_despawn();
            if entity.is_removed() {
                continue;
            }

            if entity.entity_type() != &vanilla_entities::PLAYER
                && !in_entity_ticking_range(ChunkPos::from_entity_pos(entity.position()))
            {
                continue;
            }

            if Self::is_valid_passenger_or_stop_riding(&entity) {
                continue;
            }

            // Vanilla deliberately has no same-tick de-duplication here. A relationship change
            // may make an entity tick once as a passenger and once from its later root-list slot.
            self.tick_non_passenger(&entity);
        }
    }

    fn ticking_entity_ids(&self) -> Vec<i32> {
        self.state.read().tick_list.snapshot_ids()
    }

    fn chunk_visibility(state: &ManagerState, chunk: ChunkPos) -> EntityVisibility {
        state
            .chunk_visibility
            .get(&chunk)
            .copied()
            .unwrap_or(EntityVisibility::Hidden)
    }

    fn effective_visibility(
        entry: &EntityEntry,
        chunk_visibility: EntityVisibility,
    ) -> EntityVisibility {
        if entry.entity.is_always_ticking() {
            return EntityVisibility::Ticking;
        }
        if entry.ownership == EntityOwnership::External {
            return EntityVisibility::Tracked;
        }
        chunk_visibility
    }

    fn lifecycle_visibility_for(
        entry: &EntityEntry,
        chunk_visibility: EntityVisibility,
    ) -> EntityVisibility {
        Self::effective_visibility(entry, chunk_visibility)
    }

    fn apply_entity_lifecycle_after_insert(
        state: &mut ManagerState,
        entity_id: i32,
    ) -> EntityLifecycleChanges {
        let Some(entry) = state.live_by_id.get(entity_id) else {
            return EntityLifecycleChanges::default();
        };
        let visibility =
            Self::lifecycle_visibility_for(entry, Self::chunk_visibility(state, entry.chunk));
        let entity = Arc::clone(&entry.entity);
        let should_tick = visibility.is_ticking();

        let mut lifecycle = EntityLifecycleChanges::default();
        if visibility.is_accessible() {
            lifecycle.tracking_started.push(Arc::clone(&entity));
        }
        if should_tick && state.tick_list.add(&entity) {
            lifecycle.ticking_started.push(entity);
        }
        lifecycle
    }

    fn apply_chunk_visibility_change(
        state: &mut ManagerState,
        chunk: ChunkPos,
        previous: EntityVisibility,
        new: EntityVisibility,
    ) -> EntityLifecycleChanges {
        let entity_ids = Self::entity_ids_in_chunk_order(state, chunk);
        let mut lifecycle = EntityLifecycleChanges::default();

        for entity_id in entity_ids {
            let Some(entry) = state.live_by_id.get_mut(entity_id) else {
                continue;
            };

            entry.accessible = entry.ownership == EntityOwnership::External || new.is_accessible();

            if entry.ownership != EntityOwnership::ManagerOwned {
                continue;
            }

            let old_visibility = Self::lifecycle_visibility_for(entry, previous);
            let new_visibility = Self::lifecycle_visibility_for(entry, new);
            if old_visibility == new_visibility {
                continue;
            }

            let entity = Arc::clone(&entry.entity);
            if old_visibility.is_ticking()
                && !new_visibility.is_ticking()
                && state.tick_list.remove(entity_id).is_some()
            {
                lifecycle.ticking_stopped.push(Arc::clone(&entity));
            }

            if old_visibility.is_accessible() && !new_visibility.is_accessible() {
                state.accessible_order.remove(entity_id);
                lifecycle.tracking_stopped.push(Arc::clone(&entity));
            } else if !old_visibility.is_accessible() && new_visibility.is_accessible() {
                state.accessible_order.insert(entity_id);
                lifecycle.tracking_started.push(Arc::clone(&entity));
            }

            if !old_visibility.is_ticking()
                && new_visibility.is_ticking()
                && state.tick_list.add(&entity)
            {
                lifecycle.ticking_started.push(entity);
            }
        }

        lifecycle
    }

    fn is_entity_frozen_by_tick_rate(entity: &dyn Entity, runs_normally: bool) -> bool {
        !runs_normally
            && entity.entity_type() != &vanilla_entities::PLAYER
            && entity.count_player_passengers() == 0
    }

    fn has_pending_world_change_in_vehicle_chain(entity: &SharedEntity) -> bool {
        if entity.is_world_change_pending() {
            return true;
        }

        let Some(mut vehicle) = entity.vehicle() else {
            return false;
        };

        let mut visited = VehicleChain::new();
        visited.push(entity.id());
        loop {
            assert!(
                !visited.contains(&vehicle.id()),
                "cyclic passenger relationship involving entity {}",
                entity.id()
            );
            visited.push(vehicle.id());
            if vehicle.is_world_change_pending() {
                return true;
            }
            let Some(current) = vehicle.vehicle() else {
                return false;
            };
            vehicle = current;
        }
    }

    fn is_accessible(state: &ManagerState, entry: &EntityEntry) -> bool {
        Self::is_accessible_at(state, entry.ownership, entry.chunk)
    }

    fn is_accessible_at(state: &ManagerState, ownership: EntityOwnership, chunk: ChunkPos) -> bool {
        ownership == EntityOwnership::External
            || Self::chunk_visibility(state, chunk).is_accessible()
    }

    fn is_valid_passenger_or_stop_riding(entity: &SharedEntity) -> bool {
        let Some(vehicle) = entity.vehicle() else {
            return false;
        };

        if !vehicle.is_removed() && vehicle.has_passenger(entity.as_ref()) {
            Self::assert_acyclic_vehicle_chain(entity);
            return true;
        }

        entity.stop_riding();
        false
    }

    fn assert_acyclic_vehicle_chain(entity: &SharedEntity) {
        let mut visited = VehicleChain::new();
        visited.push(entity.id());

        let mut vehicle = entity.vehicle();
        while let Some(current) = vehicle {
            assert!(
                !visited.contains(&current.id()),
                "cyclic passenger relationship involving entity {}",
                entity.id()
            );
            visited.push(current.id());
            vehicle = current.vehicle();
        }
    }

    fn tick_non_passenger(&self, entity: &SharedEntity) {
        snapshot_old_pos_and_rot_for_tick(entity.as_ref());
        entity.advance_tick_count();
        entity.tick();
        self.tick_vehicle_passengers(entity.as_ref());
    }

    fn tick_vehicle_passengers(&self, vehicle: &dyn Entity) {
        tick_vehicle_passengers_if(vehicle, &mut |entity| self.can_tick_entity_now(entity.id()));
    }

    fn can_tick_entity_now(&self, entity_id: i32) -> bool {
        let state = self.state.read();
        let Some(entry) = state.live_by_id.get(entity_id) else {
            return false;
        };
        Self::can_tick_entry(&state, entity_id, entry)
    }

    fn tickable_entity(&self, entity_id: i32) -> Option<SharedEntity> {
        let state = self.state.read();
        let entry = state.live_by_id.get(entity_id)?;
        Self::can_tick_entry(&state, entity_id, entry).then(|| Arc::clone(&entry.entity))
    }

    fn can_tick_entry(state: &ManagerState, entity_id: i32, entry: &EntityEntry) -> bool {
        if Self::has_pending_world_change_in_vehicle_chain(&entry.entity) {
            return false;
        }

        let in_tick_list = state.tick_list.contains(entity_id);
        match entry.ownership {
            EntityOwnership::External => {
                entry.entity.entity_type() == &vanilla_entities::PLAYER || in_tick_list
            }
            EntityOwnership::ManagerOwned => in_tick_list,
        }
    }

    fn insert_live_entry(state: &mut ManagerState, mut entry: EntityEntry) {
        let entity_id = entry.entity.id();
        entry.bounding_box = entry.entity.bounding_box();
        entry.spatial_cells = EntitySpatialCellBounds::from_aabb(&entry.bounding_box).cells();
        let is_accessible = Self::is_accessible_at(state, entry.ownership, entry.chunk);
        entry.accessible = is_accessible;
        assert!(
            !state.live_by_id.contains_key(entity_id),
            "entity id {entity_id} is already registered in the world entity manager"
        );
        assert!(
            state.live_by_uuid.insert(entry.uuid, entity_id).is_none(),
            "entity uuid {} is already registered in the world entity manager",
            entry.uuid
        );
        entry.query_order = EntityQueryOrder {
            section: PackedSectionPos::from(entry.section),
            insertion: Self::next_section_order(state),
        };

        state
            .by_section
            .entry(PackedSectionPos::from(entry.section))
            .or_default()
            .insert(entity_id);
        state
            .by_chunk
            .entry(entry.chunk)
            .or_default()
            .insert(entity_id);
        if entry.ownership == EntityOwnership::ManagerOwned
            && Self::chunk_visibility(state, entry.chunk) == EntityVisibility::Hidden
        {
            state.chunks_to_unload.insert(entry.chunk);
        }
        let hard_collision_relevant = entry.hard_collision_relevant;
        let entity_slot = state.live_by_id.insert(entity_id, entry);
        Self::insert_into_spatial_indexes(state, entity_slot, hard_collision_relevant, None);

        if is_accessible {
            state.accessible_order.insert(entity_id);
        }
    }

    fn push_saveable_entity(
        result: &mut Vec<SharedEntity>,
        seen_ids: &mut FxHashSet<i32>,
        seen_uuids: &mut FxHashSet<Uuid>,
        entry: &EntityEntry,
    ) {
        if !entry.should_save() || !seen_ids.insert(entry.entity.id()) {
            return;
        }
        assert!(
            seen_uuids.insert(entry.uuid),
            "duplicate saveable entity uuid {} in world entity manager",
            entry.uuid
        );
        result.push(Arc::clone(&entry.entity));
    }

    fn remove_live_entry(state: &mut ManagerState, entity_id: i32) -> Option<EntityEntry> {
        let (entity_slot, entry) = state.live_by_id.remove(entity_id)?;
        state.tick_list.remove(entity_id);
        state.live_by_uuid.remove(&entry.uuid);
        state.accessible_order.remove(entity_id);
        Self::remove_from_section(state, entry.section, entity_id);
        Self::remove_from_spatial_indexes(
            state,
            &entry.spatial_cells,
            entity_slot,
            entry.hard_collision_relevant,
            None,
        );

        Self::remove_from_chunk(state, entry.chunk, entity_id);

        Some(entry)
    }

    fn next_section_order(state: &mut ManagerState) -> u64 {
        assert!(
            state.next_section_order < u64::MAX,
            "entity section insertion order exhausted"
        );

        let order = state.next_section_order;
        state.next_section_order += 1;

        order
    }

    /// Indexes `entity_slot` in every spatial index it belongs to, skipping cells inside `retained`.
    fn insert_into_spatial_indexes(
        state: &mut ManagerState,
        entity_slot: EntitySlot,
        hard_collision_relevant: bool,
        retained: Option<EntitySpatialCellBounds>,
    ) {
        Self::insert_into_spatial_cells(
            state,
            entity_slot,
            EntityCollisionCandidates::All,
            retained,
        );

        if hard_collision_relevant {
            Self::insert_into_spatial_cells(
                state,
                entity_slot,
                EntityCollisionCandidates::HardCollisionRelevant,
                retained,
            );
        }
    }

    /// Removes `entity_slot` from every spatial index it belongs to, keeping cells inside `retained`.
    fn remove_from_spatial_indexes(
        state: &mut ManagerState,
        cells: &[EntitySpatialCell],
        entity_slot: EntitySlot,
        hard_collision_relevant: bool,
        retained: Option<EntitySpatialCellBounds>,
    ) {
        Self::remove_from_spatial_cells(
            state,
            cells,
            entity_slot,
            EntityCollisionCandidates::All,
            retained,
        );

        if hard_collision_relevant {
            Self::remove_from_spatial_cells(
                state,
                cells,
                entity_slot,
                EntityCollisionCandidates::HardCollisionRelevant,
                retained,
            );
        }
    }

    fn insert_into_spatial_cells(
        state: &mut ManagerState,
        entity_slot: EntitySlot,
        candidates: EntityCollisionCandidates,
        retained_bounds: Option<EntitySpatialCellBounds>,
    ) {
        match retained_bounds {
            Some(bounds) => {
                Self::insert_into_spatial_cells_matching(state, entity_slot, candidates, |cell| {
                    !bounds.contains(cell)
                });
            }
            None => {
                Self::insert_into_spatial_cells_matching(state, entity_slot, candidates, |_| true);
            }
        }
    }

    fn insert_into_spatial_cells_matching(
        state: &mut ManagerState,
        entity_slot: EntitySlot,
        candidates: EntityCollisionCandidates,
        accept_cell: impl Fn(EntitySpatialCell) -> bool,
    ) {
        let entry = state.live_by_id.entry(entity_slot);
        let query_order = entry.query_order;
        let spatial_index = match candidates {
            EntityCollisionCandidates::All => &mut state.by_spatial_cell,
            EntityCollisionCandidates::HardCollisionRelevant => &mut state.by_hard_collision_cell,
        };

        for cell in &entry.spatial_cells {
            if !accept_cell(*cell) {
                continue;
            }

            let entries = spatial_index.entry(*cell).or_default();
            let insertion_index = entries
                .entities
                .partition_point(|slot| state.live_by_id.entry(*slot).query_order < query_order);
            entries.entities.insert(insertion_index, entity_slot);
        }
    }

    fn remove_from_spatial_cells(
        state: &mut ManagerState,
        cells: &[EntitySpatialCell],
        entity_slot: EntitySlot,
        candidates: EntityCollisionCandidates,
        retained_bounds: Option<EntitySpatialCellBounds>,
    ) {
        match retained_bounds {
            Some(bounds) => Self::remove_from_spatial_cells_matching(
                state,
                cells,
                entity_slot,
                candidates,
                |cell| !bounds.contains(cell),
            ),
            None => Self::remove_from_spatial_cells_matching(
                state,
                cells,
                entity_slot,
                candidates,
                |_| true,
            ),
        }
    }

    fn remove_from_spatial_cells_matching(
        state: &mut ManagerState,
        cells: &[EntitySpatialCell],
        entity_slot: EntitySlot,
        candidates: EntityCollisionCandidates,
        accept_cell: impl Fn(EntitySpatialCell) -> bool,
    ) {
        let spatial_index = match candidates {
            EntityCollisionCandidates::All => &mut state.by_spatial_cell,
            EntityCollisionCandidates::HardCollisionRelevant => &mut state.by_hard_collision_cell,
        };

        for cell in cells {
            if !accept_cell(*cell) {
                continue;
            }

            let remove_cell = if let Some(entries) = spatial_index.get_mut(cell) {
                if let Some(index) = entries
                    .entities
                    .iter()
                    .position(|slot| *slot == entity_slot)
                {
                    entries.entities.remove(index);
                }

                entries.entities.is_empty()
            } else {
                false
            };

            if remove_cell {
                spatial_index.remove(cell);
            }
        }
    }

    fn remove_from_section(state: &mut ManagerState, section: SectionPos, entity_id: i32) {
        let packed = PackedSectionPos::from(section);
        let remove_section = if let Some(entity_ids) = state.by_section.get_mut(&packed) {
            entity_ids.remove(entity_id);
            entity_ids.is_empty()
        } else {
            false
        };
        if remove_section {
            state.by_section.remove(&packed);
        }
    }

    fn remove_from_chunk(state: &mut ManagerState, chunk: ChunkPos, entity_id: i32) {
        let remove_chunk = if let Some(entity_ids) = state.by_chunk.get_mut(&chunk) {
            entity_ids.remove(&entity_id);
            entity_ids.is_empty()
        } else {
            false
        };
        if remove_chunk {
            state.by_chunk.remove(&chunk);
        }
    }
}

impl Default for WorldEntityManager {
    fn default() -> Self {
        Self::new()
    }
}

mod entries;
mod spatial_query;

#[cfg(feature = "benchmark-support")]
pub mod benchmark_support;

#[cfg(test)]
mod tests;
