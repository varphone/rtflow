//! Fragmented MP4 segment writer: standard `ftyp`+`moov` init followed
//! by `moof`/`mdat` fragments at keyframe boundaries. Files play in
//! ffprobe/VLC/browsers directly and stay readable up to the last
//! complete fragment after a crash.
use super::format::*;
use super::*;
use rtflow_pipeline::AnnexbToAvccElement;
use std::collections::HashMap;
mod esds;
mod muxer;

use esds::esds_box;
pub use muxer::Mp4Muxer;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum RecordingFormat {
    #[default]
    Native,
    Mp4,
}

pub fn mp4_supported(description: &MediaDescription) -> bool {
    validate_mp4_description(description).is_ok()
}

pub(super) fn validate_mp4_description(description: &MediaDescription) -> Result<()> {
    if description.tracks.is_empty() {
        return Err(Error::Media("recording requires at least one track".into()));
    }
    for track in &description.tracks {
        match track.codec {
            Codec::H264
            | Codec::H265
            | Codec::AAC
            | Codec::OPUS
            | Codec::MP3
            | Codec::PCMA
            | Codec::PCMU
            | Codec::AC3
            | Codec::EAC3
            | Codec::TEXT => {}
            other => {
                return Err(Error::Media(format!(
                    "mp4 recording does not support codec {other:?}"
                )));
            }
        }
    }
    Ok(())
}

#[derive(Clone)]
enum TrackParams {
    Avc(Bytes),
    Hvc(Bytes),
    Aac(Bytes),
    Opus,
    Esds(u8),
    Ac3(Bytes),
    Eac3(Bytes),
}

struct PendingSample {
    pts: Duration,
    dts: Duration,
    keyframe: bool,
    data: Bytes,
}

struct TrackState {
    id: u8,
    mp4_id: u32,
    kind: MediaKind,
    codec: Codec,
    clock: u32,
    channels: u32,
    width: u16,
    height: u16,
    params: Option<TrackParams>,
    samples: Vec<PendingSample>,
    default_dur: u32,
}

pub(super) struct Mp4SegmentWriter {
    writer: BufWriter<File>,
    partial: PathBuf,
    final_path: PathBuf,
    pub(super) start_pts: Duration,
    pub(super) bytes: u64,
    description: MediaDescription,
    tracks: Vec<TrackState>,
    track_index: HashMap<u8, usize>,
    init_written: bool,
    frag_seq: u32,
    pending: Vec<AccessUnit>,
    pending_bytes: u64,
    max_pending_bytes: u64,
}

fn bx(out: &mut Vec<u8>, typ: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len().saturating_add(8) as u32).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(payload);
}

fn full_bx(out: &mut Vec<u8>, typ: &[u8; 4], version: u8, flags: u32, payload: &[u8]) {
    let mut body = Vec::with_capacity(payload.len().saturating_add(4));
    body.push(version);
    body.extend_from_slice(&flags.to_be_bytes()[1..]);
    body.extend_from_slice(payload);
    bx(out, typ, &body);
}

fn ticks(value: Duration, clock: u32) -> u64 {
    let t = value
        .as_micros()
        .saturating_mul(u128::from(clock))
        .checked_div(1_000_000)
        .unwrap_or(0);
    u64::try_from(t).unwrap_or(u64::MAX)
}

fn mp4_time() -> u32 {
    (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_add(2_082_848_800)) as u32
}

fn fmtp_param<'a>(fmtp: &'a str, key: &str) -> Option<&'a str> {
    fmtp.split(';').find_map(|part| {
        let part = part.trim();
        part.strip_prefix(key).map(str::trim)
    })
}

