//! Byte-budgeted broadcast bus for mount frames.
//!
//! `tokio::sync::broadcast` bounds the ring by frame count only. A 4K
//! keyframe and a tiny audio frame therefore consume very different amounts
//! of memory. This bus keeps both bounds: at most `max_frames` entries and at
//! most `max_bytes` of frame payload. Slow subscribers observe a `Lagged`
//! count and resume at the oldest retained frame, matching broadcast
//! semantics.
#![allow(dead_code)]

use rtflow_media::AccessUnit;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum FrameRecvError {
    /// Number of frames evicted before the receiver could read them.
    Lagged(usize),
    Closed,
}

impl std::fmt::Display for FrameRecvError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lagged(count) => write!(formatter, "frame bus lagged by {count}"),
            Self::Closed => formatter.write_str("frame bus closed"),
        }
    }
}

impl std::error::Error for FrameRecvError {}

struct State {
    frames: VecDeque<Arc<AccessUnit>>,
    bytes: usize,
    front_sequence: u64,
    next_sequence: u64,
}

pub struct FrameBus {
    // A `RwLock` was measured as a regression here: with one frame in flight
    // the receivers take the lock after the publisher released it, so there is
    // no contention to share and the read-lock bookkeeping only adds cost
    // (see docs/audits/2026-12-performance.md §5).
    state: Mutex<State>,
    notify: Notify,
    receivers: AtomicUsize,
    closed: AtomicBool,
    max_frames: usize,
    max_bytes: usize,
}

