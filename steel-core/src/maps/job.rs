use std::{
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll, Waker},
};

use crate::server::jobs::{JobPoll, ServerJob, ServerJobContext};

/// Map work that waits for chunks or generation workers across server ticks.
pub(super) struct MapJob {
    future: Pin<Box<dyn Future<Output = io::Result<()>> + Send>>,
}

impl MapJob {
    pub(super) fn new(future: impl Future<Output = io::Result<()>> + Send + 'static) -> Self {
        Self {
            future: Box::pin(future),
        }
    }

    pub(super) fn advance(&mut self) -> JobPoll {
        match self
            .future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Pending => JobPoll::Pending,
            Poll::Ready(result) => {
                if let Err(error) = result {
                    log::error!("Map update failed: {error}");
                }
                JobPoll::Finished
            }
        }
    }
}

impl ServerJob for MapJob {
    fn poll(&mut self, _: &mut ServerJobContext) -> JobPoll {
        self.advance()
    }
    fn must_complete_before_shutdown(&self) -> bool {
        true
    }
}
