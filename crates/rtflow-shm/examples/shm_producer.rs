//! Rust rtflow-shm producer example: loop Annex-B frames from a file into
//! a server shm mount. Usage:
//!   shm_producer <socket> <mount> <annexb-file> [fps] [h264|h265] [width height]
//! With width/height the format is declared in the handshake
//! (`connect_with_description`); otherwise the static configured format is used.
//! The C twin is shm_producer.c next to this file (single-header client).

use bytes::Bytes;
use rtflow_media::{Codec, MediaDescription, MediaKind, TrackDescription};
use rtflow_shm::{PushFrame, ShmProducer};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn nal_type(buf: &[u8], is265: bool) -> Option<(usize, u8)> {
    let sc = if buf.len() >= 4 && buf[..4] == [0, 0, 0, 1] {
        4
    } else if buf.len() >= 3 && buf[..3] == [0, 0, 1] {
        3
    } else {
        return None;
    };
    let byte = *buf.get(sc)?;
    let ty = if is265 {
        (byte >> 1) & 0x3F
    } else {
        byte & 0x1F
    };
    Some((sc, ty))
}

fn au_starts(buf: &[u8], is265: bool) -> bool {
    let Some((sc, ty)) = nal_type(buf, is265) else {
        return false;
    };
    let first = buf
        .get(sc + if is265 { 2 } else { 1 })
        .copied()
        .unwrap_or(0);
    if !is265 {
        ty == 9 || ((ty == 1 || ty == 5) && first >> 7 == 1)
    } else {
        ty == 35 || ((19..=21).contains(&ty) && first >> 7 == 1)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!(
            "usage: {} <socket> <mount> <annexb-file> [fps] [h264|h265] [width height]",
            args[0]
        );
        std::process::exit(2);
    }
    let fps: u64 = args
        .get(4)
        .and_then(|s| s.parse().ok())
        .filter(|v| *v > 0)
        .unwrap_or(25);
    let is265 = args.get(5).map(|s| s == "h265").unwrap_or(false);
    let codec = if is265 { Codec::H265 } else { Codec::H264 };
    let buf = std::fs::read(&args[3])?;
    // Split into access units (AUD or first-slice boundaries).
    let mut aus: Vec<(usize, usize, bool)> = Vec::new();
    let mut start: Option<usize> = None;
    let mut key = false;
    for i in 0..buf.len().saturating_sub(4) {
        let Some((sc, ty)) = nal_type(&buf[i..], is265) else {
            continue;
        };
        if au_starts(&buf[i..], is265) {
            if let Some(s) = start {
                aus.push((s, i - s, key));
            }
            start = Some(i);
            key = false;
        }
        let idr = (is265 && (19..=21).contains(&ty)) || (!is265 && ty == 5);
        if idr {
            key = true;
        }
        let _ = sc;
    }
    if let Some(s) = start {
        aus.push((s, buf.len() - s, key));
    }
    if aus.is_empty() {
        return Err("no access units found".into());
    }
    let mut producer = match (args.get(6), args.get(7)) {
        (Some(w), Some(h)) => {
            let (w, h) = (w.parse::<u32>().unwrap_or(0), h.parse::<u32>().unwrap_or(0));
            if w == 0 || h == 0 {
                ShmProducer::connect(std::path::Path::new(&args[1]), &args[2])?
            } else {
                let desc = MediaDescription::new(
                    args[2].as_str(),
                    vec![TrackDescription {
                        simulcast_id: None,
                        id: 0,
                        kind: MediaKind::Video,
                        codec,
                        clock_rate: 90000,
                        channels: None,
                        payload_type: 96,
                        fmtp: None,
                        control: Arc::from("track0"),
                        width: Some(w),
                        height: Some(h),
                        frame_rate: Some((fps as u32, 1)),
                        direction: None,
                        ptime: None,
                        rtcp: None,
                        bandwidth_as: None,
                        rtx: None,
                        crypto: None,
                        extradata: Bytes::new(),
                    }],
                );
                ShmProducer::connect_with_description(
                    std::path::Path::new(&args[1]),
                    &args[2],
                    &desc,
                )?
            }
        }
        _ => ShmProducer::connect(std::path::Path::new(&args[1]), &args[2])?,
    };
    let t0 = Instant::now();
    let mut idx: u64 = 0;
    loop {
        let (off, len, keyframe) = aus[(idx as usize) % aus.len()];
        let pts_ns = idx * 1_000_000_000 / fps;
        let frame = PushFrame::new(0, codec, pts_ns, &buf[off..off + len]).with_keyframe(keyframe);
        match producer.push_wait(&frame, Some(Duration::from_millis(100))) {
            Ok(rtflow_shm::PushOutcome::Accepted) => idx += 1,
            Ok(_) => std::thread::sleep(Duration::from_millis(2)),
            Err(e) => return Err(Box::new(e)),
        }
        let target = t0 + Duration::from_nanos(idx * 1_000_000_000 / fps);
        let now = Instant::now();
        if target > now {
            std::thread::sleep(target - now);
        }
    }
}
