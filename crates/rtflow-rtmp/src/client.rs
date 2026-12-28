//! RTMP pull/publish client.
//!
//! Pull: connect to an RTMP server, play a stream, and turn FLV media
//! messages into AccessUnits (with a MediaDescription built from the
//! sequence headers). Publish: connect, send sequence headers from a
//! description, then forward access units as FLV tags. Only the simple
//! (non-digest) handshake is implemented, matching the server side.

use crate::amf::{AmfValue, decode_values, encode_values};
use crate::chunk::{Chunker, Dechunker, RtmpMessage};
use crate::flv::{self, AudioData, VideoData};
use rtflow_core::error::{Error, Result};
use rtflow_media::{AccessUnit, Codec, MediaDescription, MediaKind, TrackDescription};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MSG_COMMAND: u8 = 20;
const MSG_AUDIO: u8 = 8;
const MSG_VIDEO: u8 = 9;
const CSID_COMMAND: u32 = 3;
const CSID_AUDIO: u32 = 8;
const CSID_VIDEO: u32 = 9;

/// Parsed rtmp:// URL pieces.
#[derive(Debug, Clone)]
pub struct RtmpUrl {
    pub host: String,
    pub port: u16,
    pub app: String,
    pub stream_key: String,
    pub tc_url: String,
}

pub fn parse_rtmp_url(url: &str) -> Result<RtmpUrl> {
    let rest = url.strip_prefix("rtmp://").ok_or_else(|| {
        Error::Media(format!(
            "unsupported RTMP URL (rtmps client unsupported): {url}"
        ))
    })?;
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, path),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(Error::Media(format!("missing RTMP host in URL: {url}")));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok() => {
            (host.to_string(), port.parse::<u16>().unwrap_or(1935))
        }
        _ => (authority.to_string(), 1935u16),
    };
    let mut segments = path.splitn(2, '/');
    let app = segments.next().unwrap_or("").to_string();
    let stream_key = segments
        .next()
        .unwrap_or("")
        .trim_start_matches('/')
        .to_string();
    if app.is_empty() {
        return Err(Error::Media(format!("missing RTMP app in URL: {url}")));
    }
    if stream_key.is_empty() {
        return Err(Error::Media(format!(
            "missing RTMP stream key in URL: {url}"
        )));
    }
    let tc_url = format!("rtmp://{host}:{port}/{app}");
    Ok(RtmpUrl {
        host,
        port,
        app,
        stream_key,
        tc_url,
    })
}

fn fill_client_random(buf: &mut [u8]) {
    let mut state = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0x9e37_79b9_7f4a_7c15, |d| {
            d.as_nanos() as u64 ^ u64::from(std::process::id()) << 32
        });
    for slot in buf.iter_mut() {
        // xorshift64*
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *slot = (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 56) as u8;
    }
}

async fn client_handshake(stream: &mut TcpStream) -> Result<()> {
    let mut c1 = vec![0u8; 1536];
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as u32);
    if let Some(dst) = c1.get_mut(..4) {
        dst.copy_from_slice(&now_secs.to_be_bytes());
    }
    if let Some(random) = c1.get_mut(8..) {
        fill_client_random(random);
    }
    let mut hello = Vec::with_capacity(1537);
    hello.push(3u8);
    hello.extend_from_slice(&c1);
    stream.write_all(&hello).await?;
    let mut response = vec![0u8; 1 + 1536 + 1536];
    stream.read_exact(&mut response).await?;
    if response.first() != Some(&3) {
        return Err(Error::Media("unsupported RTMP server version".into()));
    }
    // C2 = S1 verbatim (simple handshake).
    let s1 = response.get(1..1 + 1536).unwrap_or(&[]);
    stream.write_all(s1).await?;
    Ok(())
}

async fn send_command(
    stream: &mut TcpStream,
    chunker: &mut Chunker,
    stream_id: u32,
    values: &[AmfValue],
) -> Result<()> {
    let msg = RtmpMessage {
        chunk_stream_id: CSID_COMMAND,
        timestamp: 0,
        msg_type: MSG_COMMAND,
        msg_stream_id: stream_id,
        payload: encode_values(values),
    };
    let bytes = chunker.encode(&msg);
    stream.write_all(&bytes).await?;
    Ok(())
}

