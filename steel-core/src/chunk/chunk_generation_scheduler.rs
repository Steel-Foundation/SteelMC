//! Reactive 4-ring DAG chunk generation scheduler with flat 32x32 region tiles
//! and pull-based persistent Rayon workers.

use std::{
    collections::BTreeSet,
    io, iter,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use rustc_hash::FxHashMap;
use tokio_util::task::task_tracker::TaskTrackerToken;

use steel_utils::{ChunkPos, locks::SyncMutex};

use crate::chunk::{
    chunk_holder::{ChunkHolder, ChunkSaveDependency},
    chunk_holder_cache::ChunkHolderCache,
    chunk_map::ChunkMap,
    chunk_pyramid::GENERATION_PYRAMID,
    chunk_ticket_manager::ChunkTicketLevel,
    light::{LIGHT_CACHE_RADIUS, LightWorkWindowGate, LightWorkWindowReservation},
    status::ChunkStatus,
};

const TILE_SIZE: i32 = 32;
const TILE_LEN: usize = (TILE_SIZE * TILE_SIZE) as usize;

const SS_R8_RADIUS: i32 = 8;
const SS_R8_THRESHOLD: u16 = ((SS_R8_RADIUS * 2 + 1) * (SS_R8_RADIUS * 2 + 1)) as u16;
const RING_R1_RADIUS: i32 = 1;
const RING_R1_THRESHOLD: u8 = ((RING_R1_RADIUS * 2 + 1) * (RING_R1_RADIUS * 2 + 1)) as u8;

const FEATURES_COLOR_PERIOD: i32 = 3;
const LIGHT_COLOR_PERIOD: i32 = 5;

const RING_SS_R8: u8 = 1 << 0;
const RING_BIOMES_R1: u8 = 1 << 1;
const RING_TERRAIN_R1: u8 = 1 << 2;
const RING_INIT_LIGHT_R1: u8 = 1 << 3;

const MAX_LOAD_ERROR_RADIUS: i32 = GENERATION_PYRAMID
    .get_step_to(ChunkStatus::Full)
    .accumulated_dependencies
    .get_radius_of(ChunkStatus::Empty) as i32;

const MAX_STRUCTURE_REFERENCE_RADIUS: u8 = SS_R8_RADIUS as u8;

type TileCoord = (i32, i32);

#[inline]
const fn tile_coord(x: i32, z: i32) -> TileCoord {
    (x.div_euclid(TILE_SIZE), z.div_euclid(TILE_SIZE))
}

#[inline]
const fn local_index(x: i32, z: i32) -> usize {
    let lx = x.rem_euclid(TILE_SIZE) as usize;
    let lz = z.rem_euclid(TILE_SIZE) as usize;
    lz * (TILE_SIZE as usize) + lx
}

#[inline]
const fn ring_mask_for_status(status: Option<ChunkStatus>) -> u8 {
    match status {
        None | Some(ChunkStatus::Empty) => 0,
        Some(ChunkStatus::StructureStarts | ChunkStatus::StructureReferences) => RING_SS_R8,
        Some(ChunkStatus::Biomes) => RING_SS_R8 | RING_BIOMES_R1,
        Some(ChunkStatus::Terrain | ChunkStatus::Features) => {
            RING_SS_R8 | RING_BIOMES_R1 | RING_TERRAIN_R1
        }
        Some(
            ChunkStatus::InitializeLight
            | ChunkStatus::Light
            | ChunkStatus::Spawn
            | ChunkStatus::Full,
        ) => RING_SS_R8 | RING_BIOMES_R1 | RING_TERRAIN_R1 | RING_INIT_LIGHT_R1,
    }
}

#[inline]
const fn spatial_color(pos: ChunkPos, status: ChunkStatus) -> u8 {
    match status {
        ChunkStatus::Features => {
            (pos.0.x.rem_euclid(FEATURES_COLOR_PERIOD) * FEATURES_COLOR_PERIOD
                + pos.0.y.rem_euclid(FEATURES_COLOR_PERIOD)) as u8
        }
        ChunkStatus::Light => {
            (pos.0.x.rem_euclid(LIGHT_COLOR_PERIOD) * LIGHT_COLOR_PERIOD
                + pos.0.y.rem_euclid(LIGHT_COLOR_PERIOD)) as u8
        }
        _ => 0,
    }
}

#[inline]
const fn step_depends_on_ring(status: ChunkStatus, ring_bit: u8) -> bool {
    match status {
        ChunkStatus::StructureReferences | ChunkStatus::Biomes => ring_bit == RING_SS_R8,
        ChunkStatus::Terrain => ring_bit == RING_SS_R8 || ring_bit == RING_BIOMES_R1,
        ChunkStatus::Features => ring_bit == RING_SS_R8 || ring_bit == RING_TERRAIN_R1,
        ChunkStatus::Light => ring_bit == RING_INIT_LIGHT_R1,
        ChunkStatus::Spawn => ring_bit == RING_BIOMES_R1,
        ChunkStatus::Empty
        | ChunkStatus::StructureStarts
        | ChunkStatus::InitializeLight
        | ChunkStatus::Full => false,
    }
}

/// Priority ordering for runnable generation steps.
///
/// Orders player simulation chunks first, then deeper statuses (`Full` down to `Empty`)
/// so border halos complete before spawning new lower-status work, then load level, then
/// spatial checkerboard phase so concurrent `Features`/`Light` jobs avoid section contention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ReadyStep {
    simulation_bucket: u8,
    simulation_level: ChunkTicketLevel,
    status_desc: u8,
    load_level: ChunkTicketLevel,
    spatial_color: u8,
    pos_x: i32,
    pos_z: i32,
    status_index: u8,
}

impl ReadyStep {
    pub(crate) const fn new(
        pos: ChunkPos,
        status: ChunkStatus,
        load_level: Option<ChunkTicketLevel>,
        simulation_level: Option<ChunkTicketLevel>,
    ) -> Self {
        let simulation_bucket = if simulation_level.is_some() { 0 } else { 1 };
        let status_index = status.get_index() as u8;
        let status_desc = (ChunkStatus::Full.get_index() as u8) - status_index;
        Self {
            simulation_bucket,
            simulation_level: match simulation_level {
                Some(level) => level,
                None => ChunkTicketLevel::MAX,
            },
            status_desc,
            load_level: match load_level {
                Some(level) => level,
                None => ChunkTicketLevel::MAX,
            },
            spatial_color: spatial_color(pos, status),
            pos_x: pos.0.x,
            pos_z: pos.0.y,
            status_index,
        }
    }

    #[inline]
    const fn pos(self) -> ChunkPos {
        ChunkPos::new(self.pos_x, self.pos_z)
    }

    #[inline]
    fn status(self) -> ChunkStatus {
        ChunkStatus::from_index(usize::from(self.status_index))
            .expect("ReadyStep always stores a valid ChunkStatus index")
    }
}

