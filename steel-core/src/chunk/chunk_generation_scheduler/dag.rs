use std::{collections::BTreeSet, io, sync::Arc};

use rustc_hash::FxHashMap;

use steel_utils::ChunkPos;

use super::tile::{
    ChunkNode, MAX_LOAD_ERROR_RADIUS, RING_R1_RADIUS, ReadyStep, RegionTile, Ring, SS_R8_RADIUS,
    TILE_SIZE, TileCoord, for_each_tile_slice, local_index, tile_coord,
};
use crate::chunk::{
    chunk_holder::{ChunkHolder, ChunkSaveDependency},
    chunk_holder_cache::ChunkHolderCache,
    chunk_pyramid::GENERATION_PYRAMID,
    light::{LIGHT_CACHE_RADIUS, LightWorkWindowGate, LightWorkWindowReservation},
    status::ChunkStatus,
};

pub(crate) struct DispatchedJob {
    pub(crate) pos: ChunkPos,
    pub(super) job_id: u64,
    pub(crate) status: ChunkStatus,
    pub(super) target_status: ChunkStatus,
    pub(super) holder: Arc<ChunkHolder>,
    pub(super) cache: Arc<ChunkHolderCache>,
    pub(super) center_save_dependency: ChunkSaveDependency,
    pub(super) light_reservation: Option<LightWorkWindowReservation>,
}

pub(super) struct DagState {
    pub(super) tiles: FxHashMap<TileCoord, Box<RegionTile>>,
    pub(super) ready: BTreeSet<ReadyStep>,
    pub(super) ready_light: BTreeSet<ReadyStep>,
    /// Tracks holders unregistered while a worker is still executing a step on them so
    /// a revival of the same holder restores `in_flight_job` instead of double-scheduling.
    pub(super) detached_in_flight: FxHashMap<ChunkPos, Vec<(Arc<ChunkHolder>, u64)>>,
    pub(super) next_job_id: u64,
    pub(super) active_workers: usize,
    pub(super) in_flight_jobs: usize,
    pub(super) light_blocked: bool,
    pub(super) failed_empty_count: usize,
}

impl DagState {
    pub(super) fn new() -> Self {
        Self {
            tiles: FxHashMap::default(),
            ready: BTreeSet::new(),
            ready_light: BTreeSet::new(),
            detached_in_flight: FxHashMap::default(),
            next_job_id: 1,
            active_workers: 0,
            in_flight_jobs: 0,
            light_blocked: false,
            failed_empty_count: 0,
        }
    }

    pub(super) fn take_detached_in_flight(
        &mut self,
        pos: ChunkPos,
        holder: &Arc<ChunkHolder>,
    ) -> Option<u64> {
        let entries = self.detached_in_flight.get_mut(&pos)?;
        let index = entries
            .iter()
            .position(|(candidate, _)| Arc::ptr_eq(candidate, holder))?;
        let (_, job_id) = entries.swap_remove(index);
        if entries.is_empty() {
            self.detached_in_flight.remove(&pos);
        }
        Some(job_id)
    }

    pub(super) fn remove_detached_in_flight(&mut self, pos: ChunkPos, job_id: u64) {
        let Some(entries) = self.detached_in_flight.get_mut(&pos) else {
            return;
        };
        if let Some(index) = entries.iter().position(|(_, id)| *id == job_id) {
            entries.swap_remove(index);
        }
        if entries.is_empty() {
            self.detached_in_flight.remove(&pos);
        }
    }

