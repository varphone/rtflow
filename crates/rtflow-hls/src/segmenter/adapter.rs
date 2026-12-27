use super::{Segment, Segmenter, SegmenterConfig};
use bytes::{Bytes, BytesMut};
use rtflow_core::error::Result;
use rtflow_media::{AccessUnit, MediaDescription, Muxer};
use tokio::sync::broadcast;

/// [`Muxer`] adapter over the broadcast-based [`Segmenter`]: completed
/// segments are drained into one concatenated media stream (init segment
/// first and again on discontinuity, then each media segment). Segment
/// cuts, init rebuilding on reconfiguration and TS/fMP4 formats are all
/// inherited from the segmenter unchanged.
pub struct HlsSegmenterMuxer {
    segmenter: Segmenter,
    rx: broadcast::Receiver<Segment>,
    description: MediaDescription,
    pending: BytesMut,
    init_written: bool,
}

impl HlsSegmenterMuxer {
    pub fn new(config: SegmenterConfig, description: &MediaDescription) -> Self {
        let segmenter = Segmenter::new(config, description);
        let rx = segmenter.subscribe();
        Self {
            segmenter,
            rx,
            description: description.clone(),
            pending: BytesMut::new(),
            init_written: false,
        }
    }

    pub fn new_mpegts(config: SegmenterConfig, description: &MediaDescription) -> Self {
        let segmenter = Segmenter::new_mpegts(config, description);
        let rx = segmenter.subscribe();
        Self {
            segmenter,
            rx,
            description: description.clone(),
            pending: BytesMut::new(),
            init_written: false,
        }
    }

    fn drain(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok(segment) => {
                    if !self.init_written || segment.discontinuity {
                        self.pending.extend_from_slice(&segment.init);
                    }
                    self.init_written = true;
                    self.pending.extend_from_slice(&segment.data);
                }
                Err(broadcast::error::TryRecvError::Empty)
                | Err(broadcast::error::TryRecvError::Closed) => break,
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
            }
        }
    }
}

impl Muxer for HlsSegmenterMuxer {
    fn description(&self) -> &MediaDescription {
        &self.description
    }

    fn write_unit(&mut self, unit: &AccessUnit) -> Result<()> {
        self.segmenter.push(unit.clone());
        self.drain();
        Ok(())
    }

    fn take_output(&mut self) -> Bytes {
        self.drain();
        self.pending.split_to(self.pending.len()).freeze()
    }

    fn finish(self: Box<Self>) -> Result<Bytes> {
        let mut this = *self;
        this.segmenter.flush();
        this.drain();
        Ok(this.pending.split_to(this.pending.len()).freeze())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtflow_media::TrackDescription;
    use std::time::Duration;

    fn keyframe(pts_ms: u64, with_params: bool) -> AccessUnit {
        let mut data = Vec::new();
        if with_params {
            data.extend_from_slice(&[
                0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, 0xda, 0x02, 0x80, 0xf6, 0xe0,
            ]);
            data.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
        }
        data.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00]);
        AccessUnit {
            nal_offsets: None,
            track_id: 0,
            codec: rtflow_media::Codec::H264,
            pts: Duration::from_millis(pts_ms),
            dts: None,
            rtp_timestamp: (pts_ms as u32).saturating_mul(90),
            is_keyframe: true,
            data: Bytes::from(data),
        }
    }

    #[test]
    fn muxer_trait_roundtrip_emits_init_and_media() {
        let sps: &[u8] = &[0x67, 0x42, 0x00, 0x1e, 0xda, 0x02, 0x80, 0xf6, 0xe0];
        let pps: &[u8] = &[0x68, 0xce, 0x3c, 0x80];
        let description = MediaDescription::new(
            "test",
            vec![TrackDescription::h264_video(0, sps, pps, 640, 360, 25)],
        );
        let config = SegmenterConfig {
            segment_duration: Duration::from_millis(100),
            lookback_count: 4,
        };
        let mut muxer: Box<dyn Muxer> = Box::new(HlsSegmenterMuxer::new(config, &description));
        for (pts_ms, params) in [(0u64, true), (120, false), (240, false)] {
            muxer.write_unit(&keyframe(pts_ms, params)).unwrap();
        }
        let mut out = muxer.take_output().to_vec();
        out.extend_from_slice(&muxer.finish().unwrap());
        assert!(
            out.len() > 16,
            "expected init+media bytes, got {}",
            out.len()
        );
        assert_eq!(&out[4..8], b"ftyp");
        assert!(
            out.windows(4).any(|w| w == b"moof"),
            "expected a media segment"
        );
    }
}
