use std::{io, sync::Arc};

use steel_registry::structure::StructureRef;
use steel_utils::{BlockPos, ChunkPos, Identifier};
use steel_worldgen::structure::start::ExplorationClaimId;

use super::{chunk_io::MapChunk, exploration::ExplorationDestinations};
use crate::{
    chunk::{chunk_holder::ChunkHolder, status::ChunkStatus},
    chunk_saver::ChunkStructureInfo,
    world::World,
    worldgen::{
        generator::ChunkGenerator,
        structure::{StructureLocateCandidate, StructureLocatePlan},
    },
};

mod claims;
mod lookahead;
use claims::{ClaimTarget, StructureClaims};
use lookahead::MapStructureLookahead;

pub(super) struct MapStructureSearch {
    world: Arc<World>,
    plan: StructureLocatePlan,
    origin: BlockPos,
    create_reference: bool,
    claim: Option<ExplorationClaimId>,
}

enum SavedStructureInfo {
    Unqueried,
    Unknown,
    Known(ChunkStructureInfo),
    LoadRequired,
}

impl SavedStructureInfo {
    async fn read(world: &World, pos: ChunkPos) -> Self {
        let chunk_map = &world.chunk_map;
        match chunk_map
            .storage
            .read_structure_info(pos, &chunk_map.generation_pool)
            .await
        {
            Ok(Some(info)) => Self::Known(info),
            Ok(None) => Self::Unknown,
            Err(error) => {
                tracing::warn!(chunk = ?pos, %error,
                    "Structure scan failed; using the normal chunk load and recovery path");
                Self::LoadRequired
            }
        }
    }

    fn presence(
        &self,
        key: &Identifier,
        require_unreferenced: bool,
        claim: Option<ExplorationClaimId>,
    ) -> Option<bool> {
        match self {
            Self::Known(info) => Some(info.matches_search(key, require_unreferenced, claim)),
            _ => None,
        }
    }
}

impl MapStructureSearch {
    pub(super) fn new(
        world: &Arc<World>,
        plan: StructureLocatePlan,
        origin: BlockPos,
        create_reference: bool,
        claim: Option<ExplorationClaimId>,
    ) -> Self {
        Self {
            world: Arc::clone(world),
            plan,
            origin,
            create_reference,
            claim,
        }
    }

    fn current_structure_chunk(&self, pos: ChunkPos) -> Option<Arc<ChunkHolder>> {
        for chunks in [
            &self.world.chunk_map.chunks,
            &self.world.chunk_map.unloading_chunks,
        ] {
            if let Some(holder) = chunks.read_sync(&pos, |_, holder| Arc::clone(holder))
                && holder.try_chunk(ChunkStatus::StructureStarts).is_some()
            {
                return Some(holder);
            }
        }
        None
    }

    fn known_presence(&self, holder: &ChunkHolder, key: &Identifier) -> Option<bool> {
        let chunk = holder.try_chunk(ChunkStatus::StructureStarts)?;

        Some(chunk.structure_starts().get(key).is_some_and(|start| {
            !start.pieces.is_empty()
                && start
                    .reference_state()
                    .matches_search(self.create_reference, self.claim)
        }))
    }

