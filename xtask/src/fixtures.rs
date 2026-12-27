use crate::common;
use sha2::Digest;
use std::path::{Path, PathBuf};
use std::process::Command;

// Fixture generation (`cargo xtask fixtures`, `cargo xtask fixtures test-source`).
// Ports of scripts/regenerate-fixtures.sh and scripts/gen-test-source-samples.py.

fn ffmpeg_bin() -> String {
    common::ffmpeg_bin()
}

fn run_cmd(argv: &[String]) -> Result<(), String> {
    let status = Command::new(&argv[0])
        .args(&argv[1..])
        .status()
        .map_err(|e| format!("spawn {}: {e}", argv[0]))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("command failed ({status}): {}", argv.join(" ")))
    }
}

/// `cargo xtask fixtures` — regenerate tests/fixtures media files + SHA256SUMS.
pub fn regen() -> i32 {
    match regen_inner() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn regen_inner() -> Result<(), String> {
    let root = common::root();
    let dir = root.join("tests/fixtures");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let ff = ffmpeg_bin();
    let p = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let base = |extra: &[&str]| -> Vec<String> {
        let mut v: Vec<String> = vec![
            ff.clone(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-y".into(),
        ];
        v.extend(extra.iter().map(|s| s.to_string()));
        v
    };
    let mut common_video: Vec<String> = base(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x64:rate=5",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=1000:sample_rate=48000",
        "-t",
        "0.4",
        "-shortest",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-tune",
        "zerolatency",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "1",
        "-threads",
        "1",
        "-c:a",
        "aac",
        "-b:a",
        "32k",
        "-ar",
        "48000",
        "-ac",
        "2",
        "-fflags",
        "+bitexact",
    ]);
    common_video.push(p("h264-aac.mp4"));
    run_cmd(&common_video)?;
    let copy_cmd = |args: &[&str]| -> Vec<String> {
        let mut v = base(&["-i", &p("h264-aac.mp4"), "-map", "0", "-c", "copy"]);
        v.extend(args.iter().map(|s| s.to_string()));
        v
    };
    let mut c = copy_cmd(&["-fflags", "+bitexact"]);
    c.push(p("h264-aac.mov"));
    run_cmd(&c)?;
    let mut c = copy_cmd(&[
        "-movflags",
        "frag_keyframe+empty_moov",
        "-fflags",
        "+bitexact",
    ]);
    c.push(p("h264-aac-fragmented.mp4"));
    run_cmd(&c)?;
    let mut c = copy_cmd(&["-fflags", "+bitexact"]);
    c.push(p("h264-aac.mkv"));
    run_cmd(&c)?;
    let mut c = copy_cmd(&["-fflags", "+bitexact", "-f", "mpegts"]);
    c.push(p("h264-aac.ts"));
    run_cmd(&c)?;
    // m2ts: prefix each 188-byte TS packet with its big-endian index.
    let ts = std::fs::read(dir.join("h264-aac.ts")).map_err(|e| e.to_string())?;
    let mut m2ts: Vec<u8> = Vec::new();
    for (idx, packet) in (0_u32..).zip(ts.as_chunks::<188>().0.iter()) {
        m2ts.extend_from_slice(&idx.to_be_bytes());
        m2ts.extend_from_slice(packet);
    }
    std::fs::write(dir.join("h264-aac.m2ts"), m2ts).map_err(|e| e.to_string())?;
    let mut c = base(&[
        "-i",
        &p("h264-aac.mp4"),
        "-map",
        "0:v:0",
        "-c",
        "copy",
        "-bsf:v",
        "h264_mp4toannexb",
        "-f",
        "h264",
    ]);
    c.push(p("video.h264"));
    run_cmd(&c)?;
    let mut c = base(&[
        "-i",
        &p("h264-aac.mp4"),
        "-map",
        "0:a:0",
        "-c",
        "copy",
        "-f",
        "adts",
    ]);
    c.push(p("audio.aac"));
    run_cmd(&c)?;
    let mut c = base(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x64:rate=5",
        "-t",
        "0.4",
        "-c:v",
        "libx265",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "1",
        "-x265-params",
        "pools=1:frame-threads=1:log-level=error",
        "-an",
        "-fflags",
        "+bitexact",
    ]);
    c.push(p("h265.mp4"));
    run_cmd(&c)?;
    let copy265 = |args: &[&str]| -> Vec<String> {
        let mut v = base(&["-i", &p("h265.mp4"), "-map", "0", "-c", "copy"]);
        v.extend(args.iter().map(|s| s.to_string()));
        v
    };
    let mut c = copy265(&["-fflags", "+bitexact"]);
    c.push(p("h265.mkv"));
    run_cmd(&c)?;
    let mut c = copy265(&["-fflags", "+bitexact", "-f", "mpegts"]);
    c.push(p("h265.ts"));
    run_cmd(&c)?;
    let mut c = base(&[
        "-i",
        &p("h265.mp4"),
        "-map",
        "0:v:0",
        "-c",
        "copy",
        "-bsf:v",
        "hevc_mp4toannexb",
        "-f",
        "hevc",
    ]);
    c.push(p("video.h265"));
    run_cmd(&c)?;
    let mut c = base(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=8000",
        "-t",
        "0.2",
        "-c:a",
        "pcm_alaw",
        "-ac",
        "1",
        "-fflags",
        "+bitexact",
    ]);
    c.push(p("pcma.wav"));
    run_cmd(&c)?;
    let mut c = base(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=660:sample_rate=8000",
        "-t",
        "0.2",
        "-c:a",
        "pcm_mulaw",
        "-ac",
        "1",
        "-fflags",
        "+bitexact",
    ]);
    c.push(p("pcmu.wav"));
    run_cmd(&c)?;
    let mut c = base(&[
        "-i",
        &p("pcma.wav"),
        "-map",
        "0:a:0",
        "-c",
        "copy",
        "-f",
        "alaw",
    ]);
    c.push(p("audio.pcma"));
    run_cmd(&c)?;
    let mut c = base(&[
        "-i",
        &p("pcmu.wav"),
        "-map",
        "0:a:0",
        "-c",
        "copy",
        "-f",
        "mulaw",
    ]);
    c.push(p("audio.pcmu"));
    run_cmd(&c)?;
    // SHA256SUMS in sha256sum format («<hex>  <name>»).
    let names = [
        "h264-aac.mp4",
        "h264-aac.mov",
        "h264-aac-fragmented.mp4",
        "h264-aac.mkv",
        "h264-aac.ts",
        "h264-aac.m2ts",
        "video.h264",
        "audio.aac",
        "h265.mp4",
        "h265.mkv",
        "h265.ts",
        "video.h265",
        "pcma.wav",
        "pcmu.wav",
        "audio.pcma",
        "audio.pcmu",
    ];
    let mut sums = String::new();
    for name in names {
        let bytes = std::fs::read(dir.join(name)).map_err(|e| format!("read {name}: {e}"))?;
        let digest = sha2::Sha256::digest(&bytes);
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        sums.push_str(&format!("{hex}  {name}\n"));
    }
    std::fs::write(dir.join("SHA256SUMS"), sums).map_err(|e| e.to_string())?;
    Ok(())
}

