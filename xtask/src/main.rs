use clap::{Parser, Subcommand, ValueEnum};
use std::process::ExitCode;

mod bench;
mod checks;
mod chrome;
mod common;
mod cross_check;
mod dash_smoke;
mod demo;
mod dialog;
mod fixtures;
mod layout;
mod live555;
mod publish;
mod rtmps;
mod thirdparty;

/// Cross-platform repo tooling and third-party interoperability harnesses.
///
/// Four command groups, one naming rule each:
///   check  static repo checks (no third-party tools involved)
///   test   third-party interoperability suites (opt-in, not in `cargo test`)
///   bench  latency / CPU pullers against a running server
///   perf   criterion hot-path baselines
///   demo   multi-protocol gateway demo (build, publish, verify, play commands)
///   fixtures  regenerate test fixtures / built-in test-source samples
#[derive(Parser)]
#[command(name = "xtask", version, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Static repository checks (docs, examples, layering, tree).
    Check {
        #[command(subcommand)]
        what: CheckCmd,
    },
    /// Third-party interoperability suites (ffmpeg/GStreamer/live555/Chrome/...).
    Test {
        #[command(subcommand)]
        what: TestCmd,
    },
    /// Latency and CPU pullers: measure a running server, print JSON.
    Bench {
        #[command(subcommand)]
        mode: BenchCmd,
    },
    /// Criterion hot-path baselines (see RTFLOW_PERF_SECONDS for the perf profile).
    Perf {
        /// Baseline label (default: current local time, YYYYMMDD-HHMM).
        label: Option<String>,
    },
    /// Multi-protocol gateway demo: build, start, publish a test signal,
    /// verify endpoints and print playback commands.
    Demo {
        /// Run for this many seconds then exit (default: until stopped).
        #[arg(long)]
        duration: Option<u64>,
    },
    /// Regenerate media fixtures (default) or built-in test-source samples
    /// (`fixtures test-source`).
    Fixtures {
        #[command(subcommand)]
        what: Option<FixturesCmd>,
    },
    /// Internal crate publish-order printer used by the release script.
    #[command(name = "publish-order", hide = true)]
    PublishOrder,
    /// Internal RTMPS publisher used by `test cross` (not a user entry point).
    #[command(name = "rtmps-publish", hide = true)]
    RtmpsPublish {
        #[arg(default_value = "127.0.0.1")]
        host: String,
        #[arg(default_value_t = 1935)]
        port: u16,
        #[arg(default_value = "secure")]
        stream: String,
    },
}

#[derive(Subcommand)]
enum CheckCmd {
    /// Stale crate/module references, docs links and H1 titles.
    Docs,
    /// Docs links and H1 titles only.
    DocsLinks,
    /// Version consistency across Cargo, UI package, Helm chart and docs.
    Versions,
    /// Build every example and smoke-test `--help`.
    Examples,
    /// Workspace layering rules (dependencies must point downwards).
    Layering {
        /// Print the dependency-edge matrix.
        #[arg(long)]
        matrix: bool,
    },
    /// Repository layout guardrail against scripts/tree-baseline.json.
    Tree {
        /// Rewrite scripts/tree-baseline.json from the current tree.
        #[arg(long)]
        write_baseline: bool,
    },
    /// Run all static checks: docs, versions, layering, tree, examples.
    All,
}

#[derive(Subcommand)]
enum TestCmd {
    /// FFmpeg/GStreamer/MediaMTX/RTMPS interoperability matrix.
    Cross,
    /// RTSP completeness/correctness against the live555 reference.
    Live555,
    /// Headless-Chrome browser playback smoke (WHEP/HLS).
    Chrome,
    /// HA cluster chaos drill: in-process 3-node failover/lease test (ignored by default).
    Ha,
    /// DASH example smoke: dash_server + fixture push + segment decode checks.
    DashSmoke,
    /// Dispatcher: run the cross/live555 suites, plus opt-in rust/bench extras.
    ThirdParty {
        /// Which suites to run (default: all).
        #[arg(long, value_enum, default_value_t = Only::All)]
        only: Only,
    },
}

