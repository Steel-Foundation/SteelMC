use std::{io, iter, sync::Arc};

use steel_utils::ChunkPos;

use crate::chunk::{
    chunk_holder::{ChunkHolder, ChunkSaveDependency},
    chunk_pyramid::GENERATION_PYRAMID,
    chunk_ticket_manager::ChunkTicketLevel,
    status::ChunkStatus,
};

pub(super) const TILE_SIZE: i32 = 32;
pub(super) const TILE_LEN: usize = (TILE_SIZE * TILE_SIZE) as usize;

pub(super) const SS_R8_RADIUS: i32 = 8;
pub(super) const SS_R8_THRESHOLD: u16 = ((SS_R8_RADIUS * 2 + 1) * (SS_R8_RADIUS * 2 + 1)) as u16;
pub(super) const RING_R1_RADIUS: i32 = 1;
pub(super) const RING_R1_THRESHOLD: u8 =
    ((RING_R1_RADIUS * 2 + 1) * (RING_R1_RADIUS * 2 + 1)) as u8;

const FEATURES_COLOR_PERIOD: i32 = 3;
const LIGHT_COLOR_PERIOD: i32 = 5;

pub(super) const MAX_LOAD_ERROR_RADIUS: i32 = GENERATION_PYRAMID
    .get_step_to(ChunkStatus::Full)
    .accumulated_dependencies
    .get_radius_of(ChunkStatus::Empty) as i32;

pub(super) type TileCoord = (i32, i32);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Ring {
    StructureStarts,
    Biomes,
    Terrain,
    InitializeLight,
}

impl Ring {
    pub(super) const ALL: [Self; 4] = [
        Self::StructureStarts,
        Self::Biomes,
        Self::Terrain,
        Self::InitializeLight,
    ];

    #[inline]
    pub(super) const fn bit(self) -> u8 {
        match self {
            Self::StructureStarts => 1 << 0,
            Self::Biomes => 1 << 1,
            Self::Terrain => 1 << 2,
            Self::InitializeLight => 1 << 3,
        }
    }

    #[inline]
    pub(super) const fn radius(self) -> i32 {
        match self {
            Self::StructureStarts => SS_R8_RADIUS,
            Self::Biomes | Self::Terrain | Self::InitializeLight => RING_R1_RADIUS,
        }
    }

    #[inline]
    pub(super) const fn mask_for_status(status: Option<ChunkStatus>) -> u8 {
        const SS: u8 = Ring::StructureStarts.bit();
        const BIOMES: u8 = Ring::Biomes.bit();
        const TERRAIN: u8 = Ring::Terrain.bit();
        const INIT_LIGHT: u8 = Ring::InitializeLight.bit();

        match status {
            None | Some(ChunkStatus::Empty) => 0,
            Some(ChunkStatus::StructureStarts | ChunkStatus::StructureReferences) => SS,
            Some(ChunkStatus::Biomes) => SS | BIOMES,
            Some(ChunkStatus::Terrain | ChunkStatus::Features) => SS | BIOMES | TERRAIN,
            Some(
                ChunkStatus::InitializeLight
                | ChunkStatus::Light
                | ChunkStatus::Spawn
                | ChunkStatus::Full,
            ) => SS | BIOMES | TERRAIN | INIT_LIGHT,
        }
    }

