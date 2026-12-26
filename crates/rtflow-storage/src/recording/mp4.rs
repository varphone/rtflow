//! Fragmented MP4 segment writer: standard `ftyp`+`moov` init followed
//! by `moof`/`mdat` fragments at keyframe boundaries. Files play in
//! ffprobe/VLC/browsers directly and stay readable up to the last
//! complete fragment after a crash.
use super::format::*;
use super::*;
use bytes::BytesMut;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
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
            | Codec::Aac
            | Codec::Opus
            | Codec::Mp3
            | Codec::Pcma
            | Codec::Pcmu => {}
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
    out.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(payload);
}

fn full_bx(out: &mut Vec<u8>, typ: &[u8; 4], version: u8, flags: u32, payload: &[u8]) {
    let mut body = Vec::with_capacity(payload.len() + 4);
    body.push(version);
    body.extend_from_slice(&flags.to_be_bytes()[1..]);
    body.extend_from_slice(payload);
    bx(out, typ, &body);
}

fn ticks(value: Duration, clock: u32) -> u64 {
    let t = value.as_micros() * u128::from(clock) / 1_000_000;
    u64::try_from(t).unwrap_or(u64::MAX)
}

fn mp4_time() -> u32 {
    (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        + 2_082_848_800) as u32
}

fn annexb_to_avcc(data: &[u8], codec: Codec) -> Bytes {
    let mut out = BytesMut::new();
    let mut i = 0usize;
    while i + 3 <= data.len() {
        let (sc_len, nal_start) = if data[i..].starts_with(&[0, 0, 0, 1]) {
            (4, i + 4)
        } else if data[i..].starts_with(&[0, 0, 1]) {
            (3, i + 3)
        } else {
            i += 1;
            continue;
        };
        let mut end = data.len();
        let mut j = nal_start;
        while j + 3 < data.len() {
            if data[j..].starts_with(&[0, 0, 1]) || data[j..].starts_with(&[0, 0, 0, 1]) {
                end = j;
                break;
            }
            j += 1;
        }
        let nal = &data[nal_start..end];
        if !nal.is_empty() && !drop_nal(codec, nal) {
            out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            out.extend_from_slice(nal);
        }
        i = end;
        let _ = sc_len;
    }
    if out.is_empty() {
        Bytes::copy_from_slice(data)
    } else {
        out.freeze()
    }
}