/// `cargo xtask fixtures test-source` — regenerate the embedded samples used
/// by rtflow's built-in test source (test-source feature only).
pub fn test_source() -> i32 {
    match test_source_inner() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

struct TsGen {
    ff: String,
    out: PathBuf,
}

impl TsGen {
    fn run(&self, args: &[String]) -> Result<(), String> {
        let mut argv: Vec<String> = vec![
            self.ff.clone(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-y".into(),
        ];
        argv.extend(args.iter().cloned());
        run_cmd(&argv)
    }

    fn write(&self, name: &str, frames: &[(bool, Vec<u8>)]) -> Result<(), String> {
        let mut data: Vec<u8> = b"RTS1".to_vec();
        data.extend_from_slice(&(frames.len() as u16).to_le_bytes());
        for (key, payload) in frames {
            data.push(if *key { 1 } else { 0 });
            data.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            data.extend_from_slice(payload);
        }
        std::fs::write(self.out.join(name), &data).map_err(|e| e.to_string())?;
        println!("{name}: {} units, {} bytes", frames.len(), data.len());
        Ok(())
    }

    fn video_raw(
        &self,
        name: &str,
        encoder: &str,
        extra: &[&str],
        muxer: &str,
    ) -> Result<PathBuf, String> {
        let path = self.out.join(format!("{name}.raw"));
        let mut args: Vec<String> = vec![
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            "testsrc2=size=176x144:rate=10:duration=1".into(),
            "-c:v".into(),
            encoder.into(),
            "-g".into(),
            "10".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
        ];
        args.extend(extra.iter().map(|s| s.to_string()));
        args.push("-f".into());
        args.push(muxer.into());
        args.push(path.to_string_lossy().into_owned());
        self.run(&args)?;
        Ok(path)
    }
}

fn find_starts(buf: &[u8]) -> Vec<(usize, usize)> {
    let mut starts = Vec::new();
    let mut i = 0usize;
    while i + 3 < buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
            starts.push((i, 3));
            i += 3;
        } else if i + 4 < buf.len()
            && buf[i] == 0
            && buf[i + 1] == 0
            && buf[i + 2] == 0
            && buf[i + 3] == 1
        {
            starts.push((i, 4));
            i += 4;
        } else {
            i += 1;
        }
    }
    starts
}

