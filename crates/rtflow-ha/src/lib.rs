//! Two-instance HA (primary/standby): a publish gate on the mount
//! registry plus a peer heartbeat watchdog.
//!
//! Promotion safety is this crate's majority-vote + lease machinery:
//! a persisted one-vote-per-term record (`ha-state.toml`), strict-
//! majority ballots, and lease-loss demotion — deliberately no
//! Raft/etcd (see ADR-0007 in docs/architecture/decisions/).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rtflow_core::metrics::MetricsRegistry;
use rtflow_http::{Handler, ResponseWriter};
use rtflow_mount::MountRegistry;

mod heartbeat;
mod persist;
mod watchdog;

pub(crate) use heartbeat::json_escape;
pub use heartbeat::*;
pub(crate) use persist::grant_vote;
pub use persist::*;
pub use watchdog::*;
pub(crate) use watchdog::{extract_i64_field, extract_string_field, random_bytes};

#[cfg(test)]
pub(crate) use watchdog::{
    LoopParams, parse_peer_body, peer_beats, probe_peer, probe_vote, watch_loop,
};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod probe_http_tests;
