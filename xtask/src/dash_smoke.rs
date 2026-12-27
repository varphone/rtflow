use crate::common::{self, Procs};
use std::path::{Path, PathBuf};
use std::time::Duration;

// DASH smoke test (`cargo xtask test dash-smoke`). Port of scripts/dash-smoke.sh:
// start the dash_server example, push a fixture loop via FFmpeg, fetch the
// init/segment files and print decode + avcC diagnostics. Exit code is
// non-zero when any fetch/decode step fails (mirrors the script's set -e).

struct Ctx {
    root: PathBuf,
    work: PathBuf,
    ffmpeg: String,
    ffprobe: String,
    procs: Procs,
}

impl Ctx {
    fn run_and_print(&self, argv: &[String], max_lines: usize) -> i32 {
        let log = self.work.join("tmp-run.log");
        let rc = common::run_to_log_timeout(argv, &log, Duration::from_secs(60), None);
        if let Ok(text) = std::fs::read_to_string(&log) {
            for line in text.lines().take(max_lines) {
                println!("{line}");
            }
        }
        rc
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn be_u32(buf: &[u8], at: usize) -> Result<u32, String> {
    buf.get(at..at + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| "unexpected end of file".to_string())
}

fn dump_avcc(init: &[u8]) -> Result<(), String> {
    let Some(pos) = find_subslice(init, b"avcC") else {
        return Ok(());
    };
    if pos < 4 {
        return Err("avcC at offset < 4".to_string());
    }
    let size_pos = pos - 4;
    let box_size = be_u32(init, size_pos)? as usize;
    let payload = init
        .get(pos + 4..size_pos + box_size)
        .ok_or("avcC box out of bounds")?;
    let byte = |i: usize| -> Result<u8, String> {
        payload
            .get(i)
            .copied()
            .ok_or_else(|| "avcC payload too short".to_string())
    };
    println!("avcC box at offset {size_pos}, size={box_size}");
    println!("Payload ({} bytes): {}", payload.len(), hex(payload));
    println!("  configVersion: {}", byte(0)?);
    println!("  profile: {:#04x}", byte(1)?);
    println!("  compat: {:#04x}", byte(2)?);
    println!("  level: {:#04x}", byte(3)?);
    println!("  lengthSizeMinusOne: {}", byte(4)? & 0x03);
    let num_sps = byte(5)? & 0x1F;
    println!("  numSPS: {num_sps}");
    let sps_len = u16::from_be_bytes([byte(6)?, byte(7)?]) as usize;
    let sps = payload.get(8..8 + sps_len).ok_or("SPS out of bounds")?;
    println!("  SPS ({sps_len} bytes): {}", hex(sps));
    let pps_offset = 8 + sps_len;
    let num_pps = payload.get(pps_offset).copied().ok_or("avcC PPS missing")?;
    println!("  numPPS: {num_pps}");
    let pps_len = u16::from_be_bytes([
        *payload.get(pps_offset + 1).ok_or("avcC truncated")?,
        *payload.get(pps_offset + 2).ok_or("avcC truncated")?,
    ]) as usize;
    let pps = payload
        .get(pps_offset + 3..pps_offset + 3 + pps_len)
        .ok_or("PPS out of bounds")?;
    println!("  PPS ({pps_len} bytes): {}", hex(pps));
    Ok(())
}

fn dump_first_sample(seg0: &[u8]) -> Result<(), String> {
    let moof_pos = find_subslice(seg0, b"moof").ok_or("moof not found")? - 4;
    let moof_size = be_u32(seg0, moof_pos)? as usize;
    let mdat_pos = moof_pos + moof_size;
    let mdat_size = be_u32(seg0, mdat_pos)? as usize;
    println!("moof at {moof_pos}, size={moof_size}");
    println!("mdat at {mdat_pos}, size={mdat_size}");
    let sample_start = mdat_pos + 8;
    let nal_len = be_u32(seg0, sample_start)?;
    let nal_type = seg0
        .get(sample_start + 4)
        .copied()
        .ok_or("truncated sample")?
        & 0x1F;
    println!("First NAL: len={nal_len}, type={nal_type} (7=SPS,8=PPS,5=IDR,1=non-IDR)");
    let first32 = seg0.get(sample_start..sample_start + 32).unwrap_or(&[]);
    println!("First 32 bytes of mdat payload: {}", hex(first32));
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn run() -> i32 {
    let root = common::root();
    let work = std::env::temp_dir().join(format!(
        "dash-smoke-{}-{}",
        common::now_ms(),
        std::process::id()
    ));
    std::fs::create_dir_all(&work).expect("create workdir");
    let ffmpeg = common::ffmpeg_bin();
    let mut ctx = Ctx {
        ffprobe: common::ffprobe_bin(&ffmpeg),
        ffmpeg,
        procs: Procs::new(),
        root,
        work,
    };
    let code = run_inner(&mut ctx);
    ctx.procs.terminate_remaining();
    if code == 0 {
        let _ = std::fs::remove_dir_all(&ctx.work);
    } else {
        eprintln!("logs kept under {}", ctx.work.display());
    }
    code
}

fn fail(msg: &str) -> i32 {
    eprintln!("{msg}");
    1
}

fn run_inner(ctx: &mut Ctx) -> i32 {
    common::kill_by_name(&["dash_server"]);
    std::thread::sleep(Duration::from_secs(1));
    common::wait_free(8554);
    common::wait_free(38080);
    // Build the dash_server example (the script used `cargo run`).
    let build_rc = common::run_to_log_timeout(
        &[
            "cargo".into(),
            "build".into(),
            "--example".into(),
            "dash_server".into(),
            "--features".into(),
            "dash,server,http".into(),
        ],
        &ctx.work.join("dash-build.log"),
        Duration::from_secs(1800),
        Some(&ctx.root.clone()),
    );
    if build_rc != 0 {
        return fail(&format!(
            "dash_server build failed (see {})",
            ctx.work.join("dash-build.log").display()
        ));
    }
    let server_bin = common::exe_path(&ctx.root.join("target/debug/examples/dash_server"));
    ctx.procs.spawn_env(
        &[
            server_bin.to_string_lossy().into_owned(),
            "--codecs".into(),
            "h264".into(),
            "--http-listen".into(),
            "0.0.0.0:38080".into(),
        ],
        &ctx.work.join("dash_server.log"),
        Some(&ctx.root.clone()),
        &[("RUST_LOG".to_string(), "debug".to_string())],
    );
    let root_clone = ctx.root.clone();
    ctx.procs.spawn(
        &[
            ctx.ffmpeg.clone(),
            "-re".into(),
            "-stream_loop".into(),
            "-1".into(),
            "-i".into(),
            root_clone
                .join("tests/fixtures/h264-aac.mp4")
                .to_string_lossy()
                .into_owned(),
            "-map".into(),
            "0:v".into(),
            "-c".into(),
            "copy".into(),
            "-f".into(),
            "rtsp".into(),
            "rtsp://127.0.0.1:8554/live/stream".into(),
        ],
        &ctx.work.join("ffmpeg_push.log"),
        None,
    );
    std::thread::sleep(Duration::from_secs(12));
    // Fetch init + first two available segments, resolving names from the
    // manifest SegmentTemplate (initialization/media attributes); the old
    // fixed init.mp4/segment_N.m4s names 404 against current dash_server.
    let base = "http://127.0.0.1:38080/live/stream";
    let manifest =
        match common::http_get_text(&format!("{base}/manifest.mpd"), Duration::from_secs(10)) {
            Ok(t) => t,
            Err(e) => return fail(&format!("manifest fetch failed: {e:?}")),
        };
    let attr = |name: &str| -> Option<String> {
        let key = format!("{name}=\"");
        let start = manifest.find(&key)? + key.len();
        let rest = &manifest[start..];
        let end = rest.find('"')?;
        Some(rest[..end].to_string())
    };
    let (Some(init_name), Some(media_tmpl)) = (attr("initialization"), attr("media")) else {
        return fail("manifest missing SegmentTemplate initialization/media");
    };
    let start_number: u64 = attr("startNumber")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let init_path = ctx.work.join("init.mp4");
    let seg0_path = ctx.work.join("seg0.m4s");
    let seg1_path = ctx.work.join("seg1.m4s");
    if !common::http_get_file(
        &format!("{base}/{init_name}"),
        &init_path,
        Duration::from_secs(10),
    ) {
        return fail(&format!("fetch failed: {base}/{init_name}"));
    }
    let mut fetched = 0usize;
    for n in start_number..start_number + 16 {
        if fetched >= 2 {
            break;
        }
        let seg_name = media_tmpl.replace("$Number$", &n.to_string());
        let dest = if fetched == 0 { &seg0_path } else { &seg1_path };
        if common::http_get_file(&format!("{base}/{seg_name}"), dest, Duration::from_secs(10)) {
            fetched += 1;
        }
    }
    if fetched < 2 {
        return fail("fewer than two DASH segments available");
    }
    println!("=== Sizes ===");
    for p in [&init_path, &seg0_path, &seg1_path] {
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        println!("{}: {size} bytes", p.display());
    }
    let read = |p: &Path| std::fs::read(p).unwrap_or_default();
    let init = read(&init_path);
    let seg0 = read(&seg0_path);
    let seg1 = read(&seg1_path);
    let concat =
        |parts: &[&[u8]]| -> Vec<u8> { parts.iter().flat_map(|p| p.iter().copied()).collect() };
    let combined0 = ctx.work.join("combined0.mp4");
    let _ = std::fs::write(&combined0, concat(&[&init, &seg0]));
    println!();
    println!("=== Combined (init + seg0) ffprobe verbose ===");
    let rc = ctx.run_and_print(
        &[
            ctx.ffprobe.clone(),
            "-v".into(),
            "error".into(),
            "-show_streams".into(),
            combined0.to_string_lossy().into_owned(),
        ],
        25,
    );
    if rc != 0 {
        return fail(&format!("ffprobe failed ({rc})"));
    }
    let combined1 = ctx.work.join("combined1.mp4");
    let _ = std::fs::write(&combined1, concat(&[&init, &seg1]));
    let combined_multi = ctx.work.join("combined_multi.mp4");
    let _ = std::fs::write(&combined_multi, concat(&[&init, &seg0, &seg1]));
    for (label, file) in [
        ("=== Try decoding with ffmpeg ===", &combined0),
        ("=== Combined (init + seg1) decode ===", &combined1),
        (
            "=== Multi-segment decode (init + seg0 + seg1) ===",
            &combined_multi,
        ),
    ] {
        println!();
        println!("{label}");
        let rc = ctx.run_and_print(
            &[
                ctx.ffmpeg.clone(),
                "-v".into(),
                "error".into(),
                "-i".into(),
                file.to_string_lossy().into_owned(),
                "-f".into(),
                "null".into(),
                "-".into(),
            ],
            10,
        );
        println!("Exit code: {rc}");
        if rc != 0 {
            return fail(&format!("decode failed for {} ({rc})", file.display()));
        }
    }
    println!();
    println!("=== avcC hex dump ===");
    if let Err(e) = dump_avcc(&init) {
        return fail(&format!("avcC dump failed: {e}"));
    }
    println!();
    println!("=== First sample data from seg0 ===");
    if let Err(e) = dump_first_sample(&seg0) {
        return fail(&format!("first sample dump failed: {e}"));
    }
    println!();
    println!("=== DONE ===");
    0
}