async fn read_messages(
    stream: &mut TcpStream,
    dechunker: &mut Dechunker,
) -> Result<Option<Vec<RtmpMessage>>> {
    let mut buf = [0u8; 16384];
    // Idle bound: a play on a not-yet-published stream gets a status
    // reply but no media and no close from some servers; without a
    // timeout the pull would wait forever instead of reconnecting.
    let n = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut buf))
        .await
        .map_err(|_| Error::Media("RTMP read idle timeout".into()))??;
    if n == 0 {
        return Ok(None);
    }
    dechunker.feed(buf.get(..n).unwrap_or(&[]));
    let mut out = Vec::new();
    for msg in dechunker.poll_messages() {
        match msg.msg_type {
            1 => {
                if let Some(size) = msg.payload.get(..4) {
                    let size = u32::from_be_bytes(size.try_into().unwrap_or_default());
                    if (1..16_777_216).contains(&size) {
                        dechunker.set_chunk_size(size);
                    }
                }
            }
            2 => dechunker.abort_stream(msg.chunk_stream_id),
            _ => out.push(msg),
        }
    }
    Ok(Some(out))
}

async fn connect_and_create_stream(
    stream: &mut TcpStream,
    chunker: &mut Chunker,
    dechunker: &mut Dechunker,
    url: &RtmpUrl,
) -> Result<u32> {
    let connect_values = vec![
        AmfValue::Str("connect".to_string()),
        AmfValue::Number(0.0),
        AmfValue::Object(vec![
            ("app".to_string(), AmfValue::Str(url.app.clone())),
            ("tcUrl".to_string(), AmfValue::Str(url.tc_url.clone())),
            (
                "flashVer".to_string(),
                AmfValue::Str("FMLE/3.0 (compatible; rtflow)".to_string()),
            ),
            ("objectEncoding".to_string(), AmfValue::Number(0.0)),
        ]),
    ];
    send_command(stream, chunker, 0, &connect_values).await?;
    let create_values = vec![
        AmfValue::Str("createStream".to_string()),
        AmfValue::Number(1.0),
        AmfValue::Null,
    ];
    send_command(stream, chunker, 0, &create_values).await?;
    // Drain until the createStream result arrives (bounded).
    let deadline = tokio::time::Instant::now()
        .checked_add(Duration::from_secs(5))
        .unwrap_or_else(tokio::time::Instant::now);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(1);
        }
        let messages = tokio::time::timeout(remaining, read_messages(stream, dechunker)).await;
        let messages = match messages {
            Ok(Ok(Some(messages))) => messages,
            Ok(Ok(None)) => {
                return Err(Error::Media("RTMP server closed during connect".into()));
            }
            Ok(Err(error)) => return Err(error),
            Err(_) => return Ok(1),
        };
        for msg in messages {
            if msg.msg_type != MSG_COMMAND {
                continue;
            }
            let Ok(values) = decode_values(&msg.payload) else {
                continue;
            };
            let invoke = values.first().and_then(AmfValue::as_str).unwrap_or("");
            // Our server (and FFmpeg-era servers) answer createStream
            // with a "_result" echoing the transaction id (1) followed
            // by the allocated stream id as the last number; other
            // servers may echo the "createStream" name instead.
            let txid = values.get(1).and_then(AmfValue::as_number);
            if invoke == "createStream" || (invoke == "_result" && txid == Some(1.0)) {
                for value in &values {
                    if let Some(number) = value.as_number()
                        && number > 0.0
                        && number < 1_000_000.0
                    {
                        return Ok(number as u32);
                    }
                }
            }
        }
    }
}

fn aac_config_from_asc(data: &[u8]) -> Option<(u32, u8)> {
    let first = *data.first()?;
    let second = *data.get(1)?;
    let index = (((first & 0x07) as usize) << 1) | ((second as usize) >> 7);
    let rate = rtflow_media::bitstream::aac_sample_rate_for_index(index as u8)?;
    let channels = ((second >> 3) & 0x0f).max(1);
    Some((rate, channels))
}

