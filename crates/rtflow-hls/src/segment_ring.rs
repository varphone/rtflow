use super::segmenter::Segment;
use std::collections::VecDeque;
use std::sync::RwLock;

/// Hard upper bound for the sliding window. A typo in configuration must not
/// pin arbitrarily many segments (and their keyframes) in memory.
pub const MAX_SEGMENTS: usize = 128;

/// Default retained-bytes ceiling for one ring. Segment count alone does
/// not bound memory: 128 segments of a high-bitrate stream can be hundreds
/// of MiB.
pub const DEFAULT_MAX_RETAINED_BYTES: usize = 128 * 1024 * 1024;

struct RingState {
    segments: VecDeque<Segment>,
    total_bytes: usize,
}

/// Bounded ring buffer for completed segments.
pub struct SegmentRing {
    segments: RwLock<RingState>,
    /// Playlist window (`EXT-X-MEDIA-SEQUENCE` .. last).
    playlist_segments: usize,
    /// Total retained segments. Larger than the playlist window so a
    /// client that falls behind (background tab, slow segment fetch) can
    /// still fetch a segment that has just left the playlist instead of
    /// retrying a 404 forever.
    max_segments: usize,
    /// Retained-bytes ceiling applied in addition to the segment count.
    max_bytes: usize,
    /// Signalled after an accepted [`SegmentRing::push`], so blocking
    /// playlist reloads wait for the next segment instead of polling.
    pushed: tokio::sync::Notify,
}

impl SegmentRing {
    pub fn new(max_segments: usize) -> Self {
        Self::with_retention(max_segments, max_segments)
    }

    /// `playlist_segments` is the advertised window; `retained_segments`
    /// (at least the window) is kept for late segment requests.
    pub fn with_retention(playlist_segments: usize, retained_segments: usize) -> Self {
        Self::with_retention_and_bytes(
            playlist_segments,
            retained_segments,
            DEFAULT_MAX_RETAINED_BYTES,
        )
    }

    pub fn with_retention_and_bytes(
        playlist_segments: usize,
        retained_segments: usize,
        max_bytes: usize,
    ) -> Self {
        let retained = retained_segments.clamp(1, MAX_SEGMENTS);
        let playlist = playlist_segments.clamp(1, retained);
        Self {
            segments: RwLock::new(RingState {
                segments: VecDeque::with_capacity(retained),
                total_bytes: 0,
            }),
            playlist_segments: playlist,
            max_segments: retained,
            max_bytes: max_bytes.max(1),
            pushed: tokio::sync::Notify::new(),
        }
    }

    /// Push a new segment, evicting the oldest while over either budget.
    pub fn push(&self, segment: Segment) {
        let segment_bytes = segment.init.len().saturating_add(segment.data.len());
        let mut state = self
            .segments
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A segmenter restart or a racing producer must never insert an
        // older sequence after a newer one: the playlist would go
        // 114,115,116,115 and hls.js would treat it as a seek backwards.
        if state
            .segments
            .back()
            .is_some_and(|last| segment.sequence <= last.sequence)
        {
            return;
        }
        state.segments.push_back(segment);
        state.total_bytes = state.total_bytes.saturating_add(segment_bytes);
        while state.segments.len() > 1
            && (state.segments.len() > self.max_segments || state.total_bytes > self.max_bytes)
        {
            if let Some(evicted) = state.segments.pop_front() {
                state.total_bytes = state
                    .total_bytes
                    .saturating_sub(evicted.init.len().saturating_add(evicted.data.len()));
            }
        }
        drop(state);
        self.pushed.notify_waiters();
    }

    /// Get a snapshot of all segments (for playlist generation).
    pub fn snapshot(&self) -> Vec<Segment> {
        let segments = self
            .segments
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut snapshot: Vec<Segment> = segments
            .segments
            .iter()
            .rev()
            .take(self.playlist_segments)
            .cloned()
            .collect();
        // Push already enforces monotonic order, but sorting makes the
        // playlist deterministic even if a future producer changes that.
        snapshot.sort_by_key(|segment| segment.sequence);
        snapshot
    }

    /// Sequence number of the newest segment.
    ///
    /// Blocking playlist reloads only need the edge, not a cloned window:
    /// `snapshot()` clones every retained segment and sorts it.
    pub fn latest_sequence(&self) -> Option<u64> {
        let segments = self
            .segments
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        segments.segments.back().map(|segment| segment.sequence)
    }

    /// Future that resolves when a segment is pushed.
    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.pushed.notified()
    }

    /// Get the latest init segment data.
    pub fn latest_init(&self) -> Option<bytes::Bytes> {
        let segments = self
            .segments
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        segments.segments.back().map(|s| s.init.clone())
    }

    /// Get a specific segment by sequence number.
    pub fn get(&self, sequence: u64) -> Option<Segment> {
        let segments = self
            .segments
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let first = segments.segments.front()?.sequence;
        let last = segments.segments.back()?.sequence;
        if sequence < first || sequence > last {
            return None;
        }
        // Do not index by (sequence - first): a dropped segment (e.g. a
        // broadcast lag in an older producer) leaves a gap and would make
        // every later segment 404, which hls.js retries indefinitely.
        segments
            .segments
            .iter()
            .find(|segment| segment.sequence == sequence)
            .cloned()
    }

    /// Remove all segments (mount restart/reuse).
    pub fn clear(&self) {
        let mut state = self
            .segments
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.segments.clear();
        state.total_bytes = 0;
    }

    /// Number of segments currently stored.
    pub fn len(&self) -> usize {
        self.segments
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .segments
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.segments
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .segments
            .is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_capacity_is_normalized_without_panicking() {
        let ring = SegmentRing::new(0);
        assert!(ring.is_empty());
    }

    #[test]
    fn oversized_window_is_clamped() {
        let ring = SegmentRing::new(usize::MAX);
        assert_eq!(ring.max_segments, MAX_SEGMENTS);
    }
}

#[cfg(test)]
mod retention_tests {
    use super::*;
    use crate::segmenter::Segment;
    use bytes::Bytes;
    use std::time::Duration;

    fn segment(sequence: u64) -> Segment {
        Segment {
            sequence,
            duration: Duration::from_secs(1),
            init: Bytes::new(),
            data: Bytes::new(),
            starts_with_keyframe: true,
            discontinuity: false,
            discontinuity_sequence: None,
            timestamp: Duration::from_secs(sequence),
            format: crate::segmenter::SegmentFormat::Fmp4,
            subtitles: Vec::new(),
            events: Vec::new(),
        }
    }

    #[test]
    fn playlist_window_is_smaller_than_retention() {
        let ring = SegmentRing::with_retention(2, 5);
        for sequence in 0..5 {
            ring.push(segment(sequence));
        }
        let playlist = ring.snapshot();
        assert_eq!(
            playlist.iter().map(|s| s.sequence).collect::<Vec<_>>(),
            vec![3, 4]
        );
        assert!(
            ring.get(0).is_some(),
            "evicted playlist segment stays fetchable"
        );
        assert_eq!(ring.len(), 5);
    }

    #[test]
    fn byte_budget_evicts_oldest_but_keeps_newest() {
        let ring = SegmentRing::with_retention_and_bytes(3, 8, 10);
        for sequence in 0..4u64 {
            let mut seg = segment(sequence);
            seg.data = Bytes::from(vec![0u8; 4]);
            ring.push(seg);
        }
        assert_eq!(ring.len(), 2);
        assert!(ring.get(0).is_none());
        assert!(ring.get(3).is_some());
        assert_eq!(ring.latest_sequence(), Some(3));
    }
}
