//! Server section configuration.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServerSection {
    pub name: String,
    #[serde(with = "humantime_serde")]
    pub shutdown_grace: Duration,
    /// Tokio worker threads for the server runtime (0 = available parallelism).
    pub worker_threads: usize,
    pub state_dir: PathBuf,
    pub public_rtsp: Option<String>,
    pub public_rtmp: Option<String>,
    pub public_srt: Option<String>,
    pub public_http: Option<String>,
}

impl Default for ServerSection {
    fn default() -> Self {
        Self {
            name: "rtflow".into(),
            shutdown_grace: Duration::from_secs(10),
            worker_threads: 0,
            state_dir: PathBuf::from("./state"),
            public_rtsp: None,
            public_rtmp: None,
            public_srt: None,
            public_http: None,
        }
    }
}