/// Suite selector for `test third-party --only`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum Only {
    #[default]
    All,
    /// The `test cross` suite.
    // (no legacy aliases: xtask is new, old script names are not carried over)
    Cross,
    /// The `test live555` suite.
    #[value(name = "live555")]
    Live555,
    /// Cargo suites gated behind the `third-party` feature.
    Rust,
    /// Print the manual bench/performance entry points.
    Bench,
}

impl Only {
    pub fn includes(self, suite: Only) -> bool {
        self as u8 == Only::All as u8 || self as u8 == suite as u8
    }
}

#[derive(Subcommand)]
enum FixturesCmd {
    /// Regenerate tests/fixtures media files and SHA256SUMS.
    Regen,
    /// Regenerate the built-in test-source samples (src/source/assets).
    TestSource,
}
#[derive(Subcommand)]
pub enum BenchCmd {
    /// RTSP pull latency (RTP timestamps + frame numbers).
    Rtsp { url: String, duration: f64 },
    /// HTTP-FLV pull latency (chunked or plain).
    Flv { url: String, duration: f64 },
    /// Glass-to-glass latency (burned frame numbers, ffmpeg rawvideo).
    Glass { url: String, duration: f64 },
    /// HLS playlist / first-segment join latency.
    Hls { url: String, duration: f64 },
    /// Process CPU seconds from `/proc/<pid>/stat` (utime+stime).
    Cputime { pid: u32 },
}

fn run_ha_chaos() -> i32 {
    let status = std::process::Command::new("cargo")
        .args([
            "test",
            "-p",
            "rtflow-server",
            "--test",
            "ha_cluster",
            "--",
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ])
        .status();
    match status {
        Ok(status) if status.success() => 0,
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!("ha chaos: failed to run cargo test: {error}");
            1
        }
    }
}

fn run_all_checks() -> i32 {
    let mut code = 0i32;
    for (name, f) in [
        ("docs", (|| checks::docs_paths()) as fn() -> i32),
        ("versions", (|| checks::versions()) as fn() -> i32),
        ("layering", (|| checks::layering(false)) as fn() -> i32),
        ("tree", (|| checks::tree(false)) as fn() -> i32),
        ("examples", (|| checks::examples()) as fn() -> i32),
    ] {
        let rc = f();
        if rc != 0 {
            eprintln!("check all: {name} failed ({rc})");
            code = 1;
        }
    }
    code
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let code = match cli.cmd {
        Cmd::Check { what } => match what {
            CheckCmd::Docs => checks::docs_paths(),
            CheckCmd::DocsLinks => checks::docs_links(),
            CheckCmd::Versions => checks::versions(),
            CheckCmd::Examples => checks::examples(),
            CheckCmd::Layering { matrix } => checks::layering(matrix),
            CheckCmd::Tree { write_baseline } => checks::tree(write_baseline),
            CheckCmd::All => run_all_checks(),
        },
        Cmd::Test { what } => match what {
            TestCmd::Cross => cross_check::run(),
            TestCmd::Live555 => live555::run(),
            TestCmd::Chrome => chrome::run(),
            TestCmd::Ha => run_ha_chaos(),
            TestCmd::DashSmoke => dash_smoke::run(),
            TestCmd::ThirdParty { only } => thirdparty::run(only),
        },
        Cmd::Bench { mode } => bench::run(&mode),
        Cmd::Perf { label } => checks::perf_baseline(label),
        Cmd::Demo { duration } => demo::run(duration),
        Cmd::Fixtures { what } => match what {
            Some(FixturesCmd::TestSource) => fixtures::test_source(),
            _ => fixtures::regen(),
        },
        Cmd::PublishOrder => publish::order(),
        Cmd::RtmpsPublish { host, port, stream } => rtmps::run(&host, port, &stream),
    };
    ExitCode::from(code.clamp(0, 255) as u8)
}