/// Pull-side stream state: sequence-header knowledge + description build.
#[derive(Default)]
struct PullState {
    video_codec: Option<Codec>,
    video_seq: Option<bytes::Bytes>,
    audio_codec: Option<Codec>,
    audio_seq: Option<bytes::Bytes>,
    audio_sample_rate: Option<u32>,
    audio_channels: Option<u8>,
    base_ts: Option<u32>,
    description: Option<MediaDescription>,
    video_track_id: u8,
    audio_track_id: u8,
}

impl PullState {
    fn finalize(&mut self) {
        if self.description.is_some() {
            return;
        }
        let mut tracks: Vec<TrackDescription> = Vec::new();
        if let Some(codec) = self.video_codec {
            tracks.push(TrackDescription {
                simulcast_id: None,
                extradata: self.video_seq.clone().unwrap_or_default(),
                id: 0,
                kind: MediaKind::Video,
                codec,
                clock_rate: 90_000,
                channels: None,
                payload_type: 96,
                fmtp: None,
                control: Arc::from("trackID=0"),
                width: None,
                height: None,
                frame_rate: None,
                direction: None,
                ptime: None,
                rtcp: None,
                bandwidth_as: None,
                rtx: None,
                crypto: None,
            });
            self.video_track_id = 0;
        }
        if let Some(codec) = self.audio_codec {
            let id = tracks.len() as u8;
            self.audio_track_id = id;
            tracks.push(TrackDescription {
                simulcast_id: None,
                extradata: self.audio_seq.clone().unwrap_or_default(),
                id,
                kind: MediaKind::Audio,
                codec,
                clock_rate: self.audio_sample_rate.unwrap_or(48_000),
                channels: Some(self.audio_channels.unwrap_or(2).max(1)),
                payload_type: 96u8.saturating_add(id),
                fmtp: None,
                control: Arc::from(format!("trackID={id}")),
                width: None,
                height: None,
                frame_rate: None,
                direction: None,
                ptime: None,
                rtcp: None,
                bandwidth_as: None,
                rtx: None,
                crypto: None,
            });
        }
        if !tracks.is_empty() {
            self.description = Some(MediaDescription {
                session_name: Arc::from("rtmp-pull"),
                tracks,
                connection: None,
            });
        }
    }

    fn note_video(&mut self, codec: Codec, seq: Option<bytes::Bytes>) {
        if self.video_codec.is_none() {
            self.video_codec = Some(codec);
        }
        if seq.is_some() && self.video_seq.is_none() {
            self.video_seq = seq;
        }
    }

    fn note_audio(
        &mut self,
        codec: Codec,
        seq: Option<bytes::Bytes>,
        sample_rate: Option<u32>,
        channels: Option<u8>,
    ) {
        if self.audio_codec.is_none() {
            self.audio_codec = Some(codec);
        }
        if seq.is_some() && self.audio_seq.is_none() {
            self.audio_seq = seq;
        }
        if self.audio_sample_rate.is_none() {
            self.audio_sample_rate = sample_rate;
        }
        if self.audio_channels.is_none() {
            self.audio_channels = channels;
        }
    }

    fn base(&mut self, timestamp: u32) -> u32 {
        let base = *self.base_ts.get_or_insert(timestamp);
        timestamp.wrapping_sub(base)
    }
}

/// RTMP pull client: play a stream and receive access units.
pub struct RtmpPullClient {
    stream: TcpStream,
    dechunker: Dechunker,
    state: PullState,
}

impl RtmpPullClient {
    pub async fn connect(url: &str) -> Result<Self> {
        let parsed = parse_rtmp_url(url)?;
        let mut stream = TcpStream::connect((parsed.host.as_str(), parsed.port)).await?;
        client_handshake(&mut stream).await?;
        let mut chunker = Chunker::new();
        let mut dechunker = Dechunker::new();
        let stream_id =
            connect_and_create_stream(&mut stream, &mut chunker, &mut dechunker, &parsed).await?;
        let play_values = vec![
            AmfValue::Str("play".to_string()),
            AmfValue::Number(0.0),
            AmfValue::Null,
            AmfValue::Str(parsed.stream_key.clone()),
        ];
        send_command(&mut stream, &mut chunker, stream_id, &play_values).await?;
        Ok(Self {
            stream,
            dechunker,
            state: PullState::default(),
        })
    }

