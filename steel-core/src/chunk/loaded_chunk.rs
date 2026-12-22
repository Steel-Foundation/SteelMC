use std::{io, sync::Arc};

use steel_utils::ChunkPos;

use crate::{
    chunk::{
        chunk_holder::ChunkHolder,
        chunk_request::{ChunkRequestHandle, ChunkTicketKind},
        status::ChunkStatus,
    },
    world::World,
};

/// Retains a loaded holder and any ticket used to obtain it while chunk data is read.
pub(crate) struct LoadedChunk {
    pub(crate) holder: Arc<ChunkHolder>,
    _request: Option<ChunkRequestHandle>,
}

impl LoadedChunk {
    pub(crate) fn get_loaded(world: &World, pos: ChunkPos, status: ChunkStatus) -> Option<Self> {
        let holder = world
            .chunk_map
            .chunks
            .read_sync(&pos, |_, holder| Arc::clone(holder))?;
        holder.try_chunk(status)?;
        // Retaining the holder prevents unload finalization while it is read.
        Some(Self {
            holder,
            _request: None,
        })
    }

    /// Uses an existing chunk's permitted generation work without adding a ticket.
    pub(crate) async fn load_if_present(
        world: &Arc<World>,
        pos: ChunkPos,
        status: ChunkStatus,
    ) -> io::Result<Option<Self>> {
        let Some(holder) = world
            .chunk_map
            .chunks
            .read_sync(&pos, |_, holder| Arc::clone(holder))
        else {
            return Ok(None);
        };
        if holder.is_status_disallowed(status) {
            return Ok(None);
        }
        if holder.try_chunk(status).is_none()
            && (!world
                .chunk_map
                .schedule_existing_chunk_generation(&holder, status)
                || holder.await_chunk_or_load_error(status).await?.is_none())
        {
            return Ok(None);
        }
        Ok(Some(Self {
            holder,
            _request: None,
        }))
    }

    pub(crate) async fn load(
        world: &Arc<World>,
        pos: ChunkPos,
        status: ChunkStatus,
        ticket_kind: ChunkTicketKind,
    ) -> io::Result<Self> {
        if let Some(chunk) = Self::get_loaded(world, pos, status) {
            return Ok(chunk);
        }
        let request = world.chunk_map.request_chunk(pos, status, ticket_kind);
        Self::from_request(request).await
    }

    pub(crate) async fn from_request(request: ChunkRequestHandle) -> io::Result<Self> {
        let holder = request.wait_for_single_chunk().await?;
        Ok(Self {
            holder,
            _request: Some(request),
        })
    }
}
