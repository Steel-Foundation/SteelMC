//! Simulation propagation stops at the block-ticking boundary.

pub use super::chunk_tracker::ChunkLevelChange as SimulationLevelChange;
use super::{chunk_ticket_manager::ChunkTicketLevel, chunk_tracker::ChunkTracker};

/// Vanilla's simulation tracker, with an independent graph and ticking limit.
pub type SimulationTicketManager = ChunkTracker<{ ChunkTicketLevel::BLOCK_TICKING_CHUNK.raw() }>;