struct ChunkNode {
    holder: Arc<ChunkHolder>,
    target_status: ChunkStatus,
    published_status: Option<ChunkStatus>,
    contributed_rings: u8,
    in_flight: bool,
    queued: Option<ReadyStep>,
    pending_save_dependency: Option<ChunkSaveDependency>,
    load_error: Option<Arc<io::Error>>,
}

impl ChunkNode {
    fn next_runnable_status(&self) -> Option<ChunkStatus> {
        if self.in_flight || self.load_error.is_some() {
            return None;
        }
        let next = match self.published_status {
            None => ChunkStatus::Empty,
            Some(current) => current.next()?,
        };
        if next > self.target_status || self.holder.is_status_disallowed(next) {
            return None;
        }
        Some(next)
    }

    fn has_unfinished_work(&self) -> bool {
        self.load_error.is_none()
            && self
                .published_status
                .is_none_or(|published| published < self.target_status)
    }

    fn sync_pending_save_dependency(&mut self, stopped: bool) {
        let should_hold = !stopped && self.has_unfinished_work();
        match (should_hold, self.pending_save_dependency.is_some()) {
            (true, false) => {
                self.pending_save_dependency = Some(self.holder.add_save_dependency());
            }
            (false, true) => {
                self.pending_save_dependency = None;
            }
            _ => {}
        }
    }
}

struct RegionTile {
    nodes: Box<[Option<ChunkNode>]>,
    ss_r8: [u16; TILE_LEN],
    biomes_r1: [u8; TILE_LEN],
    terrain_r1: [u8; TILE_LEN],
    init_light_r1: [u8; TILE_LEN],
    active_count: u16,
    ring_refcount: u32,
}

impl RegionTile {
    fn new_boxed() -> Box<Self> {
        let nodes = iter::repeat_with(|| None).take(TILE_LEN).collect();
        Box::new(Self {
            nodes,
            ss_r8: [0; TILE_LEN],
            biomes_r1: [0; TILE_LEN],
            terrain_r1: [0; TILE_LEN],
            init_light_r1: [0; TILE_LEN],
            active_count: 0,
            ring_refcount: 0,
        })
    }

    #[inline]
    const fn is_empty(&self) -> bool {
        self.active_count == 0 && self.ring_refcount == 0
    }

    #[inline]
    const fn dependencies_satisfied(&self, idx: usize, status: ChunkStatus) -> bool {
        match status {
            ChunkStatus::Empty
            | ChunkStatus::StructureStarts
            | ChunkStatus::InitializeLight
            | ChunkStatus::Full => true,
            ChunkStatus::StructureReferences | ChunkStatus::Biomes => {
                self.ss_r8[idx] == SS_R8_THRESHOLD
            }
            ChunkStatus::Terrain => {
                self.ss_r8[idx] == SS_R8_THRESHOLD && self.biomes_r1[idx] == RING_R1_THRESHOLD
            }
            ChunkStatus::Features => {
                self.ss_r8[idx] == SS_R8_THRESHOLD && self.terrain_r1[idx] == RING_R1_THRESHOLD
            }
            ChunkStatus::Light => self.init_light_r1[idx] == RING_R1_THRESHOLD,
            ChunkStatus::Spawn => self.biomes_r1[idx] == RING_R1_THRESHOLD,
        }
    }
}

/// One dispatched unit of work popped by a persistent Rayon worker.
pub(crate) struct DispatchedJob {
    pub(crate) pos: ChunkPos,
    pub(crate) status: ChunkStatus,
    pub(crate) target_status: ChunkStatus,
    pub(crate) holder: Arc<ChunkHolder>,
    pub(crate) cache: Arc<ChunkHolderCache>,
    pub(crate) _center_save_dependency: ChunkSaveDependency,
    pub(crate) light_reservation: Option<LightWorkWindowReservation>,
}

struct DagState {
    tiles: FxHashMap<TileCoord, Box<RegionTile>>,
    ready: BTreeSet<ReadyStep>,
    ready_light: BTreeSet<ReadyStep>,
    active_workers: usize,
    stopped: bool,
    failed_empty_count: usize,
}

impl DagState {
    fn new() -> Self {
        Self {
            tiles: FxHashMap::default(),
            ready: BTreeSet::new(),
            ready_light: BTreeSet::new(),
            active_workers: 0,
            stopped: false,
            failed_empty_count: 0,
        }
    }

    fn remove_queued_step(
        ready: &mut BTreeSet<ReadyStep>,
        ready_light: &mut BTreeSet<ReadyStep>,
        node: &mut ChunkNode,
    ) {
        if let Some(step) = node.queued.take() {
            if step.status() == ChunkStatus::Light {
                ready_light.remove(&step);
            } else {
                ready.remove(&step);
            }
        }
    }

    fn enqueue_node_if_ready(
        tile: &mut RegionTile,
        idx: usize,
        pos: ChunkPos,
        ready: &mut BTreeSet<ReadyStep>,
        ready_light: &mut BTreeSet<ReadyStep>,
    ) {
        let Some(next_status) = tile.nodes[idx]
            .as_ref()
            .and_then(ChunkNode::next_runnable_status)
        else {
            return;
        };
        if !tile.dependencies_satisfied(idx, next_status) {
            return;
        }
        let Some(node) = tile.nodes[idx].as_mut() else {
            return;
        };
        if node.queued.is_some() {
            return;
        }
        let step = ReadyStep::new(
            pos,
            next_status,
            node.holder.load_level(),
            node.holder.simulation_level(),
        );
        if next_status == ChunkStatus::Light {
            ready_light.insert(step);
        } else {
            ready.insert(step);
        }
        node.queued = Some(step);
    }

    fn add_ring_contributions(&mut self, center: ChunkPos, added_mask: u8) {
        if added_mask & RING_SS_R8 != 0 {
            Self::increment_ring(
                &mut self.tiles,
                &mut self.ready,
                &mut self.ready_light,
                center,
                SS_R8_RADIUS,
                RING_SS_R8,
            );
        }
        if added_mask & RING_BIOMES_R1 != 0 {
            Self::increment_ring(
                &mut self.tiles,
                &mut self.ready,
                &mut self.ready_light,
                center,
                RING_R1_RADIUS,
                RING_BIOMES_R1,
            );
        }
        if added_mask & RING_TERRAIN_R1 != 0 {
            Self::increment_ring(
                &mut self.tiles,
                &mut self.ready,
                &mut self.ready_light,
                center,
                RING_R1_RADIUS,
                RING_TERRAIN_R1,
            );
        }
        if added_mask & RING_INIT_LIGHT_R1 != 0 {
            Self::increment_ring(
                &mut self.tiles,
                &mut self.ready,
                &mut self.ready_light,
                center,
                RING_R1_RADIUS,
                RING_INIT_LIGHT_R1,
            );
        }
    }