fn decode_b64(text: &str) -> Option<Vec<u8>> {
    // Minimal standard-alphabet base64 for sprop values.
    fn val(b: u8) -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some(u32::from(b.saturating_sub(b'A'))),
            b'a'..=b'z' => Some(u32::from(b.saturating_sub(b'a').saturating_add(26))),
            b'0'..=b'9' => Some(u32::from(b.saturating_sub(b'0').saturating_add(52))),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = text.bytes().filter(|b| *b != b'=').collect();
    let mut out = Vec::with_capacity(
        bytes
            .len()
            .checked_mul(3)
            .and_then(|v| v.checked_div(4))
            .unwrap_or(0),
    );
    for chunk in bytes.chunks(4) {
        let mut acc = 0u32;
        for &b in chunk {
            acc = (acc << 6) | val(b)?;
        }
        acc = acc.wrapping_shl((6usize.saturating_mul(4usize.saturating_sub(chunk.len()))) as u32);
        let acc_bytes = acc.to_be_bytes();
        out.extend_from_slice(
            acc_bytes
                .get(
                    1..1usize.saturating_add(
                        chunk
                            .len()
                            .checked_mul(3)
                            .and_then(|v| v.checked_div(4))
                            .unwrap_or(0),
                    ),
                )
                .unwrap_or(&[]),
        );
    }
    Some(out)
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let byte = |pair: &str| u8::from_str_radix(pair, 16).ok();
    text.as_bytes()
        .chunks(2)
        .map(|chunk| byte(std::str::from_utf8(chunk).ok()?))
        .collect()
}
impl Mp4SegmentWriter {
    pub(super) fn create(
        directory: &Path,
        description: &MediaDescription,
        start_pts: Duration,
        max_pending_bytes: u64,
    ) -> Result<Self> {
        validate_mp4_description(description)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sequence = SEGMENT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            "segment-{stamp:020}-{sequence:016x}-{:016}.mp4",
            duration_us(start_pts)
        );
        let final_path = directory.join(name);
        let partial = final_path.with_extension("mp4.partial");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&partial)?;
        let mut tracks = Vec::new();
        let mut track_index = HashMap::new();
        for (index, track) in description
            .tracks
            .iter()
            .filter(|track| track.kind != MediaKind::Subtitle)
            .enumerate()
        {
            let default_dur = match track.codec {
                Codec::AAC => 1024,
                Codec::OPUS => 960,
                Codec::AC3 | Codec::EAC3 => 1536,
                Codec::MP3 => 1152,
                Codec::PCMA | Codec::PCMU => 160,
                _ => (track.clock_rate / 25).max(1),
            };
            track_index.insert(track.id, index);
            tracks.push(TrackState {
                id: track.id,
                mp4_id: u32::from(track.id) + 1,
                kind: track.kind,
                codec: track.codec,
                clock: track.clock_rate.max(1),
                channels: track.channels.map(u32::from).unwrap_or(1),
                width: track
                    .width
                    .map(|w| w.min(u32::from(u16::MAX)) as u16)
                    .unwrap_or(0),
                height: track
                    .height
                    .map(|h| h.min(u32::from(u16::MAX)) as u16)
                    .unwrap_or(0),
                params: None,
                samples: Vec::new(),
                default_dur,
            });
        }
        Ok(Self {
            writer: BufWriter::with_capacity(256 * 1024, file),
            partial,
            final_path,
            start_pts,
            bytes: 0,
            description: description.clone(),
            tracks,
            track_index,
            init_written: false,
            frag_seq: 0,
            pending: Vec::new(),
            pending_bytes: 0,
            max_pending_bytes,
        })
    }

    pub(super) fn write_unit(&mut self, unit: &AccessUnit) -> Result<()> {
        if self.init_written {
            return self.add_sample(unit);
        }
        self.pending_bytes = self
            .pending_bytes
            .saturating_add((unit.data.len() as u64).saturating_add(32));
        if self.pending_bytes > self.max_pending_bytes {
            return Err(Error::Limit("mp4 recording init pending"));
        }
        self.pending.push(unit.clone());
        if self.try_build_init()? {
            self.write_init()?;
            let pending = std::mem::take(&mut self.pending);
            self.pending_bytes = 0;
            for queued in pending {
                self.add_sample(&queued)?;
            }
        }
        Ok(())
    }

    fn track_description(&self, track_id: u8) -> Option<&TrackDescription> {
        self.description.tracks.iter().find(|t| t.id == track_id)
    }

    fn try_build_init(&mut self) -> Result<bool> {
        for index in 0..self.tracks.len() {
            let Some((snap_id, snap_codec, snap_clock, snap_channels, snap_ready)) = self
                .tracks
                .get(index)
                .map(|t| (t.id, t.codec, t.clock, t.channels, t.params.is_some()))
            else {
                continue;
            };
            if snap_ready {
                continue;
            }
            // Normalized extradata from the description boundary wins; the
            // fmtp/keyframe learning below stays as the fallback.
            if let Some(desc) = self.track_description(snap_id)
                && !desc.extradata.is_empty()
            {
                let codec = snap_codec;
                let params = match codec {
                    Codec::H264 => Some(TrackParams::Avc(desc.extradata.clone())),
                    Codec::H265 => Some(TrackParams::Hvc(desc.extradata.clone())),
                    Codec::AAC => Some(TrackParams::Aac(desc.extradata.clone())),
                    Codec::AC3 => Some(TrackParams::Ac3(desc.extradata.clone())),
                    Codec::EAC3 => Some(TrackParams::Eac3(desc.extradata.clone())),
                    _ => None,
                };
                if let Some(params) = params {
                    if let Some(track) = self.tracks.get_mut(index) {
                        track.params = Some(params);
                    }
                    continue;
                }
            }
            let (track_id, codec, clock, channels) =
                (snap_id, snap_codec, snap_clock, snap_channels);
            let fmtp = self
                .track_description(track_id)
                .and_then(|t| t.fmtp.as_deref());
            let params = match codec {
                Codec::H264 => {
                    let mut found = None;
                    if let Some(sprops) = fmtp.and_then(|f| fmtp_param(f, "sprop-parameter-sets="))
                    {
                        let parts: Vec<&str> = sprops.split(',').collect();
                        if parts.len() == 2
                            && let (Some(sps), Some(pps)) = (
                                parts.first().and_then(|part| decode_b64(part)),
                                parts.get(1).and_then(|part| decode_b64(part)),
                            )
                        {
                            found = rtflow_media::bitstream::build_avc_config_record(&sps, &pps)
                                .map(TrackParams::Avc);
                        }
                    }
                    if found.is_none() {
                        for unit in &self.pending {
                            if unit.track_id != track_id {
                                continue;
                            }
                            let sets = rtflow_media::bitstream::h264_parameter_sets(&unit.data);
                            if let (Some(sps), Some(pps)) = (sets.sps, sets.pps) {
                                found =
                                    rtflow_media::bitstream::build_avc_config_record(&sps, &pps)
                                        .map(TrackParams::Avc);
                                break;
                            }
                        }
                    }
                    found
                }
                Codec::H265 => {
                    let mut found = None;
                    for unit in &self.pending {
                        if unit.track_id != track_id {
                            continue;
                        }
                        let sets = rtflow_media::bitstream::h265_parameter_sets(&unit.data);
                        if let (Some(vps), Some(sps), Some(pps)) = (sets.vps, sets.sps, sets.pps) {
                            found =
                                rtflow_media::bitstream::build_hevc_config_record(&vps, &sps, &pps)
                                    .map(TrackParams::Hvc);
                            break;
                        }
                    }
                    found
                }
                Codec::AAC => {
                    let asc = fmtp
                        .and_then(|f| fmtp_param(f, "config="))
                        .and_then(decode_hex)
                        .filter(|bytes| !bytes.is_empty())
                        .map(Bytes::from)
                        .unwrap_or_else(|| {
                            rtflow_media::bitstream::aac_audio_specific_config_bytes(
                                clock,
                                channels.min(u32::from(u8::MAX)) as u8,
                            )
                        });
                    Some(TrackParams::Aac(asc))
                }
                Codec::OPUS => Some(TrackParams::Opus),
                Codec::AC3 => self
                    .pending
                    .iter()
                    .find(|unit| unit.track_id == track_id)
                    .and_then(|unit| rtflow_media::bitstream::ac3_dac3_from_frame(&unit.data))
                    .map(|config| TrackParams::Ac3(Bytes::from(config))),
                Codec::EAC3 => self
                    .pending
                    .iter()
                    .find(|unit| unit.track_id == track_id)
                    .and_then(|unit| rtflow_media::bitstream::eac3_dec3_from_frame(&unit.data))
                    .map(|config| TrackParams::Eac3(Bytes::from(config))),
                Codec::MP3 => Some(TrackParams::Esds(0x6B)),
                Codec::PCMA => Some(TrackParams::Esds(0xA9)),
                Codec::PCMU => Some(TrackParams::Esds(0xAA)),
                _ => None,
            };
            if let Some(track) = self.tracks.get_mut(index) {
                track.params = params;
            }
        }
        Ok(self.tracks.iter().all(|t| t.params.is_some()))
    }

    fn add_sample(&mut self, unit: &AccessUnit) -> Result<()> {
        let Some(&index) = self.track_index.get(&unit.track_id) else {
            return Ok(());
        };
        let Some((is_video, codec)) = self
            .tracks
            .get(index)
            .map(|track| (track.kind == MediaKind::Video, track.codec))
        else {
            return Ok(());
        };
        if is_video
            && unit.is_keyframe
            && self
                .tracks
                .get(index)
                .is_some_and(|track| !track.samples.is_empty())
        {
            self.flush_track(index)?;
        }
        let data = match codec {
            Codec::H264 | Codec::H265 => AnnexbToAvccElement::convert(&unit.data, unit.codec),
            _ => unit.data.clone(),
        };
        let sample = PendingSample {
            pts: unit.pts,
            dts: unit.dts.unwrap_or(unit.pts),
            keyframe: unit.is_keyframe,
            data,
        };
        let span_hit = match self.tracks.get_mut(index) {
            Some(track) => {
                track.samples.push(sample);
                track.kind == MediaKind::Audio
                    && track.samples.len() >= 2
                    && track.samples.last().is_some_and(|last| {
                        last.pts.saturating_sub(
                            track.samples.first().map_or(last.pts, |first| first.pts),
                        ) >= Duration::from_secs(1)
                    })
            }
            None => false,
        };
        if span_hit {
            self.flush_track(index)?;
        }
        Ok(())
    }

    fn flush_track(&mut self, index: usize) -> Result<()> {
        let Some(track) = self.tracks.get_mut(index) else {
            return Ok(());
        };
        if track.samples.is_empty() {
            return Ok(());
        }
        let samples = std::mem::take(&mut track.samples);
        let clock = track.clock;
        let mp4_id = track.mp4_id;
        let mut durations: Vec<u32> = Vec::with_capacity(samples.len());
        let mut default_dur = track.default_dur;
        for i in 0..samples.len() {
            let dur = if i.saturating_add(1) < samples.len() {
                let d = match (samples.get(i.saturating_add(1)), samples.get(i)) {
                    (Some(next), Some(current)) => {
                        ticks(next.dts.saturating_sub(current.dts), clock)
                    }
                    _ => 0,
                };
                if d == 0 { u64::from(default_dur) } else { d }
            } else {
                u64::from(default_dur)
            };
            durations.push(dur.min(u64::from(u32::MAX)) as u32);
            if i.saturating_add(1) < samples.len() {
                default_dur = durations.last().copied().unwrap_or(default_dur);
            }
        }
        track.default_dur = default_dur;
        self.frag_seq = self.frag_seq.saturating_add(1);
        let mut moof: Vec<u8> = Vec::new();
        {
            let mut mfhd = Vec::new();
            mfhd.extend_from_slice(&self.frag_seq.to_be_bytes());
            full_bx(&mut moof, b"mfhd", 0, 0, &mfhd);
        }
        let mut traf: Vec<u8> = Vec::new();
        {
            let mut tfhd = Vec::new();
            tfhd.extend_from_slice(&mp4_id.to_be_bytes());
            full_bx(&mut traf, b"tfhd", 0, 0x020000, &tfhd);
        }
        {
            let mut tfdt = Vec::new();
            let first_dts = samples.first().map_or(Duration::ZERO, |sample| sample.dts);
            tfdt.extend_from_slice(&ticks(first_dts, clock).to_be_bytes());
            full_bx(&mut traf, b"tfdt", 1, 0, &tfdt);
        }
        let mut trun: Vec<u8> = Vec::new();
        trun.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        let data_offset_pos = moof.len().saturating_add(traf.len()).saturating_add(24);
        trun.extend_from_slice(&0u32.to_be_bytes()); // data_offset placeholder
        for (sample, dur) in samples.iter().zip(&durations) {
            let flags: u32 = if sample.keyframe {
                0x0200_0000
            } else {
                0x0101_0000
            };
            let cto =
                ticks(sample.pts.saturating_sub(sample.dts), clock).min(u64::from(u32::MAX)) as u32;
            trun.extend_from_slice(&dur.to_be_bytes());
            trun.extend_from_slice(&(sample.data.len() as u32).to_be_bytes());
            trun.extend_from_slice(&flags.to_be_bytes());
            trun.extend_from_slice(&cto.to_be_bytes());
        }
        full_bx(&mut traf, b"trun", 0, 0x000F01, &trun);
        bx(&mut moof, b"traf", &traf);
        let samples_bytes: u64 = samples.iter().map(|s| s.data.len() as u64).sum();
        let mdat_header: u64 = 8;
        // data_offset is measured from the start of the enclosing moof
        // box (default-base-is-moof), including its 8-byte header.
        let data_offset = (moof.len() as u64)
            .saturating_add(8)
            .saturating_add(mdat_header) as u32;
        if let Some(dst) = moof.get_mut(data_offset_pos..data_offset_pos.saturating_add(4)) {
            dst.copy_from_slice(&data_offset.to_be_bytes());
        }
        let mut moof_box: Vec<u8> = Vec::with_capacity(moof.len().saturating_add(8));
        moof_box.extend_from_slice(&(moof.len().saturating_add(8) as u32).to_be_bytes());
        moof_box.extend_from_slice(b"moof");
        moof_box.extend_from_slice(&moof);
        self.writer.write_all(&moof_box)?;
        let mut mdat_header = (samples_bytes.saturating_add(8) as u32)
            .to_be_bytes()
            .to_vec();
        mdat_header.extend_from_slice(b"mdat");
        self.writer.write_all(&mdat_header)?;
        for sample in &samples {
            self.writer.write_all(&sample.data)?;
        }
        self.bytes = self.bytes.saturating_add(
            (moof_box.len() as u64)
                .saturating_add(8)
                .saturating_add(samples_bytes),
        );
        Ok(())
    }
    fn write_init(&mut self) -> Result<()> {
        let init = self.build_init_bytes();
        self.writer.write_all(&init)?;
        self.bytes = self.bytes.saturating_add(init.len() as u64);
        self.init_written = true;
        Ok(())
    }

    fn build_init_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut ftyp = Vec::new();
        ftyp.extend_from_slice(b"isom");
        ftyp.extend_from_slice(&512u32.to_be_bytes());
        for brand in [b"isom" as &[u8; 4], b"iso6", b"mp41"] {
            ftyp.extend_from_slice(brand);
        }
        if self.tracks.iter().any(|t| t.codec == Codec::H264) {
            ftyp.extend_from_slice(&rtflow_media::Codec::H264.fourcc());
        }
        if self.tracks.iter().any(|t| t.codec == Codec::H265) {
            ftyp.extend_from_slice(b"hevc");
        }
        bx(&mut out, b"ftyp", &ftyp);
        let mut moov: Vec<u8> = Vec::new();
        {
            let now = mp4_time();
            let mut mvhd = Vec::new();
            mvhd.extend_from_slice(&now.to_be_bytes());
            mvhd.extend_from_slice(&now.to_be_bytes());
            mvhd.extend_from_slice(&1000u32.to_be_bytes());
            mvhd.extend_from_slice(&0u32.to_be_bytes());
            mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes());
            mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
            mvhd.extend_from_slice(&0u16.to_be_bytes());
            mvhd.extend_from_slice(&[0u8; 8]);
            for value in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
                mvhd.extend_from_slice(&value.to_be_bytes());
            }
            mvhd.extend_from_slice(&[0u8; 24]);
            let next_id = self
                .tracks
                .iter()
                .map(|t| t.mp4_id)
                .max()
                .unwrap_or(0)
                .saturating_add(1);
            mvhd.extend_from_slice(&next_id.to_be_bytes());
            full_bx(&mut moov, b"mvhd", 0, 0, &mvhd);
        }
        for track in &self.tracks {
            let trak = build_trak(track, &self.description);
            bx(&mut moov, b"trak", &trak);
        }
        {
            let mut mvex: Vec<u8> = Vec::new();
            full_bx(&mut mvex, b"mehd", 0, 0, &0u32.to_be_bytes());
            for track in &self.tracks {
                let mut trex = Vec::new();
                trex.extend_from_slice(&track.mp4_id.to_be_bytes());
                trex.extend_from_slice(&1u32.to_be_bytes());
                trex.extend_from_slice(&[0u8; 8]); // default duration + size
                trex.extend_from_slice(&0x0101_0000u32.to_be_bytes());
                full_bx(&mut mvex, b"trex", 0, 0, &trex);
            }
            bx(&mut moov, b"mvex", &mvex);
        }
        bx(&mut out, b"moov", &moov);
        out
    }

    pub(super) fn finalize(mut self, sync: bool) -> Result<u64> {
        let result = self.finish(sync);
        if result.is_err() {
            let _ = std::fs::remove_file(&self.partial);
        }
        result
    }

    fn finish(&mut self, sync: bool) -> Result<u64> {
        if !self.init_written {
            if self.pending.is_empty() {
                // No units ever arrived: keep an empty file like native.
            } else if self.try_build_init()? {
                self.write_init()?;
                let pending = std::mem::take(&mut self.pending);
                self.pending_bytes = 0;
                for unit in pending {
                    self.add_sample(&unit)?;
                }
            } else {
                return Err(Error::Media("mp4 init unavailable".into()));
            }
        }
        for index in 0..self.tracks.len() {
            self.flush_track(index)?;
        }
        self.writer.flush()?;
        if sync {
            self.writer.get_ref().sync_all()?;
        }
        std::fs::rename(&self.partial, &self.final_path)?;
        if sync && let Some(parent) = self.final_path.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(self.bytes)
    }

    pub(super) fn abort(self) {
        drop(self.writer);
        let _ = std::fs::remove_file(&self.partial);
    }
}