impl FrameBus {
    pub fn new(max_frames: usize, max_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                frames: VecDeque::new(),
                bytes: 0,
                front_sequence: 0,
                next_sequence: 0,
            }),
            notify: Notify::new(),
            receivers: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
            max_frames: max_frames.max(1),
            max_bytes: max_bytes.max(1),
        })
    }

    pub fn subscribe(self: &Arc<Self>) -> FrameReceiver {
        self.receivers.fetch_add(1, Ordering::AcqRel);
        let cursor = {
            let state = self.lock();
            state.next_sequence
        };
        FrameReceiver {
            bus: self.clone(),
            cursor,
            closed: false,
            track_filter: None,
            audio_viewers: None,
        }
    }

    pub fn receiver_count(&self) -> usize {
        self.receivers.load(Ordering::Relaxed)
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Publish one frame, evicting the oldest entries until both budgets fit.
    /// Returns the number of receivers that were notified (0 is valid).
    pub fn send(&self, frame: Arc<AccessUnit>) -> Result<(), FrameRecvError> {
        if self.is_closed() {
            return Err(FrameRecvError::Closed);
        }
        if frame.data.len() > self.max_bytes {
            return Err(FrameRecvError::Lagged(0));
        }
        {
            let mut state = self.lock();
            state.bytes = state.bytes.saturating_add(frame.data.len());
            state.frames.push_back(frame);
            state.next_sequence = state.next_sequence.saturating_add(1);
            while state.frames.len() > self.max_frames
                || (state.bytes > self.max_bytes && state.frames.len() > 1)
            {
                let Some(removed) = state.frames.pop_front() else {
                    break;
                };
                state.bytes = state.bytes.saturating_sub(removed.data.len());
                state.front_sequence = state.front_sequence.saturating_add(1);
            }
        }
        self.notify.notify_waiters();
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

pub struct FrameReceiver {
    bus: Arc<FrameBus>,
    cursor: u64,
    closed: bool,
    /// Only deliver frames for this track (None = all tracks). WebRTC sends one
    /// track per sender; without this filter a video sender also packetizes and
    /// encrypts the other video track (main + sub) into the same RTP stream.
    track_filter: Option<u8>,
    /// Per-mount audio viewer count incremented by `Mount` when this receiver
    /// includes an audio track. Dropping the receiver releases the count so the
    /// source can stop the expensive Opus encoder when only video is watched.
    audio_viewers: Option<Arc<AtomicUsize>>,
}

impl FrameReceiver {
    /// Restrict this receiver to one track (see [`Mount`](crate::Mount)).
    pub(crate) fn filter_track(&mut self, track_id: u8) {
        self.track_filter = Some(track_id);
    }

    /// Count this receiver as an audio viewer until it is dropped.
    pub(crate) fn count_audio_viewer(&mut self, viewers: Arc<AtomicUsize>) {
        if self.audio_viewers.is_none() {
            viewers.fetch_add(1, Ordering::Relaxed);
            self.audio_viewers = Some(viewers);
        }
    }

    fn delivers(&self, track_id: u8) -> bool {
        self.track_filter.is_none_or(|wanted| wanted == track_id)
    }

    pub async fn recv(&mut self) -> Result<Arc<AccessUnit>, FrameRecvError> {
        loop {
            // Register before inspecting state so a send between lock release
            // and await cannot be lost. Registration alone is not enough:
            // `Notify::notified()` only joins the waiter list on its first
            // poll and `send` uses `notify_waiters` (which stores no permit),
            // so a send landing between the state check and the await would be
            // dropped and the frame would wait for the *next* send. Enabling
            // the waiter up front closes that window.
            let notified = self.bus.notify.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            {
                let state = self.bus.lock();
                if self.cursor < state.front_sequence {
                    let dropped = state.front_sequence.saturating_sub(self.cursor) as usize;
                    self.cursor = state.front_sequence;
                    return Err(FrameRecvError::Lagged(dropped));
                }
                if self.cursor < state.next_sequence {
                    let index = self.cursor.saturating_sub(state.front_sequence) as usize;
                    let Some(frame) = state.frames.get(index).cloned() else {
                        self.closed = true;
                        return Err(FrameRecvError::Closed);
                    };
                    self.cursor = self.cursor.saturating_add(1);
                    if !self.delivers(frame.track_id) {
                        continue;
                    }
                    return Ok(frame);
                }
                if self.bus.is_closed() {
                    self.closed = true;
                    return Err(FrameRecvError::Closed);
                }
            }
            notified.await;
        }
    }

    pub fn try_recv(&mut self) -> Result<Arc<AccessUnit>, FrameRecvError> {
        loop {
            let state = self.bus.lock();
            if self.cursor < state.front_sequence {
                let dropped = state.front_sequence.saturating_sub(self.cursor) as usize;
                self.cursor = state.front_sequence;
                return Err(FrameRecvError::Lagged(dropped));
            }
            if self.cursor < state.next_sequence {
                let index = self.cursor.saturating_sub(state.front_sequence) as usize;
                let Some(frame) = state.frames.get(index).cloned() else {
                    return Err(FrameRecvError::Closed);
                };
                self.cursor = self.cursor.saturating_add(1);
                if !self.delivers(frame.track_id) {
                    continue;
                }
                return Ok(frame);
            }
            if self.bus.is_closed() {
                return Err(FrameRecvError::Closed);
            }
            return Err(FrameRecvError::Lagged(0));
        }
    }
}

impl Drop for FrameReceiver {
    fn drop(&mut self) {
        self.bus.receivers.fetch_sub(1, Ordering::AcqRel);
        if let Some(viewers) = &self.audio_viewers {
            viewers.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtflow_media::Codec;
    use std::time::Duration;

    fn frame(timestamp: u32, size: usize) -> AccessUnit {
        AccessUnit {
            nal_offsets: None,
            track_id: 0,
            codec: Codec::H264,
            pts: Duration::ZERO,
            dts: None,
            rtp_timestamp: timestamp,
            is_keyframe: true,
            data: bytes::Bytes::from(vec![0u8; size]),
        }
    }

    #[tokio::test]
    async fn byte_budget_evicts_oldest_and_reports_lag() {
        let bus = FrameBus::new(16, 10);
        let mut receiver = bus.subscribe();
        bus.send(Arc::new(frame(1, 6))).unwrap();
        bus.send(Arc::new(frame(2, 6))).unwrap();
        assert!(matches!(
            receiver.recv().await,
            Err(FrameRecvError::Lagged(1))
        ));
        let delivered = receiver.recv().await.unwrap();
        assert_eq!(delivered.rtp_timestamp, 2);
    }

    #[tokio::test]
    async fn recv_wakes_on_send_and_on_close() {
        let bus = FrameBus::new(4, 1024);
        let mut receiver = bus.subscribe();
        let sender = bus.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            sender.send(Arc::new(frame(7, 1))).unwrap();
        });
        let delivered = tokio::time::timeout(Duration::from_secs(1), receiver.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivered.rtp_timestamp, 7);

        let mut receiver = bus.subscribe();
        let sender = bus.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            sender.close();
        });
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), receiver.recv())
                .await
                .unwrap(),
            Err(FrameRecvError::Closed)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recv_does_not_lose_a_send_that_races_the_state_check() {
        // A send that lands between the receiver's state check and its await
        // must still wake it. Before the waiter was enabled up front, such a
        // frame slept until the next send (one frame period of extra latency,
        // or a stall when the publisher paused).
        for _ in 0..5_000 {
            let bus = FrameBus::new(4, 1024);
            let mut receiver = bus.subscribe();
            let sender = bus.clone();
            let producer = tokio::spawn(async move {
                sender.send(Arc::new(frame(1, 1))).unwrap();
            });
            let delivered = tokio::time::timeout(Duration::from_millis(250), receiver.recv())
                .await
                .expect("lost wakeup: recv slept through a send")
                .expect("frame delivered");
            assert_eq!(delivered.rtp_timestamp, 1);
            producer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn subscriber_starts_at_next_frame() {
        let bus = FrameBus::new(8, 1024);
        bus.send(Arc::new(frame(1, 1))).unwrap();
        let mut receiver = bus.subscribe();
        bus.send(Arc::new(frame(2, 1))).unwrap();
        assert_eq!(receiver.recv().await.unwrap().rtp_timestamp, 2);
    }

    #[tokio::test]
    async fn lag_reports_evicted_count_and_resumes_at_oldest() {
        let bus = FrameBus::new(2, 1024);
        let mut receiver = bus.subscribe();
        for timestamp in 1..=4 {
            bus.send(Arc::new(frame(timestamp, 1))).unwrap();
        }
        assert!(matches!(
            receiver.recv().await,
            Err(FrameRecvError::Lagged(2))
        ));
        assert_eq!(receiver.recv().await.unwrap().rtp_timestamp, 3);
        assert_eq!(receiver.recv().await.unwrap().rtp_timestamp, 4);
    }

    #[tokio::test]
    async fn close_drains_buffered_frames_then_closes() {
        let bus = FrameBus::new(8, 1024);
        let mut receiver = bus.subscribe();
        bus.send(Arc::new(frame(1, 1))).unwrap();
        bus.close();
        assert_eq!(receiver.recv().await.unwrap().rtp_timestamp, 1);
        assert!(matches!(receiver.recv().await, Err(FrameRecvError::Closed)));
    }

    #[tokio::test]
    async fn receiver_count_tracks_subscription_drop() {
        let bus = FrameBus::new(8, 1024);
        assert_eq!(bus.receiver_count(), 0);
        let first = bus.subscribe();
        let second = bus.subscribe();
        assert_eq!(bus.receiver_count(), 2);
        drop(first);
        assert_eq!(bus.receiver_count(), 1);
        drop(second);
        assert_eq!(bus.receiver_count(), 0);
    }

    #[tokio::test]
    async fn oversized_frame_is_rejected_without_evicting() {
        let bus = FrameBus::new(4, 8);
        let mut receiver = bus.subscribe();
        assert!(bus.send(Arc::new(frame(1, 16))).is_err());
        bus.send(Arc::new(frame(2, 4))).unwrap();
        assert_eq!(receiver.recv().await.unwrap().rtp_timestamp, 2);
    }

    #[tokio::test]
    async fn track_filter_delivers_only_the_requested_track() {
        let bus = FrameBus::new(8, 1024);
        let mut receiver = bus.subscribe();
        receiver.filter_track(1);
        let mut first = frame(1, 1);
        first.track_id = 0;
        let mut second = frame(2, 1);
        second.track_id = 1;
        bus.send(Arc::new(first)).unwrap();
        bus.send(Arc::new(second)).unwrap();
        // The audio/video of track 0 is skipped without surfacing a lag.
        assert_eq!(receiver.recv().await.unwrap().track_id, 1);
        assert_eq!(receiver.try_recv().unwrap_err(), FrameRecvError::Lagged(0));
    }

    #[tokio::test]
    async fn audio_viewer_count_is_released_on_receiver_drop() {
        let bus = FrameBus::new(8, 1024);
        let viewers = Arc::new(AtomicUsize::new(0));
        let mut receiver = bus.subscribe();
        receiver.count_audio_viewer(viewers.clone());
        assert_eq!(viewers.load(Ordering::Relaxed), 1);
        drop(receiver);
        assert_eq!(viewers.load(Ordering::Relaxed), 0);
    }
}
