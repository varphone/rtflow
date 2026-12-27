use crate::common::root;
use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

// ---------- stale-reference scan (check-docs-paths) ----------

const STALE_WORDS: [&str; 10] = [
    "Result",
    "media",
    "rtp",
    "rtcp",
    "recording",
    "tls",
    "server",
    "client",
    "mount",
    "error",
];

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn stale_hit(line: &str) -> bool {
    // \brtspflow\b
    for (idx, _) in line.match_indices("rtspflow") {
        let before = line[..idx].chars().last();
        let after = line[idx + 8..].chars().next();
        if !before.is_some_and(is_word) && !after.is_some_and(is_word) {
            return true;
        }
    }
    // (^|[^:a-zA-Z_])rtsp::(Result|media|...)\b
    for (idx, _) in line.match_indices("rtsp::") {
        let before = line[..idx].chars().last();
        if before.is_some_and(|c| c == ':' || c.is_ascii_alphabetic() || c == '_') {
            continue;
        }
        let rest = &line[idx + 6..];
        let word: String = rest.chars().take_while(|c| is_word(*c)).collect();
        if STALE_WORDS.contains(&word.as_str()) {
            return true;
        }
    }
    false
}

fn collect_md(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            collect_md(&p, out);
        } else if p.extension().is_some_and(|e| e == "md") {
            out.push(p);
        }
    }
}