    fn increment_ring(
        tiles: &mut FxHashMap<TileCoord, Box<RegionTile>>,
        ready: &mut BTreeSet<ReadyStep>,
        ready_light: &mut BTreeSet<ReadyStep>,
        center: ChunkPos,
        radius: i32,
        ring_bit: u8,
    ) {
        let min_x = center.0.x - radius;
        let max_x = center.0.x + radius;
        let min_z = center.0.y - radius;
        let max_z = center.0.y + radius;

        for rz in min_z.div_euclid(TILE_SIZE)..=max_z.div_euclid(TILE_SIZE) {
            let tile_origin_z = rz * TILE_SIZE;
            let z0 = min_z.max(tile_origin_z);
            let z1 = max_z.min(tile_origin_z + TILE_SIZE - 1);
            let lz0 = (z0 - tile_origin_z) as usize;
            let lz1 = (z1 - tile_origin_z) as usize;

            for rx in min_x.div_euclid(TILE_SIZE)..=max_x.div_euclid(TILE_SIZE) {
                let tile_origin_x = rx * TILE_SIZE;
                let x0 = min_x.max(tile_origin_x);
                let x1 = max_x.min(tile_origin_x + TILE_SIZE - 1);
                let lx0 = (x0 - tile_origin_x) as usize;
                let lx1 = (x1 - tile_origin_x) as usize;

                let tile = tiles.entry((rx, rz)).or_insert_with(RegionTile::new_boxed);
                let cells_touched = ((lx1 - lx0 + 1) * (lz1 - lz0 + 1)) as u32;
                tile.ring_refcount += cells_touched;

                for lz in lz0..=lz1 {
                    let row = lz * (TILE_SIZE as usize);
                    let world_z = tile_origin_z + lz as i32;
                    for lx in lx0..=lx1 {
                        let idx = row + lx;
                        let hit_threshold = match ring_bit {
                            RING_SS_R8 => {
                                tile.ss_r8[idx] += 1;
                                tile.ss_r8[idx] == SS_R8_THRESHOLD
                            }
                            RING_BIOMES_R1 => {
                                tile.biomes_r1[idx] += 1;
                                tile.biomes_r1[idx] == RING_R1_THRESHOLD
                            }
                            RING_TERRAIN_R1 => {
                                tile.terrain_r1[idx] += 1;
                                tile.terrain_r1[idx] == RING_R1_THRESHOLD
                            }
                            RING_INIT_LIGHT_R1 => {
                                tile.init_light_r1[idx] += 1;
                                tile.init_light_r1[idx] == RING_R1_THRESHOLD
                            }
                            _ => false,
                        };
                        if hit_threshold && tile.nodes[idx].is_some() {
                            let world_x = tile_origin_x + lx as i32;
                            Self::enqueue_node_if_ready(
                                tile,
                                idx,
                                ChunkPos::new(world_x, world_z),
                                ready,
                                ready_light,
                            );
                        }
                    }
                }
            }
        }
    }

    fn remove_ring_contributions(&mut self, center: ChunkPos, removed_mask: u8) {
        if removed_mask & RING_SS_R8 != 0 {
            Self::decrement_ring(
                &mut self.tiles,
                &mut self.ready,
                &mut self.ready_light,
                center,
                SS_R8_RADIUS,
                RING_SS_R8,
            );
        }
        if removed_mask & RING_BIOMES_R1 != 0 {
            Self::decrement_ring(
                &mut self.tiles,
                &mut self.ready,
                &mut self.ready_light,
                center,
                RING_R1_RADIUS,
                RING_BIOMES_R1,
            );
        }
        if removed_mask & RING_TERRAIN_R1 != 0 {
            Self::decrement_ring(
                &mut self.tiles,
                &mut self.ready,
                &mut self.ready_light,
                center,
                RING_R1_RADIUS,
                RING_TERRAIN_R1,
            );
        }
        if removed_mask & RING_INIT_LIGHT_R1 != 0 {
            Self::decrement_ring(
                &mut self.tiles,
                &mut self.ready,
                &mut self.ready_light,
                center,
                RING_R1_RADIUS,
                RING_INIT_LIGHT_R1,
            );
        }
    }

    fn decrement_ring(
        tiles: &mut FxHashMap<TileCoord, Box<RegionTile>>,
        ready: &mut BTreeSet<ReadyStep>,
        ready_light: &mut BTreeSet<ReadyStep>,
        center: ChunkPos,
        radius: i32,
        ring_bit: u8,
    ) {
        let min_x = center.0.x - radius;
        let max_x = center.0.x + radius;
        let min_z = center.0.y - radius;
        let max_z = center.0.y + radius;

        for rz in min_z.div_euclid(TILE_SIZE)..=max_z.div_euclid(TILE_SIZE) {
            let tile_origin_z = rz * TILE_SIZE;
            let z0 = min_z.max(tile_origin_z);
            let z1 = max_z.min(tile_origin_z + TILE_SIZE - 1);
            let lz0 = (z0 - tile_origin_z) as usize;
            let lz1 = (z1 - tile_origin_z) as usize;

            for rx in min_x.div_euclid(TILE_SIZE)..=max_x.div_euclid(TILE_SIZE) {
                let tile_origin_x = rx * TILE_SIZE;
                let x0 = min_x.max(tile_origin_x);
                let x1 = max_x.min(tile_origin_x + TILE_SIZE - 1);
                let lx0 = (x0 - tile_origin_x) as usize;
                let lx1 = (x1 - tile_origin_x) as usize;

                let should_remove = {
                    let Some(tile) = tiles.get_mut(&(rx, rz)) else {
                        continue;
                    };
                    let cells_touched = ((lx1 - lx0 + 1) * (lz1 - lz0 + 1)) as u32;
                    debug_assert!(tile.ring_refcount >= cells_touched);
                    tile.ring_refcount = tile.ring_refcount.saturating_sub(cells_touched);

                    for lz in lz0..=lz1 {
                        let row = lz * (TILE_SIZE as usize);
                        for lx in lx0..=lx1 {
                            let idx = row + lx;
                            let dropped_below = match ring_bit {
                                RING_SS_R8 => {
                                    let was_full = tile.ss_r8[idx] == SS_R8_THRESHOLD;
                                    tile.ss_r8[idx] = tile.ss_r8[idx].saturating_sub(1);
                                    was_full
                                }
                                RING_BIOMES_R1 => {
                                    let was_full = tile.biomes_r1[idx] == RING_R1_THRESHOLD;
                                    tile.biomes_r1[idx] = tile.biomes_r1[idx].saturating_sub(1);
                                    was_full
                                }
                                RING_TERRAIN_R1 => {
                                    let was_full = tile.terrain_r1[idx] == RING_R1_THRESHOLD;
                                    tile.terrain_r1[idx] = tile.terrain_r1[idx].saturating_sub(1);
                                    was_full
                                }
                                RING_INIT_LIGHT_R1 => {
                                    let was_full = tile.init_light_r1[idx] == RING_R1_THRESHOLD;
                                    tile.init_light_r1[idx] =
                                        tile.init_light_r1[idx].saturating_sub(1);
                                    was_full
                                }
                                _ => false,
                            };
                            if dropped_below
                                && let Some(node) = tile.nodes[idx].as_mut()
                                && let Some(queued) = node.queued
                                && step_depends_on_ring(queued.status(), ring_bit)
                            {
                                Self::remove_queued_step(ready, ready_light, node);
                            }
                        }
                    }

                    tile.is_empty()
                };

                if should_remove {
                    tiles.remove(&(rx, rz));
                }
            }
        }
    }

