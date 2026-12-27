//! Bounded WHEP client media receive queue admission.

use std::sync::atomic::{AtomicUsize, Ordering};

use rtflow_media::AccessUnit;
use tokio::sync::mpsc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EnqueueOutcome {
    Sent,
    DroppedNewest,
    Closed,
}

/// Live semantics: never block the depacketizer/RTP receive task; when the
/// consumer is too slow (by count or by bytes), drop the newest unit instead
/// of stalling the socket.
pub(super) fn enqueue_unit(
    sender: &mpsc::Sender<AccessUnit>,
    queued_bytes: &AtomicUsize,
    max_bytes: usize,
    unit: AccessUnit,
) -> EnqueueOutcome {
    let len = unit.data.len();
    let byte_bounded = max_bytes > 0;
    if byte_bounded {
        let reserved = queued_bytes.fetch_add(len, Ordering::Relaxed);
        if len > max_bytes || reserved > max_bytes.saturating_sub(len.min(max_bytes)) {
            let _ = queued_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                Some(current.saturating_sub(len))
            });
            tracing::debug!("WHEP client receive queue byte budget full; dropping frame");
            return EnqueueOutcome::DroppedNewest;
        }
    }
    match sender.try_send(unit) {
        Ok(()) => EnqueueOutcome::Sent,
        Err(mpsc::error::TrySendError::Full(_)) => {
            if byte_bounded {
                let _ = queued_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                    Some(current.saturating_sub(len))
                });
            }
            tracing::debug!("WHEP client receive queue full; dropping frame");
            EnqueueOutcome::DroppedNewest
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {
            if byte_bounded {
                let _ = queued_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                    Some(current.saturating_sub(len))
                });
            }
            EnqueueOutcome::Closed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtflow_media::Codec;
    use std::time::Duration;

    fn unit(rtp_timestamp: u32) -> AccessUnit {
        AccessUnit {
            nal_offsets: None,
            track_id: 0,
            codec: Codec::H264,
            pts: Duration::from_millis(u64::from(rtp_timestamp)),
            dts: None,
            rtp_timestamp,
            is_keyframe: true,
            data: bytes::Bytes::from_static(&[0, 0, 0, 1, 0x65]),
        }
    }

    #[tokio::test]
    async fn queue_full_drops_newest_without_stalling() {
        let (tx, mut rx) = mpsc::channel(1);
        let queued = AtomicUsize::new(0);
        assert_eq!(enqueue_unit(&tx, &queued, 0, unit(1)), EnqueueOutcome::Sent);
        assert_eq!(
            enqueue_unit(&tx, &queued, 0, unit(2)),
            EnqueueOutcome::DroppedNewest
        );
        assert_eq!(rx.recv().await.unwrap().rtp_timestamp, 1);
        drop(rx);
        assert_eq!(
            enqueue_unit(&tx, &queued, 0, unit(3)),
            EnqueueOutcome::Closed
        );
    }

    #[tokio::test]
    async fn queue_byte_budget_drops_newest_until_consumed() {
        let (tx, mut rx) = mpsc::channel(16);
        let queued = AtomicUsize::new(0);
        assert_eq!(enqueue_unit(&tx, &queued, 8, unit(1)), EnqueueOutcome::Sent);
        assert_eq!(
            enqueue_unit(&tx, &queued, 8, unit(2)),
            EnqueueOutcome::DroppedNewest
        );
        let first = rx.recv().await.unwrap();
        let _ = queued.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            Some(current.saturating_sub(first.data.len()))
        });
        assert_eq!(enqueue_unit(&tx, &queued, 8, unit(3)), EnqueueOutcome::Sent);
    }
}