    /// Finalized description once sequence headers + first frames seen.
    pub fn description(&self) -> Option<&MediaDescription> {
        self.state.description.as_ref()
    }

    /// Read once from the socket; returns completed units (possibly
    /// empty when only control messages arrived), or None at EOF.
    pub async fn recv_units(&mut self) -> Result<Option<Vec<AccessUnit>>> {
        let Some(messages) = read_messages(&mut self.stream, &mut self.dechunker).await? else {
            return Ok(None);
        };
        let mut out = Vec::new();
        for msg in &messages {
            if msg.msg_type == MSG_COMMAND
                && msg.payload.windows(14).any(|w| w == b"StreamNotFound")
            {
                return Err(Error::Media("RTMP play: stream not found".into()));
            }
            self.handle_message(msg, &mut out);
        }
        Ok(Some(out))
    }

    fn handle_message(&mut self, msg: &RtmpMessage, out: &mut Vec<AccessUnit>) {
        match msg.msg_type {
            MSG_VIDEO => {
                let Some(video) = flv::parse_video_tag(&msg.payload) else {
                    return;
                };
                self.handle_video(video, msg.timestamp, out);
            }
            MSG_AUDIO => {
                let Some(audio) = flv::parse_audio_tag(&msg.payload) else {
                    return;
                };
                self.handle_audio(audio, msg.timestamp, out);
            }
            _ => {}
        }
    }

    fn handle_video(&mut self, video: VideoData, timestamp: u32, out: &mut Vec<AccessUnit>) {
        match video {
            VideoData::AvcSequenceHeader(data) => {
                self.state.note_video(Codec::H264, Some(data));
            }
            VideoData::HevcSequenceHeader(data) => {
                self.state.note_video(Codec::H265, Some(data));
            }
            VideoData::Vp9SequenceHeader(data) => {
                self.state.note_video(Codec::Vp9, Some(data));
            }
            VideoData::Av1SequenceHeader(data) => {
                self.state.note_video(Codec::Av1, Some(data));
            }
            VideoData::AvcNalu {
                data,
                is_keyframe,
                composition_time,
            } => {
                self.state.note_video(Codec::H264, None);
                self.state.finalize();
                let ts_ms = self.state.base(timestamp);
                let pts_ms = i64::from(ts_ms)
                    .saturating_add(i64::from(composition_time))
                    .max(0) as u32;
                let converted = if is_keyframe {
                    flv::avcc_to_annexb(&data, self.state.video_seq.as_deref())
                } else {
                    flv::avcc_to_annexb(&data, None)
                };
                out.push(AccessUnit {
                    nal_offsets: None,
                    track_id: self.state.video_track_id,
                    codec: Codec::H264,
                    pts: Duration::from_millis(u64::from(pts_ms)),
                    dts: Some(Duration::from_millis(u64::from(ts_ms))),
                    rtp_timestamp: ts_ms.wrapping_mul(90),
                    is_keyframe,
                    data: converted,
                });
            }
            VideoData::HevcNalu {
                data,
                is_keyframe,
                composition_time,
            } => {
                self.state.note_video(Codec::H265, None);
                self.state.finalize();
                let ts_ms = self.state.base(timestamp);
                let pts_ms = i64::from(ts_ms)
                    .saturating_add(i64::from(composition_time))
                    .max(0) as u32;
                let converted = if is_keyframe {
                    flv::avcc_to_annexb(&data, self.state.video_seq.as_deref())
                } else {
                    flv::avcc_to_annexb(&data, None)
                };
                out.push(AccessUnit {
                    nal_offsets: None,
                    track_id: self.state.video_track_id,
                    codec: Codec::H265,
                    pts: Duration::from_millis(u64::from(pts_ms)),
                    dts: Some(Duration::from_millis(u64::from(ts_ms))),
                    rtp_timestamp: ts_ms.wrapping_mul(90),
                    is_keyframe,
                    data: converted,
                });
            }
            VideoData::Vp9Nalu {
                data,
                is_keyframe,
                composition_time,
            } => {
                self.state.note_video(Codec::Vp9, None);
                self.state.finalize();
                let ts_ms = self.state.base(timestamp);
                let pts_ms = i64::from(ts_ms)
                    .saturating_add(i64::from(composition_time))
                    .max(0) as u32;
                out.push(AccessUnit {
                    nal_offsets: None,
                    track_id: self.state.video_track_id,
                    codec: Codec::Vp9,
                    pts: Duration::from_millis(u64::from(pts_ms)),
                    dts: Some(Duration::from_millis(u64::from(ts_ms))),
                    rtp_timestamp: ts_ms.wrapping_mul(90),
                    is_keyframe,
                    data,
                });
            }
            VideoData::Av1Nalu {
                data,
                is_keyframe,
                composition_time,
            } => {
                self.state.note_video(Codec::Av1, None);
                self.state.finalize();
                let ts_ms = self.state.base(timestamp);
                let pts_ms = i64::from(ts_ms)
                    .saturating_add(i64::from(composition_time))
                    .max(0) as u32;
                out.push(AccessUnit {
                    nal_offsets: None,
                    track_id: self.state.video_track_id,
                    codec: Codec::Av1,
                    pts: Duration::from_millis(u64::from(pts_ms)),
                    dts: Some(Duration::from_millis(u64::from(ts_ms))),
                    rtp_timestamp: ts_ms.wrapping_mul(90),
                    is_keyframe,
                    data,
                });
            }
        }
    }

