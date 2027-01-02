//! Read idle tracking for connections that have no keep-alive yet.

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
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
pub(crate) struct LastRead(Arc<ReadActivity>);

struct ReadActivity {
    last_read_at: SyncMutex<Instant>,
    tracking: AtomicBool,
}

impl LastRead {
    /// Wraps `read` so that every received byte restarts the timeout.
    pub(crate) fn track(read: JavaTransportRead) -> (Self, JavaTransportRead) {
        let last_read = Self(Arc::new(ReadActivity {
            last_read_at: SyncMutex::new(Instant::now()),
            tracking: AtomicBool::new(true),
        }));
        let tracked = TrackedRead {
            read,
            last_read: Some(last_read.clone()),
        };
        (last_read, Box::new(tracked))
    }

    /// releases the read clock on the reader next poll after the login handoff
    pub(crate) fn stop_tracking(&self) {
        self.0.tracking.store(false, Ordering::Relaxed);
    }

    /// Completes once no bytes have arrived for [`READ_TIMEOUT`].
    pub(crate) async fn timed_out(&self) {
        loop {
            let deadline = *self.0.last_read_at.lock() + READ_TIMEOUT;

            if Instant::now() >= deadline {
                return;
            }
            sleep_until(deadline).await;
        }
    }
}

struct TrackedRead {
    read: JavaTransportRead,
    last_read: Option<LastRead>,
}

impl AsyncRead for TrackedRead {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let Self { read, last_read } = self.get_mut();
        let reader = Pin::new(read);

        let Some(clock) = last_read else {
            return reader.poll_read(context, buffer);
        };

        if !clock.0.tracking.load(Ordering::Relaxed) {
            *last_read = None;
            return reader.poll_read(context, buffer);
        }

        let filled = buffer.filled().len();
        let result = reader.poll_read(context, buffer);

        if buffer.filled().len() > filled {
            *clock.0.last_read_at.lock() = Instant::now();
        }

        result
    }
}