fn build_trak(track: &TrackState, _description: &MediaDescription) -> Vec<u8> {
    let mut trak: Vec<u8> = Vec::new();
    {
        let now = mp4_time();
        let mut tkhd = Vec::new();
        tkhd.extend_from_slice(&now.to_be_bytes());
        tkhd.extend_from_slice(&now.to_be_bytes());
        tkhd.extend_from_slice(&track.mp4_id.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 16]); // creation, duration, reserved
        tkhd.extend_from_slice(&0i16.to_be_bytes());
        let alternate_group: i16 = if track.kind == MediaKind::Audio { 1 } else { 0 };
        tkhd.extend_from_slice(&alternate_group.to_be_bytes());
        let volume: u16 = if track.kind == MediaKind::Audio {
            0x0100
        } else {
            0
        };
        tkhd.extend_from_slice(&volume.to_be_bytes());
        tkhd.extend_from_slice(&0u16.to_be_bytes());
        for value in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
            tkhd.extend_from_slice(&value.to_be_bytes());
        }
        tkhd.extend_from_slice(&(u32::from(track.width) << 16).to_be_bytes());
        tkhd.extend_from_slice(&(u32::from(track.height) << 16).to_be_bytes());
        full_bx(&mut trak, b"tkhd", 0, 0x000007, &tkhd);
    }
    let mut mdia: Vec<u8> = Vec::new();
    {
        let now = mp4_time();
        let mut mdhd = Vec::new();
        mdhd.extend_from_slice(&now.to_be_bytes());
        mdhd.extend_from_slice(&now.to_be_bytes());
        mdhd.extend_from_slice(&track.clock.to_be_bytes());
        mdhd.extend_from_slice(&0u32.to_be_bytes());
        mdhd.extend_from_slice(&[0x55, 0xC4, 0, 0]); // language + pre_defined
        full_bx(&mut mdia, b"mdhd", 0, 0, &mdhd);
    }
    {
        let mut hdlr = Vec::new();
        hdlr.extend_from_slice(&0u32.to_be_bytes());
        hdlr.extend_from_slice(if track.kind == MediaKind::Video {
            b"vide"
        } else {
            b"soun"
        });
        hdlr.extend_from_slice(&[0u8; 12]);
        hdlr.extend_from_slice(b"rtflow\0");
        full_bx(&mut mdia, b"hdlr", 0, 0, &hdlr);
    }
    let mut minf: Vec<u8> = Vec::new();
    if track.kind == MediaKind::Video {
        let mut vmhd = Vec::new();
        vmhd.extend_from_slice(&[0u8; 8]);
        full_bx(&mut minf, b"vmhd", 0, 1, &vmhd);
    } else {
        let mut smhd = Vec::new();
        smhd.extend_from_slice(&[0u8; 4]);
        full_bx(&mut minf, b"smhd", 0, 0, &smhd);
    }
    {
        let mut dinf: Vec<u8> = Vec::new();
        let mut dref = Vec::new();
        dref.extend_from_slice(&1u32.to_be_bytes());
        full_bx(&mut dref, b"url ", 0, 1, &[]);
        full_bx(&mut dinf, b"dref", 0, 0, &dref);
        bx(&mut minf, b"dinf", &dinf);
    }
    {
        let mut stbl: Vec<u8> = Vec::new();
        let mut stsd = Vec::new();
        stsd.extend_from_slice(&1u32.to_be_bytes());
        stsd.extend_from_slice(&sample_entry(track));
        full_bx(&mut stbl, b"stsd", 0, 0, &stsd);
        for typ in [b"stts" as &[u8; 4], b"stsc", b"stco"] {
            full_bx(&mut stbl, typ, 0, 0, &0u32.to_be_bytes());
        }
        {
            let mut stsz = Vec::new();
            stsz.extend_from_slice(&[0u8; 8]);
            full_bx(&mut stbl, b"stsz", 0, 0, &stsz);
        }
        bx(&mut minf, b"stbl", &stbl);
    }
    bx(&mut mdia, b"minf", &minf);
    bx(&mut trak, b"mdia", &mdia);
    trak
}