    fn build_dense_pinned_cache(
        tiles: &FxHashMap<TileCoord, Box<RegionTile>>,
        center: ChunkPos,
        radius: i32,
    ) -> Option<Arc<ChunkHolderCache>> {
        let min_x = center.0.x - radius;
        let max_x = center.0.x + radius;
        let min_z = center.0.y - radius;
        let max_z = center.0.y + radius;
        let size = (radius * 2 + 1) as usize;
        let mut entries = Vec::with_capacity(size * size);

        for rz in min_z.div_euclid(TILE_SIZE)..=max_z.div_euclid(TILE_SIZE) {
            let tile_origin_z = rz * TILE_SIZE;
            let z0 = min_z.max(tile_origin_z);
            let z1 = max_z.min(tile_origin_z + TILE_SIZE - 1);
            let lz0 = (z0 - tile_origin_z) as usize;
            let lz1 = (z1 - tile_origin_z) as usize;

            // Radius <= 8 spans at most two X-tiles; look them up once per Z-band.
            let mut x_tiles: [Option<(&RegionTile, usize, usize)>; 2] = [None, None];
            let mut x_tile_count = 0usize;
            for rx in min_x.div_euclid(TILE_SIZE)..=max_x.div_euclid(TILE_SIZE) {
                let tile = tiles.get(&(rx, rz))?.as_ref();
                let tile_origin_x = rx * TILE_SIZE;
                let lx0 = (min_x.max(tile_origin_x) - tile_origin_x) as usize;
                let lx1 = (max_x.min(tile_origin_x + TILE_SIZE - 1) - tile_origin_x) as usize;
                x_tiles[x_tile_count] = Some((tile, lx0, lx1));
                x_tile_count += 1;
            }

            for lz in lz0..=lz1 {
                let row = lz * (TILE_SIZE as usize);
                for slot in x_tiles.iter().take(x_tile_count) {
                    let Some((tile, lx0, lx1)) = *slot else {
                        unreachable!();
                    };
                    for lx in lx0..=lx1 {
                        let node = tile.nodes[row + lx].as_ref()?;
                        entries.push(node.holder.add_save_dependency());
                    }
                }
            }
        }

        Some(Arc::new(ChunkHolderCache::from_pinned(
            center.0.x, center.0.y, radius, entries,
        )))
    }

    fn build_sparse_pinned_cache(
        tiles: &FxHashMap<TileCoord, Box<RegionTile>>,
        center: ChunkPos,
        radius: i32,
    ) -> Arc<ChunkHolderCache> {
        let min_x = center.0.x - radius;
        let max_x = center.0.x + radius;
        let min_z = center.0.y - radius;
        let max_z = center.0.y + radius;
        let size = (radius * 2 + 1) as usize;
        let mut entries = Vec::with_capacity(size * size);

        for rz in min_z.div_euclid(TILE_SIZE)..=max_z.div_euclid(TILE_SIZE) {
            let tile_origin_z = rz * TILE_SIZE;
            let z0 = min_z.max(tile_origin_z);
            let z1 = max_z.min(tile_origin_z + TILE_SIZE - 1);
            let lz0 = (z0 - tile_origin_z) as usize;
            let lz1 = (z1 - tile_origin_z) as usize;

            let mut x_tiles: [Option<(Option<&RegionTile>, usize, usize)>; 2] = [None, None];
            let mut x_tile_count = 0usize;
            for rx in min_x.div_euclid(TILE_SIZE)..=max_x.div_euclid(TILE_SIZE) {
                let tile = tiles.get(&(rx, rz)).map(Box::as_ref);
                let tile_origin_x = rx * TILE_SIZE;
                let lx0 = (min_x.max(tile_origin_x) - tile_origin_x) as usize;
                let lx1 = (max_x.min(tile_origin_x + TILE_SIZE - 1) - tile_origin_x) as usize;
                x_tiles[x_tile_count] = Some((tile, lx0, lx1));
                x_tile_count += 1;
            }

            for lz in lz0..=lz1 {
                let row = lz * (TILE_SIZE as usize);
                for slot in x_tiles.iter().take(x_tile_count) {
                    let Some((tile, lx0, lx1)) = *slot else {
                        unreachable!();
                    };
                    if let Some(tile) = tile {
                        for lx in lx0..=lx1 {
                            entries.push(
                                tile.nodes[row + lx]
                                    .as_ref()
                                    .map(|node| node.holder.add_save_dependency()),
                            );
                        }
                    } else {
                        for _ in lx0..=lx1 {
                            entries.push(None);
                        }
                    }
                }
            }
        }

        Arc::new(ChunkHolderCache::from_pinned_sparse(
            center.0.x, center.0.y, radius, entries,
        ))
    }

    fn build_step_cache(
        tiles: &FxHashMap<TileCoord, Box<RegionTile>>,
        pos: ChunkPos,
        status: ChunkStatus,
        holder: &ChunkHolder,
    ) -> Option<Arc<ChunkHolderCache>> {
        match status {
            ChunkStatus::Empty
            | ChunkStatus::StructureStarts
            | ChunkStatus::Biomes
            | ChunkStatus::InitializeLight
            | ChunkStatus::Full => Some(ChunkHolderCache::empty()),
            ChunkStatus::StructureReferences => {
                Self::build_dense_pinned_cache(tiles, pos, SS_R8_RADIUS)
            }
            ChunkStatus::Terrain | ChunkStatus::Features => {
                let ref_radius =
                    holder
                        .try_chunk(ChunkStatus::StructureReferences)
                        .map_or(1, |chunk| {
                            i32::from(
                                chunk
                                    .max_structure_reference_radius()
                                    .clamp(1, MAX_STRUCTURE_REFERENCE_RADIUS),
                            )
                        });
                Self::build_dense_pinned_cache(tiles, pos, ref_radius)
            }
            ChunkStatus::Light => Some(Self::build_sparse_pinned_cache(
                tiles,
                pos,
                LIGHT_CACHE_RADIUS,
            )),
            ChunkStatus::Spawn => Self::build_dense_pinned_cache(tiles, pos, RING_R1_RADIUS),
        }
    }