fn split_annexb(buf: &[u8], aud_type: u8) -> Vec<Vec<u8>> {
    let starts = find_starts(buf);
    let mut frames: Vec<Vec<u8>> = Vec::new();
    let mut current: Option<usize> = None;
    for (pos, sc) in &starts {
        let nal_type = if aud_type == 9 {
            buf[pos + sc] & 0x1F
        } else {
            (buf[pos + sc] >> 1) & 0x3F
        };
        if nal_type == aud_type {
            if let Some(cur) = current {
                frames.push(buf[cur..*pos].to_vec());
            }
            current = Some(*pos);
        }
    }
    if let Some(cur) = current {
        frames.push(buf[cur..].to_vec());
    }
    frames
}

fn annexb_keyframe(au: &[u8], is_h265: bool) -> bool {
    for (index, _) in au.windows(4).enumerate() {
        let start =
            if au[index] == 0 && au[index + 1] == 0 && au[index + 2] == 0 && au[index + 3] == 1 {
                index + 4
            } else if au[index] == 0 && au[index + 1] == 0 && au[index + 2] == 1 {
                index + 3
            } else {
                continue;
            };
        if start >= au.len() {
            continue;
        }
        let header = au[start];
        if is_h265 {
            let nal_type = (header >> 1) & 0x3F;
            if (16..=21).contains(&nal_type) {
                return true;
            }
        } else if header & 0x1F == 5 {
            return true;
        }
    }
    false
}

fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))
}