    async fn generated_at(
        &self,
        candidate: StructureLocateCandidate,
        lookahead: &mut MapStructureLookahead,
        remaining: &[StructureLocateCandidate],
        claims: &mut StructureClaims,
    ) -> io::Result<bool> {
        let Some(structures) = self.plan.structures_for_candidate(candidate) else {
            return Err(io::Error::other("structure candidate lost its placement"));
        };
        let mut loaded: Option<MapChunk> = None;
        let mut saved = SavedStructureInfo::Unqueried;
        for key in structures {
            let mut known = self
                .current_structure_chunk(candidate.chunk_pos)
                .and_then(|holder| self.known_presence(&holder, key));
            if known.is_none() && loaded.is_none() {
                if matches!(saved, SavedStructureInfo::Unqueried) {
                    saved = SavedStructureInfo::read(&self.world, candidate.chunk_pos).await;
                }
                // A chunk may have finished loading or been claimed during disk I/O.
                known = self
                    .current_structure_chunk(candidate.chunk_pos)
                    .and_then(|holder| self.known_presence(&holder, key))
                    .or_else(|| saved.presence(key, self.create_reference, self.claim));
            }

            if known == Some(false) {
                continue;
            }
            if known == Some(true) && !self.create_reference {
                return Ok(true);
            }
            if known.is_none() && !matches!(saved, SavedStructureInfo::LoadRequired) {
                let generator = self
                    .world
                    .chunk_map
                    .world_gen_context
                    .generator
                    .structure_generator()
                    .ok_or_else(|| io::Error::other("structure search lost its generator"))?;
                if !generator
                    .locate_candidate_is_structure_chunk(&self.plan, candidate)
                    .ok_or_else(|| io::Error::other("structure candidate lost its placement"))?
                {
                    return Ok(false);
                }
            }
            if loaded.is_none() {
                loaded = Some(
                    lookahead
                        .load(&self.world, candidate, remaining, &self.plan)
                        .await?,
                );
            }
            let loaded = loaded
                .as_ref()
                .ok_or_else(|| io::Error::other("structure candidate lost readiness"))?;
            let found = if self.create_reference {
                claims
                    .try_claim(loaded, key, ClaimTarget::Destination(self.claim))
                    .await?
            } else {
                self.known_presence(&loaded.holder, key)
                    .ok_or_else(|| io::Error::other("structure candidate lost readiness"))?
            };
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) async fn find(
        self,
        radius: i32,
        lookahead_limit: usize,
    ) -> io::Result<Option<BlockPos>> {
        let runtime = Arc::clone(&self.world.chunk_map.chunk_runtime);

        StructureClaims::run(&runtime, |mut claims| async move {
            self.find_in_order(radius, lookahead_limit, &mut claims)
                .await
        })
        .await
    }

    async fn find_in_order(
        &self,
        radius: i32,
        lookahead_limit: usize,
        claims: &mut StructureClaims,
    ) -> io::Result<Option<BlockPos>> {
        let mut lookahead = MapStructureLookahead::new(lookahead_limit)?;
        let mut nearest: Option<BlockPos> = None;
        let mut scan = None;
        let mut ring_nearest = None;
        let mut ring_result: Option<BlockPos> = None;
        let candidates = self.plan.ring_candidates_in_placement_order();
        for (index, &candidate) in candidates.iter().enumerate() {
            if scan != Some(candidate.scan_id()) {
                if let Some(position) = ring_result.take()
                    && nearest.is_none_or(|current| {
                        position.squared_distance(self.origin)
                            < current.squared_distance(self.origin)
                    })
                {
                    nearest = Some(position);
                }
                scan = Some(candidate.scan_id());
                ring_nearest = None;
            }
            let distance = candidate.ring_distance_squared(self.origin);
            if ring_nearest.is_some_and(|best| distance >= best) {
                lookahead.discard(candidate.chunk_pos);
                continue;
            }
            let found = self
                .generated_at(candidate, &mut lookahead, &candidates[index..], claims)
                .await?;
            lookahead.discard(candidate.chunk_pos);
            if found {
                ring_nearest = Some(distance);
                ring_result = Some(candidate.locate_pos);
            }
        }
        if let Some(position) = ring_result
            && nearest.is_none_or(|current| {
                position.squared_distance(self.origin) < current.squared_distance(self.origin)
            })
        {
            nearest = Some(position);
        }
        if !self.plan.has_random_spread() {
            return Ok(nearest);
        }
        for radius in 0..=radius {
            let mut scan = None;
            let mut found_in_scan = false;
            let mut found_in_radius = false;
            let candidates = self
                .plan
                .random_spread_candidates_at_radius(self.origin, radius);
            for (index, &candidate) in candidates.iter().enumerate() {
                if scan != Some(candidate.scan_id()) {
                    scan = Some(candidate.scan_id());
                    found_in_scan = false;
                }
                if found_in_scan {
                    lookahead.discard(candidate.chunk_pos);
                    continue;
                }
                let found = self
                    .generated_at(candidate, &mut lookahead, &candidates[index..], claims)
                    .await?;
                lookahead.discard(candidate.chunk_pos);
                if !found {
                    continue;
                }
                found_in_scan = true;
                found_in_radius = true;
                if nearest.is_none_or(|current| {
                    candidate.locate_pos.squared_distance(self.origin)
                        < current.squared_distance(self.origin)
                }) {
                    nearest = Some(candidate.locate_pos);
                }
            }
            if found_in_radius {
                break;
            }
        }
        Ok(nearest)
    }
}

impl World {
    /// placements that can hold any of the structures if this world has some
    pub(super) fn plan_map_structure_search(
        &self,
        structures: &[StructureRef],
    ) -> Option<StructureLocatePlan> {
        let generator = self
            .chunk_map
            .world_gen_context
            .generator
            .structure_generator()?;

        let keys = structures
            .iter()
            .map(|structure| structure.key.clone())
            .collect::<Vec<_>>();

        generator.locate_plan_for_structures(&keys)
    }

    /// Finds the nearest requested structure, optionally claiming every start
    /// vanilla's placement scans accept along the way.
    /// Bounded generation lookahead may save extra chunks beyond vanilla's visited
    /// candidates; selection and reference claims retain vanilla's scan order.
    pub async fn find_nearest_map_structure(
        self: &Arc<Self>,
        structures: &[StructureRef],
        origin: BlockPos,
        search_radius: i32,
        skip_known_structures: bool,
    ) -> io::Result<Option<BlockPos>> {
        self.search_map_structures(
            self.plan_map_structure_search(structures),
            origin,
            search_radius,
            skip_known_structures,
            None,
        )
        .await
    }

    pub(super) async fn search_map_structures(
        self: &Arc<Self>,
        plan: Option<StructureLocatePlan>,
        origin: BlockPos,
        search_radius: i32,
        skip_known_structures: bool,
        claim: Option<ExplorationClaimId>,
    ) -> io::Result<Option<BlockPos>> {
        let Some(plan) = plan else {
            return Ok(None);
        };

        MapStructureSearch::new(self, plan, origin, skip_known_structures, claim)
            .find(search_radius, self.chunk_map.max_running_generation_tasks())
            .await
    }

    /// Claims the first matching structure containing the loot origin before a
    /// new exploration target is searched.
    pub async fn claim_map_structure_at(
        self: &Arc<Self>,
        structures: &[StructureRef],
        origin: BlockPos,
    ) -> io::Result<()> {
        let world = Arc::clone(self);

        let structures = ExplorationDestinations::from_slice(structures);
        StructureClaims::run(&self.chunk_map.chunk_runtime, |mut claims| async move {
            claims.claim_at_origin(&world, &structures, origin).await
        })
        .await
    }
}