    fn audio_unit(
        &mut self,
        codec: Codec,
        data: bytes::Bytes,
        timestamp: u32,
        composition_time: i32,
        out: &mut Vec<AccessUnit>,
    ) {
        self.state.finalize();
        let ts_ms = self.state.base(timestamp);
        let pts_ms = i64::from(ts_ms)
            .saturating_add(i64::from(composition_time))
            .max(0) as u32;
        let sample_rate = self.state.audio_sample_rate.unwrap_or(48_000);
        out.push(AccessUnit {
            nal_offsets: None,
            track_id: self.state.audio_track_id,
            codec,
            pts: Duration::from_millis(u64::from(pts_ms)),
            dts: Some(Duration::from_millis(u64::from(ts_ms))),
            rtp_timestamp: u32::try_from(
                u64::from(pts_ms)
                    .saturating_mul(u64::from(sample_rate))
                    .checked_div(1000)
                    .unwrap_or(0),
            )
            .unwrap_or(u32::MAX),
            is_keyframe: true,
            data,
        });
    }

    fn handle_audio(&mut self, audio: AudioData, timestamp: u32, out: &mut Vec<AccessUnit>) {
        let is_eac3 = matches!(audio, AudioData::Eac3SequenceHeader(_));
        match audio {
            AudioData::AacSequenceHeader(data) => {
                let (rate, channels) = aac_config_from_asc(&data).unwrap_or((48_000, 2));
                self.state
                    .note_audio(Codec::Aac, Some(data), Some(rate), Some(channels));
            }
            AudioData::AacRaw(data) => {
                self.state.note_audio(Codec::Aac, None, None, None);
                self.audio_unit(Codec::Aac, data, timestamp, 0, out);
            }
            AudioData::OpusSequenceHeader(data) => {
                let channels = data.get(9).copied().unwrap_or(2).max(1);
                self.state
                    .note_audio(Codec::Opus, Some(data), Some(48_000), Some(channels));
            }
            AudioData::OpusRaw(data) => {
                self.state.note_audio(Codec::Opus, None, Some(48_000), None);
                self.audio_unit(Codec::Opus, data, timestamp, 0, out);
            }
            AudioData::Mp3 {
                data,
                sample_rate,
                channels,
            } => {
                self.state
                    .note_audio(Codec::Mp3, None, Some(sample_rate), Some(channels));
                self.audio_unit(Codec::Mp3, data, timestamp, 0, out);
            }
            AudioData::Pcma(data) => {
                self.state
                    .note_audio(Codec::Pcma, None, Some(8_000), Some(1));
                self.audio_unit(Codec::Pcma, data, timestamp, 0, out);
            }
            AudioData::Pcmu(data) => {
                self.state
                    .note_audio(Codec::Pcmu, None, Some(8_000), Some(1));
                self.audio_unit(Codec::Pcmu, data, timestamp, 0, out);
            }
            AudioData::Ac3SequenceHeader(data) | AudioData::Eac3SequenceHeader(data) => {
                let eac3 = is_eac3;
                let codec = if eac3 { Codec::Eac3 } else { Codec::Ac3 };
                let (rate, channels) = if eac3 {
                    let fscod = data.get(2).map_or(0, |b| b >> 6);
                    let rate = match fscod {
                        1 => 44_100,
                        2 => 32_000,
                        _ => 48_000,
                    };
                    let byte3 = data.get(3).copied().unwrap_or(0);
                    let channels = rtflow_media::bitstream::ac3_channel_count(
                        (byte3 >> 1) & 0x07,
                        byte3 & 0x01 != 0,
                    );
                    (rate, channels)
                } else {
                    let fscod = data.first().map_or(0, |b| b >> 6);
                    let rate = match fscod {
                        1 => 44_100,
                        2 => 32_000,
                        _ => 48_000,
                    };
                    let byte1 = data.get(1).copied().unwrap_or(0);
                    let channels = rtflow_media::bitstream::ac3_channel_count(
                        (byte1 >> 3) & 0x07,
                        byte1 & 0x04 != 0,
                    );
                    (rate, channels)
                };
                self.state
                    .note_audio(codec, Some(data), Some(rate), Some(channels));
            }
            AudioData::Ac3Raw {
                data,
                composition_time,
            } => {
                self.state.note_audio(Codec::Ac3, None, None, None);
                self.audio_unit(Codec::Ac3, data, timestamp, composition_time, out);
            }
            AudioData::Eac3Raw {
                data,
                composition_time,
            } => {
                self.state.note_audio(Codec::Eac3, None, None, None);
                self.audio_unit(Codec::Eac3, data, timestamp, composition_time, out);
            }
        }
    }
}

