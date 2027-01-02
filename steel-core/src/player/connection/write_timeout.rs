use std::{
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use tokio::{
    io::AsyncWrite,
    time::{Sleep, sleep},
};

/// applies a timeout to a pending operation on the outbound transport
pub struct WriteTimeout<W> {
    writer: W,
    timeout: Duration,
    timer: Option<Pin<Box<Sleep>>>,
}

impl<W> WriteTimeout<W> {
    /// wraps an outbound transport with the given stall timeout
    pub const fn new(writer: W, timeout: Duration) -> Self {
        Self {
            writer,
            timeout,
            timer: None,
        }
    }

    fn poll_operation<T>(
        &mut self,
        cx: &mut Context<'_>,
        result: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if result.is_ready() {
            self.timer = None;
            return result;
        }

        let timer = self
            .timer
            .get_or_insert_with(|| Box::pin(sleep(self.timeout)));

        if timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "outbound transport stalled",
            )));
        }

        Poll::Pending
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for WriteTimeout<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.writer).poll_write(cx, buf);

        this.poll_operation(cx, result)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.writer).poll_flush(cx);

        this.poll_operation(cx, result)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.writer).poll_shutdown(cx);

        this.poll_operation(cx, result)
    }
}