    pub(super) fn remove_queued_step(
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

    pub(super) fn enqueue_node_if_ready(
        tile: &mut RegionTile,
        idx: usize,
        pos: ChunkPos,
        ready: &mut BTreeSet<ReadyStep>,
        ready_light: &mut BTreeSet<ReadyStep>,
        light_blocked: &mut bool,
    ) {
        let Some(next_status) = tile.node(idx).and_then(ChunkNode::next_runnable_status) else {
            return;
        };
        if !tile.dependencies_satisfied(idx, next_status) {
            return;
        }
        let Some(node) = tile.node_mut(idx) else {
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
            *light_blocked = false;
        } else {
            ready.insert(step);
        }
        node.queued = Some(step);
    }

    pub(super) fn add_ring_contributions(&mut self, center: ChunkPos, added_mask: u8) {
        for ring in Ring::ALL {
            if added_mask & ring.bit() == 0 {
                continue;
            }
            for_each_tile_slice(center, ring.radius(), |slice| {
                let tile = self
                    .tiles
                    .entry(slice.coord)
                    .or_insert_with(RegionTile::new_boxed);
                tile.increment_ring_slice(slice, ring, |tile, idx, pos| {
                    Self::enqueue_node_if_ready(
                        tile,
                        idx,
                        pos,
                        &mut self.ready,
                        &mut self.ready_light,
                        &mut self.light_blocked,
                    );
                });
            });
        }
    }

    pub(super) fn remove_ring_contributions(&mut self, center: ChunkPos, removed_mask: u8) {
        for ring in Ring::ALL {
            if removed_mask & ring.bit() == 0 {
                continue;
            }
            for_each_tile_slice(center, ring.radius(), |slice| {
                let should_remove = {
                    let Some(tile) = self.tiles.get_mut(&slice.coord) else {
                        return;
                    };
                    tile.decrement_ring_slice(slice, ring, |node| {
                        if let Some(queued) = node.queued
                            && Ring::step_depends_on(queued.status(), ring)
                        {
                            Self::remove_queued_step(&mut self.ready, &mut self.ready_light, node);
                        }
                    });
                    tile.is_empty()
                };
                if should_remove {
                    self.tiles.remove(&slice.coord);
                }
            });
        }
    }

    fn build_pinned_cache(
        tiles: &FxHashMap<TileCoord, Box<RegionTile>>,
        center: ChunkPos,
        radius: i32,
        allow_missing: bool,
    ) -> Option<Arc<ChunkHolderCache>> {
        debug_assert!(
            radius >= 0 && radius * 2 < TILE_SIZE,
            "cache diameter must fit within two tiles"
        );

        let min_x = center.0.x - radius;
        let max_x = center.0.x + radius;
        let min_z = center.0.y - radius;
        let max_z = center.0.y + radius;
        let size = (radius * 2 + 1) as usize;
        let mut entries = Vec::with_capacity(size * size);

        for rz in min_z.div_euclid(TILE_SIZE)..=max_z.div_euclid(TILE_SIZE) {
            let origin_z = rz * TILE_SIZE;
            let lz0 = (min_z.max(origin_z) - origin_z) as usize;
            let lz1 = (max_z.min(origin_z + TILE_SIZE - 1) - origin_z) as usize;

            let mut x_tiles: [Option<(Option<&RegionTile>, usize, usize)>; 2] = [None, None];
            let mut x_tile_count = 0usize;
            for rx in min_x.div_euclid(TILE_SIZE)..=max_x.div_euclid(TILE_SIZE) {
                let tile = tiles
                    .get(&(rx, rz))
                    .map(Box::as_ref)
                    .filter(|tile| tile.has_nodes());
                if !allow_missing && tile.is_none() {
                    return None;
                }
                let origin_x = rx * TILE_SIZE;
                let lx0 = (min_x.max(origin_x) - origin_x) as usize;
                let lx1 = (max_x.min(origin_x + TILE_SIZE - 1) - origin_x) as usize;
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
                            match tile.node(row + lx) {
                                Some(node) => entries.push(Some(node.holder.add_save_dependency())),
                                None if allow_missing => entries.push(None),
                                None => return None,
                            }
                        }
                    } else {
                        entries.resize_with(entries.len() + (lx1 - lx0 + 1), || None);
                    }
                }
            }
        }

        Some(Arc::new(ChunkHolderCache::from_pinned(
            center.0.x, center.0.y, radius, entries,
        )))
    }

    pub(super) fn build_step_cache(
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
                Self::build_pinned_cache(tiles, pos, SS_R8_RADIUS, false)
            }
            ChunkStatus::Terrain | ChunkStatus::Features => {
                let ref_radius =
                    holder
                        .try_chunk(ChunkStatus::StructureReferences)
                        .map_or(1, |chunk| {
                            i32::from(
                                chunk
                                    .max_structure_reference_radius()
                                    .clamp(1, SS_R8_RADIUS as u8),
                            )
                        });
                Self::build_pinned_cache(tiles, pos, ref_radius, false)
            }
            ChunkStatus::Light => Self::build_pinned_cache(tiles, pos, LIGHT_CACHE_RADIUS, true),
            ChunkStatus::Spawn => Self::build_pinned_cache(tiles, pos, RING_R1_RADIUS, false),
        }
    }

    pub(super) fn find_neighbor_load_error(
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
        let mut found = None;
        for_each_tile_slice(pos, radius, |slice| {
            if found.is_some() {
                return;
            }
            let Some(tile) = self.tiles.get(&slice.coord).filter(|tile| tile.has_nodes()) else {
                return;
            };
            for lz in slice.lz0..=slice.lz1 {
                let row = lz * (TILE_SIZE as usize);
                for lx in slice.lx0..=slice.lx1 {
                    if let Some(node) = tile.node(row + lx)
                        && let Some(error) = node.load_error.as_ref()
                    {
                        found = Some(Arc::clone(error));
                        return;
                    }
                }
            }
        });
        found
    }

    pub(super) fn propagate_load_error_to_dependents(
        &self,
        failed_pos: ChunkPos,
        error: &Arc<io::Error>,
    ) {
        for_each_tile_slice(failed_pos, MAX_LOAD_ERROR_RADIUS, |slice| {
            let Some(tile) = self.tiles.get(&slice.coord).filter(|tile| tile.has_nodes()) else {
                return;
            };
            for lz in slice.lz0..=slice.lz1 {
                let row = lz * (TILE_SIZE as usize);
                let world_z = slice.origin_z + lz as i32;
                for lx in slice.lx0..=slice.lx1 {
                    let Some(node) = tile.node(row + lx) else {
                        continue;
                    };
                    if !node.has_unfinished_work() {
                        continue;
                    }
                    let world_x = slice.origin_x + lx as i32;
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
        });
    }

    /// Clears stale propagated `generation_load_error` on dependents when a previously
    /// failed chunk is removed or recovers, re-applying any remaining neighbor error.
    pub(super) fn refresh_dependent_load_errors(&self, cleared_pos: ChunkPos) {
        for_each_tile_slice(cleared_pos, MAX_LOAD_ERROR_RADIUS, |slice| {
            let Some(tile) = self.tiles.get(&slice.coord).filter(|tile| tile.has_nodes()) else {
                return;
            };
            for lz in slice.lz0..=slice.lz1 {
                let row = lz * (TILE_SIZE as usize);
                let world_z = slice.origin_z + lz as i32;
                for lx in slice.lx0..=slice.lx1 {
                    let Some(node) = tile.node(row + lx) else {
                        continue;
                    };
                    if node.load_error.is_some() {
                        continue;
                    }
                    let world_x = slice.origin_x + lx as i32;
                    let distance = (world_x - cleared_pos.0.x)
                        .abs()
                        .max((world_z - cleared_pos.0.y).abs());
                    let required_radius = GENERATION_PYRAMID
                        .get_step_to(node.target_status)
                        .accumulated_dependencies
                        .get_radius_of(ChunkStatus::Empty)
                        as i32;
                    if distance <= required_radius {
                        node.holder.clear_generation_load_error();
                        if node.has_unfinished_work()
                            && let Some(error) = self.find_neighbor_load_error(
                                ChunkPos::new(world_x, world_z),
                                node.target_status,
                            )
                        {
                            node.holder.record_generation_load_error(error);
                        }
                    }
                }
            }
        });
    }

    pub(super) fn pop_next_job(
        &mut self,
        light_gate: &Arc<LightWorkWindowGate>,
        stopped: bool,
    ) -> Option<DispatchedJob> {
        if stopped {
            return None;
        }

        // Prefer the highest-priority non-overlapping Light job in one gate lock.
        while !self.light_blocked && !self.ready_light.is_empty() {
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
                        tile.node(idx).is_some_and(|node| {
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
                let pos = stale.pos();
                if let Some(node) = self
                    .tiles
                    .get_mut(&tile_coord(pos.0.x, pos.0.y))
                    .and_then(|tile| tile.node_mut(local_index(pos.0.x, pos.0.y)))
                    && node.queued == Some(stale)
                {
                    node.queued = None;
                }
            }

            let Some((reservation, step)) = reserved else {
                if !self.ready_light.is_empty() {
                    self.light_blocked = true;
                }
                break;
            };

            self.ready_light.remove(&step);
            let pos = step.pos();
            let tc = tile_coord(pos.0.x, pos.0.y);
            let idx = local_index(pos.0.x, pos.0.y);
            match self.claim_node_job(tc, idx, pos, ChunkStatus::Light, Some(reservation)) {
                Ok(job) => return Some(job),
                Err(Some(aborted)) => {
                    // Abort without running `on_release` while `DagState` is locked.
                    aborted.abort();
                }
                Err(None) => {}
            }
        }

        while let Some(step) = self.ready.pop_first() {
            let pos = step.pos();
            let status = step.status();
            let tc = tile_coord(pos.0.x, pos.0.y);
            let idx = local_index(pos.0.x, pos.0.y);
            if let Ok(job) = self.claim_node_job(tc, idx, pos, status, None) {
                return Some(job);
            }
        }

        None
    }

    pub(super) fn claim_node_job(
        &mut self,
        tc: TileCoord,
        idx: usize,
        pos: ChunkPos,
        status: ChunkStatus,
        light_reservation: Option<LightWorkWindowReservation>,
    ) -> Result<DispatchedJob, Option<LightWorkWindowReservation>> {
        let (holder, target_status) = {
            let Some(tile) = self.tiles.get_mut(&tc) else {
                return Err(light_reservation);
            };
            let satisfied = tile.dependencies_satisfied(idx, status);
            let Some(node) = tile.node_mut(idx) else {
                return Err(light_reservation);
            };
            node.queued = None;
            if !satisfied || node.next_runnable_status() != Some(status) {
                return Err(light_reservation);
            }
            (Arc::clone(&node.holder), node.target_status)
        };

        let Some(cache) = Self::build_step_cache(&self.tiles, pos, status, &holder) else {
            return Err(light_reservation);
        };
        let center_save_dependency = holder.add_save_dependency();
        let job_id = self.next_job_id;
        self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
        if let Some(node) = self.tiles.get_mut(&tc).and_then(|tile| tile.node_mut(idx)) {
            node.in_flight_job = Some(job_id);
        }
        self.in_flight_jobs += 1;

        Ok(DispatchedJob {
            pos,
            job_id,
            status,
            target_status,
            holder,
            cache,
            center_save_dependency,
            light_reservation,
        })
    }

    pub(super) fn record_published(
        &mut self,
        pos: ChunkPos,
        job_id: u64,
        holder: &Arc<ChunkHolder>,
        completed_status: ChunkStatus,
        stopped: bool,
    ) {
        self.in_flight_jobs = self.in_flight_jobs.saturating_sub(1);
        let tc = tile_coord(pos.0.x, pos.0.y);
        let idx = local_index(pos.0.x, pos.0.y);
        let (matched, added_mask) = {
            if let Some(node) = self.tiles.get_mut(&tc).and_then(|tile| tile.node_mut(idx))
                && Arc::ptr_eq(&node.holder, holder)
                && node.in_flight_job == Some(job_id)
            {
                node.in_flight_job = None;
                let actual_published = node.holder.published_status().max(Some(completed_status));
                if actual_published > node.published_status {
                    node.published_status = actual_published;
                }
                let desired_mask = Ring::mask_for_status(node.published_status);
                let added = desired_mask & !node.contributed_rings;
                node.contributed_rings |= added;
                node.sync_pending_save_dependency(stopped);
                (true, added)
            } else {
                (false, 0)
            }
        };

        if !matched {
            self.remove_detached_in_flight(pos, job_id);
            return;
        }

        if added_mask != 0 {
            self.add_ring_contributions(pos, added_mask);
        }

        let Self {
            tiles,
            ready,
            ready_light,
            light_blocked,
            ..
        } = self;
        if let Some(tile) = tiles.get_mut(&tc) {
            Self::enqueue_node_if_ready(tile, idx, pos, ready, ready_light, light_blocked);
        }
    }

    pub(super) fn record_load_error(
        &mut self,
        pos: ChunkPos,
        job_id: u64,
        holder: &Arc<ChunkHolder>,
        error: &Arc<io::Error>,
    ) {
        self.in_flight_jobs = self.in_flight_jobs.saturating_sub(1);
        let tc = tile_coord(pos.0.x, pos.0.y);
        let idx = local_index(pos.0.x, pos.0.y);
        let matched = {
            let Self {
                tiles,
                failed_empty_count,
                ..
            } = self;
            if let Some(node) = tiles.get_mut(&tc).and_then(|tile| tile.node_mut(idx))
                && Arc::ptr_eq(&node.holder, holder)
                && node.in_flight_job == Some(job_id)
            {
                node.in_flight_job = None;
                if node.load_error.is_none() {
                    *failed_empty_count += 1;
                }
                node.load_error = Some(Arc::clone(error));
                node.pending_save_dependency = None;
                node.holder.record_generation_load_error(Arc::clone(error));
                true
            } else {
                false
            }
        };
        if matched {
            self.propagate_load_error_to_dependents(pos, error);
        } else {
            self.remove_detached_in_flight(pos, job_id);
        }
    }

    pub(super) fn record_cancelled(
        &mut self,
        pos: ChunkPos,
        job_id: u64,
        holder: &Arc<ChunkHolder>,
        stopped: bool,
    ) {
        self.in_flight_jobs = self.in_flight_jobs.saturating_sub(1);
        let tc = tile_coord(pos.0.x, pos.0.y);
        let idx = local_index(pos.0.x, pos.0.y);
        let (matched, added_mask) = {
            if let Some(tile) = self.tiles.get_mut(&tc)
                && let Some(node) = tile.node_mut(idx)
                && Arc::ptr_eq(&node.holder, holder)
                && node.in_flight_job == Some(job_id)
            {
                node.in_flight_job = None;
                let actual_published = node.holder.published_status();
                if actual_published > node.published_status {
                    node.published_status = actual_published;
                }
                let desired_mask = Ring::mask_for_status(node.published_status);
                let added = desired_mask & !node.contributed_rings;
                node.contributed_rings |= added;
                node.sync_pending_save_dependency(stopped);
                (true, added)
            } else {
                (false, 0)
            }
        };
        if !matched {
            self.remove_detached_in_flight(pos, job_id);
            return;
        }
        if added_mask != 0 {
            self.add_ring_contributions(pos, added_mask);
        }
        let Self {
            tiles,
            ready,
            ready_light,
            light_blocked,
            ..
        } = self;
        if let Some(tile) = tiles.get_mut(&tc) {
            Self::enqueue_node_if_ready(tile, idx, pos, ready, ready_light, light_blocked);
        }
    }

    pub(super) fn workers_to_spawn(&mut self, max_workers: usize, stopped: bool) -> usize {
        if stopped {
            return 0;
        }
        let light_work = if self.light_blocked {
            0
        } else {
            self.ready_light.len()
        };
        let available_work = self.ready.len() + light_work;
        if available_work == 0 || self.active_workers >= max_workers {
            return 0;
        }
        let target_workers = (self.in_flight_jobs + available_work).min(max_workers);
        let to_spawn = target_workers.saturating_sub(self.active_workers);
        self.active_workers += to_spawn;
        to_spawn
    }
}
