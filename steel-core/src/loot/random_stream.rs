//! One shared random stream that loot evaluations use in turn.

use std::{
    cell::RefCell,
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use parking_lot::ReentrantMutex;

use steel_utils::random::RandomSource;

use super::{OperationError, OperationResult};

/// Worlds that tick in parallel wait for each other here, so each evaluation
/// draws all of its values without another one in between.
pub(crate) struct RandomStream {
    // Reentrant so an evaluation nested inside another one of the same stream
    // reports an error instead of deadlocking.
    random: ReentrantMutex<RefCell<RandomSource>>,
    revision: Arc<AtomicU64>,
}

impl RandomStream {
    pub(crate) const fn new(random: RandomSource, revision: Arc<AtomicU64>) -> Self {
        Self {
            random: ReentrantMutex::new(RefCell::new(random)),
            revision,
        }
    }

    pub(super) fn with_random<T>(
        &self,
        evaluate: impl FnOnce(&mut RandomSource) -> OperationResult<T>,
    ) -> OperationResult<T> {
        let stream = self.random.lock();
        let mut random = stream.try_borrow_mut().map_err(|_| {
            OperationError::RandomUnavailable("random stream is already being evaluated")
        })?;
        let result = evaluate(&mut random);
        self.revision.fetch_add(1, Ordering::Release);
        result
    }

    pub(super) fn persistent_state(&self) -> io::Result<[i64; 2]> {
        let stream = self.random.lock();
        let random = stream.try_borrow().map_err(io::Error::other)?;
        let RandomSource::Xoroshiro(random) = &*random else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "named sequence is not a Xoroshiro source",
            ));
        };
        Ok(random.state().map(u64::cast_signed))
    }
}