fn drop_nal(codec: Codec, nal: &[u8]) -> bool {
    match codec {
        Codec::H264 => matches!(nal[0] & 0x1f, 7..=9),
        Codec::H265 => matches!((nal[0] >> 1) & 0x3f, 32..=35),
        _ => false,
    }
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
            b'A'..=b'Z' => Some(u32::from(b - b'A')),
            b'a'..=b'z' => Some(u32::from(b - b'a' + 26)),
            b'0'..=b'9' => Some(u32::from(b - b'0' + 52)),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = text.bytes().filter(|b| *b != b'=').collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut acc = 0u32;
        for &b in chunk {
            acc = (acc << 6) | val(b)?;
        }
        acc <<= 6 * (4 - chunk.len());
        out.extend_from_slice(&acc.to_be_bytes()[1..1 + chunk.len() * 3 / 4]);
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
        for (index, track) in description.tracks.iter().enumerate() {
            let default_dur = match track.codec {
                Codec::Aac => 1024,
                Codec::Opus => 960,
                Codec::Mp3 => 1152,
                Codec::Pcma | Codec::Pcmu => 160,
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
            .saturating_add(unit.data.len() as u64 + 32);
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
            if self.tracks[index].params.is_some() {
                continue;
            }
            let (track_id, codec, clock, channels) = {
                let t = &self.tracks[index];
                (t.id, t.codec, t.clock, t.channels)
            };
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
                            && let (Some(sps), Some(pps)) =
                                (decode_b64(parts[0]), decode_b64(parts[1]))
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
                Codec::Aac => {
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
                Codec::Opus => Some(TrackParams::Opus),
                Codec::Mp3 => Some(TrackParams::Esds(0x6B)),
                Codec::Pcma => Some(TrackParams::Esds(0xA9)),
                Codec::Pcmu => Some(TrackParams::Esds(0xAA)),
                _ => None,
            };
            self.tracks[index].params = params;
        }
        Ok(self.tracks.iter().all(|t| t.params.is_some()))
    }

    fn add_sample(&mut self, unit: &AccessUnit) -> Result<()> {
        let Some(&index) = self.track_index.get(&unit.track_id) else {
            return Ok(());
        };
        let is_video = self.tracks[index].kind == MediaKind::Video;
        if is_video && unit.is_keyframe && !self.tracks[index].samples.is_empty() {
            self.flush_track(index)?;
        }
        let data = match self.tracks[index].codec {
            Codec::H264 | Codec::H265 => annexb_to_avcc(&unit.data, unit.codec),
            _ => unit.data.clone(),
        };
        let sample = PendingSample {
            pts: unit.pts,
            dts: unit.dts.unwrap_or(unit.pts),
            keyframe: unit.is_keyframe,
            data,
        };
        let span_hit = {
            let track = &mut self.tracks[index];
            track.samples.push(sample);
            track.kind == MediaKind::Audio
                && track.samples.len() >= 2
                && track
                    .samples
                    .last()
                    .unwrap()
                    .pts
                    .saturating_sub(track.samples[0].pts)
                    >= Duration::from_secs(1)
        };
        if span_hit {
            self.flush_track(index)?;
        }
        Ok(())
    }

    fn flush_track(&mut self, index: usize) -> Result<()> {
        let track = &mut self.tracks[index];
        if track.samples.is_empty() {
            return Ok(());
        }
        let samples = std::mem::take(&mut track.samples);
        let clock = track.clock;
        let mp4_id = track.mp4_id;
        let mut durations: Vec<u32> = Vec::with_capacity(samples.len());
        let mut default_dur = track.default_dur;
        for i in 0..samples.len() {
            let dur = if i + 1 < samples.len() {
                let d = ticks(samples[i + 1].dts.saturating_sub(samples[i].dts), clock);
                if d == 0 { u64::from(default_dur) } else { d }
            } else {
                u64::from(default_dur)
            };
            durations.push(dur.min(u64::from(u32::MAX)) as u32);
            if i + 1 < samples.len() {
                default_dur = durations[i];
            }
        }
        track.default_dur = default_dur;
        self.frag_seq += 1;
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
            tfdt.extend_from_slice(&ticks(samples[0].dts, clock).to_be_bytes());
            full_bx(&mut traf, b"tfdt", 1, 0, &tfdt);
        }
        let mut trun: Vec<u8> = Vec::new();
        trun.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        let data_offset_pos = moof.len() + traf.len() + 24;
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
        let data_offset = (moof.len() as u64 + 8 + mdat_header) as u32;
        moof[data_offset_pos..data_offset_pos + 4].copy_from_slice(&data_offset.to_be_bytes());
        let mut moof_box: Vec<u8> = Vec::with_capacity(moof.len() + 8);
        moof_box.extend_from_slice(&((moof.len() + 8) as u32).to_be_bytes());
        moof_box.extend_from_slice(b"moof");
        moof_box.extend_from_slice(&moof);
        self.writer.write_all(&moof_box)?;
        let mut mdat_header_buf = Vec::with_capacity(8);
        mdat_header_buf.extend_from_slice(&((samples_bytes + 8) as u32).to_be_bytes());
        mdat_header_buf.extend_from_slice(b"mdat");
        self.writer.write_all(&mdat_header_buf)?;
        for sample in &samples {
            self.writer.write_all(&sample.data)?;
        }
        self.bytes = self
            .bytes
            .saturating_add(moof_box.len() as u64 + mdat_header + samples_bytes);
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
            ftyp.extend_from_slice(b"avc1");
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
            let next_id = self.tracks.iter().map(|t| t.mp4_id).max().unwrap_or(0) + 1;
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
                trex.extend_from_slice(&0u32.to_be_bytes());
                trex.extend_from_slice(&0u32.to_be_bytes());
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
        tkhd.extend_from_slice(&0u32.to_be_bytes());
        tkhd.extend_from_slice(&0u32.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 8]);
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
        mdhd.extend_from_slice(&0x55C4u16.to_be_bytes());
        mdhd.extend_from_slice(&0u16.to_be_bytes());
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
        vmhd.extend_from_slice(&0u16.to_be_bytes());
        vmhd.extend_from_slice(&[0u8; 6]);
        full_bx(&mut minf, b"vmhd", 0, 1, &vmhd);
    } else {
        let mut smhd = Vec::new();
        smhd.extend_from_slice(&0i16.to_be_bytes());
        smhd.extend_from_slice(&0u16.to_be_bytes());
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
            stsz.extend_from_slice(&0u32.to_be_bytes());
            stsz.extend_from_slice(&0u32.to_be_bytes());
            full_bx(&mut stbl, b"stsz", 0, 0, &stsz);
        }
        bx(&mut minf, b"stbl", &stbl);
    }
    bx(&mut mdia, b"minf", &minf);
    bx(&mut trak, b"mdia", &mdia);
    trak
}