fn test_source_inner() -> Result<(), String> {
    let ff = std::env::var("FFMPEG")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(common::ffmpeg_bin);
    let root = common::root();
    // NOTE: the Python original wrote to <root>/src/source/assets, which
    // predates the workspace layout; the embedded samples actually live in
    // crates/rtflow-source/src/assets, so generate there.
    let out = root.join("crates/rtflow-source/src/assets");
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let g = TsGen {
        ff,
        out: out.clone(),
    };
    // H.264 / H.265: split at access-unit delimiters.
    for (name, encoder, params, muxer, is_h265, aud) in [
        (
            "h264",
            "libx264",
            vec![
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-x264-params",
                "aud=1:repeat-headers=1",
            ],
            "h264",
            false,
            9u8,
        ),
        (
            "h265",
            "libx265",
            vec![
                "-preset",
                "ultrafast",
                "-x265-params",
                "aud=1:keyint=10:min-keyint=10:scenecut=0:repeat-headers=1",
            ],
            "hevc",
            true,
            35u8,
        ),
    ] {
        let raw = g.video_raw(name, encoder, &params, muxer)?;
        let buf = read_file(&raw)?;
        let frames = split_annexb(&buf, aud);
        let units: Vec<(bool, Vec<u8>)> = frames
            .iter()
            .map(|au| (annexb_keyframe(au, is_h265), au.clone()))
            .collect();
        g.write(&format!("{name}.bin"), &units)?;
        let _ = std::fs::remove_file(&raw);
    }
    // IVF codecs (VP8/VP9/AV1).
    for (name, encoder, extra) in [
        ("vp8", "libvpx", vec!["-b:v", "200k"]),
        ("vp9", "libvpx-vp9", vec!["-b:v", "200k"]),
        ("av1", "libsvtav1", vec!["-preset", "12", "-crf", "50"]),
    ] {
        let path = out.join(format!("{name}.ivf"));
        let mut args: Vec<String> = vec![
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            "testsrc2=size=176x144:rate=10:duration=1".into(),
            "-c:v".into(),
            encoder.into(),
            "-g".into(),
            "10".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
        ];
        args.extend(extra.iter().map(|s| s.to_string()));
        args.push("-f".into());
        args.push("ivf".into());
        args.push(path.to_string_lossy().into_owned());
        g.run(&args)?;
        let buf = read_file(&path)?;
        let mut offset = 32usize;
        let mut frames: Vec<Vec<u8>> = Vec::new();
        while offset + 12 <= buf.len() {
            let size = u32::from_le_bytes([
                buf[offset],
                buf[offset + 1],
                buf[offset + 2],
                buf[offset + 3],
            ]) as usize;
            offset += 12;
            if offset + size > buf.len() {
                break;
            }
            frames.push(buf[offset..offset + size].to_vec());
            offset += size;
        }
        let units: Vec<(bool, Vec<u8>)> = frames
            .into_iter()
            .enumerate()
            .map(|(i, f)| (i == 0, f))
            .collect();
        g.write(&format!("{name}.bin"), &units)?;
        let _ = std::fs::remove_file(&path);
    }
    // MPEG-4 Part 2: each VOP starts an access unit; keep the VOS/VO/VOL prefix.
    let raw = g.video_raw("mpeg4", "mpeg4", &["-q:v", "5"], "m4v")?;
    let buf = read_file(&raw)?;
    let vops: Vec<usize> = buf
        .windows(4)
        .enumerate()
        .filter(|(_, w)| w[0] == 0 && w[1] == 0 && w[2] == 1 && w[3] == 0xB6)
        .map(|(i, _)| i)
        .collect();
    let mut units: Vec<(bool, Vec<u8>)> = Vec::new();
    for (index, start) in vops.iter().enumerate() {
        let end = if index + 1 < vops.len() {
            vops[index + 1]
        } else {
            buf.len()
        };
        let mut payload: Vec<u8> = Vec::new();
        if index == 0 {
            payload.extend_from_slice(&buf[..*start]);
        }
        payload.extend_from_slice(&buf[*start..end]);
        let key = *start + 4 < buf.len() && (buf[start + 4] >> 6) == 0;
        units.push((key, payload));
    }
    g.write("mpeg4.bin", &units)?;
    let _ = std::fs::remove_file(&raw);
    // H.263: every picture starts with the 22-bit PSC.
    let raw = g.video_raw("h263", "h263", &[], "h263")?;
    let buf = read_file(&raw)?;
    let psc: Vec<usize> = buf
        .windows(3)
        .enumerate()
        .filter(|(_, w)| w[0] == 0 && w[1] == 0 && w[2] == 0x80)
        .map(|(i, _)| i)
        .collect();
    let mut units: Vec<(bool, Vec<u8>)> = Vec::new();
    for (index, start) in psc.iter().enumerate() {
        let end = if index + 1 < psc.len() {
            psc[index + 1]
        } else {
            buf.len()
        };
        units.push((true, buf[*start..end].to_vec()));
    }
    g.write("h263.bin", &units)?;
    let _ = std::fs::remove_file(&raw);
    // MJPEG: concatenated SOI..EOI frames.
    let raw = g.video_raw(
        "jpeg",
        "mjpeg",
        &["-huffman", "default", "-q:v", "8", "-pix_fmt", "yuvj420p"],
        "mjpeg",
    )?;
    let buf = read_file(&raw)?;
    let soi: Vec<usize> = buf
        .windows(2)
        .enumerate()
        .filter(|(_, w)| w[0] == 0xFF && w[1] == 0xD8)
        .map(|(i, _)| i)
        .collect();
    let mut units: Vec<(bool, Vec<u8>)> = Vec::new();
    for (index, start) in soi.iter().enumerate() {
        let end = if index + 1 < soi.len() {
            soi[index + 1]
        } else {
            buf.len()
        };
        units.push((true, buf[*start..end].to_vec()));
    }
    g.write("jpeg.bin", &units)?;
    let _ = std::fs::remove_file(&raw);
    test_source_audio(&g, &out)?;
    Ok(())
}

