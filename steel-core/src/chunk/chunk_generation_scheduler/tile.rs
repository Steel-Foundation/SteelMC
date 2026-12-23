use std::{array, cmp::Reverse, io, iter, sync::Arc};

use rustc_hash::FxHashMap;

use steel_utils::ChunkPos;

use crate::chunk::{
    chunk_holder::ChunkHolder, chunk_holder_cache::ChunkHolderCache,
    chunk_pyramid::GENERATION_PYRAMID, chunk_ticket_manager::ChunkTicketLevel,
    light::LIGHT_CACHE_RADIUS, status::ChunkStatus,
};

const TILE_SIZE: i32 = 32;
const TILE_LEN: usize = (TILE_SIZE * TILE_SIZE) as usize;

const STRUCTURE_STARTS_RADIUS: i32 = 8;
const NEIGHBOR_RADIUS: i32 = 1;

const FEATURES_COLOR_PERIOD: i32 = 3;
const LIGHT_COLOR_PERIOD: i32 = 3;

/// Farthest distance at which one chunk's load can hold up another chunk.
pub(super) const MAX_DEPENDENCY_RADIUS: i32 = dependency_radius(ChunkStatus::Full);

/// Returns how far from a chunk targeting `target` other chunks must at least be loaded.
pub(super) const fn dependency_radius(target: ChunkStatus) -> i32 {
    GENERATION_PYRAMID
        .get_step_to(target)
        .accumulated_dependencies
        .get_radius_of(ChunkStatus::Empty) as i32
}

pub(super) const fn chebyshev_distance(left: ChunkPos, right: ChunkPos) -> i32 {
    let dx = (left.0.x - right.0.x).abs();
    let dz = (left.0.y - right.0.y).abs();
    if dx > dz { dx } else { dz }
}

/// A neighborhood of chunks that must all have reached [`Ring::status`].
///
/// Every neighbor requirement in `GENERATION_PYRAMID` is covered by one of these, so
/// readiness reduces to comparing one counter per ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ring {
    StructureStarts,
    NoiseBiomes,
    Terrain,
    InitializeLight,
}

impl Ring {
    pub(super) const ALL: [Self; 4] = [
        Self::StructureStarts,
        Self::NoiseBiomes,
        Self::Terrain,
        Self::InitializeLight,
    ];

    /// The status a chunk must publish to count toward this ring.
    pub(super) const fn status(self) -> ChunkStatus {
        match self {
            Self::StructureStarts => ChunkStatus::StructureStarts,
            Self::NoiseBiomes => ChunkStatus::NoiseBiomes,
            Self::Terrain => ChunkStatus::Terrain,
            Self::InitializeLight => ChunkStatus::InitializeLight,
        }
    }

    pub(super) const fn radius(self) -> i32 {
        match self {
            Self::StructureStarts => STRUCTURE_STARTS_RADIUS,
            Self::NoiseBiomes | Self::Terrain | Self::InitializeLight => NEIGHBOR_RADIUS,
        }
    }

    /// Number of chunks in the ring's square, and so the count at which it is complete.
    const fn threshold(self) -> u16 {
        let diameter = self.radius() * 2 + 1;
        (diameter * diameter) as u16
    }

    pub(super) const fn bit(self) -> u8 {
        1 << self as u8
    }

    /// Returns the rings a chunk counts toward once it has published `status`.
    pub(super) fn mask_for_status(status: Option<ChunkStatus>) -> u8 {
        Self::ALL
            .into_iter()
            .filter(|ring| status >= Some(ring.status()))
            .fold(0, |mask, ring| mask | ring.bit())
    }