fn sample_entry(track: &TrackState) -> Vec<u8> {
    let mut entry: Vec<u8> = Vec::new();
    match track.codec {
        Codec::H264 | Codec::H265 => {
            let is_h264 = track.codec == Codec::H264;
            entry.extend_from_slice(if is_h264 { b"avc1" } else { b"hvc1" });
            entry.extend_from_slice(&[0u8; 6]);
            entry.extend_from_slice(&1u16.to_be_bytes());
            entry.extend_from_slice(&[0u8; 16]);
            entry.extend_from_slice(&track.width.to_be_bytes());
            entry.extend_from_slice(&track.height.to_be_bytes());
            entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
            entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
            entry.extend_from_slice(&0u32.to_be_bytes());
            entry.extend_from_slice(&1u16.to_be_bytes());
            entry.extend_from_slice(&[0u8; 32]);
            entry.extend_from_slice(&0x0018u16.to_be_bytes());
            entry.extend_from_slice(&(-1i16).to_be_bytes());
            let params = track.params.as_ref().expect("init requires params");
            let (typ, record) = match params {
                TrackParams::Avc(record) => (b"avcC" as &[u8; 4], record),
                TrackParams::Hvc(record) => (b"hvcC" as &[u8; 4], record),
                _ => unreachable!(),
            };
            let mut child: Vec<u8> = Vec::new();
            bx(&mut child, typ, record);
            entry.extend_from_slice(&child);
        }
        Codec::Opus => {
            entry.extend_from_slice(b"Opus");
            entry.extend_from_slice(&[0u8; 6]);
            entry.extend_from_slice(&1u16.to_be_bytes());
            entry.extend_from_slice(&[0u8; 8]);
            entry.extend_from_slice(&(track.channels as u16).to_be_bytes());
            entry.extend_from_slice(&16u16.to_be_bytes());
            entry.extend_from_slice(&0u16.to_be_bytes());
            entry.extend_from_slice(&0u16.to_be_bytes());
            entry.extend_from_slice(&(track.clock << 16).to_be_bytes());
            let mut dops = Vec::new();
            dops.push(0u8);
            dops.push(track.channels.min(255) as u8);
            dops.extend_from_slice(&0u16.to_be_bytes());
            dops.extend_from_slice(&track.clock.to_be_bytes());
            dops.extend_from_slice(&0i16.to_be_bytes());
            dops.push(0u8);
            let mut child: Vec<u8> = Vec::new();
            bx(&mut child, b"dOps", &dops);
            entry.extend_from_slice(&child);
        }
        _ => {
            entry.extend_from_slice(b"mp4a");
            entry.extend_from_slice(&[0u8; 6]);
            entry.extend_from_slice(&1u16.to_be_bytes());
            entry.extend_from_slice(&[0u8; 8]);
            entry.extend_from_slice(&(track.channels as u16).to_be_bytes());
            entry.extend_from_slice(&16u16.to_be_bytes());
            entry.extend_from_slice(&0u16.to_be_bytes());
            entry.extend_from_slice(&0u16.to_be_bytes());
            entry.extend_from_slice(&(track.clock << 16).to_be_bytes());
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
    let mut boxed: Vec<u8> = Vec::with_capacity(entry.len() + 8);
    boxed.extend_from_slice(&((entry.len() + 8) as u32).to_be_bytes());
    // The entry format bytes are the first 4 bytes already in `entry`."
    boxed.extend_from_slice(&entry);
    boxed
}

fn descriptor(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    if payload.len() < 128 {
        out.push(payload.len() as u8);
    } else {
        out.push(0x81);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

fn esds_box(es_id: u32, object_type: u8, specific_info: &[u8]) -> Vec<u8> {
    let mut specific = Vec::new();
    if !specific_info.is_empty() {
        specific = descriptor(0x05, specific_info);
    }
    let mut decoder_config = Vec::new();
    decoder_config.push(object_type);
    decoder_config.push(0x15);
    decoder_config.extend_from_slice(&[0u8; 3]);
    decoder_config.extend_from_slice(&0u32.to_be_bytes());
    decoder_config.extend_from_slice(&0u32.to_be_bytes());
    decoder_config.extend_from_slice(&specific);
    let decoder_config = descriptor(0x04, &decoder_config);
    let sl = descriptor(0x06, &[0x02]);
    let mut es = Vec::new();
    es.extend_from_slice(&(es_id as u16).to_be_bytes());
    es.push(0u8);
    es.extend_from_slice(&decoder_config);
    es.extend_from_slice(&sl);
    let es = descriptor(0x03, &es);
    let mut out: Vec<u8> = Vec::new();
    full_bx(&mut out, b"esds", 0, 0, &es);
    out
}