fn test_source_audio(g: &TsGen, out: &Path) -> Result<(), String> {
    // AAC: ADTS frames without the 7/9-byte ADTS headers.
    let path = out.join("aac.adts");
    g.run(&[
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        "sine=frequency=440:sample_rate=48000:duration=1".into(),
        "-c:a".into(),
        "aac".into(),
        "-b:a".into(),
        "64k".into(),
        "-ac".into(),
        "2".into(),
        "-f".into(),
        "adts".into(),
        path.to_string_lossy().into_owned(),
    ])?;
    let buf = read_file(&path)?;
    let mut offset = 0usize;
    let mut frames: Vec<(bool, Vec<u8>)> = Vec::new();
    while offset + 7 <= buf.len() && buf[offset] == 0xFF && (buf[offset + 1] & 0xF0) == 0xF0 {
        let header = 7 + if buf[offset + 1] & 1 == 1 { 0 } else { 2 };
        let length = (((buf[offset + 3] & 3) as usize) << 11)
            | ((buf[offset + 4] as usize) << 3)
            | ((buf[offset + 5] as usize) >> 5);
        if length == 0 || offset + length > buf.len() {
            break;
        }
        frames.push((true, buf[offset + header..offset + length].to_vec()));
        offset += length;
    }
    g.write("aac.bin", &frames)?;
    let _ = std::fs::remove_file(&path);
    // MP3: strip the ID3 tag, then split at frame headers.
    let path = out.join("mp3.mp3");
    g.run(&[
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        "sine=frequency=440:sample_rate=44100:duration=1".into(),
        "-c:a".into(),
        "libmp3lame".into(),
        "-b:a".into(),
        "64k".into(),
        "-f".into(),
        "mp3".into(),
        path.to_string_lossy().into_owned(),
    ])?;
    let buf = read_file(&path)?;
    let mut offset = 0usize;
    if buf.len() >= 10 && &buf[..3] == b"ID3" {
        let size = (((buf[6] & 0x7F) as usize) << 21)
            | (((buf[7] & 0x7F) as usize) << 14)
            | (((buf[8] & 0x7F) as usize) << 7)
            | ((buf[9] & 0x7F) as usize);
        offset = 10 + size;
    }
    let bitrates = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    let mut frames: Vec<(bool, Vec<u8>)> = Vec::new();
    while offset + 4 <= buf.len() && buf[offset] == 0xFF && (buf[offset + 1] & 0xE0) == 0xE0 {
        let bitrate = bitrates[((buf[offset + 2] >> 4) & 0xF) as usize] * 1000;
        let sample_rate = match (buf[offset + 2] >> 2) & 3 {
            0 => 44100,
            1 => 48000,
            2 => 32000,
            _ => break,
        };
        let length = 144 * bitrate / sample_rate + ((buf[offset + 2] >> 1) & 1) as usize;
        if length == 0 || offset + length > buf.len() {
            break;
        }
        frames.push((true, buf[offset..offset + length].to_vec()));
        offset += length;
    }
    g.write("mp3.bin", &frames)?;
    let _ = std::fs::remove_file(&path);
    // G.726 at 16/24/32/40 kbit/s: 20 ms frames (40/60/80/100 bytes).
    for (rate, size) in [(16, 40usize), (24, 60), (32, 80), (40, 100)] {
        let path = out.join(format!("g726_{rate}.raw"));
        g.run(&[
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            "sine=frequency=440:sample_rate=8000:duration=1".into(),
            "-c:a".into(),
            "g726".into(),
            "-b:a".into(),
            format!("{rate}k"),
            "-f".into(),
            "g726".into(),
            path.to_string_lossy().into_owned(),
        ])?;
        let buf = read_file(&path)?;
        let frames: Vec<(bool, Vec<u8>)> = if buf.len() >= size {
            buf.chunks(size)
                .filter(|c| c.len() == size)
                .map(|c| (true, c.to_vec()))
                .collect()
        } else {
            Vec::new()
        };
        g.write(&format!("g726_{rate}.bin"), &frames)?;
        let _ = std::fs::remove_file(&path);
    }
    // Opus: Ogg pages -> packets; drop OpusHead/OpusTags.
    let path = out.join("opus.ogg");
    g.run(&[
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        "sine=frequency=440:sample_rate=48000:duration=1".into(),
        "-c:a".into(),
        "libopus".into(),
        "-b:a".into(),
        "64k".into(),
        "-f".into(),
        "ogg".into(),
        path.to_string_lossy().into_owned(),
    ])?;
    let buf = read_file(&path)?;
    let mut offset = 0usize;
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    while offset + 27 <= buf.len() && &buf[offset..offset + 4] == b"OggS" {
        let seg_count = buf[offset + 26] as usize;
        if offset + 27 + seg_count > buf.len() {
            break;
        }
        let segments: Vec<u8> = buf[offset + 27..offset + 27 + seg_count].to_vec();
        let mut data_offset = offset + 27 + seg_count;
        let mut truncated = false;
        for segment in &segments {
            let seg_len = *segment as usize;
            if data_offset + seg_len > buf.len() {
                truncated = true;
                break;
            }
            current.extend_from_slice(&buf[data_offset..data_offset + seg_len]);
            data_offset += seg_len;
            if seg_len < 255 {
                packets.push(std::mem::take(&mut current));
            }
        }
        if truncated {
            break;
        }
        offset = data_offset;
    }
    let frames: Vec<(bool, Vec<u8>)> = packets
        .into_iter()
        .filter(|p| !p.starts_with(b"OpusHead") && !p.starts_with(b"OpusTags"))
        .map(|p| (true, p))
        .collect();
    g.write("opus.bin", &frames)?;
    let _ = std::fs::remove_file(&path);
    Ok(())
}