    /// Returns whether the step producing `status` needs this ring to be complete.
    pub(super) const fn is_required_by(self, status: ChunkStatus) -> bool {
        match status {
            ChunkStatus::StructureReferences | ChunkStatus::NoiseBiomes | ChunkStatus::Terrain => {
                matches!(self, Self::StructureStarts)
            }
            ChunkStatus::Biomes => matches!(self, Self::NoiseBiomes),
            ChunkStatus::Features => matches!(self, Self::StructureStarts | Self::Terrain),
            // Spawn only needs Features, which Light already waited past.
            ChunkStatus::Light | ChunkStatus::Spawn => matches!(self, Self::InitializeLight),
            ChunkStatus::Empty
            | ChunkStatus::StructureStarts
            | ChunkStatus::InitializeLight
            | ChunkStatus::Full => false,
        }
    }
}

type TileCoord = (i32, i32);

const fn tile_coord(pos: ChunkPos) -> TileCoord {
    (pos.0.x.div_euclid(TILE_SIZE), pos.0.y.div_euclid(TILE_SIZE))
}

pub(super) const fn local_index(pos: ChunkPos) -> usize {
    let x = pos.0.x.rem_euclid(TILE_SIZE) as usize;
    let z = pos.0.y.rem_euclid(TILE_SIZE) as usize;
    z * TILE_SIZE as usize + x
}

/// The part of a square of chunks that falls inside one tile, with inclusive bounds.
#[derive(Clone, Copy)]
struct TileSlice {
    coord: TileCoord,
    min: ChunkPos,
    max: ChunkPos,
}

impl TileSlice {
    fn positions(self) -> impl Iterator<Item = ChunkPos> {
        (self.min.0.y..=self.max.0.y)
            .flat_map(move |z| (self.min.0.x..=self.max.0.x).map(move |x| ChunkPos::new(x, z)))
    }
}

/// Splits the square around `center` by tile, so each tile is looked up once.
fn tile_slices(center: ChunkPos, radius: i32) -> impl Iterator<Item = TileSlice> {
    let min = ChunkPos::new(center.0.x - radius, center.0.y - radius);
    let max = ChunkPos::new(center.0.x + radius, center.0.y + radius);
    let (min_tile_x, min_tile_z) = tile_coord(min);
    let (max_tile_x, max_tile_z) = tile_coord(max);

    (min_tile_z..=max_tile_z).flat_map(move |tile_z| {
        (min_tile_x..=max_tile_x).map(move |tile_x| {
            let origin_x = tile_x * TILE_SIZE;
            let origin_z = tile_z * TILE_SIZE;
            TileSlice {
                coord: (tile_x, tile_z),
                min: ChunkPos::new(min.0.x.max(origin_x), min.0.y.max(origin_z)),
                max: ChunkPos::new(
                    max.0.x.min(origin_x + TILE_SIZE - 1),
                    max.0.y.min(origin_z + TILE_SIZE - 1),
                ),
            }
        })
    })
}

const fn spatial_color(pos: ChunkPos, status: ChunkStatus) -> u8 {
    let period = match status {
        ChunkStatus::Features => FEATURES_COLOR_PERIOD,
        ChunkStatus::Light => LIGHT_COLOR_PERIOD,
        _ => return 0,
    };
    (pos.0.x.rem_euclid(period) * period + pos.0.y.rem_euclid(period)) as u8
}

/// Priority ordering for runnable generation steps; the smallest runs first.
///
/// Orders player simulation chunks first, then deeper statuses (`Full` down to `Empty`)
/// so border halos complete before spawning new lower-status work, then load level, then
/// spatial checkerboard phase so concurrent `Features`/`Light` jobs avoid section contention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ReadyStep {
    outside_simulation: bool,
    simulation_level: ChunkTicketLevel,
    status: Reverse<ChunkStatus>,
    load_level: ChunkTicketLevel,
    spatial_color: u8,
    x: i32,
    z: i32,
}

impl ReadyStep {
    pub(crate) fn new(
        pos: ChunkPos,
        status: ChunkStatus,
        load_level: Option<ChunkTicketLevel>,
        simulation_level: Option<ChunkTicketLevel>,
    ) -> Self {
        Self {
            outside_simulation: simulation_level.is_none(),
            simulation_level: simulation_level.unwrap_or(ChunkTicketLevel::MAX),
            status: Reverse(status),
            load_level: load_level.unwrap_or(ChunkTicketLevel::MAX),
            spatial_color: spatial_color(pos, status),
            x: pos.0.x,
            z: pos.0.y,
        }
    }