/// RTMP publish client: send a mount description + access units.
pub struct RtmpPublishClient {
    stream: TcpStream,
    chunker: Chunker,
    stream_id: u32,
    seq_sent: std::collections::HashSet<u8>,
}

impl RtmpPublishClient {
    pub async fn connect(url: &str) -> Result<Self> {
        let parsed = parse_rtmp_url(url)?;
        let mut stream = TcpStream::connect((parsed.host.as_str(), parsed.port)).await?;
        client_handshake(&mut stream).await?;
        let mut chunker = Chunker::new();
        let mut dechunker = Dechunker::new();
        let stream_id =
            connect_and_create_stream(&mut stream, &mut chunker, &mut dechunker, &parsed).await?;
        let publish_values = vec![
            AmfValue::Str("publish".to_string()),
            AmfValue::Number(0.0),
            AmfValue::Null,
            AmfValue::Str(parsed.stream_key.clone()),
            AmfValue::Str("live".to_string()),
        ];
        send_command(&mut stream, &mut chunker, stream_id, &publish_values).await?;
        Ok(Self {
            stream,
            chunker,
            stream_id,
            seq_sent: std::collections::HashSet::new(),
        })
    }

    /// Send sequence headers for tracks whose extradata is known.
    pub async fn send_description(&mut self, description: &MediaDescription) -> Result<()> {
        for track in &description.tracks {
            if track.extradata.is_empty() {
                continue;
            }
            let unit = AccessUnit {
                nal_offsets: None,
                track_id: track.id,
                codec: track.codec,
                pts: Duration::ZERO,
                dts: None,
                rtp_timestamp: 0,
                is_keyframe: true,
                data: track.extradata.clone(),
            };
            let (msg_type, csid, payload) = match track.kind {
                MediaKind::Video => (MSG_VIDEO, CSID_VIDEO, flv::build_video_tag(&unit, true)),
                MediaKind::Audio => (MSG_AUDIO, CSID_AUDIO, flv::build_audio_tag(&unit, true)),
                _ => continue,
            };
            self.write_medium(csid, msg_type, 0, payload).await?;
            self.seq_sent.insert(track.id);
        }
        Ok(())
    }

