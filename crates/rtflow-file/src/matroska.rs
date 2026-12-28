use super::{
    bitstream::{
        VideoConfig, aac_audio_specific_config, avcc_config, hvcc_config, is_keyframe,
        length_prefixed_to_annex_b, prepend_parameter_sets,
    },
    source::{DemuxedSample, Demuxer, file_description, rtp_timestamp, track_description},
};
use bytes::Bytes;
use matroska_demuxer::{Frame, MatroskaFile, TrackType};
use rtflow_core::error::{Error, Result};
use rtflow_media::{AccessUnit, Codec, MediaDescription};
use std::{
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) struct MatroskaDemuxer {
    path: PathBuf,
    reader: MatroskaFile<BufReader<File>>,
    description: MediaDescription,
    duration: Option<Duration>,
    timestamp_scale: u64,
    tracks: Vec<TrackState>,
    frame: Frame,
    max_sample_size: usize,
    pending_output: Option<DemuxedSample>,
}

struct TrackState {
    source_id: u64,
    track_id: u8,
    codec: Codec,
    clock_rate: u32,
    codec_delay_ns: u64,
    default_duration_ns: Option<u64>,
    video_config: Option<VideoConfig>,
    text_is_ass: bool,
}

impl MatroskaDemuxer {
    pub fn open(path: &Path, max_sample_size: usize) -> Result<Self> {
        let reader = MatroskaFile::open(BufReader::new(File::open(path)?))
            .map_err(|error| Error::Media(format!("invalid Matroska/WebM container: {error}")))?;
        let timestamp_scale = reader.info().timestamp_scale().get();
        let duration = reader.info().duration().and_then(|value| {
            let nanos = value * timestamp_scale as f64;
            nanos
                .is_finite()
                .then(|| Duration::from_secs_f64(nanos / 1_000_000_000.0))
        });
        let mut tracks = Vec::new();
        let mut descriptions = Vec::new();
        for source in reader.tracks() {
            if !source.flag_enabled()
                || !matches!(source.track_type(), TrackType::Video | TrackType::Audio)
            {
                continue;
            }
            let parsed = match source.codec_id() {
                "V_MPEG4/ISO/AVC" => {
                    let private = source.codec_private().ok_or_else(|| {
                        Error::Media("Matroska AVC track has no CodecPrivate".into())
                    })?;
                    let config = avcc_config(private)?;
                    let record = config.record.clone();
                    Some((
                        Codec::H264,
                        90_000,
                        None,
                        config.fmtp.clone(),
                        Some(config),
                        record,
                    ))
                }
                "V_MPEGH/ISO/HEVC" => {
                    let private = source.codec_private().ok_or_else(|| {
                        Error::Media("Matroska HEVC track has no CodecPrivate".into())
                    })?;
                    let config = hvcc_config(private)?;
                    let record = config.record.clone();
                    Some((
                        Codec::H265,
                        90_000,
                        None,
                        config.fmtp.clone(),
                        Some(config),
                        record,
                    ))
                }
                "V_VP8" => Some((Codec::VP8, 90_000, None, None, None, Default::default())),
                "V_VP9" => Some((Codec::VP9, 90_000, None, None, None, Default::default())),
                "V_AV1" => Some((Codec::AV1, 90_000, None, None, None, Default::default())),
                "A_AC3" => Some((
                    Codec::AC3,
                    source
                        .audio()
                        .map(|audio| audio.sampling_frequency() as u32)
                        .filter(|rate| *rate > 0)
                        .unwrap_or(48_000),
                    Some(
                        source
                            .audio()
                            .map(|audio| audio.channels().get() as u8)
                            .unwrap_or(2),
                    ),
                    None,
                    None,
                    Default::default(),
                )),
                "A_EAC3" => Some((
                    Codec::EAC3,
                    source
                        .audio()
                        .map(|audio| audio.sampling_frequency() as u32)
                        .filter(|rate| *rate > 0)
                        .unwrap_or(48_000),
                    Some(
                        source
                            .audio()
                            .map(|audio| audio.channels().get() as u8)
                            .unwrap_or(2),
                    ),
                    None,
                    None,
                    Default::default(),
                )),
                "S_TEXT/UTF8" => Some((Codec::TEXT, 1000, None, None, None, Default::default())),
                "S_TEXT/ASS" | "S_TEXT/SSA" => {
                    Some((Codec::TEXT, 1000, None, None, None, Default::default()))
                }
                "A_OPUS" => Some((
                    Codec::OPUS,
                    48_000,
                    Some(
                        source
                            .audio()
                            .map(|audio| audio.channels().get() as u8)
                            .unwrap_or(2),
                    ),
                    None,
                    None,
                    Default::default(),
                )),
                "A_MPEG/LAYER" => Some((
                    Codec::MP3,
                    source
                        .audio()
                        .map(|audio| audio.sampling_frequency() as u32)
                        .filter(|rate| *rate > 0)
                        .unwrap_or(44_100),
                    Some(
                        source
                            .audio()
                            .map(|audio| audio.channels().get() as u8)
                            .unwrap_or(2),
                    ),
                    None,
                    None,
                    Default::default(),
                )),
                "A_AAC" => {
                    let private = source.codec_private().ok_or_else(|| {
                        Error::Media("Matroska AAC track has no AudioSpecificConfig".into())
                    })?;
                    let (sample_rate, channels, fmtp) = aac_audio_specific_config(private)?;
                    Some((
                        Codec::AAC,
                        sample_rate,
                        Some(channels),
                        Some(fmtp),
                        None,
                        bytes::Bytes::copy_from_slice(private),
                    ))
                }
                "A_MS/ACM" => parse_wave_format(source.codec_private())?,
                _ => None,
            };
            let Some((codec, clock_rate, channels, fmtp, video_config, extradata)) = parsed else {
                continue;
            };
            if source
                .content_encodings()
                .is_some_and(|values| !values.is_empty())
            {
                return Err(Error::Media(format!(
                    "Matroska content encoding is unsupported for track {}",
                    source.track_number()
                )));
            }
            let track_id =
                u8::try_from(tracks.len()).map_err(|_| Error::Limit("file media tracks"))?;
            if track_id > 31 {
                return Err(Error::Limit("dynamic RTP payload types"));
            }
            descriptions.push(track_description(
                track_id, codec, clock_rate, channels, fmtp, extradata,
            ));
            tracks.push(TrackState {
                source_id: source.track_number().get(),
                track_id,
                codec,
                clock_rate,
                codec_delay_ns: source.codec_delay().unwrap_or(0),
                default_duration_ns: source.default_duration().map(|value| value.get()),
                video_config,
                text_is_ass: matches!(source.codec_id(), "S_TEXT/ASS" | "S_TEXT/SSA"),
            });
        }
        if tracks.is_empty() {
            return Err(Error::Media(
                "Matroska/WebM has no supported H264, H265, VP8, VP9, AV1, AAC, Opus, MP3, AC-3, E-AC-3, G.711, or text tracks".into(),
            ));
        }
        Ok(Self {
            path: path.to_owned(),
            reader,
            description: file_description(
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("Matroska file"),
                descriptions,
            ),
            duration,
            timestamp_scale,
            tracks,
            frame: Frame::default(),
            max_sample_size,
            pending_output: None,
        })
    }

