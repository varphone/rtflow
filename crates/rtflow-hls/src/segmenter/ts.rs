//! Live MPEG-TS HLS via the `transmux` crate's streaming TS-HLS segmenter.
//!
//! This intentionally does not hand-roll PAT/PMT/PES or AVCC→Annex-B:
//! `transmux::StreamingTsHlsSegmenter` already implements keyframe-aligned
//! TS segments, PAT/PMT repetition, continuity counters, rolling playlists and
//! the Apple HLS IDR cut policy. We only adapt this project's `AccessUnit`s to
//! its IR (`TrackSpec` + `Sample`) and expose the result as an HLS `Segment`.

use super::sps::{h264_dimensions_from_avcc, h265_dimensions_from_hvcc};
use super::{Segment, SegmentFormat, SegmenterConfig, pending_limits};
use broadcast_core::ids::TrackId;
use broadcast_core::stage::{Instant, Stage};
use broadcast_core::timescale::Timescale;
use bytes::Bytes;
use isobmff::avc_config::AVCConfigurationBox;
use isobmff::hevc_config::HEVCConfigurationBox;
use isobmff::mp4esds::{
    DecoderConfigDescriptor, DecoderSpecificInfo, ESDescriptor, EsdsBox, SLConfigDescriptor,
};
use rtflow_media::{Codec, MediaDescription, MediaKind};
use std::time::Duration;
use transmux::mux_stage::{MuxInput, MuxOutput};
use transmux::ts_hls::StreamingTsHlsSegmenter;
use transmux::ts_hls::TsHlsTimings;
use transmux::{CodecConfig, Sample, TrackSpec};

/// PCR fill and audio catch-up policy: fill decode-time gaps up to 10 s with
/// PCR-only packets, and hold a cut at most 1 s for lagging audio (the values
/// the transmux CLI uses).
fn timings() -> TsHlsTimings {
    TsHlsTimings {
        max_pcr_fill: Duration::from_secs(10),
        catch_up_hold: Duration::from_secs(1),
    }
}

pub(super) struct TsPipeline {
    segmenter: StreamingTsHlsSegmenter,
    sequence_offset: u64,
    timestamp: Duration,
    track_ids: std::collections::HashMap<u8, TrackId>,
    timescales: std::collections::HashMap<u8, u32>,
    /// Nominal per-sample duration in track timescale ticks. RTMP ingest
    /// timestamps are not reliable enough to drive HLS segment duration
    /// (ffmpeg publishers can arrive with 1.5–1.8× inflated deltas); the
    /// codec frame rate / AAC frame size is the stable clock.
    durations: std::collections::HashMap<u8, u32>,
    discontinuity_sequence: u32,
}

fn aac_esds(sample_rate: u32, channels: u16) -> EsdsBox {
    // AAC-LC AudioSpecificConfig: object type 2, 4-bit frequency index,
    // 4-bit channel configuration. HLS AAC ingest is LC here.
    let index = match sample_rate {
        96_000 => 0u8,
        88_200 => 1,
        64_000 => 2,
        48_000 => 3,
        44_100 => 4,
        32_000 => 5,
        24_000 => 6,
        22_050 => 7,
        16_000 => 8,
        12_000 => 9,
        11_025 => 10,
        8_000 => 11,
        _ => 4,
    };
    let asc = vec![
        (2u8 << 3) | (index >> 1),
        ((index & 1) << 7) | ((channels as u8 & 0x0f) << 3),
    ];
    EsdsBox::new(ESDescriptor::new(
        1,
        0,
        Some(DecoderConfigDescriptor::new(
            0x40,
            0x05,
            false,
            0,
            0,
            0,
            Some(DecoderSpecificInfo::new(asc)),
        )),
        Some(SLConfigDescriptor::predefined_two()),
    ))
}