    pub(super) const fn pos(self) -> ChunkPos {
        ChunkPos::new(self.x, self.z)
    }

    pub(super) const fn status(self) -> ChunkStatus {
        self.status.0
    }
}

/// A registered chunk and its progress toward `target_status`.
pub(super) struct ChunkNode {
    pub(super) holder: Arc<ChunkHolder>,
    pub(super) target_status: ChunkStatus,
    /// Status whose ring contributions are recorded; trails the holder while a job runs.
    pub(super) published_status: Option<ChunkStatus>,
    pub(super) contributed_rings: u8,
    pub(super) in_flight_job: Option<u64>,
    pub(super) queued: Option<ReadyStep>,
    pub(super) load_error: Option<Arc<io::Error>>,
}

impl ChunkNode {
    pub(super) const fn new(
        holder: Arc<ChunkHolder>,
        target_status: ChunkStatus,
        in_flight_job: Option<u64>,
    ) -> Self {
        Self {
            holder,
            target_status,
            published_status: None,
            contributed_rings: 0,
            in_flight_job,
            queued: None,
            load_error: None,
        }
    }

    pub(super) fn next_runnable_status(&self) -> Option<ChunkStatus> {
        if self.in_flight_job.is_some() || self.load_error.is_some() {
            return None;
        }
        let next = match self.published_status {
            None => ChunkStatus::Empty,
            Some(current) => current.next()?,
        };
        (next <= self.target_status && !self.holder.is_status_disallowed(next)).then_some(next)
    }

    pub(super) fn has_unfinished_work(&self) -> bool {
        self.load_error.is_none() && self.published_status < Some(self.target_status)
    }
}

/// A 32x32 block of chunks with dense nodes and ring counters.
///
/// Counters cover every position a contribution reaches, including chunks that are not
/// registered, so registering one later starts from the right counts.
pub(super) struct RegionTile {
    nodes: Option<Box<[Option<ChunkNode>]>>,
    ring_counts: [[u16; TILE_LEN]; Ring::ALL.len()],
    node_count: u32,
    /// Sum of all ring counters, so an unused tile can be reclaimed.
    contribution_count: u32,
}

impl RegionTile {
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            nodes: None,
            ring_counts: array::from_fn(|_| [0; TILE_LEN]),
            node_count: 0,
            contribution_count: 0,
        })
    }

    pub(super) fn node(&self, index: usize) -> Option<&ChunkNode> {
        self.nodes.as_deref()?[index].as_ref()
    }

    pub(super) fn node_mut(&mut self, index: usize) -> Option<&mut ChunkNode> {
        self.nodes.as_deref_mut()?[index].as_mut()
    }

    pub(super) fn insert_node(&mut self, index: usize, node: ChunkNode) {
        let nodes = self
            .nodes
            .get_or_insert_with(|| iter::repeat_with(|| None).take(TILE_LEN).collect());
        debug_assert!(nodes[index].is_none());
        nodes[index] = Some(node);
        self.node_count += 1;
    }

    fn take_node(&mut self, index: usize) -> Option<ChunkNode> {
        let node = self.nodes.as_deref_mut()?[index].take()?;
        self.node_count -= 1;
        if self.node_count == 0 {
            self.nodes = None;
        }
        Some(node)
    }

    const fn is_empty(&self) -> bool {
        self.node_count == 0 && self.contribution_count == 0
    }

    pub(super) fn dependencies_satisfied(&self, index: usize, status: ChunkStatus) -> bool {
        Ring::ALL.into_iter().all(|ring| {
            !ring.is_required_by(status)
                || self.ring_counts[ring as usize][index] == ring.threshold()
        })
    }

    /// Counts one more contributor, returning whether that completed the ring.
    fn add_contribution(&mut self, ring: Ring, index: usize) -> bool {
        let count = &mut self.ring_counts[ring as usize][index];
        *count += 1;
        debug_assert!(*count <= ring.threshold());
        self.contribution_count += 1;
        *count == ring.threshold()
    }

    /// Counts one contributor less, returning whether the ring was complete before.
    fn remove_contribution(&mut self, ring: Ring, index: usize) -> bool {
        let count = &mut self.ring_counts[ring as usize][index];
        let was_complete = *count == ring.threshold();
        debug_assert!(*count > 0);
        *count -= 1;
        self.contribution_count -= 1;
        was_complete
    }
}