    fn next_inner(&mut self) -> Result<Option<DemuxedSample>> {
        loop {
            let available = self
                .reader
                .next_frame(&mut self.frame)
                .map_err(|error| Error::Media(format!("failed to read Matroska frame: {error}")))?;
            if !available {
                return Ok(None);
            }
            let Some(track) = self
                .tracks
                .iter()
                .find(|track| track.source_id == self.frame.track)
            else {
                continue;
            };
            if self.frame.data.len() > self.max_sample_size {
                return Err(Error::Limit("Matroska media sample size"));
            }
            let timestamp_ns = self
                .frame
                .timestamp
                .saturating_mul(self.timestamp_scale)
                .saturating_sub(track.codec_delay_ns);
            let pts = Duration::from_nanos(timestamp_ns);
            let duration_ns = self
                .frame
                .duration
                .map(|value| value.saturating_mul(self.timestamp_scale))
                .or(track.default_duration_ns);
            let source_data = Bytes::from(std::mem::take(&mut self.frame.data));
            let marked_keyframe = self.frame.is_keyframe.unwrap_or(false);
            let data = match &track.video_config {
                Some(config) => length_prefixed_to_annex_b(
                    source_data,
                    config.length_size,
                    &config.parameter_sets,
                    marked_keyframe,
                )?,
                None => source_data,
            };
            let keyframe = self
                .frame
                .is_keyframe
                .unwrap_or_else(|| is_keyframe(track.codec, &data));
            let data = match &track.video_config {
                Some(config) if keyframe && !marked_keyframe => {
                    prepend_parameter_sets(data, &config.parameter_sets)
                }
                _ => data,
            };
            let data = if track.codec == Codec::TEXT && track.text_is_ass {
                ass_to_text(&data)
            } else {
                data
            };
            return Ok(Some(DemuxedSample {
                unit: AccessUnit {
                    nal_offsets: None,
                    track_id: track.track_id,
                    codec: track.codec,
                    pts,
                    dts: None,
                    rtp_timestamp: rtp_timestamp(pts, track.clock_rate),
                    is_keyframe: keyframe,
                    data,
                },
                duration: duration_ns.map(Duration::from_nanos),
            }));
        }
    }

