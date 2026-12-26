//! Read idle tracking for connections that have no keep-alive yet.

use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, ReadBuf},
    time::{Instant, sleep_until},
};

use steel_core::player::connection::JavaTransportRead;
use steel_utils::locks::SyncMutex;

/// Vanilla's `ReadTimeoutHandler` limit.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// When the transport last delivered bytes.
#[derive(Clone)]
pub(crate) struct LastRead(Arc<SyncMutex<Instant>>);

impl LastRead {
    /// Wraps `read` so that every received byte restarts the timeout.
    pub(crate) fn track(read: JavaTransportRead) -> (Self, JavaTransportRead) {
        let last_read = Self(Arc::new(SyncMutex::new(Instant::now())));
        let tracked = TrackedRead {
            read,
            last_read: last_read.clone(),
        };
        (last_read, Box::new(tracked))
    }

    /// Completes once no bytes have arrived for [`READ_TIMEOUT`].
    pub(crate) async fn timed_out(&self) {
        loop {
            let deadline = *self.0.lock() + READ_TIMEOUT;
            if Instant::now() >= deadline {
                return;
            }
            sleep_until(deadline).await;
        }
    }
}

struct TrackedRead {
    read: JavaTransportRead,
    last_read: LastRead,
}

impl AsyncRead for TrackedRead {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let filled = buffer.filled().len();
        let result = Pin::new(&mut self.read).poll_read(context, buffer);
        if buffer.filled().len() > filled {
            *self.last_read.0.lock() = Instant::now();
        }
        result
    }
}