pub fn track_spec(track: &rtflow_media::TrackDescription) -> Option<TrackSpec> {
    match track.codec {
        Codec::H264 => {
            let config = track.fmtp.as_deref().and_then(|fmtp| {
                let value = fmtp
                    .split(';')
                    .find(|part| part.trim().starts_with("sprop-parameter-sets"))?
                    .split_once('=')?
                    .1;
                let mut nals = value.split(',').filter_map(|v| {
                    use base64::Engine;
                    base64::engine::general_purpose::STANDARD
                        .decode(v.trim())
                        .ok()
                });
                let sps = nals.next()?;
                let pps = nals.next()?;
                let mut config =
                    Vec::with_capacity(sps.len().saturating_add(pps.len()).saturating_add(16));
                config.extend_from_slice(&[
                    1,
                    sps.get(1).copied().unwrap_or(0),
                    sps.get(2).copied().unwrap_or(0),
                    sps.get(3).copied().unwrap_or(0),
                    0xff,
                    0xe1,
                ]);
                config.extend_from_slice(&(sps.len() as u16).to_be_bytes());
                config.extend_from_slice(&sps);
                config.push(1);
                config.extend_from_slice(&(pps.len() as u16).to_be_bytes());
                config.extend_from_slice(&pps);
                Some(config)
            })?;
            let dimensions = h264_dimensions_from_avcc(&config).unwrap_or((
                track.width.unwrap_or(0) as u16,
                track.height.unwrap_or(0) as u16,
            ));
            let avcc = AVCConfigurationBox::parse_body(&config).ok()?;
            Some(TrackSpec::new(
                TrackId::new(u32::from(track.id) + 1),
                Timescale::try_new(track.clock_rate).ok()?,
                CodecConfig::Avc {
                    config: avcc,
                    width: dimensions.0,
                    height: dimensions.1,
                },
            ))
        }
        Codec::H265 => {
            let fmtp = track.fmtp.as_deref()?;
            let value = |key: &str| {
                fmtp.split(';')
                    .find(|part| part.trim().starts_with(key))
                    .and_then(|part| part.split_once('='))
                    .and_then(|(_, value)| {
                        use base64::Engine;
                        base64::engine::general_purpose::STANDARD
                            .decode(value.trim())
                            .ok()
                    })
            };
            let config = rtflow_media::bitstream::build_hevc_config_record(
                &value("sprop-vps")?,
                &value("sprop-sps")?,
                &value("sprop-pps")?,
            )?;
            let dimensions = h265_dimensions_from_hvcc(&config).unwrap_or((
                track.width.unwrap_or(0) as u16,
                track.height.unwrap_or(0) as u16,
            ));
            let hvcc = HEVCConfigurationBox::parse_body(&config).ok()?;
            Some(TrackSpec::new(
                TrackId::new(u32::from(track.id) + 1),
                Timescale::try_new(track.clock_rate).ok()?,
                CodecConfig::Hevc {
                    config: hvcc,
                    width: dimensions.0,
                    height: dimensions.1,
                },
            ))
        }
        Codec::Aac => Some(TrackSpec::new(
            TrackId::new(u32::from(track.id) + 1),
            Timescale::try_new(track.clock_rate).ok()?,
            CodecConfig::Aac {
                esds: aac_esds(track.clock_rate, track.channels.unwrap_or(2) as u16),
                channel_count: track.channels.unwrap_or(2) as u16,
                sample_rate: track.clock_rate,
                sample_size: 16,
            },
        )),
        _ => None,
    }
}

impl TsPipeline {
    pub(super) fn new(description: &MediaDescription, config: &SegmenterConfig) -> Option<Self> {
        let mut specs = Vec::new();
        let mut track_ids = std::collections::HashMap::new();
        let mut timescales = std::collections::HashMap::new();
        let mut durations = std::collections::HashMap::new();
        for track in &description.tracks {
            if let Some(spec) = track_spec(track) {
                track_ids.insert(track.id, spec.track_id);
                timescales.insert(track.id, track.clock_rate);
                let duration = match track.kind {
                    MediaKind::Video => track
                        .frame_rate
                        .map(|(num, den)| {
                            (u64::from(track.clock_rate)
                                .checked_mul(u64::from(den))
                                .and_then(|v| v.checked_div(u64::from(num).max(1)))
                                .unwrap_or(0)) as u32
                        })
                        .unwrap_or(3_000),
                    // AAC frame = 1024 samples; the track timescale is the
                    // sample rate, so its duration is exactly 1024 ticks.
                    MediaKind::Audio => 1024,
                    _ => 3_000,
                };
                durations.insert(track.id, duration.max(1));
                specs.push(spec);
            }
        }
        if specs.is_empty()
            || !specs.iter().any(|spec| {
                matches!(
                    spec.config,
                    CodecConfig::Avc { .. } | CodecConfig::Hevc { .. }
                )
            })
        {
            return None;
        }
        let target_secs = config.segment_duration.as_secs().max(1) as u32;
        let segmenter = StreamingTsHlsSegmenter::new(
            specs,
            target_secs,
            config.lookback_count.max(3),
            pending_limits(),
            timings(),
        )
        .ok()?;
        Some(Self {
            segmenter,
            sequence_offset: 0,
            timestamp: Duration::ZERO,
            track_ids,
            timescales,
            durations,
            discontinuity_sequence: 0,
        })
    }