    fn reopen(&mut self) -> Result<()> {
        self.reader = MatroskaFile::open(BufReader::new(File::open(&self.path)?))
            .map_err(|error| Error::Media(format!("failed to reopen Matroska file: {error}")))?;
        self.frame = Frame::default();
        self.pending_output = None;
        Ok(())
    }
}

fn ass_to_text(data: &[u8]) -> Bytes {
    let text = String::from_utf8_lossy(data).into_owned();
    let dialogue = text.splitn(11, ',').last().unwrap_or(&text).to_owned();
    let mut out = String::with_capacity(dialogue.len());
    let mut chars = dialogue.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '{' {
            for skipped in chars.by_ref() {
                if skipped == '}' {
                    break;
                }
            }
        } else if ch as u32 == 92 {
            match chars.next() {
                Some('N') | Some('n') => out.push('\n'),
                Some('h') => out.push(' '),
                Some(other) => {
                    out.push(92u8 as char);
                    out.push(other);
                }
                None => out.push(92u8 as char),
            }
        } else {
            out.push(ch);
        }
    }
    Bytes::from(out)
}

impl Demuxer for MatroskaDemuxer {
    fn description(&self) -> &MediaDescription {
        &self.description
    }
    fn duration(&self) -> Option<Duration> {
        self.duration
    }
    fn next_sample(&mut self) -> Result<Option<DemuxedSample>> {
        if self.pending_output.is_some() {
            return Ok(self.pending_output.take());
        }
        self.next_inner()
    }
    fn seek(&mut self, position: Duration) -> Result<()> {
        self.reopen()?;
        if position.is_zero() {
            return Ok(());
        }
        let target = (position
            .as_nanos()
            .checked_div(u128::from(self.timestamp_scale))
            .unwrap_or(0))
        .min(u128::from(u64::MAX)) as u64;
        self.reader
            .seek(target.saturating_sub(1))
            .map_err(|error| Error::Media(format!("failed to seek Matroska file: {error}")))?;
        while let Some(sample) = self.next_inner()? {
            if sample.unit.pts >= position {
                self.pending_output = Some(sample);
                break;
            }
        }
        Ok(())
    }
}

type ParsedTrack = Option<(
    Codec,
    u32,
    Option<u8>,
    Option<std::sync::Arc<str>>,
    Option<VideoConfig>,
    bytes::Bytes,
)>;

fn parse_wave_format(private: Option<&[u8]>) -> Result<ParsedTrack> {
    let Some(private) = private else {
        return Ok(None);
    };
    if private.len() < 16 {
        return Ok(None);
    }
    let tag = u16::from_le_bytes([
        private.first().copied().unwrap_or(0),
        private.get(1).copied().unwrap_or(0),
    ]);
    let channels = u16::from_le_bytes([
        private.get(2).copied().unwrap_or(0),
        private.get(3).copied().unwrap_or(0),
    ]);
    let sample_rate = u32::from_le_bytes(
        private
            .get(4..8)
            .and_then(|slice| slice.try_into().ok())
            .unwrap_or_default(),
    );
    if channels == 0 || channels > u16::from(u8::MAX) || sample_rate == 0 {
        return Ok(None);
    }
    let codec = match tag {
        6 => Codec::PCMA,
        7 => Codec::PCMU,
        _ => return Ok(None),
    };
    Ok(Some((
        codec,
        sample_rate,
        Some(channels as u8),
        None,
        None,
        Default::default(),
    )))
}