    #[inline]
    pub(super) const fn step_depends_on(status: ChunkStatus, ring: Self) -> bool {
        match status {
            ChunkStatus::StructureReferences | ChunkStatus::Biomes => {
                matches!(ring, Self::StructureStarts)
            }
            ChunkStatus::Terrain => matches!(ring, Self::StructureStarts | Self::Biomes),
            ChunkStatus::Features => matches!(ring, Self::StructureStarts | Self::Terrain),
            ChunkStatus::Light => matches!(ring, Self::InitializeLight),
            ChunkStatus::Spawn => matches!(ring, Self::Biomes),
            ChunkStatus::Empty
            | ChunkStatus::StructureStarts
            | ChunkStatus::InitializeLight
            | ChunkStatus::Full => false,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct TileSlice {
    pub(super) coord: TileCoord,
    pub(super) origin_x: i32,
    pub(super) origin_z: i32,
    pub(super) lx0: usize,
    pub(super) lx1: usize,
    pub(super) lz0: usize,
    pub(super) lz1: usize,
}

impl TileSlice {
    #[inline]
    pub(super) const fn cell_count(self) -> u32 {
        ((self.lx1 - self.lx0 + 1) * (self.lz1 - self.lz0 + 1)) as u32
    }
}

pub(super) fn for_each_tile_slice(center: ChunkPos, radius: i32, mut f: impl FnMut(TileSlice)) {
    let min_x = center.0.x - radius;
    let max_x = center.0.x + radius;
    let min_z = center.0.y - radius;
    let max_z = center.0.y + radius;

    for rz in min_z.div_euclid(TILE_SIZE)..=max_z.div_euclid(TILE_SIZE) {
        let origin_z = rz * TILE_SIZE;
        let lz0 = (min_z.max(origin_z) - origin_z) as usize;
        let lz1 = (max_z.min(origin_z + TILE_SIZE - 1) - origin_z) as usize;

        for rx in min_x.div_euclid(TILE_SIZE)..=max_x.div_euclid(TILE_SIZE) {
            let origin_x = rx * TILE_SIZE;
            let lx0 = (min_x.max(origin_x) - origin_x) as usize;
            let lx1 = (max_x.min(origin_x + TILE_SIZE - 1) - origin_x) as usize;

            f(TileSlice {
                coord: (rx, rz),
                origin_x,
                origin_z,
                lx0,
                lx1,
                lz0,
                lz1,
            });
        }
    }
}

#[inline]
pub(super) const fn tile_coord(x: i32, z: i32) -> TileCoord {
    (x.div_euclid(TILE_SIZE), z.div_euclid(TILE_SIZE))
}

#[inline]
pub(super) const fn local_index(x: i32, z: i32) -> usize {
    let lx = x.rem_euclid(TILE_SIZE) as usize;
    let lz = z.rem_euclid(TILE_SIZE) as usize;
    lz * (TILE_SIZE as usize) + lx
}

#[inline]
pub(super) const fn spatial_color(pos: ChunkPos, status: ChunkStatus) -> u8 {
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
}

impl ReadyStep {
    const FULL_INDEX: u8 = ChunkStatus::Full.get_index() as u8;

    pub(crate) const fn new(
        pos: ChunkPos,
        status: ChunkStatus,
        load_level: Option<ChunkTicketLevel>,
        simulation_level: Option<ChunkTicketLevel>,
    ) -> Self {
        let simulation_bucket = if simulation_level.is_some() { 0 } else { 1 };
        let status_desc = Self::FULL_INDEX - (status.get_index() as u8);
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
        }
    }

    #[inline]
    pub(super) const fn pos(self) -> ChunkPos {
        ChunkPos::new(self.pos_x, self.pos_z)
    }

    #[inline]
    pub(super) fn status(self) -> ChunkStatus {
        ChunkStatus::from_index(usize::from(Self::FULL_INDEX - self.status_desc))
            .expect("ReadyStep always stores a valid ChunkStatus index")
    }
}

pub(super) struct ChunkNode {
    pub(super) holder: Arc<ChunkHolder>,
    pub(super) target_status: ChunkStatus,
    pub(super) published_status: Option<ChunkStatus>,
    pub(super) contributed_rings: u8,
    pub(super) in_flight_job: Option<u64>,
    pub(super) queued: Option<ReadyStep>,
    pub(super) pending_save_dependency: Option<ChunkSaveDependency>,
    pub(super) load_error: Option<Arc<io::Error>>,
}

impl ChunkNode {
    pub(super) fn next_runnable_status(&self) -> Option<ChunkStatus> {
        if self.in_flight_job.is_some() || self.load_error.is_some() {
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

    pub(super) fn has_unfinished_work(&self) -> bool {
        self.load_error.is_none()
            && self
                .published_status
                .is_none_or(|published| published < self.target_status)
    }

    pub(super) fn sync_pending_save_dependency(&mut self, stopped: bool) {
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

pub(super) struct RegionTile {
    nodes: Option<Box<[Option<ChunkNode>]>>,
    ss_r8: [u16; TILE_LEN],
    biomes_r1: [u8; TILE_LEN],
    terrain_r1: [u8; TILE_LEN],
    init_light_r1: [u8; TILE_LEN],
    pub(super) active_count: u16,
    pub(super) ring_refcount: u32,
}

impl RegionTile {
    pub(super) fn new_boxed() -> Box<Self> {
        Box::new(Self {
            nodes: None,
            ss_r8: [0; TILE_LEN],
            biomes_r1: [0; TILE_LEN],
            terrain_r1: [0; TILE_LEN],
            init_light_r1: [0; TILE_LEN],
            active_count: 0,
            ring_refcount: 0,
        })
    }

    #[inline]
    pub(super) fn node(&self, idx: usize) -> Option<&ChunkNode> {
        self.nodes.as_deref().and_then(|nodes| nodes[idx].as_ref())
    }

    #[inline]
    pub(super) fn node_mut(&mut self, idx: usize) -> Option<&mut ChunkNode> {
        self.nodes
            .as_deref_mut()
            .and_then(|nodes| nodes[idx].as_mut())
    }

    pub(super) fn insert_node(&mut self, idx: usize, node: ChunkNode) {
        let nodes = self
            .nodes
            .get_or_insert_with(|| iter::repeat_with(|| None).take(TILE_LEN).collect());
        debug_assert!(nodes[idx].is_none());
        nodes[idx] = Some(node);
        self.active_count += 1;
    }

    pub(super) fn take_node(&mut self, idx: usize) -> Option<ChunkNode> {
        let node = self.nodes.as_deref_mut()?.get_mut(idx)?.take()?;
        self.active_count = self.active_count.saturating_sub(1);
        if self.active_count == 0 {
            self.nodes = None;
        }
        Some(node)
    }

    pub(super) fn for_each_node_mut(&mut self, mut f: impl FnMut(&mut ChunkNode)) {
        if let Some(nodes) = self.nodes.as_deref_mut() {
            for node in nodes.iter_mut().flatten() {
                f(node);
            }
        }
    }

    #[inline]
    pub(super) const fn has_nodes(&self) -> bool {
        self.nodes.is_some()
    }

    #[inline]
    pub(super) const fn is_empty(&self) -> bool {
        self.active_count == 0 && self.ring_refcount == 0
    }

    #[inline]
    pub(super) const fn dependencies_satisfied(&self, idx: usize, status: ChunkStatus) -> bool {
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

    pub(super) fn increment_ring_slice(
        &mut self,
        slice: TileSlice,
        ring: Ring,
        mut on_threshold: impl FnMut(&mut Self, usize, ChunkPos),
    ) {
        self.ring_refcount += slice.cell_count();
        match ring {
            Ring::StructureStarts => {
                for_each_slice_cell(slice, |idx, pos| {
                    self.ss_r8[idx] += 1;
                    debug_assert!(self.ss_r8[idx] <= SS_R8_THRESHOLD);
                    if self.ss_r8[idx] == SS_R8_THRESHOLD && self.node(idx).is_some() {
                        on_threshold(self, idx, pos);
                    }
                });
            }
            Ring::Biomes => {
                for_each_slice_cell(slice, |idx, pos| {
                    self.biomes_r1[idx] += 1;
                    debug_assert!(self.biomes_r1[idx] <= RING_R1_THRESHOLD);
                    if self.biomes_r1[idx] == RING_R1_THRESHOLD && self.node(idx).is_some() {
                        on_threshold(self, idx, pos);
                    }
                });
            }
            Ring::Terrain => {
                for_each_slice_cell(slice, |idx, pos| {
                    self.terrain_r1[idx] += 1;
                    debug_assert!(self.terrain_r1[idx] <= RING_R1_THRESHOLD);
                    if self.terrain_r1[idx] == RING_R1_THRESHOLD && self.node(idx).is_some() {
                        on_threshold(self, idx, pos);
                    }
                });
            }
            Ring::InitializeLight => {
                for_each_slice_cell(slice, |idx, pos| {
                    self.init_light_r1[idx] += 1;
                    debug_assert!(self.init_light_r1[idx] <= RING_R1_THRESHOLD);
                    if self.init_light_r1[idx] == RING_R1_THRESHOLD && self.node(idx).is_some() {
                        on_threshold(self, idx, pos);
                    }
                });
            }
        }
    }

    pub(super) fn decrement_ring_slice(
        &mut self,
        slice: TileSlice,
        ring: Ring,
        mut on_dropped_below: impl FnMut(&mut ChunkNode),
    ) {
        let cells = slice.cell_count();
        debug_assert!(self.ring_refcount >= cells);
        self.ring_refcount = self.ring_refcount.saturating_sub(cells);

        match ring {
            Ring::StructureStarts => {
                for_each_slice_cell(slice, |idx, _| {
                    let was_full = self.ss_r8[idx] == SS_R8_THRESHOLD;
                    self.ss_r8[idx] = self.ss_r8[idx].saturating_sub(1);
                    if was_full && let Some(node) = self.node_mut(idx) {
                        on_dropped_below(node);
                    }
                });
            }
            Ring::Biomes => {
                for_each_slice_cell(slice, |idx, _| {
                    let was_full = self.biomes_r1[idx] == RING_R1_THRESHOLD;
                    self.biomes_r1[idx] = self.biomes_r1[idx].saturating_sub(1);
                    if was_full && let Some(node) = self.node_mut(idx) {
                        on_dropped_below(node);
                    }
                });
            }
            Ring::Terrain => {
                for_each_slice_cell(slice, |idx, _| {
                    let was_full = self.terrain_r1[idx] == RING_R1_THRESHOLD;
                    self.terrain_r1[idx] = self.terrain_r1[idx].saturating_sub(1);
                    if was_full && let Some(node) = self.node_mut(idx) {
                        on_dropped_below(node);
                    }
                });
            }
            Ring::InitializeLight => {
                for_each_slice_cell(slice, |idx, _| {
                    let was_full = self.init_light_r1[idx] == RING_R1_THRESHOLD;
                    self.init_light_r1[idx] = self.init_light_r1[idx].saturating_sub(1);
                    if was_full && let Some(node) = self.node_mut(idx) {
                        on_dropped_below(node);
                    }
                });
            }
        }
    }
}

#[inline]
fn for_each_slice_cell(slice: TileSlice, mut f: impl FnMut(usize, ChunkPos)) {
    for lz in slice.lz0..=slice.lz1 {
        let row = lz * (TILE_SIZE as usize);
        let world_z = slice.origin_z + lz as i32;
        for lx in slice.lx0..=slice.lx1 {
            f(row + lx, ChunkPos::new(slice.origin_x + lx as i32, world_z));
        }
    }
}
