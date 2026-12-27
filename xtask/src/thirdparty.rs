use crate::Only;
use crate::common::root;
use std::process::Command;

fn run_suite(name: &str, argv: &[String], failures: &mut i32) {
    println!("== {name}: {}", argv.join(" "));
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("xtask"));
    let code = if argv[0] == "__self__" {
        Command::new(&exe)
            .args(&argv[1..])
            .current_dir(root())
            .status()
            .map(|s| s.code().unwrap_or(1))
            .unwrap_or(1)
    } else {
        Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(root())
            .status()
            .map(|s| s.code().unwrap_or(1))
            .unwrap_or(1)
    };
    if code == 0 {
        println!("PASS {name}");
    } else {
        println!("FAIL {name}");
        *failures += 1;
    }
}

pub fn run(only: Only) -> i32 {
    let want_rust = only == Only::Rust
        || (only.includes(Only::All)
            && std::env::var("RUN_RUST_THIRD_PARTY").ok().as_deref() == Some("1"));
    let want_bench = only == Only::Bench
        || (only.includes(Only::All) && std::env::var("RUN_BENCH").ok().as_deref() == Some("1"));
    let mut failures = 0i32;
    if only.includes(Only::Cross) {
        run_suite(
            "cross-check",
            &["__self__".into(), "test".into(), "cross".into()],
            &mut failures,
        );
    }
    if only.includes(Only::Live555) {
        run_suite(
            "live555",
            &["__self__".into(), "test".into(), "live555".into()],
            &mut failures,
        );
    }
    if want_rust {
        run_suite(
            "rust-interop",
            &[
                "cargo".into(),
                "test".into(),
                "-p".into(),
                "rtflow".into(),
                "--features".into(),
                "third-party".into(),
                "--test".into(),
                "interop".into(),
                "--".into(),
                "--ignored".into(),
            ],
            &mut failures,
        );
        run_suite(
            "rust-server-ffmpeg",
            &[
                "cargo".into(),
                "test".into(),
                "-p".into(),
                "rtflow-server".into(),
                "--features".into(),
                "third-party".into(),
                "--test".into(),
                "dash".into(),
                "--test".into(),
                "srt_pull".into(),
                "--test".into(),
                "srt_push".into(),
                "--test".into(),
                "srt_encryption".into(),
                "--test".into(),
                "streaming".into(),
            ],
            &mut failures,
        );
        run_suite(
            "rust-gst",
            &[
                "cargo".into(),
                "test".into(),
                "-p".into(),
                "rtflow-gst".into(),
                "--features".into(),
                "third-party".into(),
                "--test".into(),
                "transcoder".into(),
                "--".into(),
                "--ignored".into(),
            ],
            &mut failures,
        );
    }
    if want_bench {
        println!("== bench (manual orchestration required)");
        println!("   competitor latency/CPU: cargo xtask bench --help");
        println!("   criterion baseline:     cargo xtask perf <label>");
    }
    println!("THIRD_PARTY_SUMMARY failures={failures}");
    if failures == 0 { 0 } else { 1 }
}