/// Sparse map of [`RegionTile`]s addressed by chunk position.
#[derive(Default)]
pub(super) struct RegionTiles(FxHashMap<TileCoord, Box<RegionTile>>);

impl RegionTiles {
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    pub(super) fn tile_mut(&mut self, pos: ChunkPos) -> Option<&mut RegionTile> {
        self.0.get_mut(&tile_coord(pos)).map(Box::as_mut)
    }

    pub(super) fn tile_or_insert(&mut self, pos: ChunkPos) -> &mut RegionTile {
        self.0
            .entry(tile_coord(pos))
            .or_insert_with(RegionTile::new_boxed)
    }

    pub(super) fn node(&self, pos: ChunkPos) -> Option<&ChunkNode> {
        self.0.get(&tile_coord(pos))?.node(local_index(pos))
    }

    pub(super) fn node_mut(&mut self, pos: ChunkPos) -> Option<&mut ChunkNode> {
        self.tile_mut(pos)?.node_mut(local_index(pos))
    }

    pub(super) fn take_node(&mut self, pos: ChunkPos) -> Option<ChunkNode> {
        let tile = self.tile_mut(pos)?;
        let node = tile.take_node(local_index(pos))?;
        if tile.is_empty() {
            self.0.remove(&tile_coord(pos));
        }
        Some(node)
    }

    /// Returns the registered nodes in the square around `center`.
    pub(super) fn nodes_within(
        &self,
        center: ChunkPos,
        radius: i32,
    ) -> impl Iterator<Item = (ChunkPos, &ChunkNode)> {
        tile_slices(center, radius)
            .filter_map(|slice| Some((slice, self.0.get(&slice.coord)?)))
            .flat_map(|(slice, tile)| {
                slice
                    .positions()
                    .filter_map(move |pos| Some((pos, tile.node(local_index(pos))?)))
            })
    }

    /// Counts `center` toward `ring`, calling `on_complete` for each position it completes.
    pub(super) fn add_ring_contribution(
        &mut self,
        center: ChunkPos,
        ring: Ring,
        mut on_complete: impl FnMut(&mut RegionTile, ChunkPos),
    ) {
        for slice in tile_slices(center, ring.radius()) {
            let tile = self
                .0
                .entry(slice.coord)
                .or_insert_with(RegionTile::new_boxed);
            slice.positions().for_each(|pos| {
                if tile.add_contribution(ring, local_index(pos)) {
                    on_complete(tile, pos);
                }
            });
        }
    }

    /// Stops counting `center` toward `ring`, calling `on_broken` for each registered node
    /// whose ring was complete.
    pub(super) fn remove_ring_contribution(
        &mut self,
        center: ChunkPos,
        ring: Ring,
        mut on_broken: impl FnMut(&mut ChunkNode),
    ) {
        for slice in tile_slices(center, ring.radius()) {
            let Some(tile) = self.0.get_mut(&slice.coord) else {
                debug_assert!(false, "ring contribution removed from a missing tile");
                continue;
            };
            slice.positions().for_each(|pos| {
                let index = local_index(pos);
                if tile.remove_contribution(ring, index)
                    && let Some(node) = tile.node_mut(index)
                {
                    on_broken(node);
                }
            });
            if tile.is_empty() {
                self.0.remove(&slice.coord);
            }
        }
    }