    fn find_neighbor_load_error(
        &self,
        pos: ChunkPos,
        target_status: ChunkStatus,
    ) -> Option<Arc<io::Error>> {
        if self.failed_empty_count == 0 {
            return None;
        }
        let radius = GENERATION_PYRAMID
            .get_step_to(target_status)
            .accumulated_dependencies
            .get_radius_of(ChunkStatus::Empty) as i32;
        let min_x = pos.0.x - radius;
        let max_x = pos.0.x + radius;
        let min_z = pos.0.y - radius;
        let max_z = pos.0.y + radius;

        for rz in min_z.div_euclid(TILE_SIZE)..=max_z.div_euclid(TILE_SIZE) {
            let tile_min_z = rz * TILE_SIZE;
            let lz0 = (min_z.max(tile_min_z) - tile_min_z) as usize;
            let lz1 = (max_z.min(tile_min_z + TILE_SIZE - 1) - tile_min_z) as usize;
            for rx in min_x.div_euclid(TILE_SIZE)..=max_x.div_euclid(TILE_SIZE) {
                let Some(tile) = self.tiles.get(&(rx, rz)) else {
                    continue;
                };
                let tile_min_x = rx * TILE_SIZE;
                let lx0 = (min_x.max(tile_min_x) - tile_min_x) as usize;
                let lx1 = (max_x.min(tile_min_x + TILE_SIZE - 1) - tile_min_x) as usize;
                for lz in lz0..=lz1 {
                    let row = lz * (TILE_SIZE as usize);
                    for lx in lx0..=lx1 {
                        if let Some(node) = tile.nodes[row + lx].as_ref()
                            && let Some(error) = node.load_error.as_ref()
                        {
                            return Some(Arc::clone(error));
                        }
                    }
                }
            }
        }
        None
    }

    fn propagate_load_error_to_dependents(&self, failed_pos: ChunkPos, error: &Arc<io::Error>) {
        let min_x = failed_pos.0.x - MAX_LOAD_ERROR_RADIUS;
        let max_x = failed_pos.0.x + MAX_LOAD_ERROR_RADIUS;
        let min_z = failed_pos.0.y - MAX_LOAD_ERROR_RADIUS;
        let max_z = failed_pos.0.y + MAX_LOAD_ERROR_RADIUS;

        for rz in min_z.div_euclid(TILE_SIZE)..=max_z.div_euclid(TILE_SIZE) {
            let tile_min_z = rz * TILE_SIZE;
            let lz0 = (min_z.max(tile_min_z) - tile_min_z) as usize;
            let lz1 = (max_z.min(tile_min_z + TILE_SIZE - 1) - tile_min_z) as usize;
            for rx in min_x.div_euclid(TILE_SIZE)..=max_x.div_euclid(TILE_SIZE) {
                let Some(tile) = self.tiles.get(&(rx, rz)) else {
                    continue;
                };
                let tile_min_x = rx * TILE_SIZE;
                let lx0 = (min_x.max(tile_min_x) - tile_min_x) as usize;
                let lx1 = (max_x.min(tile_min_x + TILE_SIZE - 1) - tile_min_x) as usize;
                for lz in lz0..=lz1 {
                    let row = lz * (TILE_SIZE as usize);
                    let world_z = tile_min_z + lz as i32;
                    for lx in lx0..=lx1 {
                        let Some(node) = tile.nodes[row + lx].as_ref() else {
                            continue;
                        };
                        if !node.has_unfinished_work() {
                            continue;
                        }
                        let world_x = tile_min_x + lx as i32;
                        let distance = (world_x - failed_pos.0.x)
                            .abs()
                            .max((world_z - failed_pos.0.y).abs());
                        let required_radius = GENERATION_PYRAMID
                            .get_step_to(node.target_status)
                            .accumulated_dependencies
                            .get_radius_of(ChunkStatus::Empty)
                            as i32;
                        if distance <= required_radius {
                            node.holder.record_generation_load_error(Arc::clone(error));
                        }
                    }
                }
            }
        }
    }

    fn pop_next_job(&mut self, light_gate: &Arc<LightWorkWindowGate>) -> Option<DispatchedJob> {
        if self.stopped {
            return None;
        }

        // First try to claim the highest-priority non-overlapping Light job in one gate lock.
        if !self.ready_light.is_empty() {
            let mut stale_light = Vec::new();
            let reserved = light_gate.try_reserve_first(|active_centers| {
                for &candidate in &self.ready_light {
                    let pos = candidate.pos();
                    if active_centers
                        .iter()
                        .any(|&active| LightWorkWindowGate::windows_overlap(pos, active))
                    {
                        continue;
                    }
                    let tc = tile_coord(pos.0.x, pos.0.y);
                    let idx = local_index(pos.0.x, pos.0.y);
                    let is_valid = self.tiles.get(&tc).is_some_and(|tile| {
                        tile.nodes[idx].as_ref().is_some_and(|node| {
                            node.next_runnable_status() == Some(ChunkStatus::Light)
                                && tile.dependencies_satisfied(idx, ChunkStatus::Light)
                        })
                    });
                    if is_valid {
                        return Some((pos, candidate));
                    }
                    stale_light.push(candidate);
                }
                None
            });

            for stale in stale_light {
                self.ready_light.remove(&stale);
            }

            if let Some((reservation, step)) = reserved {
                self.ready_light.remove(&step);
                let pos = step.pos();
                let tc = tile_coord(pos.0.x, pos.0.y);
                let idx = local_index(pos.0.x, pos.0.y);
                if let Some(job) =
                    self.claim_node_job(tc, idx, pos, ChunkStatus::Light, Some(reservation))
                {
                    return Some(job);
                }
            }
        }

        // Otherwise pop from the general ready queue.
        while let Some(step) = self.ready.pop_first() {
            let pos = step.pos();
            let status = step.status();
            let tc = tile_coord(pos.0.x, pos.0.y);
            let idx = local_index(pos.0.x, pos.0.y);
            if let Some(job) = self.claim_node_job(tc, idx, pos, status, None) {
                return Some(job);
            }
        }

        None
    }

    fn claim_node_job(
        &mut self,
        tc: TileCoord,
        idx: usize,
        pos: ChunkPos,
        status: ChunkStatus,
        light_reservation: Option<LightWorkWindowReservation>,
    ) -> Option<DispatchedJob> {
        let (holder, target_status) = {
            let tile = self.tiles.get_mut(&tc)?;
            let satisfied = tile.dependencies_satisfied(idx, status);
            let node = tile.nodes[idx].as_mut()?;
            node.queued = None;
            if !satisfied || node.next_runnable_status() != Some(status) {
                return None;
            }
            (Arc::clone(&node.holder), node.target_status)
        };

        let cache = Self::build_step_cache(&self.tiles, pos, status, &holder)?;
        let center_save_dependency = holder.add_save_dependency();
        if let Some(node) = self
            .tiles
            .get_mut(&tc)
            .and_then(|tile| tile.nodes[idx].as_mut())
        {
            node.in_flight = true;
        }

        Some(DispatchedJob {
            pos,
            status,
            target_status,
            holder,
            cache,
            _center_save_dependency: center_save_dependency,
            light_reservation,
        })
    }

