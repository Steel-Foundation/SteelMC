//! Neighborhood chunk holder cache and step-error types used by chunk generation stages.

use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, OnceLock},
};

use crate::chunk::chunk_holder::{ChunkHolder, ChunkSaveDependency};

static EMPTY_CACHE: OnceLock<Arc<ChunkHolderCache>> = OnceLock::new();

/// Why a scheduled chunk step did not complete.
#[derive(Debug, thiserror::Error)]
pub enum ChunkStepError {
    /// The step was cancelled or its status could not be reached.
    #[error("chunk step unavailable")]
    Unavailable,
    /// Loading the chunk from storage failed.
    #[error(transparent)]
    Load(Arc<io::Error>),
}

/// A pinned future representing a neighbor's readiness (used by region generation and tests).
pub type NeighborReady = Pin<Box<dyn Future<Output = Result<(), ChunkStepError>> + Send + Sync>>;

/// A pre-filled, row-major cache of neighboring chunk holders.
pub struct ChunkHolderCache {
    bounds: CacheBounds,
    entries: ChunkHolderCacheEntries,
}

enum ChunkHolderCacheEntries {
    Empty,
    Scoped(Vec<Arc<ChunkHolder>>),
    /// Each guard owns the holder reference and keeps it pinned until the step finishes.
    Pinned(Vec<ChunkSaveDependency>),
    /// Sparse pinned window (used by Light's radius-2 cache when distance-2 chunks are optional).
    PinnedSparse(Vec<Option<ChunkSaveDependency>>),
}

impl ChunkHolderCache {
    /// Returns a shared zero-allocation empty cache for radius-0 stages.
    #[must_use]
    pub(crate) fn empty() -> Arc<Self> {
        Arc::clone(EMPTY_CACHE.get_or_init(|| {
            Arc::new(Self {
                bounds: CacheBounds {
                    min_x: 0,
                    min_z: 0,
                    size: 0,
                },
                entries: ChunkHolderCacheEntries::Empty,
            })
        }))
    }

    /// Creates a cache for work whose callers already own the holder lifecycle.
    #[must_use]
    pub fn create(
        center_x: i32,
        center_z: i32,
        radius: i32,
        mut factory: impl FnMut(i32, i32) -> Arc<ChunkHolder>,
    ) -> Self {
        let bounds = CacheBounds::new(center_x, center_z, radius);
        let entries = bounds.positions().map(|(x, z)| factory(x, z)).collect();
        Self {
            bounds,
            entries: ChunkHolderCacheEntries::Scoped(entries),
        }
    }

    /// Creates a dense pinned cache from pre-collected row-major save dependencies.
    #[must_use]
    pub(crate) fn from_pinned(
        center_x: i32,
        center_z: i32,
        radius: i32,
        entries: Vec<ChunkSaveDependency>,
    ) -> Self {
        let bounds = CacheBounds::new(center_x, center_z, radius);
        debug_assert_eq!(entries.len(), (bounds.size * bounds.size) as usize);
        Self {
            bounds,
            entries: ChunkHolderCacheEntries::Pinned(entries),
        }
    }

    /// Creates a sparse pinned cache from pre-collected row-major optional save dependencies.
    #[must_use]
    pub(crate) fn from_pinned_sparse(
        center_x: i32,
        center_z: i32,
        radius: i32,
        entries: Vec<Option<ChunkSaveDependency>>,
    ) -> Self {
        let bounds = CacheBounds::new(center_x, center_z, radius);
        debug_assert_eq!(entries.len(), (bounds.size * bounds.size) as usize);
        Self {
            bounds,
            entries: ChunkHolderCacheEntries::PinnedSparse(entries),
        }
    }

    /// Gets a reference to a holder by chunk coordinates.
    ///
    /// # Panics
    /// Panics if coordinates are out of bounds.
    #[must_use]
    pub fn get(&self, x: i32, z: i32) -> &Arc<ChunkHolder> {
        let Some(holder) = self.try_get(x, z) else {
            panic!(
                "Out of bounds: ({x}, {z}) vs [({}, {}) to ({}, {})]",
                self.bounds.min_x,
                self.bounds.min_z,
                self.bounds.min_x + self.bounds.size - 1,
                self.bounds.min_z + self.bounds.size - 1
            );
        };
        holder
    }

    /// Gets a reference to a holder by chunk coordinates, if present.
    #[must_use]
    pub fn try_get(&self, x: i32, z: i32) -> Option<&Arc<ChunkHolder>> {
        let rel_x = x - self.bounds.min_x;
        let rel_z = z - self.bounds.min_z;
        if rel_x < 0 || rel_x >= self.bounds.size || rel_z < 0 || rel_z >= self.bounds.size {
            return None;
        }

        let index = (rel_z * self.bounds.size + rel_x) as usize;
        match &self.entries {
            ChunkHolderCacheEntries::Empty => None,
            ChunkHolderCacheEntries::Scoped(holders) => holders.get(index),
            ChunkHolderCacheEntries::Pinned(dependencies) => {
                dependencies.get(index).map(ChunkSaveDependency::holder)
            }
            ChunkHolderCacheEntries::PinnedSparse(dependencies) => dependencies
                .get(index)
                .and_then(|entry| entry.as_ref().map(ChunkSaveDependency::holder)),
        }
    }
}

struct CacheBounds {
    min_x: i32,
    min_z: i32,
    size: i32,
}

impl CacheBounds {
    const fn new(center_x: i32, center_z: i32, radius: i32) -> Self {
        Self {
            min_x: center_x - radius,
            min_z: center_z - radius,
            size: radius * 2 + 1,
        }
    }

    fn positions(&self) -> impl ExactSizeIterator<Item = (i32, i32)> + '_ {
        (0..self.size * self.size).map(|index| {
            (
                self.min_x + index % self.size,
                self.min_z + index / self.size,
            )
        })
    }
}