    pub(super) fn set_sequence(&mut self, sequence: u64) {
        self.sequence_offset = sequence;
    }

    pub(super) fn push(&mut self, unit: rtflow_media::AccessUnit) -> Vec<Segment> {
        let Some(&track_id) = self.track_ids.get(&unit.track_id) else {
            return Vec::new();
        };
        let timescale = u64::from(
            self.timescales
                .get(&unit.track_id)
                .copied()
                .unwrap_or(90_000),
        );
        let ticks = |d: Duration| -> i64 {
            (d.as_secs().saturating_mul(timescale).saturating_add(
                u64::from(d.subsec_nanos())
                    .saturating_mul(timescale)
                    .checked_div(1_000_000_000)
                    .unwrap_or(0),
            )) as i64
        };
        let duration = self.durations.get(&unit.track_id).copied().unwrap_or(3_000);
        let sample = if unit.codec == Codec::Aac {
            Sample::from_raw(
                unit.data,
                Some(ticks(unit.dts.unwrap_or(unit.pts))),
                Some(ticks(unit.pts)),
                Some(duration),
            )
        } else {
            Sample::from_annexb(
                &unit.data,
                Some(ticks(unit.dts.unwrap_or(unit.pts))),
                Some(ticks(unit.pts)),
                Some(duration),
                unit.is_keyframe,
            )
        };
        let Ok(sample) = sample else {
            return Vec::new();
        };
        let input = MuxInput::Sample {
            track: track_id,
            sample,
        };
        if let Err(error) = self.segmenter.feed(input, Instant::ZERO) {
            tracing::warn!(?error, "transmux TS-HLS push failed");
        }
        self.drain()
    }

    pub(super) fn flush(&mut self) -> Vec<Segment> {
        if self.segmenter.finish().is_err() {
            return Vec::new();
        }
        self.drain()
    }

    pub(super) fn mark_discontinuity(&mut self) {
        self.segmenter.mark_discontinuity();
    }

    fn drain(&mut self) -> Vec<Segment> {
        let mut out = Vec::new();
        while let Some(output) = self.segmenter.poll() {
            let MuxOutput::Segment(segment) = output else {
                continue;
            };
            let timescale = u64::from(segment.summary.timescale.max(1));
            let duration = Duration::from_micros(
                segment
                    .summary
                    .duration
                    .saturating_mul(1_000_000)
                    .checked_div(timescale)
                    .unwrap_or(0),
            )
            .max(Duration::from_millis(1));
            self.timestamp = self.timestamp.saturating_add(duration);
            let discontinuity_sequence = if segment.summary.discontinuous {
                self.discontinuity_sequence = self.discontinuity_sequence.saturating_add(1);
                Some(self.discontinuity_sequence)
            } else {
                None
            };
            out.push(Segment {
                sequence: segment
                    .summary
                    .sequence
                    .saturating_add(self.sequence_offset),
                duration,
                init: Bytes::new(),
                data: segment.bytes,
                starts_with_keyframe: segment.summary.independent,
                discontinuity: segment.summary.discontinuous,
                discontinuity_sequence,
                timestamp: self.timestamp,
                format: SegmentFormat::MpegTs,
                subtitles: Vec::new(),
                events: Vec::new(),
            });
        }
        out
    }
}