    fn workers_to_spawn(&mut self, max_workers: usize) -> usize {
        if self.stopped {
            return 0;
        }
        let available_work = self.ready.len() + self.ready_light.len();
        if available_work == 0 || self.active_workers >= max_workers {
            return 0;
        }
        let target_workers = available_work.min(max_workers);
        let to_spawn = target_workers.saturating_sub(self.active_workers);
        self.active_workers += to_spawn;
        to_spawn
    }
}

struct WorkerExitGuard<'a> {
    scheduler: &'a ChunkGenerationScheduler,
    _token: TaskTrackerToken,
}

impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.scheduler.state.lock();
        state.active_workers = state.active_workers.saturating_sub(1);
    }
}

/// Reactive 4-ring DAG scheduler driving chunk generation across persistent Rayon workers.
pub(crate) struct ChunkGenerationScheduler {
    state: SyncMutex<DagState>,
    stopped: AtomicBool,
    ready_light_count: AtomicUsize,
}

impl ChunkGenerationScheduler {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            state: SyncMutex::new(DagState::new()),
            stopped: AtomicBool::new(false),
            ready_light_count: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn has_ready_light(&self) -> bool {
        self.ready_light_count.load(Ordering::Acquire) > 0
    }

    /// Registers an active holder or updates its target generation status.
    ///
    /// Returns `true` if the chunk still has unfinished work toward `target_status`.
    pub(crate) fn register_or_update_chunk(
        &self,
        pos: ChunkPos,
        holder: &Arc<ChunkHolder>,
        target_status: ChunkStatus,
    ) -> bool {
        let mut state = self.state.lock();
        let tc = tile_coord(pos.0.x, pos.0.y);
        let idx = local_index(pos.0.x, pos.0.y);
        let published = holder.published_status();
        let desired_mask = ring_mask_for_status(published);

        let (added_mask, needs_work, check_neighbor_error) = {
            let stopped = state.stopped;
            let DagState {
                tiles,
                ready,
                ready_light,
                failed_empty_count,
                ..
            } = &mut *state;
            let tile = tiles.entry(tc).or_insert_with(RegionTile::new_boxed);

            if let Some(node) = tile.nodes[idx].as_mut() {
                let raised_target = target_status > node.target_status;
                if raised_target && node.load_error.take().is_some() {
                    *failed_empty_count = failed_empty_count.saturating_sub(1);
                    node.holder.clear_generation_load_error();
                }
                node.target_status = target_status;
                if published > node.published_status {
                    node.published_status = published;
                }
                let added = desired_mask & !node.contributed_rings;
                node.contributed_rings |= added;
                node.sync_pending_save_dependency(stopped);
                DagState::remove_queued_step(ready, ready_light, node);
                let needs_work = node.has_unfinished_work();
                (added, needs_work, raised_target && needs_work)
            } else {
                let mut node = ChunkNode {
                    holder: Arc::clone(holder),
                    target_status,
                    published_status: published,
                    contributed_rings: desired_mask,
                    in_flight: false,
                    queued: None,
                    pending_save_dependency: None,
                    load_error: None,
                };
                node.sync_pending_save_dependency(stopped);
                let needs_work = node.has_unfinished_work();
                tile.nodes[idx] = Some(node);
                tile.active_count += 1;
                (desired_mask, needs_work, needs_work)
            }
        };

        if added_mask != 0 {
            state.add_ring_contributions(pos, added_mask);
        }

        if check_neighbor_error
            && let Some(error) = state.find_neighbor_load_error(pos, target_status)
        {
            holder.record_generation_load_error(error);
        }

        {
            let DagState {
                tiles,
                ready,
                ready_light,
                ..
            } = &mut *state;
            if let Some(tile) = tiles.get_mut(&tc) {
                DagState::enqueue_node_if_ready(tile, idx, pos, ready, ready_light);
            }
        }

        self.ready_light_count
            .store(state.ready_light.len(), Ordering::Release);
        needs_work
    }

    /// Refreshes the queued priority of an active chunk (e.g. after simulation level changes).
    pub(crate) fn refresh_priority(&self, pos: ChunkPos) {
        let mut state = self.state.lock();
        let tc = tile_coord(pos.0.x, pos.0.y);
        let idx = local_index(pos.0.x, pos.0.y);
        let DagState {
            tiles,
            ready,
            ready_light,
            ..
        } = &mut *state;
        let Some(tile) = tiles.get_mut(&tc) else {
            return;
        };
        if let Some(node) = tile.nodes[idx].as_mut()
            && node.queued.is_some()
        {
            DagState::remove_queued_step(ready, ready_light, node);
            DagState::enqueue_node_if_ready(tile, idx, pos, ready, ready_light);
            self.ready_light_count
                .store(ready_light.len(), Ordering::Release);
        }
    }

    /// Removes an unloading chunk from the DAG and subtracts its ring contributions.
    pub(crate) fn unregister_chunk(&self, pos: ChunkPos) {
        let mut state = self.state.lock();
        let tc = tile_coord(pos.0.x, pos.0.y);
        let idx = local_index(pos.0.x, pos.0.y);

        let removed_node = {
            let DagState {
                tiles,
                ready,
                ready_light,
                failed_empty_count,
                ..
            } = &mut *state;
            let Some(tile) = tiles.get_mut(&tc) else {
                return;
            };
            let Some(mut node) = tile.nodes[idx].take() else {
                return;
            };
            tile.active_count = tile.active_count.saturating_sub(1);
            DagState::remove_queued_step(ready, ready_light, &mut node);
            if node.load_error.is_some() {
                *failed_empty_count = failed_empty_count.saturating_sub(1);
            }
            if tile.is_empty() {
                tiles.remove(&tc);
            }
            node
        };

        let contributed = removed_node.contributed_rings;
        drop(removed_node);
        if contributed != 0 {
            state.remove_ring_contributions(pos, contributed);
        }
        self.ready_light_count
            .store(state.ready_light.len(), Ordering::Release);
    }

