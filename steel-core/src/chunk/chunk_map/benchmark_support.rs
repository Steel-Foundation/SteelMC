//! Fixtures for benchmarking ticking-snapshot publication without a live tick
//! loop.
//!
//! Benchmark holders are Full chunks that currently satisfy entity-ticking
//! membership and own registered scheduled-tick containers with indexed heads,
//! so both full rebuilds and incremental updates can be driven directly. These
//! wrappers exist because the benchmark targets link `steel-core` as an
//! external crate while the driven methods are crate-private.

use std::sync::Arc;

use steel_registry::{vanilla_blocks, vanilla_fluids};
use steel_utils::{BlockPos, ChunkPos};

use super::ChunkMap;
use crate::bootstrap::init_globals;
use crate::chunk::Chunk;
use crate::chunk::chunk_holder::{ChunkHolder, TickingReadiness};
use crate::chunk::chunk_ticket_manager::ChunkTicketLevel;
use crate::chunk::section::{ChunkSection, Sections};
use crate::chunk::status::ChunkStatus;
use crate::world::World;
use crate::world::tick_scheduler::TickPriority;

/// Far-future deadline so benchmark ticks index heads without ever coming due.
const BENCH_TICK_TRIGGER: i64 = 1_000_000_000;

/// Inserts a Full chunk holder that currently satisfies entity-ticking
/// membership, with one block and one fluid tick indexing its container heads.
/// Does not publish a ticking snapshot.
///
/// # Panics
///
/// Panics if the fixture holder cannot make the expected readiness transition.
pub fn insert_ticking_chunk(world: &Arc<World>, pos: ChunkPos) -> Arc<ChunkHolder> {
    init_globals();
    let min_y = world.get_min_y();
    let height = world.get_height();
    let sections = (0..height / 16)
        .map(|_| ChunkSection::new_empty())
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let chunk = Chunk::new(
        Sections::from_owned(sections),
        pos,
        min_y,
        height,
        Arc::downgrade(world),
    );
    let _ = chunk.promote_to_full();
    let holder = Arc::new(ChunkHolder::new(
        pos,
        ChunkTicketLevel::ENTITY_TICKING_CHUNK,
        Some(ChunkTicketLevel::ENTITY_TICKING_CHUNK),
        min_y,
        height,
    ));
    holder.insert_chunk(chunk, ChunkStatus::Full);
    assert_eq!(
        holder.transition_ticking_readiness(TickingReadiness::EntityTicking),
        Some(TickingReadiness::Unready)
    );
    let _ = world.chunk_map.chunks.insert_sync(pos, Arc::clone(&holder));
    world.on_entity_chunk_loaded(pos);
    if let Some(full) = holder.try_full_chunk() {
        let block_pos = BlockPos::new(pos.0.x * 16 + 1, 64, pos.0.y * 16 + 1);
        let fluid_pos = BlockPos::new(pos.0.x * 16 + 2, 64, pos.0.y * 16 + 2);
        let sub_tick_order = (i64::from(pos.0.x) << 32) | i64::from(pos.0.y);
        full.schedule_block_tick(
            block_pos,
            &vanilla_blocks::STONE,
            BENCH_TICK_TRIGGER,
            TickPriority::Normal,
            sub_tick_order,
        );
        full.schedule_fluid_tick(
            fluid_pos,
            &vanilla_fluids::WATER,
            BENCH_TICK_TRIGGER,
            TickPriority::Normal,
            sub_tick_order,
        );
    }
    // Live ticket flow reconciles publications at lifecycle boundaries;
    // benchmark drivers publish snapshots directly, so keep the queue bounded.
    world.chunk_map.full_publications.drain();
    holder
}

/// Publishes a full ticking-snapshot rebuild; returns the block-ticking count.
pub fn rebuild_ticking_snapshot(chunk_map: &ChunkMap) -> usize {
    chunk_map.rebuild_ticking_chunk_snapshot()
}

/// Applies an incremental ticking-snapshot update for `dirty` positions;
/// returns the block-ticking count.
pub fn apply_ticking_snapshot_updates(chunk_map: &ChunkMap, dirty: &[ChunkPos]) -> usize {
    chunk_map.apply_ticking_snapshot_updates(dirty)
}

/// Demotes a holder out of ticking membership for benchmark transitions.
pub fn demote_ticking_chunk(holder: &ChunkHolder) {
    holder.transition_ticking_readiness(TickingReadiness::Unready);
}

/// Promotes a holder back to entity-ticking membership.
pub fn promote_ticking_chunk(holder: &ChunkHolder) {
    holder.transition_ticking_readiness(TickingReadiness::EntityTicking);
}
