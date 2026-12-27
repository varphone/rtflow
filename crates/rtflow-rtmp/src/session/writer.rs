//! RTMP writer task: vectored chunk writes gated by a byte budget.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::super::chunk::{Chunker, RtmpMessage};
/// Byte budget for queued RTMP writer messages per connection.
pub(crate) const RTMP_WRITER_BYTE_BUDGET: usize = 4 * 1024 * 1024;

/// Sending side of the writer channel: acquires byte-budget permits
/// before queueing (released by the writer task after the write), so a
/// slow reader bounds queued payload bytes instead of message count.
#[derive(Clone)]
pub(crate) struct RtmpWriterHandle {
    pub(crate) tx: mpsc::Sender<RtmpMessage>,
    pub(crate) permits: Arc<Semaphore>,
    pub(crate) cancel: CancellationToken,
}

impl RtmpWriterHandle {
    pub(crate) async fn send(
        &self,
        msg: RtmpMessage,
    ) -> std::result::Result<(), mpsc::error::SendError<RtmpMessage>> {
        let cost = msg.payload.len().clamp(1, RTMP_WRITER_BYTE_BUDGET);
        let permit = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return Err(mpsc::error::SendError(msg)),
            permit = self.permits.acquire_many(u32::try_from(cost).unwrap_or(u32::MAX)) => match permit {
                Ok(permit) => permit,
                Err(_) => return Err(mpsc::error::SendError(msg)),
            },
        };
        match self.tx.send(msg).await {
            Ok(()) => {
                // Ownership of the permits transfers to the writer task,
                // which releases them after the write completes.
                std::mem::forget(permit);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}

pub(crate) fn spawn_writer<W>(
    write_half: W,
    chunk_size: u32,
    write_timeout: Duration,
    mut rx: mpsc::Receiver<RtmpMessage>,
    cancel: CancellationToken,
    permits: Arc<Semaphore>,
) -> (JoinHandle<()>, oneshot::Receiver<()>)
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (done_tx, done_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let mut write_stream = write_half;
        let mut chunker = Chunker::new();
        chunker.set_chunk_size(chunk_size);
        // One reusable deadline timer for every message instead of a fresh
        // timeout future (timer-wheel registration) per write.
        let mut write_sleep = Box::pin(tokio::time::sleep(Duration::from_secs(3600)));

        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                msg = rx.recv() => {
                    let Some(msg) = msg else { break };
                    // Vectored write: chunk headers come from the chunker's
                    // small reusable buffer and payload slices borrow the
                    // message, so a frame is never copied into a staging
                    // buffer. Batches of 16 chunks keep the IoSlice array
                    // on the stack.
                    let cost = msg.payload.len().clamp(1, RTMP_WRITER_BYTE_BUDGET);
                    chunker.prepare(&msg);
                    let deadline = tokio::time::Instant::now()
                        .checked_add(write_timeout)
                        .unwrap_or_else(tokio::time::Instant::now);
                    let mut failed = false;
                    for batch in chunker.header_ranges().chunks(16) {
                        let mut slices: [std::io::IoSlice<'_>; 32] = std::array::from_fn(|_| std::io::IoSlice::new(&[][..]));
                        let mut n = 0usize;
                        for (header_range, payload_range) in batch {
                            if let Some(slot) = slices.get_mut(n) {
                                *slot = std::io::IoSlice::new(chunker.header_buf().get(header_range.clone()).unwrap_or(&[]));
                                n = n.saturating_add(1);
                            }
                            if !payload_range.is_empty()
                                && let Some(slot) = slices.get_mut(n)
                            {
                                *slot = std::io::IoSlice::new(msg.payload.get(payload_range.clone()).unwrap_or(&[]));
                                n = n.saturating_add(1);
                            }
                        }
                        write_sleep.as_mut().reset(deadline);
                        let write_fut = async {
                            // Drive write_vectored to completion (tokio has
                            // no write_all_vectored), advancing an
                            // (index, skip) cursor over the stack slices.
                            let mut idx = 0usize;
                            let mut skip = 0usize;
                            while idx < n {
                                let written = if skip == 0 {
                                    write_stream.write_vectored(slices.get(idx..n).unwrap_or(&[])).await
                                } else {
                                    let mut effective: Vec<std::io::IoSlice<'_>> =
                                        Vec::with_capacity(n.saturating_sub(idx));
                                    effective.push(std::io::IoSlice::new(slices.get(idx).and_then(|slice| slice.get(skip..)).unwrap_or(&[])));
                                    effective.extend_from_slice(slices.get(idx.saturating_add(1)..n).unwrap_or(&[]));
                                    write_stream.write_vectored(&effective).await
                                };
                                let mut written = written?;
                                if written == 0 {
                                    return Err(std::io::Error::new(
                                        std::io::ErrorKind::WriteZero,
                                        "failed to write whole buffer",
                                    ));
                                }
                                while written > 0 && idx < n {
                                    let available = slices.get(idx).map_or(0, |slice| slice.len().saturating_sub(skip));
                                    if written < available {
                                        skip = skip.saturating_add(written);
                                        written = 0;
                                    } else {
                                        written = written.saturating_sub(available);
                                        idx = idx.saturating_add(1);
                                        skip = 0;
                                    }
                                }
                            }
                            Ok::<(), std::io::Error>(())
                        };
                        tokio::pin!(write_fut);
                        let write_result = tokio::select! {
                            biased;
                            result = &mut write_fut => result,
                            _ = &mut write_sleep => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "rtmp write timed out")),
                        };
                        if write_result.is_err() {
                            failed = true;
                            break;
                        }
                    }
                    // Release the byte-budget permits this message held
                    // while queued (acquired by RtmpWriterHandle::send).
                    permits.add_permits(cost);
                    if failed {
                        break;
                    }
                }
            }
        }
        let _ = done_tx.send(());
    });
    (task, done_rx)
}