    /// Pauses background worker dispatch and releases pending (non-in-flight) save dependencies.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let mut state = self.state.lock();
        state.stopped = true;
        for tile in state.tiles.values_mut() {
            for node in tile.nodes.iter_mut().flatten() {
                node.pending_save_dependency = None;
            }
        }
    }

    /// Resumes background worker dispatch and wakes workers if runnable work is queued.
    pub(crate) fn start(&self, chunk_map: &Arc<ChunkMap>) {
        self.stopped.store(false, Ordering::Release);
        let spawn_count = {
            let mut state = self.state.lock();
            state.stopped = false;
            for tile in state.tiles.values_mut() {
                for node in tile.nodes.iter_mut().flatten() {
                    node.sync_pending_save_dependency(false);
                }
            }
            let max_workers = chunk_map.generation_pool.current_num_threads().max(1);
            state.workers_to_spawn(max_workers)
        };
        Self::spawn_workers(chunk_map, spawn_count);
    }

    /// Spawns persistent Rayon workers up to `generation_pool` thread count if work is ready.
    pub(crate) fn wake_workers(&self, chunk_map: &Arc<ChunkMap>) {
        if self.is_stopped() || chunk_map.cancel_token.is_cancelled() {
            return;
        }
        let max_workers = chunk_map.generation_pool.current_num_threads().max(1);
        let spawn_count = self.state.lock().workers_to_spawn(max_workers);
        Self::spawn_workers(chunk_map, spawn_count);
    }

    fn spawn_workers(chunk_map: &Arc<ChunkMap>, count: usize) {
        for _ in 0..count {
            let map = Arc::clone(chunk_map);
            let token = chunk_map.task_tracker.token();
            chunk_map.generation_pool.spawn(move || {
                map.generation_scheduler.worker_loop(&map, token);
            });
        }
    }

    fn worker_loop(&self, chunk_map: &Arc<ChunkMap>, token: TaskTrackerToken) {
        let _guard = WorkerExitGuard {
            scheduler: self,
            _token: token,
        };

        let mut current = self.pop_initial_job(chunk_map);
        while let Some(job) = current {
            if chunk_map.cancel_token.is_cancelled() {
                current = self.complete_cancelled_and_pop_next(chunk_map, job.pos);
                continue;
            }

            let outcome = self.execute_job(chunk_map, job);
            current = match outcome {
                JobOutcome::Published { pos, status } => {
                    self.complete_published_and_pop_next(chunk_map, pos, status)
                }
                JobOutcome::LoadError { pos, error } => {
                    self.complete_load_error_and_pop_next(chunk_map, pos, error)
                }
                JobOutcome::Cancelled { pos } => {
                    self.complete_cancelled_and_pop_next(chunk_map, pos)
                }
            };
        }
    }

    fn pop_initial_job(&self, chunk_map: &Arc<ChunkMap>) -> Option<DispatchedJob> {
        if self.is_stopped() || chunk_map.cancel_token.is_cancelled() {
            return None;
        }
        let light_gate = chunk_map.light_work_window_gate();
        let mut state = self.state.lock();
        let job = state.pop_next_job(&light_gate);
        self.ready_light_count
            .store(state.ready_light.len(), Ordering::Release);
        job
    }

    fn execute_job(&self, chunk_map: &Arc<ChunkMap>, job: DispatchedJob) -> JobOutcome {
        let DispatchedJob {
            pos,
            status,
            target_status,
            holder,
            cache,
            _center_save_dependency,
            light_reservation,
        } = job;

        let mut completed_status = if status == ChunkStatus::Empty {
            match holder.execute_empty_step_sync(chunk_map) {
                Ok(published) => published,
                Err(Some(error)) => return JobOutcome::LoadError { pos, error },
                Err(None) => return JobOutcome::Cancelled { pos },
            }
        } else {
            let step = GENERATION_PYRAMID.get_step_to(status);
            if !holder.execute_generated_step_sync(step, chunk_map, &cache) {
                return JobOutcome::Cancelled { pos };
            }
            status
        };

        // Release neighbor cache and light exclusion window immediately after the stage finishes
        // so adjacent chunks can proceed without waiting for fusion or scheduler handoff.
        drop(light_reservation);
        drop(cache);

        // Back-to-back zero-radius stage fusion keeps the chunk hot in L1/L2 cache and avoids
        // intermediate scheduler lock acquisitions for stages that contribute no new rings.
        let fused_next = match completed_status {
            ChunkStatus::Empty => Some(ChunkStatus::StructureStarts),
            ChunkStatus::Features => Some(ChunkStatus::InitializeLight),
            ChunkStatus::Spawn => Some(ChunkStatus::Full),
            _ => None,
        };
        if let Some(next_status) = fused_next
            && next_status <= target_status
            && !self.is_stopped()
            && !chunk_map.cancel_token.is_cancelled()
            && !holder.is_status_disallowed(next_status)
        {
            let empty_cache = ChunkHolderCache::empty();
            let step = GENERATION_PYRAMID.get_step_to(next_status);
            if holder.execute_generated_step_sync(step, chunk_map, &empty_cache) {
                completed_status = next_status;
            }
        }

        JobOutcome::Published {
            pos,
            status: completed_status,
        }
    }

    fn complete_published_and_pop_next(
        &self,
        chunk_map: &Arc<ChunkMap>,
        pos: ChunkPos,
        completed_status: ChunkStatus,
    ) -> Option<DispatchedJob> {
        let light_gate = chunk_map.light_work_window_gate();
        let max_workers = chunk_map.generation_pool.current_num_threads().max(1);

        let (next_job, spawn_count) = {
            let mut state = self.state.lock();
            let tc = tile_coord(pos.0.x, pos.0.y);
            let idx = local_index(pos.0.x, pos.0.y);

            let added_mask = {
                let stopped = state.stopped;
                if let Some(node) = state
                    .tiles
                    .get_mut(&tc)
                    .and_then(|tile| tile.nodes[idx].as_mut())
                {
                    node.in_flight = false;
                    let actual_published =
                        node.holder.published_status().max(Some(completed_status));
                    if actual_published > node.published_status {
                        node.published_status = actual_published;
                    }
                    let desired_mask = ring_mask_for_status(node.published_status);
                    let added = desired_mask & !node.contributed_rings;
                    node.contributed_rings |= added;
                    node.sync_pending_save_dependency(stopped);
                    added
                } else {
                    0
                }
            };

            if added_mask != 0 {
                state.add_ring_contributions(pos, added_mask);
            }

            // Fuse StructureReferences -> Biomes immediately on the same worker if eligible.
            let fused_job = if completed_status == ChunkStatus::StructureReferences
                && !state.stopped
                && !chunk_map.cancel_token.is_cancelled()
            {
                state.claim_node_job(tc, idx, pos, ChunkStatus::Biomes, None)
            } else {
                None
            };

            let next_job = if let Some(job) = fused_job {
                Some(job)
            } else {
                // Re-enqueue the completed node for its next status if dependencies are already met.
                {
                    let DagState {
                        tiles,
                        ready,
                        ready_light,
                        ..
                    } = &mut *state;
                    if let Some(tile) = tiles.get_mut(&tc) {
                        DagState::enqueue_node_if_ready(tile, idx, pos, ready, ready_light);
                    }
                }
                if chunk_map.cancel_token.is_cancelled() {
                    None
                } else {
                    state.pop_next_job(&light_gate)
                }
            };

            self.ready_light_count
                .store(state.ready_light.len(), Ordering::Release);
            let spawn_count = if chunk_map.cancel_token.is_cancelled() {
                0
            } else {
                state.workers_to_spawn(max_workers)
            };
            (next_job, spawn_count)
        };

        Self::spawn_workers(chunk_map, spawn_count);
        next_job
    }

    fn complete_load_error_and_pop_next(
        &self,
        chunk_map: &Arc<ChunkMap>,
        pos: ChunkPos,
        error: Arc<io::Error>,
    ) -> Option<DispatchedJob> {
        let light_gate = chunk_map.light_work_window_gate();
        let mut state = self.state.lock();
        let tc = tile_coord(pos.0.x, pos.0.y);
        let idx = local_index(pos.0.x, pos.0.y);

        {
            let DagState {
                tiles,
                failed_empty_count,
                ..
            } = &mut *state;
            if let Some(node) = tiles.get_mut(&tc).and_then(|tile| tile.nodes[idx].as_mut()) {
                node.in_flight = false;
                if node.load_error.is_none() {
                    *failed_empty_count += 1;
                }
                node.load_error = Some(Arc::clone(&error));
                node.pending_save_dependency = None;
                node.holder.record_generation_load_error(Arc::clone(&error));
            }
        }
        state.propagate_load_error_to_dependents(pos, &error);

        let next_job = if chunk_map.cancel_token.is_cancelled() {
            None
        } else {
            state.pop_next_job(&light_gate)
        };
        self.ready_light_count
            .store(state.ready_light.len(), Ordering::Release);
        next_job
    }

    fn complete_cancelled_and_pop_next(
        &self,
        chunk_map: &Arc<ChunkMap>,
        pos: ChunkPos,
    ) -> Option<DispatchedJob> {
        let light_gate = chunk_map.light_work_window_gate();
        let mut state = self.state.lock();
        let tc = tile_coord(pos.0.x, pos.0.y);
        let idx = local_index(pos.0.x, pos.0.y);

        let stopped = state.stopped;
        {
            let DagState {
                tiles,
                ready,
                ready_light,
                ..
            } = &mut *state;
            if let Some(tile) = tiles.get_mut(&tc) {
                if let Some(node) = tile.nodes[idx].as_mut() {
                    node.in_flight = false;
                    node.sync_pending_save_dependency(stopped);
                }
                DagState::enqueue_node_if_ready(tile, idx, pos, ready, ready_light);
            }
        }

        let next_job = if chunk_map.cancel_token.is_cancelled() {
            None
        } else {
            state.pop_next_job(&light_gate)
        };
        self.ready_light_count
            .store(state.ready_light.len(), Ordering::Release);
        next_job
    }

    #[cfg(test)]
    pub(crate) fn pop_next_job_for_test(
        &self,
        light_gate: &Arc<LightWorkWindowGate>,
    ) -> Option<DispatchedJob> {
        let mut state = self.state.lock();
        let was_stopped = state.stopped;
        state.stopped = false;
        let job = state.pop_next_job(light_gate);
        state.stopped = was_stopped;
        self.ready_light_count
            .store(state.ready_light.len(), Ordering::Release);
        job
    }

    #[cfg(test)]
    pub(crate) fn build_cache_for_test(
        &self,
        pos: ChunkPos,
        status: ChunkStatus,
        holder: &ChunkHolder,
    ) -> Option<Arc<ChunkHolderCache>> {
        let state = self.state.lock();
        DagState::build_step_cache(&state.tiles, pos, status, holder)
    }

    #[cfg(test)]
    pub(crate) fn tile_count_for_test(&self) -> usize {
        self.state.lock().tiles.len()
    }
}