    /// Forward one access unit (subtitle/other kinds without an FLV
    /// mapping are dropped silently).
    pub async fn send_unit(&mut self, unit: &AccessUnit) -> Result<()> {
        // Tracks whose description carried no extradata (e.g. SRT-
        // ingested mounts) get a synthesized sequence header from
        // their first frame before any media goes out.
        if !self.seq_sent.contains(&unit.track_id)
            && let Some(seq) = synthesize_sequence_header(unit)
        {
            let seq_unit = AccessUnit {
                data: seq,
                ..unit.clone()
            };
            let (msg_type, csid, payload) = match unit.kind() {
                MediaKind::Video => (MSG_VIDEO, CSID_VIDEO, flv::build_video_tag(&seq_unit, true)),
                MediaKind::Audio => (MSG_AUDIO, CSID_AUDIO, flv::build_audio_tag(&seq_unit, true)),
                _ => (0, 0, bytes::Bytes::new()),
            };
            if msg_type != 0 {
                self.write_medium(csid, msg_type, 0, payload).await?;
            }
            self.seq_sent.insert(unit.track_id);
        }
        let timestamp = unit.pts.as_millis() as u32;
        let (msg_type, csid, payload) = match unit.codec {
            Codec::H264
            | Codec::H265
            | Codec::Vp8
            | Codec::Vp9
            | Codec::Av1
            | Codec::Jpeg
            | Codec::H263
            | Codec::Mpeg4 => (MSG_VIDEO, CSID_VIDEO, flv::build_video_tag(unit, false)),
            _ => match unit.kind() {
                MediaKind::Audio => (MSG_AUDIO, CSID_AUDIO, flv::build_audio_tag(unit, false)),
                _ => return Ok(()),
            },
        };
        self.write_medium(csid, msg_type, timestamp, payload).await
    }

    async fn write_medium(
        &mut self,
        csid: u32,
        msg_type: u8,
        timestamp: u32,
        payload: bytes::Bytes,
    ) -> Result<()> {
        let msg = RtmpMessage {
            chunk_stream_id: csid,
            timestamp,
            msg_type,
            msg_stream_id: self.stream_id,
            payload,
        };
        let bytes = self.chunker.encode(&msg);
        self.stream.write_all(&bytes).await?;
        Ok(())
    }

    pub async fn close(mut self) -> Result<()> {
        let _ = self.stream.shutdown().await;
        Ok(())
    }
}

/// Synthesize a codec configuration record from a frame when the
/// description carried no extradata: avcC/hvcC from parameter sets
/// on keyframes, dac3/dec3 from the first syncframe. AAC cannot be
/// synthesized from raw frames and returns None.
fn synthesize_sequence_header(unit: &AccessUnit) -> Option<bytes::Bytes> {
    match unit.codec {
        Codec::H264 if unit.is_keyframe => {
            let params = rtflow_media::bitstream::h264_parameter_sets(&unit.data);
            let (sps, pps) = (params.sps?, params.pps?);
            rtflow_media::bitstream::build_avc_config_record(&sps, &pps)
        }
        Codec::H265 if unit.is_keyframe => {
            let params = rtflow_media::bitstream::h265_parameter_sets(&unit.data);
            let (vps, sps, pps) = (params.vps?, params.sps?, params.pps?);
            rtflow_media::bitstream::build_hevc_config_record(&vps, &sps, &pps)
        }
        Codec::Ac3 => {
            rtflow_media::bitstream::ac3_dac3_from_frame(&unit.data).map(bytes::Bytes::from)
        }
        Codec::Eac3 => {
            rtflow_media::bitstream::eac3_dec3_from_frame(&unit.data).map(bytes::Bytes::from)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rtmp_urls() {
        let parsed = parse_rtmp_url("rtmp://example.com:1935/live/cam1").unwrap();
        assert_eq!(parsed.host, "example.com");
        assert_eq!(parsed.port, 1935);
        assert_eq!(parsed.app, "live");
        assert_eq!(parsed.stream_key, "cam1");
        assert_eq!(parsed.tc_url, "rtmp://example.com:1935/live");
        let nested = parse_rtmp_url("rtmp://127.0.0.1/live/a/b").unwrap();
        assert_eq!(nested.port, 1935);
        assert_eq!(nested.stream_key, "a/b");
        assert!(parse_rtmp_url("rtsp://127.0.0.1/live/x").is_err());
        assert!(parse_rtmp_url("rtmp://127.0.0.1/").is_err());
    }
}