    /// Pins the neighbors the step producing `status` may access.
    ///
    /// Returns `None` if a required neighbor is not registered.
    pub(super) fn build_step_cache(
        &self,
        pos: ChunkPos,
        status: ChunkStatus,
        holder: &ChunkHolder,
    ) -> Option<Arc<ChunkHolderCache>> {
        match status {
            ChunkStatus::Empty
            | ChunkStatus::StructureStarts
            | ChunkStatus::NoiseBiomes
            | ChunkStatus::InitializeLight
            | ChunkStatus::Full => Some(ChunkHolderCache::empty()),
            ChunkStatus::StructureReferences => {
                self.pin_square(pos, STRUCTURE_STARTS_RADIUS, false)
            }
            // These only read the structure starts this chunk references, and features also place
            // blocks in the neighboring chunks.
            ChunkStatus::Terrain | ChunkStatus::Features => {
                let reference_radius = holder
                    .try_chunk(ChunkStatus::StructureReferences)
                    .map_or(0, |chunk| i32::from(chunk.max_structure_reference_radius()));
                let min_radius = if status == ChunkStatus::Features {
                    NEIGHBOR_RADIUS
                } else {
                    0
                };
                let radius = reference_radius.clamp(min_radius, STRUCTURE_STARTS_RADIUS);
                self.pin_square(pos, radius, false)
            }
            // The light window is wider than the step's declared dependencies.
            ChunkStatus::Light => self.pin_square(pos, LIGHT_CACHE_RADIUS, true),
            ChunkStatus::Biomes | ChunkStatus::Spawn => {
                self.pin_square(pos, NEIGHBOR_RADIUS, false)
            }
        }
    }

    fn pin_square(
        &self,
        center: ChunkPos,
        radius: i32,
        allow_missing: bool,
    ) -> Option<Arc<ChunkHolderCache>> {
        let diameter = (radius * 2 + 1) as usize;
        let mut entries = Vec::new();
        entries.resize_with(diameter * diameter, || None);

        for slice in tile_slices(center, radius) {
            let tile = self.0.get(&slice.coord);
            for pos in slice.positions() {
                let Some(node) = tile.and_then(|tile| tile.node(local_index(pos))) else {
                    if allow_missing {
                        continue;
                    }
                    return None;
                };
                let column = (pos.0.x - center.0.x + radius) as usize;
                let row = (pos.0.y - center.0.y + radius) as usize;
                entries[row * diameter + column] = Some(node.holder.add_save_dependency());
            }
        }

        Some(Arc::new(ChunkHolderCache::from_pinned(
            center.0.x, center.0.y, radius, entries,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rings are a hand-written projection of the pyramid, so a changed step requirement
    /// must not silently leave the scheduler running that step too early.
    #[test]
    fn rings_cover_every_neighbor_requirement_of_the_generation_pyramid() {
        let mut status = Some(ChunkStatus::Empty);
        while let Some(current) = status {
            let dependencies = &GENERATION_PYRAMID.get_step_to(current).direct_dependencies;
            for distance in 1..=dependencies.get_radius() {
                let Some(required) = dependencies.get(distance) else {
                    continue;
                };
                assert!(
                    Ring::ALL.into_iter().any(|ring| {
                        ring.is_required_by(current)
                            && ring.radius() >= distance as i32
                            && ring.status() >= required
                    }),
                    "{current:?} needs {required:?} at distance {distance}"
                );
            }
            status = current.next();
        }
    }

    #[test]
    fn features_and_light_spatial_coloring_separates_neighbors() {
        let features = |x, z| spatial_color(ChunkPos::new(x, z), ChunkStatus::Features);
        assert_ne!(features(0, 0), features(1, 0));
        assert_ne!(features(0, 0), features(0, 1));
        assert_eq!(features(0, 0), features(3, 0));

        let light = |x, z| spatial_color(ChunkPos::new(x, z), ChunkStatus::Light);
        assert_ne!(light(0, 0), light(2, 2));
        assert_eq!(light(0, 0), light(3, 0));
    }
}