enum JobOutcome {
    Published {
        pos: ChunkPos,
        status: ChunkStatus,
    },
    LoadError {
        pos: ChunkPos,
        error: Arc<io::Error>,
    },
    Cancelled {
        pos: ChunkPos,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_step_prefers_simulation_then_deeper_status_then_load_level() {
        let pos = ChunkPos::new(0, 0);
        let simulated_empty = ReadyStep::new(
            pos,
            ChunkStatus::Empty,
            Some(ChunkTicketLevel::for_full_chunk_radius(1)),
            Some(ChunkTicketLevel::for_full_chunk_radius(1)),
        );
        let non_sim_full = ReadyStep::new(
            pos,
            ChunkStatus::Full,
            Some(ChunkTicketLevel::for_full_chunk_radius(8)),
            None,
        );
        assert!(simulated_empty < non_sim_full);

        // Deeper halo status must preempt shallower target work to prevent priority inversion.
        let halo_biomes =
            ReadyStep::new(pos, ChunkStatus::Biomes, Some(ChunkTicketLevel::MAX), None);
        let target_empty = ReadyStep::new(
            pos,
            ChunkStatus::Empty,
            Some(ChunkTicketLevel::FULL_CHUNK),
            None,
        );
        assert!(halo_biomes < target_empty);

        let stronger_load = ReadyStep::new(
            pos,
            ChunkStatus::Terrain,
            Some(ChunkTicketLevel::for_full_chunk_radius(4)),
            None,
        );
        let weaker_load = ReadyStep::new(
            pos,
            ChunkStatus::Terrain,
            Some(ChunkTicketLevel::for_full_chunk_radius(1)),
            None,
        );
        assert!(stronger_load < weaker_load);
    }

    #[test]
    fn features_and_light_spatial_coloring_separates_neighbors() {
        let f00 = spatial_color(ChunkPos::new(0, 0), ChunkStatus::Features);
        let f10 = spatial_color(ChunkPos::new(1, 0), ChunkStatus::Features);
        let f01 = spatial_color(ChunkPos::new(0, 1), ChunkStatus::Features);
        let f30 = spatial_color(ChunkPos::new(3, 0), ChunkStatus::Features);
        assert_ne!(f00, f10);
        assert_ne!(f00, f01);
        assert_eq!(f00, f30);

        let l00 = spatial_color(ChunkPos::new(0, 0), ChunkStatus::Light);
        let l44 = spatial_color(ChunkPos::new(4, 4), ChunkStatus::Light);
        let l50 = spatial_color(ChunkPos::new(5, 0), ChunkStatus::Light);
        assert_ne!(l00, l44);
        assert_eq!(l00, l50);
    }

    #[test]
    fn full_generation_request_drives_all_stages_and_reclaims_tiles_on_unload() {
        use std::{thread, time::Duration};

        use crate::chunk::chunk_request::{ChunkRequestState, ChunkTicketKind};
        use crate::test_support::fresh_test_world;

        let fixture = fresh_test_world("dag_full_generation_roundtrip");
        let world = &fixture.world;
        let map = &world.chunk_map;

        let mut request = map.request_square(
            ChunkPos::new(0, 0),
            2,
            ChunkStatus::Full,
            ChunkTicketKind::Pregen,
        );

        let mut ready = false;
        for _ in 0..10_000 {
            map.advance_scheduling();
            if request.poll_incrementally() == ChunkRequestState::Ready {
                ready = true;
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(ready, "5x5 Full square must complete via the DAG scheduler");
        assert!(map.generation_scheduler.tile_count_for_test() > 0);

        request.cancel();
        map.advance_scheduling();
        assert_eq!(
            map.generation_scheduler.tile_count_for_test(),
            0,
            "unloading all requested chunks must reclaim every RegionTile"
        );

        map.stop_generation_refill_loop();
        map.task_tracker.close();
        map.chunk_runtime.block_on(map.task_tracker.wait());
    }
}
