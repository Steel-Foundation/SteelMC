use std::{future::Future, io, sync::Arc};

use rustc_hash::{FxHashMap, FxHashSet};
use tokio::{
    runtime::Runtime,
    sync::{mpsc, oneshot},
};
use tokio_util::task::AbortOnDropHandle;

use steel_registry::structure::StructureRef;
use steel_utils::{BlockPos, ChunkPos, Identifier};
use steel_worldgen::structure::{StructureStart, start::ExplorationClaimId};

use crate::{
    chunk::{chunk_holder::ChunkHolder, status::ChunkStatus},
    maps::chunk_io::MapChunk,
    world::World,
};

#[derive(Clone, Copy)]
pub(super) enum ClaimTarget {
    Destination(Option<ExplorationClaimId>),
    Origin(BlockPos),
}

impl ClaimTarget {
    fn matches(self, start: &StructureStart) -> bool {
        match self {
            Self::Destination(claim) => {
                !start.pieces.is_empty() && start.reference_state().can_claim(claim)
            }
            Self::Origin(pos) => start
                .bounding_box
                .is_some_and(|bounds| bounds.contains_blockpos(pos)),
        }
    }
}

struct ClaimRequest {
    holder: Arc<ChunkHolder>,
    key: Identifier,
    target: ClaimTarget,
    result: oneshot::Sender<io::Result<bool>>,
}

impl ClaimRequest {
    fn apply(self) {
        if self.result.is_closed() {
            return;
        }
        let result = self.claim();
        if self.result.send(result).is_err() {
            tracing::trace!(structure = %self.key, "Map search stopped before receiving its claim result");
        }
    }

    fn claim(&self) -> io::Result<bool> {
        let chunk = self
            .holder
            .try_chunk(ChunkStatus::StructureStarts)
            .ok_or_else(|| io::Error::other("map claim lost structure starts"))?;
        let mut starts = chunk.structure_starts_mut();
        let Some(start) = starts.get_mut(&self.key) else {
            return Ok(false);
        };
        if !self.target.matches(start) {
            return Ok(false);
        }
        // An origin scan stops at its first containing start even when it was already claimed.
        if start.can_be_referenced() {
            start.add_reference();

            if let ClaimTarget::Destination(claim) = self.target {
                start.exploration_claim = claim;
            }

            chunk.mark_dirty();
        }

        Ok(true)
    }
}

pub(super) struct StructureClaims {
    requests: mpsc::Sender<ClaimRequest>,
    accepted: FxHashMap<ChunkPos, FxHashSet<Identifier>>,
}

impl StructureClaims {
    /// Drives the search on the chunk runtime and applies claims on the caller's tick.
    pub(super) async fn run<T, F>(
        runtime: &Runtime,
        search: impl FnOnce(Self) -> F,
    ) -> io::Result<T>
    where
        T: Send + 'static,
        F: Future<Output = io::Result<T>> + Send + 'static,
    {
        // Each search waits for the current claim before advancing to the next candidate.
        let (requests, mut pending) = mpsc::channel::<ClaimRequest>(1);
        let search = AbortOnDropHandle::new(runtime.spawn(search(Self {
            requests,
            accepted: FxHashMap::default(),
        })));

        while let Some(request) = pending.recv().await {
            request.apply();
        }
        search.await.map_err(|error| {
            io::Error::other(format!("map structure search task failed: {error}"))
        })?
    }

    pub(super) async fn try_claim(
        &mut self,
        loaded: &MapChunk,
        key: &Identifier,
        target: ClaimTarget,
    ) -> io::Result<bool> {
        let chunk = loaded
            .holder
            .try_chunk(ChunkStatus::StructureStarts)
            .ok_or_else(|| io::Error::other("map claim candidate lost structure starts"))?;

        let pos = loaded.holder.get_pos();
        let owned_destination = matches!(target, ClaimTarget::Destination(Some(_)));

        if owned_destination
            && self
                .accepted
                .get(&pos)
                .is_some_and(|keys| keys.contains(key))
        {
            return Ok(false);
        }

        if !chunk
            .structure_starts()
            .get(key)
            .is_some_and(|start| target.matches(start))
        {
            return Ok(false);
        }

        let (result, claimed) = oneshot::channel();
        self.requests
            .send(ClaimRequest {
                holder: Arc::clone(&loaded.holder),
                key: key.clone(),
                target,
                result,
            })
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::Interrupted, "map claim job was cancelled")
            })?;

        let accepted = claimed.await.map_err(|_| {
            io::Error::new(io::ErrorKind::Interrupted, "map claim job was cancelled")
        })??;

        if accepted && owned_destination {
            self.accepted.entry(pos).or_default().insert(key.clone());
        }

        Ok(accepted)
    }

    pub(super) async fn claim_at_origin(
        &mut self,
        world: &Arc<World>,
        structures: &[StructureRef],
        origin: BlockPos,
    ) -> io::Result<()> {
        let loaded = MapChunk::load(
            world,
            ChunkPos::from_block_pos(origin),
            ChunkStatus::StructureReferences,
        )
        .await?;
        let references: Vec<(Identifier, Vec<ChunkPos>)> = {
            let Some(chunk) = loaded.holder.try_chunk(ChunkStatus::StructureReferences) else {
                return Err(io::Error::other("loot origin lost structure references"));
            };
            // Structure types are unordered, as in vanilla's identity-keyed map.
            // Positions within each type retain LongOpenHashSet iteration order.
            chunk
                .structure_references()
                .iter()
                .filter(|(key, _)| structures.iter().any(|structure| structure.key == **key))
                .map(|(key, positions)| (key.clone(), positions.iter().copied().collect()))
                .collect()
        };
        for (key, positions) in references {
            for pos in positions {
                let loaded = MapChunk::load(world, pos, ChunkStatus::StructureStarts).await?;
                if self
                    .try_claim(&loaded, &key, ClaimTarget::Origin(origin))
                    .await?
                {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}