pub fn docs_paths() -> i32 {
    let root = root();
    let mut status = 0;
    let mut targets: Vec<PathBuf> = Vec::new();
    let readme = root.join("README.md");
    if readme.exists() {
        targets.push(readme);
    }
    let docs = root.join("docs");
    if docs.is_dir() {
        let mut found = Vec::new();
        collect_md(&docs, &mut found);
        targets.extend(found.into_iter().filter(|p| {
            !p.strip_prefix(&docs)
                .map(|r| r.components().any(|c| c.as_os_str() == "archive"))
                .unwrap_or(false)
        }));
    }
    let mut hits: Vec<String> = Vec::new();
    for path in &targets {
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read(path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        for (lineno, line) in text.lines().enumerate() {
            if stale_hit(line) {
                hits.push(format!("{rel}:{}:{line}", lineno + 1));
            }
        }
    }
    if !hits.is_empty() {
        println!("error: stale crate/module references (use rtflow:: instead):");
        for hit in &hits {
            println!("{hit}");
        }
        status = 1;
    }
    if docs_links() != 0 {
        status = 1;
    }
    if status == 0 {
        println!("docs-paths: ok");
    }
    status
}

// ---------- docs links + H1 (check-docs-links) ----------

fn slug(text: &str) -> String {
    let lower = text.trim().to_lowercase();
    let mut out = String::new();
    for ch in lower.chars() {
        if ch.is_alphanumeric()
            || ch == '-'
            || ch == '_'
            || ch == ' '
            || ('\u{4e00}'..='\u{9fff}').contains(&ch)
        {
            out.push(ch);
        }
    }
    let mut result = out.replace(' ', "-");
    while result.contains("--") {
        result = result.replace("--", "-");
    }
    result.trim_matches('-').to_string()
}

fn is_fence(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("```") || t.starts_with("~~~")
}

fn headings(path: &Path) -> BTreeSet<String> {
    let mut anchors = BTreeSet::new();
    let text = std::fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let mut in_fence = false;
    for line in text.lines() {
        if is_fence(line) {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && line[hashes..].starts_with(|c: char| c.is_whitespace()) {
            anchors.insert(slug(&line[hashes..]));
        }
    }
    anchors
}

fn link_targets(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut targets = Vec::new();
    let mut i = 0usize;
    while i + 1 < chars.len() {
        if chars[i] == ']' && chars[i + 1] == '(' {
            let start = i + 2;
            let mut j = start;
            while j < chars.len() && chars[j] != ')' && !chars[j].is_whitespace() {
                j += 1;
            }
            if j == start {
                i = start;
                continue;
            }
            let target: String = chars[start..j].iter().collect();
            let mut k = j;
            while k < chars.len() && chars[k].is_whitespace() {
                k += 1;
            }
            let mut ok = false;
            if k < chars.len() && chars[k] == ')' {
                ok = true;
            } else if k < chars.len() && chars[k] == '"' {
                k += 1;
                while k < chars.len() && chars[k] != '"' {
                    k += 1;
                }
                if k < chars.len() {
                    k += 1;
                    while k < chars.len() && chars[k].is_whitespace() {
                        k += 1;
                    }
                    ok = k < chars.len() && chars[k] == ')';
                }
            }
            if ok {
                targets.push(target);
                i = k + 1;
                continue;
            }
            i = start;
        } else {
            i += 1;
        }
    }
    targets
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn rel_posix(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

pub fn docs_links() -> i32 {
    let root = root();
    let mut files: Vec<PathBuf> = Vec::new();
    for name in ["README.md", "CONTRIBUTING.md", "SECURITY.md"] {
        files.push(root.join(name));
    }
    let docs = root.join("docs");
    if docs.is_dir() {
        let mut found = Vec::new();
        collect_md(&docs, &mut found);
        found.sort();
        files.extend(found);
    }
    let mut cache: HashMap<PathBuf, BTreeSet<String>> = HashMap::new();
    let mut failures: Vec<String> = Vec::new();
    for source in &files {
        if !source.exists() {
            continue;
        }
        let rel = rel_posix(&root, source);
        let text = std::fs::read(source)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let mut in_fence = false;
        for (idx, line) in text.lines().enumerate() {
            if is_fence(line) {
                in_fence = !in_fence;
                continue;
            }
            if in_fence {
                continue;
            }
            for target in link_targets(line) {
                if target.starts_with("http://")
                    || target.starts_with("https://")
                    || target.starts_with("mailto:")
                    || target.starts_with("tel:")
                {
                    continue;
                }
                if target.starts_with('#') {
                    continue;
                }
                let (path_part, fragment) = match target.split_once('#') {
                    Some((p, f)) => (p, f),
                    None => (target.as_str(), ""),
                };
                let path_part = path_part.split('?').next().unwrap_or("");
                if path_part.is_empty() {
                    continue;
                }
                let resolved =
                    normalize_path(&source.parent().unwrap_or(Path::new("")).join(path_part));
                if !resolved.exists() {
                    failures.push(format!("{rel}:{}: missing target {target}", idx + 1));
                    continue;
                }
                if !fragment.is_empty()
                    && resolved.is_file()
                    && resolved.extension().is_some_and(|e| e == "md")
                {
                    let anchors = cache
                        .entry(resolved.clone())
                        .or_insert_with(|| headings(&resolved));
                    if !anchors.contains(&slug(fragment)) {
                        failures.push(format!(
                            "{rel}:{}: missing anchor #{fragment} in {path_part}",
                            idx + 1
                        ));
                    }
                }
            }
        }
    }
    for source in &files {
        if !source.exists() {
            continue;
        }
        let rel = rel_posix(&root, source);
        let text = std::fs::read(source)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let mut in_fence = false;
        let mut titles: Vec<usize> = Vec::new();
        for (idx, line) in text.lines().enumerate() {
            if is_fence(line) {
                in_fence = !in_fence;
                continue;
            }
            if !in_fence && line.starts_with("# ") {
                titles.push(idx + 1);
            }
        }
        if titles.is_empty() {
            failures.push(format!("{rel}: no H1 title"));
        } else if titles.len() > 1 {
            let extra = titles[1..]
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            failures.push(format!("{rel}: multiple H1 titles (lines {extra})"));
        }
    }
    if !failures.is_empty() {
        println!("error: broken documentation links:");
        for failure in &failures {
            println!("  {failure}");
        }
        return 1;
    }
    println!("docs: ok (links and H1 titles)");
    0
}

// ---------- examples smoke (check-examples) ----------

const EXAMPLES: [&str; 15] = [
    "authenticated_server",
    "file_server",
    "hls_server",
    "http_flv_server",
    "live_stream_demo",
    "local_source",
    "pipeline_server",
    "proxy_server",
    "publisher_server",
    "recording_vod_server",
    "mem_probe",
    "play_client",
    "gstreamer_live_play",
    "ffmpeg_live_publish",
    "ipc_camera",
];

pub fn examples() -> i32 {
    let root = root();
    let rc = Command::new("cargo")
        .args(["build", "--quiet", "-p", "rtflow", "--examples"])
        .current_dir(&root)
        .status()
        .map(|s| s.code().unwrap_or(1))
        .unwrap_or(1);
    if rc != 0 {
        return rc;
    }
    for example in EXAMPLES {
        let mut cmd = Command::new("cargo");
        cmd.args(["run", "--quiet", "-p", "rtflow", "--example", example]);
        if example == "local_source" {
            cmd.args(["--features", "test-source"]);
        }
        cmd.args(["--", "--help"])
            .stdout(std::process::Stdio::null());
        let rc = cmd
            .current_dir(&root)
            .status()
            .map(|s| s.code().unwrap_or(1))
            .unwrap_or(1);
        if rc != 0 {
            return rc;
        }
        println!("example {example}: CLI OK");
    }
    println!(
        "gated examples (built only with their features): rtmp_server, srt_server, dash_server, webrtc_server, multi_protocol_gateway"
    );
    0
}

// ---------- perf baseline (perf-baseline) ----------

fn civil_from_days(z_in: i64) -> (i64, u32, u32) {
    let z = z_in + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn label_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}",
        sod / 3600,
        (sod % 3600) / 60
    )
}

pub fn perf_baseline(label_opt: Option<String>) -> i32 {
    let root = root();
    let label = label_opt.unwrap_or_else(label_now);
    let benches = ["rtp_send", "mount_fanout", "flv_mux", "depacketize"];
    let mut argv: Vec<String> = vec!["cargo".into(), "bench".into()];
    for bench in benches {
        argv.push("--bench".into());
        argv.push(bench.into());
    }
    argv.push("--".into());
    argv.push("--save-baseline".into());
    argv.push(label.clone());
    println!("== criterion baseline: {label}");
    let rc = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(&root)
        .status()
        .map(|s| s.code().unwrap_or(1))
        .unwrap_or(1);
    if rc != 0 {
        return rc;
    }
    if let Ok(seconds) = std::env::var("RTFLOW_PERF_SECONDS") {
        if seconds.is_empty() {
            println!("== skipping perf profile (set RTFLOW_PERF_SECONDS=<secs> to enable)");
            println!("== done");
            return 0;
        }
        if crate::common::which("perf").is_none() {
            eprintln!("!! perf not found; skipping profile");
            return 0;
        }
        let perf_dir = root.join("target/perf");
        let _ = std::fs::create_dir_all(&perf_dir);
        for bench in benches {
            println!("== perf record --bench {bench} ({seconds}s)");
            let data = perf_dir.join(format!("{bench}-{label}.data"));
            let rc = Command::new("perf")
                .args(["record", "-g", "-F", "999", "-o"])
                .arg(&data)
                .args([
                    "--",
                    "cargo",
                    "bench",
                    "--bench",
                    bench,
                    "--",
                    "--profile-time",
                    &seconds,
                ])
                .current_dir(&root)
                .status()
                .map(|s| s.code().unwrap_or(1))
                .unwrap_or(1);
            if rc != 0 {
                return rc;
            }
            let report = perf_dir.join(format!("{bench}-{label}.txt"));
            if let Ok(file) = std::fs::File::create(&report) {
                let _ = Command::new("perf")
                    .args(["report", "-i"])
                    .arg(&data)
                    .args(["--stdio", "--percent-limit", "1"])
                    .current_dir(&root)
                    .stdout(file)
                    .status();
            }
            println!("   report: target/perf/{bench}-{label}.txt");
        }
    } else {
        println!("== skipping perf profile (set RTFLOW_PERF_SECONDS=<secs> to enable)");
    }
    println!("== done");
    0
}

/// Layering check (see layout module).
pub fn layering(matrix: bool) -> i32 {
    crate::layout::layering(matrix)
}

/// Tree guardrail check (see layout module).
pub fn tree(write_baseline: bool) -> i32 {
    crate::layout::tree(write_baseline)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_pattern_flags_and_allows() {
        assert!(stale_hit("rtspflow crate"));
        assert!(stale_hit("see rtsp::media docs"));
        assert!(stale_hit("x rtsp::Result y"));
        assert!(!stale_hit("rtflow::rtsp::media"));
        assert!(!stale_hit("rtsp::Message is fine"));
        assert!(!stale_hit("myrtspflowthing"));
    }

    #[test]
    fn slug_matches_github_style() {
        assert_eq!(slug("Hello World!"), "hello-world");
        assert_eq!(
            slug("协议 × 编解码支持矩阵（当前实现口径）"),
            "协议-编解码支持矩阵当前实现口径"
        );
    }
}