fn audio_entry_prefix(entry: &mut Vec<u8>, track: &TrackState) {
    entry.extend_from_slice(&[0u8; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0u8; 8]);
    entry.extend_from_slice(&(track.channels as u16).to_be_bytes());
    entry.extend_from_slice(&16u16.to_be_bytes());
    entry.extend_from_slice(&[0u8; 4]);
    entry.extend_from_slice(&(track.clock << 16).to_be_bytes());
}

fn sample_entry(track: &TrackState) -> Vec<u8> {
    let mut entry: Vec<u8> = Vec::new();
    match track.codec {
        Codec::H264 | Codec::H265 => {
            let is_h264 = track.codec == Codec::H264;
            entry.extend_from_slice(
                &if is_h264 {
                    rtflow_media::Codec::H264
                } else {
                    rtflow_media::Codec::H265
                }
                .fourcc(),
            );
            entry.extend_from_slice(&[0u8; 6]);
            entry.extend_from_slice(&1u16.to_be_bytes());
            entry.extend_from_slice(&[0u8; 16]);
            entry.extend_from_slice(&track.width.to_be_bytes());
            entry.extend_from_slice(&track.height.to_be_bytes());
            entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
            entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
            entry.extend_from_slice(&[0, 0, 0, 0, 0, 1]); // reserved + frame_count
            entry.extend_from_slice(&[0u8; 32]);
            entry.extend_from_slice(&0x0018u16.to_be_bytes());
            entry.extend_from_slice(&(-1i16).to_be_bytes());
            // Missing/mismatched params (init segment not seen yet): emit
            // the sample entry without a config record instead of panicking.
            let child_spec = match &track.params {
                Some(TrackParams::Avc(record)) => Some((b"avcC" as &[u8; 4], record)),
                Some(TrackParams::Hvc(record)) => Some((b"hvcC" as &[u8; 4], record)),
                _ => None,
            };
            if let Some((typ, record)) = child_spec {
                let mut child: Vec<u8> = Vec::new();
                bx(&mut child, typ, record);
                entry.extend_from_slice(&child);
            }
        }
        Codec::OPUS => {
            entry.extend_from_slice(&rtflow_media::Codec::OPUS.fourcc());
            audio_entry_prefix(&mut entry, track);
            let mut dops = vec![0u8, track.channels.min(255) as u8];
            dops.extend_from_slice(&0u16.to_be_bytes());
            dops.extend_from_slice(&track.clock.to_be_bytes());
            dops.extend_from_slice(&[0u8; 3]); // output gain + channel mapping family
            let mut child: Vec<u8> = Vec::new();
            bx(&mut child, b"dOps", &dops);
            entry.extend_from_slice(&child);
        }
        Codec::AC3 => {
            entry.extend_from_slice(&rtflow_media::Codec::AC3.fourcc());
            audio_entry_prefix(&mut entry, track);
            if let Some(TrackParams::Ac3(config)) = &track.params {
                let mut child: Vec<u8> = Vec::new();
                bx(&mut child, b"dac3", config);
                entry.extend_from_slice(&child);
            }
        }
        Codec::EAC3 => {
            entry.extend_from_slice(&rtflow_media::Codec::EAC3.fourcc());
            audio_entry_prefix(&mut entry, track);
            if let Some(TrackParams::Eac3(config)) = &track.params {
                let mut child: Vec<u8> = Vec::new();
                bx(&mut child, b"dec3", config);
                entry.extend_from_slice(&child);
            }
        }
        _ => {
            entry.extend_from_slice(&rtflow_media::Codec::AAC.fourcc());
            audio_entry_prefix(&mut entry, track);
            let (object_type, specific): (u8, Bytes) = match &track.params {
                Some(TrackParams::Aac(asc)) => (0x40, asc.clone()),
                Some(TrackParams::Esds(object_type)) => (*object_type, Bytes::new()),
                _ => (0x40, Bytes::new()),
            };
            let esds = esds_box(track.mp4_id, object_type, &specific);
            entry.extend_from_slice(&esds);
        }
    }
    // Wrap the entry in its own size-prefixed box.
    let mut boxed: Vec<u8> = Vec::with_capacity(entry.len().saturating_add(8));
    boxed.extend_from_slice(&(entry.len().saturating_add(8) as u32).to_be_bytes());
    // The entry format bytes are the first 4 bytes already in `entry`."
    boxed.extend_from_slice(&entry);
    boxed
}
