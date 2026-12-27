use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncWrite, WriteHalf},
    time::{Instant, Sleep, sleep_until},
};

use rtflow_runtime::io::ControlConnection;

/// Per-connection RTSP write timeout. A peer that stops reading must not
/// pin the session, its peer slot and the shutdown grace indefinitely.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// A disarmed deadline is pushed this far out so the single `Sleep` stays
/// allocated without ever waking the task.
const IDLE_WINDOW: Duration = Duration::from_secs(3600);

/// Flush accumulated egress bytes at this size: the admission guard's counter
/// is process-wide, so one atomic per write is pure cross-core contention.
const EGRESS_FLUSH_BYTES: u64 = 64 * 1024;

pub(crate) struct TimedWriter {
    inner: WriteHalf<ControlConnection>,
    /// One timer per connection, reset per write. Building a `sleep` future
    /// per write allocated a `Box` and inserted a timer-wheel entry each time.
    timer: Pin<Box<Sleep>>,
    /// Bytes written since the last `note_egress` (see `EGRESS_FLUSH_BYTES`).
    egress: u64,
}

impl TimedWriter {
    pub(crate) fn new(inner: WriteHalf<ControlConnection>) -> Self {
        Self {
            inner,
            timer: Box::pin(sleep_until(
                Instant::now()
                    .checked_add(IDLE_WINDOW)
                    .unwrap_or_else(Instant::now),
            )),
            egress: 0,
        }
    }

    fn arm(&mut self) {
        self.timer.as_mut().reset(
            Instant::now()
                .checked_add(WRITE_TIMEOUT)
                .unwrap_or_else(Instant::now),
        );
    }

    fn disarm(&mut self) {
        self.timer.as_mut().reset(
            Instant::now()
                .checked_add(IDLE_WINDOW)
                .unwrap_or_else(Instant::now),
        );
    }

    fn record_egress(&mut self, bytes: usize) {
        self.egress = self
            .egress
            .saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
        if self.egress >= EGRESS_FLUSH_BYTES {
            self.flush_egress();
        }
    }

    fn flush_egress(&mut self) {
        if self.egress > 0 {
            rtflow_security::guard::global().note_egress(self.egress);
            self.egress = 0;
        }
    }
}

impl AsyncWrite for TimedWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.arm();
        if std::future::Future::poll(this.timer.as_mut(), cx).is_ready() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "RTSP write timeout",
            )));
        }
        match Pin::new(&mut this.inner).poll_write(cx, buf) {
            Poll::Ready(Ok(written)) => {
                this.disarm();
                this.record_egress(written);
                Poll::Ready(Ok(written))
            }
            other => other,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.arm();
        if std::future::Future::poll(this.timer.as_mut(), cx).is_ready() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "RTSP flush timeout",
            )));
        }
        match Pin::new(&mut this.inner).poll_flush(cx) {
            Poll::Ready(Ok(())) => {
                this.disarm();
                this.flush_egress();
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.flush_egress();
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

impl Drop for TimedWriter {
    fn drop(&mut self) {
        self.flush_egress();
    }
}
