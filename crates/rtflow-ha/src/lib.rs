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

/// State served by the heartbeat endpoint.
pub struct HeartbeatState {
    pub mounts: Arc<MountRegistry>,
    pub metrics: Arc<MetricsRegistry>,
    pub config_digest: String,
    pub epoch: u64,
    pub node_id: String,
    pub rtsp_port: u16,
    pub heartbeat_token: Option<String>,
    pub members: Arc<Mutex<Vec<String>>>,
    pub term: Arc<std::sync::atomic::AtomicU64>,
    pub vote: Arc<Mutex<VoteState>>,
    pub state_dir: std::path::PathBuf,
    pub pulling: Arc<Mutex<Vec<String>>>,
}

/// Heartbeat payload protocol version (bump on incompatible
/// heartbeat schema changes; absent field parses as 0 = legacy).
pub const HEARTBEAT_VERSION: u32 = 1;

/// Constant-time-ish equality for heartbeat tokens.
pub fn token_eq(provided: &str, expected: &str) -> bool {
    let mut diff = provided.len() ^ expected.len();
    for (a, b) in provided.bytes().zip(expected.bytes()) {
        diff |= usize::from(a ^ b);
    }
    diff == 0
}

fn json_escape(value: &str, out: &mut String) {
    for ch in value.chars() {
        match ch {
            '"' => out.push('"'),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
}

fn heartbeat_authorized(state: &HeartbeatState, req: &rtflow_http::HttpRequest) -> bool {
    match state.heartbeat_token.as_deref() {
        None => true,
        Some("") => true,
        Some(expected) => req
            .header("x-rtflow-heartbeat-token")
            .is_some_and(|provided| token_eq(provided, expected)),
    }
}

/// GET /ha/heartbeat: active flag, mount inventory, config digest,
/// epoch, node identity and load counters.
pub fn heartbeat_handler(state: Arc<HeartbeatState>) -> Handler {
    Arc::new(move |req, mut writer: ResponseWriter<_>| {
        let state = state.clone();
        Box::pin(async move {
            let authorized = heartbeat_authorized(&state, &req);
            if !authorized {
                writer
                    .write_body(401, "application/json", br#"{"error":"unauthorized"}"#)
                    .await?;
                return Ok(writer);
            }
            let mut paths = state.mounts.paths();
            paths.sort();
            let digest = config_digest_of(&paths);
            let unchanged = req
                .header("x-ha-mount-digest")
                .is_some_and(|client_digest| client_digest == digest);
            let list = if unchanged {
                String::new()
            } else {
                paths
                    .iter()
                    .map(|path| format!("\"{path}\""))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let mut node_id = String::new();
            json_escape(&state.node_id, &mut node_id);
            let members = state
                .members
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|member| format!("\"{member}\""))
                .collect::<Vec<_>>()
                .join(",");
            let origins = state
                .mounts
                .origin_paths()
                .into_iter()
                .map(|path| format!("\"{path}\""))
                .collect::<Vec<_>>()
                .join(",");
            let pulling = state
                .pulling
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|path| format!("\"{path}\""))
                .collect::<Vec<_>>()
                .join(",");
            let body = format!(
                "{{\"active\":{},\"mounts\":{},\"mount_list\":[{list}],\"config_digest\":\"{}\",\"epoch\":{},\"node_id\":\"{node_id}\",\"rtsp_port\":{},\"sessions_active\":{},\"mounts_active\":{},\"version\":{},\"members\":[{members}],\"mounts_digest\":\"{digest}\",\"mounts_unchanged\":{},\"origins\":[{origins}],\"pulling\":[{pulling}],\"term\":{}}}",
                state.mounts.publish_active(),
                paths.len(),
                state.config_digest,
                state.epoch,
                state.rtsp_port,
                state
                    .metrics
                    .sessions_active
                    .load(std::sync::atomic::Ordering::Relaxed),
                state
                    .metrics
                    .mounts_active
                    .load(std::sync::atomic::Ordering::Relaxed),
                HEARTBEAT_VERSION,
                unchanged,
                state.term.load(std::sync::atomic::Ordering::Relaxed),
            );
            writer
                .write_body(200, "application/json", body.as_bytes())
                .await?;
            Ok(writer)
        })
    })
}

/// Parsed peer heartbeat response.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeerStatus {
    pub active: bool,
    pub mounts: Vec<String>,
    pub digest: Option<String>,
    pub epoch: u64,
    pub node_id: Option<String>,
    pub rtsp_port: u16,
    pub sessions_active: i64,
    pub version: u32,
    pub term: u64,
    pub members: Vec<String>,
    pub mounts_digest: String,
    pub mounts_unchanged: bool,
    pub origins: Vec<String>,
    pub pulling: Vec<String>,
}

/// One cluster member observed via heartbeat.
#[derive(Clone, Debug)]
pub struct NodeInfo {
    pub node_id: String,
    pub base_url: String,
    pub host: String,
    pub status: PeerStatus,
    pub last_seen: std::time::Instant,
}

/// Membership table fed by heartbeat probes: tracks every known
/// peer with its last status and load, for mount-aware selection.
#[derive(Default)]
pub struct ClusterTable {
    nodes: Mutex<HashMap<String, NodeInfo>>,
}

impl ClusterTable {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn observe(&self, base_url: &str, status: PeerStatus) {
        let node_id = status
            .node_id
            .clone()
            .unwrap_or_else(|| base_url.to_string());
        let host = base_url
            .strip_prefix("http://")
            .unwrap_or(base_url)
            .split('/')
            .next()
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("")
            .to_string();
        let info = NodeInfo {
            node_id: node_id.clone(),
            base_url: base_url.to_string(),
            host,
            status,
            last_seen: std::time::Instant::now(),
        };
        self.nodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(node_id, info);
    }

    /// Nodes seen within ttl (cloned snapshot).
    pub fn alive(&self, ttl: Duration) -> Vec<NodeInfo> {
        let now = std::time::Instant::now();
        self.nodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|info| now.saturating_duration_since(info.last_seen) <= ttl)
            .cloned()
            .collect()
    }

    /// Drop nodes not seen within ttl.
    pub fn prune(&self, ttl: Duration) {
        let now = std::time::Instant::now();
        self.nodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, info| now.saturating_duration_since(info.last_seen) <= ttl);
    }

    /// Least-loaded active node serving path, if any.
    pub fn select_for_mount(&self, path: &str, ttl: Duration) -> Option<NodeInfo> {
        self.alive(ttl)
            .into_iter()
            .filter(|info| info.status.active && info.status.mounts.iter().any(|m| m == path))
            .min_by_key(|info| info.status.sessions_active)
    }

    /// Least-loaded active node (publish steering target), if any.
    pub fn select_active(&self, ttl: Duration) -> Option<NodeInfo> {
        self.alive(ttl)
            .into_iter()
            .filter(|info| info.status.active)
            .min_by_key(|info| info.status.sessions_active)
    }
}

/// POST /ha/vote: majority-vote RPC for quorum promotion.
/// Body {"term":N,"candidate":"node-id"}; responds
/// {"granted":bool,"term":current,"voter":"node-id"}.
pub fn vote_handler(state: Arc<HeartbeatState>) -> Handler {
    Arc::new(move |req, mut writer: ResponseWriter<_>| {
        let state = state.clone();
        Box::pin(async move {
            if !heartbeat_authorized(&state, &req) {
                writer
                    .write_body(401, "application/json", br#"{"error":"unauthorized"}"#)
                    .await?;
                return Ok(writer);
            }
            let body = String::from_utf8_lossy(&req.body).into_owned();
            let candidate = extract_string_field(&body, "candidate").unwrap_or_default();
            let term = u64::try_from(extract_i64_field(&body, "term", 0)).unwrap_or(0);
            if candidate.is_empty() || term == 0 {
                writer
                    .write_body(400, "application/json", br#"{"error":"bad vote request"}"#)
                    .await?;
                return Ok(writer);
            }
            let (granted, current) = {
                let mut vote = state
                    .vote
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let granted = grant_vote(&mut vote, term, &candidate);
                if granted {
                    persist_vote(&state.state_dir, &vote);
                }
                (granted, vote.term)
            };
            let mut voter = String::new();
            json_escape(&state.node_id, &mut voter);
            let body = format!(
                "{{\"granted\":{},\"term\":{},\"voter\":\"{voter}\"}}",
                granted, current
            );
            writer
                .write_body(200, "application/json", body.as_bytes())
                .await?;
            Ok(writer)
        })
    })
}

/// Stable-ish digest of a config value (drift detection between
/// instances; not a security hash).
pub fn config_digest_of<T: std::fmt::Debug>(value: &T) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("{value:?}").hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Prefer persisted_boot_epoch for HA roles so the sequence stays
/// strictly increasing across restarts on the same node.
/// Boot epoch (unix seconds) used for split-brain tie-breaking:
/// between two simultaneously active instances the newer epoch
/// stays active.
pub fn boot_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Unified HA state in one TOML document in the state dir
/// (generated and managed by rtflow-ha; do not edit by hand):
/// stable node identity, boot-epoch high-water mark and the
/// cluster term. Legacy loose files (node-id / ha-epoch /
/// ha-term) are imported on first read and removed after the
/// next store.
struct HaState {
    voted_term: u64,
    voted_for: Option<String>,
    node_id: Option<String>,
    epoch: u64,
    term: u64,
}

fn read_u64_file(path: std::path::PathBuf) -> u64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn load_ha_state(state_dir: &std::path::Path) -> HaState {
    let mut state = HaState {
        node_id: None,
        epoch: 0,
        term: 0,
        voted_term: 0,
        voted_for: None,
    };
    if let Ok(text) = std::fs::read_to_string(state_dir.join("ha-state.toml")) {
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "node_id" => {
                    let unquoted = value.trim().trim_matches('"');
                    if !unquoted.is_empty() {
                        state.node_id = Some(unquoted.to_string());
                    }
                }
                "epoch" => state.epoch = value.trim().parse().unwrap_or(0),
                "term" => state.term = value.trim().parse().unwrap_or(0),
                "voted_term" => state.voted_term = value.trim().parse().unwrap_or(0),
                "voted_for" => {
                    let unquoted = value.trim().trim_matches('"');
                    if !unquoted.is_empty() {
                        state.voted_for = Some(unquoted.to_string());
                    }
                }
                _ => {}
            }
        }
        return state;
    }
    if let Ok(text) = std::fs::read_to_string(state_dir.join("node-id")) {
        let existing = text.trim();
        if !existing.is_empty() {
            state.node_id = Some(existing.to_string());
        }
    }
    state.epoch = read_u64_file(state_dir.join("ha-epoch"));
    state.term = read_u64_file(state_dir.join("ha-term"));
    state
}

fn store_ha_state(state_dir: &std::path::Path, state: &HaState) {
    let _ = std::fs::create_dir_all(state_dir);
    let mut text = String::from(
        "# Generated by rtflow-ha; do not edit.
",
    );
    if let Some(node_id) = &state.node_id {
        text.push_str(&format!("node_id = \"{node_id}\"\n"));
    }
    text.push_str(&format!("epoch = {}\n", state.epoch));
    text.push_str(&format!("term = {}\n", state.term));
    text.push_str(&format!("voted_term = {}\n", state.voted_term));
    if let Some(voted_for) = &state.voted_for {
        text.push_str(&format!("voted_for = \"{voted_for}\"\n"));
    }
    let tmp = state_dir.join("ha-state.toml.tmp");
    if std::fs::write(&tmp, text).is_ok()
        && std::fs::rename(&tmp, state_dir.join("ha-state.toml")).is_ok()
    {
        for legacy in ["node-id", "ha-epoch", "ha-term"] {
            let _ = std::fs::remove_file(state_dir.join(legacy));
        }
    }
}

/// Serializes every read-modify-write of ha-state.toml within the
/// process. Writers run on several threads (watchdog term/vote
/// persistence, vote RPC handlers, startup identity), and each one
/// loads the whole document, edits its fields and stores it back;
/// without a lock two writers can interleave load/store and the
/// later store silently drops the earlier writer's update (for
/// example a vote persist clobbering a just-bumped term high-water
/// mark). Readers stay lock-free: stores go through a tmp file +
/// rename, so a load always sees a complete old or new document.
static HA_STATE_LOCK: Mutex<()> = Mutex::new(());

fn mutate_ha_state(state_dir: &std::path::Path, mutate: impl FnOnce(&mut HaState)) {
    let _guard = HA_STATE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut state = load_ha_state(state_dir);
    mutate(&mut state);
    store_ha_state(state_dir, &state);
}

/// Persisted boot epoch: strictly increasing across restarts on
/// the same node (wall clock max with the stored high-water mark,
/// then stored incremented). Falls back to the wall clock when the
/// state dir is not writable.
pub fn persisted_boot_epoch(state_dir: &std::path::Path) -> u64 {
    let mut epoch = 0u64;
    mutate_ha_state(state_dir, |state| {
        epoch = boot_epoch().max(state.epoch);
        state.epoch = epoch.saturating_add(1);
    });
    epoch
}

/// Stable node identity persisted in the state dir: generated once
/// (boot second + random suffix), then reused across restarts so
/// cluster membership and tie-breaking refer to the same node.
pub fn persisted_node_id(state_dir: &std::path::Path) -> String {
    let mut node_id = String::new();
    mutate_ha_state(state_dir, |state| {
        if let Some(existing) = &state.node_id {
            node_id = existing.clone();
            return;
        }
        let suffix: String = random_bytes(6)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        node_id = format!("node-{}-{suffix}", boot_epoch());
        state.node_id = Some(node_id.clone());
    });
    node_id
}

/// Persisted cluster term high-water mark (exchanged via
/// heartbeats; bumped on every promotion so leadership ordering
/// does not depend on wall clocks across machines).
pub fn persisted_term(state_dir: &std::path::Path) -> u64 {
    load_ha_state(state_dir).term
}

/// Persist the cluster term high-water mark (best effort).
pub fn persist_cluster_term(state_dir: &std::path::Path, term: u64) {
    mutate_ha_state(state_dir, |state| {
        if term > state.term {
            state.term = term;
        }
    });
}

/// Persisted vote record: the highest term this node has voted
/// in and who received its vote (one vote per term).
#[derive(Clone, Debug)]
pub struct VoteState {
    pub term: u64,
    pub voted_for: Option<String>,
}

fn grant_vote(state: &mut VoteState, term: u64, candidate: &str) -> bool {
    if term < state.term {
        return false;
    }
    if term > state.term {
        state.term = term;
        state.voted_for = Some(candidate.to_string());
        return true;
    }
    match &state.voted_for {
        None => {
            state.voted_for = Some(candidate.to_string());
            true
        }
        Some(existing) => existing == candidate,
    }
}

/// Load the persisted vote record for this node.
pub fn persisted_vote(state_dir: &std::path::Path) -> VoteState {
    let state = load_ha_state(state_dir);
    VoteState {
        term: state.voted_term,
        voted_for: state.voted_for,
    }
}

/// Persist the vote record (best effort).
pub fn persist_vote(state_dir: &std::path::Path, vote: &VoteState) {
    mutate_ha_state(state_dir, |state| {
        state.voted_term = vote.term;
        state.voted_for = vote.voted_for.clone();
    });
}

/// Per-peer mount-list digest cache: base URL -> (digest, mounts).
type MountDigests = Arc<Mutex<HashMap<String, (String, Vec<String>)>>>;

/// Vote RPC transport: (term, candidate node id) -> one
/// (voter node id, granted) entry per probed peer.
pub type VoteTransport = Arc<dyn Fn(u64, &str) -> Vec<(String, bool, u64)> + Send + Sync>;

/// Parameters for spawn_watchdog.
pub struct WatchdogConfig {
    pub mounts: Arc<MountRegistry>,
    pub peers: Vec<String>,
    pub own_node_id: String,
    pub interval: Duration,
    pub failover_timeout: Duration,
    pub counters: Arc<MetricsRegistry>,
    pub own_digest: String,
    pub own_epoch: u64,
    pub heartbeat_token: Option<String>,
    pub peer_file: Option<std::path::PathBuf>,
    pub quorum: Option<bool>,
    pub members: Arc<Mutex<Vec<String>>>,
    pub term: Arc<std::sync::atomic::AtomicU64>,
    pub vote: Arc<Mutex<VoteState>>,
    pub state_dir: std::path::PathBuf,
    pub sharded: bool,
    pub cluster: Arc<ClusterTable>,
}

/// Effective probe targets for one round: configured peers plus
/// entries from the optional peer file (one URL per line, blank
/// lines and #-comments ignored), deduplicated in first-seen order
/// with trailing slashes normalized. A missing/unreadable file
/// contributes nothing.
pub fn load_peer_bases(peers: &[String], peer_file: Option<&std::path::Path>) -> Vec<String> {
    let mut bases: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        let normalized = raw.trim().trim_end_matches('/').to_string();
        if !normalized.is_empty() && !bases.contains(&normalized) {
            bases.push(normalized);
        }
    };
    for peer in peers {
        push(peer);
    }
    if let Some(path) = peer_file {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                for line in text.lines() {
                    let line = line.trim();
                    if !line.is_empty() && !line.starts_with('#') {
                        push(line);
                    }
                }
            }
            Err(error) => {
                tracing::debug!(%error, path = %path.display(), "HA peer_file unreadable; using configured peers only");
            }
        }
    }
    bases
}

/// Rendezvous (highest-random-weight) score for a node/path pair.
pub fn rendezvous_score(node_id: &str, path: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    node_id.hash(&mut hasher);
    path.hash(&mut hasher);
    hasher.finish()
}

/// Owner node id for path among candidates (deterministic for a
/// fixed candidate set; removing a non-owner member never changes
/// ownership). Ties resolve to the last maximum in slice order —
/// callers pass a sorted slice for cross-node determinism.
pub fn rendezvous_owner<'a>(candidates: &[&'a str], path: &str) -> Option<&'a str> {
    candidates
        .iter()
        .max_by_key(|node_id| rendezvous_score(node_id, path))
        .copied()
}

/// Total-order tie-break between simultaneously active nodes:
/// higher cluster term wins, then higher boot epoch, then higher node_id.
fn peer_beats(peer: &PeerStatus, own_term: u64, own_epoch: u64, own_node_id: &str) -> bool {
    (peer.term, peer.epoch, peer.node_id.as_deref().unwrap_or(""))
        > (own_term, own_epoch, own_node_id)
}

/// Spawn the heartbeat watchdog probing every peer base URL such
/// as http://10.0.0.2:13080 (heartbeat path appended) each round.
/// Probe results also feed the cluster table for mount-aware
/// selection. Promotion happens only when no peer reports active;
/// demotion uses the (epoch, node_id) total order in peer_beats.
pub fn spawn_watchdog(config: WatchdogConfig) {
    let WatchdogConfig {
        mounts,
        peers,
        interval,
        failover_timeout,
        counters,
        own_digest,
        own_epoch,
        own_node_id,
        heartbeat_token,
        peer_file,
        quorum,
        members,
        term,
        vote,
        state_dir,
        sharded,
        cluster,
    } = config;
    let prune_cluster = cluster.clone();
    let prune_ttl = failover_timeout.saturating_mul(3);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(interval).await;
            prune_cluster.prune(prune_ttl);
        }
    });
    tokio::spawn(async move {
        let mount_digests: MountDigests = Arc::new(Mutex::new(HashMap::new()));
        let probe_members = members.clone();
        let probe_own_id = own_node_id.clone();
        let vote_transport: VoteTransport = {
            let vote_peers = peers.clone();
            let vote_peer_file = peer_file.clone();
            let vote_members = members.clone();
            let vote_token = heartbeat_token.clone();
            let vote_timeout = interval.min(Duration::from_secs(2));
            Arc::new(move |vote_term: u64, candidate: &str| {
                let mut bases = load_peer_bases(&vote_peers, vote_peer_file.as_deref());
                {
                    let known = vote_members
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for member in known.iter() {
                        if !bases.contains(member) && bases.len() < 64 {
                            bases.push(member.clone());
                        }
                    }
                }
                let candidate = candidate.to_string();
                std::thread::scope(|scope| {
                    let handles: Vec<_> = bases
                        .iter()
                        .map(|base| {
                            let token = vote_token.clone();
                            let candidate = candidate.clone();
                            scope.spawn(move || {
                                probe_vote(
                                    base,
                                    vote_term,
                                    &candidate,
                                    token.as_deref(),
                                    vote_timeout,
                                )
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .filter_map(|handle| handle.join().ok())
                        .collect()
                })
            })
        };
        watch_loop(
            move || {
                let mut bases = load_peer_bases(&peers, peer_file.as_deref());
                {
                    let known = probe_members
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for member in known.iter() {
                        if !bases.contains(member) && bases.len() < 64 {
                            bases.push(member.clone());
                        }
                    }
                }
                let cluster = cluster.clone();
                let heartbeat_token = heartbeat_token.clone();
                let mount_digests = mount_digests.clone();
                let own_node_id = probe_own_id.clone();
                async move {
                    let mut tasks = tokio::task::JoinSet::new();
                    for (index, base) in bases.iter().enumerate() {
                        let base = base.clone();
                        let token = heartbeat_token.clone();
                        let digest_hint = mount_digests
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .get(&base)
                            .map(|(digest, _)| digest.clone());
                        tasks.spawn(async move {
                            let status = probe_peer(
                                &base,
                                interval.min(Duration::from_secs(2)),
                                token.as_deref(),
                                digest_hint.as_deref(),
                            )
                            .await;
                            (index, base, status)
                        });
                    }
                    let mut collected: Vec<(usize, String, Option<PeerStatus>)> =
                        Vec::with_capacity(bases.len());
                    while let Some(joined) = tasks.join_next().await {
                        if let Ok(item) = joined {
                            collected.push(item);
                        }
                    }
                    collected.sort_by_key(|(index, _, _)| *index);
                    let mut results = Vec::with_capacity(collected.len());
                    for (_, base, status) in collected {
                        let mut status = status;
                        if let Some(current) = &mut status {
                            if current.mounts_unchanged {
                                let cache = mount_digests
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                if let Some((_, mounts)) = cache.get(&base) {
                                    current.mounts = mounts.clone();
                                }
                            } else {
                                mount_digests
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .insert(
                                        base.clone(),
                                        (current.mounts_digest.clone(), current.mounts.clone()),
                                    );
                            }
                        }
                        if let Some(status) = &status
                            && status.node_id.as_deref() != Some(own_node_id.as_str())
                        {
                            cluster.observe(&base, status.clone());
                        }
                        results.push(status);
                    }
                    results
                }
            },
            LoopParams {
                mounts,
                interval,
                failover_timeout,
                counters,
                own_digest,
                own_epoch,
                own_node_id,
                quorum,
                members: members.clone(),
                term: term.clone(),
                vote: vote.clone(),
                vote_transport: vote_transport.clone(),
                state_dir: state_dir.clone(),
                sharded,
            },
        )
        .await;
    });
}

struct LoopParams {
    mounts: Arc<MountRegistry>,
    interval: Duration,
    failover_timeout: Duration,
    counters: Arc<MetricsRegistry>,
    own_digest: String,
    own_epoch: u64,
    own_node_id: String,
    quorum: Option<bool>,
    members: Arc<Mutex<Vec<String>>>,
    term: Arc<std::sync::atomic::AtomicU64>,
    vote: Arc<Mutex<VoteState>>,
    vote_transport: VoteTransport,
    state_dir: std::path::PathBuf,
    sharded: bool,
}

fn demote_self(
    mounts: &Arc<MountRegistry>,
    counters: &Arc<MetricsRegistry>,
    reason: &str,
    lease_lost: bool,
) {
    tracing::warn!("HA demotion: {reason}");
    counters.record_ha_demotion();
    if lease_lost {
        counters.record_ha_lease_lost();
    }
    mounts.set_publish_active(false);
    // Drain: after a grace window, cancel publisher mounts so
    // producers reconnect to the active peer instead of splitting
    // the data plane.
    let drain_mounts = mounts.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let drained = drain_mounts.drain_publishers();
        if drained > 0 {
            tracing::warn!(
                drained,
                "HA demotion drain: cancelled publisher mounts; producers will reconnect to the active peer"
            );
        }
    });
}

/// Gossip: merge member URLs advertised in peer heartbeats into the
/// known set (bounded, http(s) only, first-seen order).
fn learn_members(members: &Arc<Mutex<Vec<String>>>, alive: &[&PeerStatus]) {
    let learned: Vec<String> = alive
        .iter()
        .flat_map(|status| status.members.iter().cloned())
        .collect();
    if learned.is_empty() {
        return;
    }
    let mut known = members
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for member in learned {
        let normalized = member.trim().trim_end_matches('/').to_string();
        if known.len() >= 64 {
            break;
        }
        if (normalized.starts_with("http://") || normalized.starts_with("https://"))
            && !known.contains(&normalized)
        {
            known.push(normalized);
        }
    }
}

async fn watch_loop<F, Fut>(mut probe: F, params: LoopParams)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Vec<Option<PeerStatus>>>,
{
    let LoopParams {
        mounts,
        interval,
        failover_timeout,
        counters,
        own_digest,
        own_epoch,
        own_node_id,
        quorum,
        members,
        term,
        vote,
        vote_transport,
        state_dir,
        sharded,
    } = params;
    let mut misses = Duration::ZERO;
    let mut lease_misses = Duration::ZERO;
    let mut version_mismatch = false;
    let mut last_peer_mounts: Vec<String> = Vec::new();
    loop {
        tokio::time::sleep(interval).await;
        let results = probe().await;
        let results: Vec<Option<PeerStatus>> = results
            .into_iter()
            .filter(|result| {
                result
                    .as_ref()
                    .is_none_or(|status| status.node_id.as_deref() != Some(own_node_id.as_str()))
            })
            .collect();
        let alive: Vec<&PeerStatus> = results.iter().filter_map(Option::as_ref).collect();
        if let Some(first) = alive.first() {
            last_peer_mounts = first.mounts.clone();
        }
        if !alive.is_empty() {
            let drifted = alive.iter().any(|status| {
                status
                    .digest
                    .as_ref()
                    .is_some_and(|digest| digest != &own_digest)
            });
            if drifted != counters.ha_config_drift() {
                tracing::warn!(
                    peer_digest = ?alive.iter().find_map(|status| status.digest.clone()),
                    own_digest = %own_digest,
                    "HA config drift detected vs peer"
                );
            }
            counters.set_ha_config_drift(drifted);
            let mismatch = alive
                .iter()
                .any(|status| status.version != HEARTBEAT_VERSION);
            if mismatch != version_mismatch {
                if mismatch {
                    let versions: Vec<u32> = alive.iter().map(|status| status.version).collect();
                    tracing::warn!(?versions, "HA heartbeat protocol version mismatch vs peer");
                }
                version_mismatch = mismatch;
            }
        }
        if sharded {
            continue;
        }
        let any_active = alive.iter().any(|status| status.active);
        let mine = mounts.publish_active();
        learn_members(&members, &alive);
        let seen_term = alive.iter().map(|status| status.term).max().unwrap_or(0);
        if seen_term > term.load(std::sync::atomic::Ordering::Relaxed) {
            term.store(seen_term, std::sync::atomic::Ordering::Relaxed);
            persist_cluster_term(&state_dir, seen_term);
        }
        let total = results.len().saturating_add(1);
        let reachable = alive.len().saturating_add(1);
        let quorum_on = quorum.unwrap_or(total >= 3);
        if mine && quorum_on && reachable.saturating_mul(2) <= total {
            lease_misses = lease_misses.saturating_add(interval);
            if lease_misses >= failover_timeout {
                demote_self(
                    &mounts,
                    &counters,
                    "quorum lease lost: majority not reachable",
                    true,
                );
                lease_misses = Duration::ZERO;
                misses = Duration::ZERO;
            }
        } else if mine && any_active {
            lease_misses = Duration::ZERO;
            // Deterministic split-brain resolution across all active
            // peers: the (epoch, node_id) maximum stays active.
            let beaten = alive.iter().filter(|status| status.active).any(|status| {
                peer_beats(
                    status,
                    term.load(std::sync::atomic::Ordering::Relaxed),
                    own_epoch,
                    &own_node_id,
                )
            });
            if beaten {
                if let Some(winner) = alive.iter().filter(|status| status.active).find(|status| {
                    peer_beats(
                        status,
                        term.load(std::sync::atomic::Ordering::Relaxed),
                        own_epoch,
                        &own_node_id,
                    )
                }) {
                    tracing::warn!(
                        winner_node = ?winner.node_id,
                        winner_term = winner.term,
                        winner_epoch = winner.epoch,
                        "HA split-brain: peer wins tie-break"
                    );
                }
                demote_self(
                    &mounts,
                    &counters,
                    "split-brain: active peer wins tie-break",
                    false,
                );
                misses = Duration::ZERO;
            }
        } else if any_active || mine {
            lease_misses = Duration::ZERO;
            misses = Duration::ZERO;
        } else {
            misses = misses.saturating_add(interval);
            if misses >= failover_timeout {
                // Re-probe once after a short jitter before
                // promoting, so a transient hiccup at the
                // deadline does not cause a spurious failover.
                let step = u32::from(random_bytes(1).first().copied().unwrap_or(0) % 10);
                tokio::time::sleep(
                    interval
                        .checked_div(10)
                        .and_then(|unit| unit.checked_mul(step))
                        .unwrap_or(Duration::ZERO),
                )
                .await;
                let confirm = probe().await;
                let confirm: Vec<Option<PeerStatus>> = confirm
                    .into_iter()
                    .filter(|result| {
                        result.as_ref().is_none_or(|status| {
                            status.node_id.as_deref() != Some(own_node_id.as_str())
                        })
                    })
                    .collect();
                let confirm_active = confirm
                    .iter()
                    .filter_map(Option::as_ref)
                    .any(|status| status.active);
                let total = confirm.len().saturating_add(1);
                let reachable = confirm
                    .iter()
                    .filter(|result| result.is_some())
                    .count()
                    .saturating_add(1);
                let quorum_on_confirm = quorum.unwrap_or(total >= 3);
                let quorum_ok = !quorum_on_confirm || reachable.saturating_mul(2) > total;
                if !confirm_active && !quorum_ok {
                    tracing::warn!(
                        reachable,
                        total,
                        "HA quorum: majority not reachable; staying standby"
                    );
                }
                if !confirm_active && quorum_ok {
                    if let Some(first) = confirm.iter().filter_map(Option::as_ref).next() {
                        last_peer_mounts = first.mounts.clone();
                    }
                    let local = mounts.paths();
                    let missing: Vec<&String> = last_peer_mounts
                        .iter()
                        .filter(|path| !local.iter().any(|known| known.as_str() == path.as_str()))
                        .collect();
                    if !missing.is_empty() {
                        tracing::warn!(
                            missing_mounts = ?missing,
                            "HA promotion: peer mounts without local counterpart (awaiting publisher reconnect)"
                        );
                    }
                    let confirm_term_max = confirm
                        .iter()
                        .filter_map(Option::as_ref)
                        .map(|status| status.term)
                        .max()
                        .unwrap_or(0);
                    let promoted_term = if quorum_on_confirm {
                        let vote_term_seen = vote
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .term;
                        let candidate_term = term
                            .load(std::sync::atomic::Ordering::Relaxed)
                            .max(confirm_term_max)
                            .max(vote_term_seen)
                            .saturating_add(1);
                        let self_granted = {
                            let mut record = vote
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let granted = grant_vote(&mut record, candidate_term, &own_node_id);
                            if granted {
                                persist_vote(&state_dir, &record);
                            }
                            granted
                        };
                        let transport = vote_transport.clone();
                        let candidate = own_node_id.clone();
                        let ballots = tokio::task::spawn_blocking(move || {
                            transport(candidate_term, &candidate)
                        })
                        .await
                        .unwrap_or_default();
                        let mut voters = std::collections::HashSet::new();
                        if self_granted {
                            voters.insert(own_node_id.clone());
                        }
                        let mut ballot_term_max = 0u64;
                        for (voter, granted, voter_term) in &ballots {
                            if !voter.is_empty() {
                                ballot_term_max = ballot_term_max.max(*voter_term);
                            }
                            if *granted && !voter.is_empty() && voter != &own_node_id {
                                voters.insert(voter.clone());
                            }
                        }
                        let granted_count = voters.len();
                        if self_granted && granted_count.saturating_mul(2) > total {
                            tracing::warn!(
                                granted = granted_count,
                                total,
                                candidate_term,
                                "HA quorum vote: majority granted; promoting self"
                            );
                            Some(candidate_term)
                        } else {
                            // Adopt a higher term seen in ballot
                            // responses so the next attempt does not
                            // retry with a stale candidate term the
                            // peers already voted past. Adoption
                            // clears the (lower-term) self vote: we
                            // have not voted in the adopted term.
                            if ballot_term_max > candidate_term {
                                let mut record = vote
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                if ballot_term_max > record.term {
                                    record.term = ballot_term_max;
                                    record.voted_for = None;
                                    persist_vote(&state_dir, &record);
                                }
                            }
                            tracing::warn!(
                                granted = granted_count,
                                total,
                                candidate_term,
                                ballot_term_max,
                                "HA quorum vote: majority not reached; staying standby"
                            );
                            None
                        }
                    } else {
                        Some(
                            term.load(std::sync::atomic::Ordering::Relaxed)
                                .max(confirm_term_max)
                                .saturating_add(1),
                        )
                    };
                    if let Some(bumped_term) = promoted_term {
                        term.store(bumped_term, std::sync::atomic::Ordering::Relaxed);
                        persist_cluster_term(&state_dir, bumped_term);
                        tracing::warn!("HA failover: no active peer reachable; promoting self");
                        counters.record_ha_promotion();
                        mounts.set_publish_active(true);
                    }
                }
                misses = Duration::ZERO;
            }
        }
    }
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = file.read_exact(&mut buf);
    }
    buf
}

fn probe_vote(
    base_url: &str,
    term: u64,
    candidate: &str,
    token: Option<&str>,
    timeout: Duration,
) -> (String, bool, u64) {
    let reject = (String::new(), false, 0);
    let Some(rest) = base_url.strip_prefix("http://") else {
        return reject;
    };
    let (authority, base_path) = match rest.find("/") {
        Some(index) => rest.split_at(index),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return reject;
    }
    let mut escaped = String::new();
    json_escape(candidate, &mut escaped);
    let body = format!("{{\"term\":{term},\"candidate\":\"{escaped}\"}}");
    let auth_line = token.map_or_else(String::new, |token| {
        format!("X-Rtflow-Heartbeat-Token: {token}\r\n")
    });
    let request = format!(
        "POST {base_path}/ha/vote HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{auth_line}Connection: close\r\n\r\n{body}",
        body.len()
    );
    let Ok(mut stream) = std::net::TcpStream::connect(authority) else {
        return reject;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    use std::io::{Read, Write};
    if stream.write_all(request.as_bytes()).is_err() {
        return reject;
    }
    let mut raw: Vec<u8> = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => {
                raw.extend_from_slice(buf.get(..read).unwrap_or(&[]));
                if raw.len() > 8192 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let granted = text.contains("\"granted\":true");
    let voter = extract_string_field(&text, "voter").unwrap_or_default();
    let voter_term = u64::try_from(extract_i64_field(&text, "term", 0)).unwrap_or(0);
    (voter, granted, voter_term)
}

async fn probe_peer(
    base_url: &str,
    timeout: Duration,
    token: Option<&str>,
    mount_digest: Option<&str>,
) -> Option<PeerStatus> {
    let rest = base_url.strip_prefix("http://")?;
    let (authority, base_path) = match rest.find('/') {
        Some(index) => rest.split_at(index),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return None;
    }
    let mut stream = tokio::time::timeout(timeout, tokio::net::TcpStream::connect(authority))
        .await
        .ok()?
        .ok()?;
    let path = format!("{base_path}/ha/heartbeat");
    let auth_line = token.map_or_else(String::new, |token| {
        format!("X-Rtflow-Heartbeat-Token: {token}\r\n")
    });
    let digest_line = mount_digest.map_or_else(String::new, |digest| {
        format!("X-Ha-Mount-Digest: {digest}\r\n")
    });
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\n{auth_line}{digest_line}Connection: close\r\n\r\n"
    );
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut raw: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let read_result = tokio::time::timeout(timeout, async {
        loop {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return Some(());
            }
            raw.extend_from_slice(chunk.get(..read)?);
            if raw.len() > 16_384 {
                return Some(());
            }
        }
    })
    .await;
    if read_result.is_err() {
        return None;
    }
    let text = std::str::from_utf8(&raw).ok()?;
    if !text.starts_with("HTTP/1.1 200") && !text.starts_with("HTTP/1.0 200") {
        return None;
    }
    parse_peer_body(text)
}

fn extract_string_field(text: &str, key: &str) -> Option<String> {
    let at = text.find(key)?;
    let tail = text.get(at..)?;
    let colon = tail.find(':')?;
    let rest = tail.get(colon..)?;
    let open = rest.find('"')?;
    let close = rest.get(open.saturating_add(1)..)?.find('"')?;
    let start = open.saturating_add(1);
    let value = rest.get(start..start.saturating_add(close))?;
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn extract_i64_field(text: &str, key: &str, fallback: i64) -> i64 {
    let Some(at) = text.find(key) else {
        return fallback;
    };
    let Some(tail) = text.get(at..) else {
        return fallback;
    };
    let Some(colon) = tail.find(':') else {
        return fallback;
    };
    let digits: String = tail
        .get(colon..)
        .map(|rest| {
            rest.chars()
                .skip(1)
                .skip_while(|ch| ch.is_whitespace())
                .take_while(|ch| ch.is_ascii_digit() || *ch == '-')
                .collect()
        })
        .unwrap_or_default();
    digits.parse::<i64>().unwrap_or(fallback)
}

fn extract_string_array(text: &str, field: &str) -> Vec<String> {
    let mut values = Vec::new();
    if let Some(at) = text.find(field) {
        let tail = text.get(at..).unwrap_or("");
        if let (Some(open), Some(close)) = (tail.find('['), tail.find(']'))
            && let Some(list) = tail.get(open.saturating_add(1)..close)
        {
            for part in list.split(',') {
                let trimmed = part.trim().trim_matches('"');
                if !trimmed.is_empty() {
                    values.push(trimmed.to_string());
                }
            }
        }
    }
    values
}

fn parse_peer_body(text: &str) -> Option<PeerStatus> {
    let at = text.find("\"active\":")?;
    let rest = text.get(at + "\"active\":".len()..)?;
    let active = if rest.starts_with("true") {
        true
    } else if rest.starts_with("false") {
        false
    } else {
        return None;
    };
    let mut mounts = Vec::new();
    if let Some(list_at) = text.find("mount_list") {
        let tail = text.get(list_at..)?;
        if let (Some(open), Some(close)) = (tail.find('['), tail.find(']')) {
            let list = tail.get(open.saturating_add(1)..close)?;
            for part in list.split(',') {
                let trimmed = part.trim().trim_matches('"');
                if !trimmed.is_empty() {
                    mounts.push(trimmed.to_string());
                }
            }
        }
    }
    Some(PeerStatus {
        active,
        mounts,
        digest: extract_string_field(text, "config_digest"),
        epoch: u64::try_from(extract_i64_field(text, "epoch", 0)).unwrap_or(0),
        node_id: extract_string_field(text, "node_id"),
        rtsp_port: u16::try_from(extract_i64_field(text, "rtsp_port", 0)).unwrap_or(0),
        sessions_active: extract_i64_field(text, "sessions_active", 0),
        version: u32::try_from(extract_i64_field(text, "version", 0)).unwrap_or(0),
        term: u64::try_from(extract_i64_field(text, "term", 0)).unwrap_or(0),
        members: extract_string_array(text, "members"),
        mounts_digest: extract_string_field(text, "mounts_digest").unwrap_or_default(),
        mounts_unchanged: text.contains("\"mounts_unchanged\":true"),
        origins: extract_string_array(text, "origins"),
        pulling: extract_string_array(text, "pulling"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(active: bool) -> Option<PeerStatus> {
        Some(PeerStatus {
            active,
            mounts: Vec::new(),
            digest: None,
            epoch: 0,
            node_id: None,
            rtsp_port: 0,
            sessions_active: 0,
            version: 0,
            term: 0,
            members: Vec::new(),
            mounts_digest: String::new(),
            mounts_unchanged: false,
            origins: Vec::new(),
            pulling: Vec::new(),
        })
    }

    #[tokio::test]
    async fn watchdog_promotes_after_misses_and_demotes_on_conflict() {
        let mounts = Arc::new(MountRegistry::new(16));
        mounts.set_publish_active(false);
        let counters = Arc::new(MetricsRegistry::default());
        // Probe script: alive, 5 misses (promotes on the 4th plus a
        // confirm probe), then peer active again (demotes).
        let script: Arc<std::sync::Mutex<std::collections::VecDeque<Option<PeerStatus>>>> =
            Arc::new(std::sync::Mutex::new(
                [
                    status(true),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(PeerStatus {
                        active: true,
                        mounts: Vec::new(),
                        digest: None,
                        epoch: 200,
                        node_id: None,
                        rtsp_port: 0,
                        sessions_active: 0,
                        version: 0,
                        term: 2,
                        members: Vec::new(),
                        mounts_digest: String::new(),
                        mounts_unchanged: false,
                        origins: Vec::new(),
                        pulling: Vec::new(),
                    }),
                    Some(PeerStatus {
                        active: true,
                        mounts: Vec::new(),
                        digest: None,
                        epoch: 200,
                        node_id: None,
                        rtsp_port: 0,
                        sessions_active: 0,
                        version: 0,
                        term: 2,
                        members: Vec::new(),
                        mounts_digest: String::new(),
                        mounts_unchanged: false,
                        origins: Vec::new(),
                        pulling: Vec::new(),
                    }),
                ]
                .into_iter()
                .collect(),
            ));
        let probe_mounts = mounts.clone();
        let handle = tokio::spawn(async move {
            let probe_script = script.clone();
            watch_loop(
                move || {
                    let probe_script = probe_script.clone();
                    async move {
                        vec![
                            probe_script
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .pop_front()
                                .unwrap_or(None),
                        ]
                    }
                },
                LoopParams {
                    mounts: probe_mounts,
                    interval: Duration::from_millis(10),
                    failover_timeout: Duration::from_millis(35),
                    counters,
                    own_digest: "digest-a".to_string(),
                    own_epoch: 100,
                    own_node_id: "node-100".to_string(),
                    quorum: Some(false),
                    vote: Arc::new(Mutex::new(VoteState {
                        term: 0,
                        voted_for: None,
                    })),
                    vote_transport: Arc::new(|_, _| Vec::new()),
                    members: Arc::new(Mutex::new(Vec::new())),
                    sharded: false,
                    term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    state_dir: std::env::temp_dir(),
                },
            )
            .await;
        });
        // Probes 1-2 (alive, first miss): still standby.
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(!mounts.publish_active());
        // Probes 3-7 (misses reach timeout, confirm probe): promoted.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(mounts.publish_active());
        // Probe 9 reports the peer active again: demoted.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!mounts.publish_active());
        handle.abort();
    }

    #[tokio::test]
    async fn watchdog_mesh_promotes_only_when_all_peers_inactive() {
        let mounts = Arc::new(MountRegistry::new(16));
        mounts.set_publish_active(false);
        let counters = Arc::new(MetricsRegistry::default());
        let peer = |epoch: u64, node: &str, term: u64| {
            Some(PeerStatus {
                active: true,
                mounts: Vec::new(),
                digest: None,
                epoch,
                node_id: Some(node.to_string()),
                rtsp_port: 8554,
                sessions_active: 0,
                version: 0,
                term,
                members: Vec::new(),
                mounts_digest: String::new(),
                mounts_unchanged: false,
                origins: Vec::new(),
                pulling: Vec::new(),
            })
        };
        // Each entry is one probe round over two peers (a, b):
        // alternating actives, then all silent (promotes on the 4th
        // miss plus confirm), then an older active (no demotion),
        // finally an equal-epoch higher node_id (demotes).
        let script: Arc<std::sync::Mutex<std::collections::VecDeque<Vec<Option<PeerStatus>>>>> =
            Arc::new(std::sync::Mutex::new(
                [
                    vec![peer(10, "node-a", 0), None],
                    vec![None, peer(10, "node-b", 0)],
                    vec![None, None],
                    vec![None, None],
                    vec![None, None],
                    vec![None, None],
                    vec![None, None],
                    vec![peer(10, "node-a", 0), None],
                    vec![peer(10, "node-a", 0), None],
                    vec![peer(10, "node-a", 0), None],
                    vec![peer(10, "node-a", 0), None],
                    vec![peer(10, "node-a", 0), None],
                    vec![None, peer(100, "node-zzz", 2)],
                ]
                .into_iter()
                .collect(),
            ));
        let probe_mounts = mounts.clone();
        let handle = tokio::spawn(async move {
            let probe_script = script.clone();
            watch_loop(
                move || {
                    let probe_script = probe_script.clone();
                    async move {
                        probe_script
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .pop_front()
                            .unwrap_or_else(|| vec![None, None])
                    }
                },
                LoopParams {
                    mounts: probe_mounts,
                    interval: Duration::from_millis(10),
                    failover_timeout: Duration::from_millis(35),
                    counters,
                    own_digest: "digest-a".to_string(),
                    own_epoch: 100,
                    own_node_id: "node-100".to_string(),
                    quorum: Some(false),
                    vote: Arc::new(Mutex::new(VoteState {
                        term: 0,
                        voted_for: None,
                    })),
                    vote_transport: Arc::new(|_, _| Vec::new()),
                    members: Arc::new(Mutex::new(Vec::new())),
                    sharded: false,
                    term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    state_dir: std::env::temp_dir(),
                },
            )
            .await;
        });
        // Rounds 1-3: some peer active or too few misses to promote.
        tokio::time::sleep(Duration::from_millis(35)).await;
        assert!(!mounts.publish_active());
        // Rounds 4-7 (misses reach timeout, confirm probe): promoted.
        for _ in 0..40 {
            if mounts.publish_active() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(mounts.publish_active());
        // Older peer stays active for several rounds: no demotion.
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(mounts.publish_active());
        // Equal epoch with higher node_id wins the tie-break: demoted.
        for _ in 0..40 {
            if !mounts.publish_active() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!mounts.publish_active());
        handle.abort();
    }

    #[test]
    fn peer_beats_uses_epoch_then_node_id_order() {
        let mk = |epoch: u64, node: Option<&str>| PeerStatus {
            active: true,
            mounts: Vec::new(),
            digest: None,
            epoch,
            node_id: node.map(str::to_string),
            rtsp_port: 0,
            sessions_active: 0,
            version: 0,
            term: 0,
            members: Vec::new(),
            mounts_digest: String::new(),
            mounts_unchanged: false,
            origins: Vec::new(),
            pulling: Vec::new(),
        };
        assert!(peer_beats(&mk(101, None), 0, 100, "node-100"));
        assert!(peer_beats(&mk(100, Some("node-zzz")), 0, 100, "node-100"));
        assert!(!peer_beats(&mk(99, Some("node-zzz")), 0, 100, "node-100"));
        assert!(!peer_beats(&mk(100, Some("node-099")), 0, 100, "node-100"));
        assert!(!peer_beats(&mk(100, Some("node-100")), 0, 100, "node-100"));
        assert!(!peer_beats(&mk(100, None), 0, 100, "node-100"));
        let mut veteran = mk(1, Some("node-aaa"));
        veteran.term = 5;
        assert!(peer_beats(&veteran, 4, 9999, "node-zzz"));
        assert!(!peer_beats(&veteran, 6, 0, "a"));
    }

    #[test]
    fn parse_peer_body_extracts_fields() {
        let body = "{\"active\":true,\"mounts\":2,\"mount_list\":[\"/live/a\",\"/live/b\"],\"config_digest\":\"abc123\",\"epoch\":42,\"node_id\":\"node-1\",\"rtsp_port\":8554,\"sessions_active\":3,\"mounts_digest\":\"abc123\",\"version\":1,\"members\":[\"http://10.0.0.2:13080\"]}";
        let parsed = parse_peer_body(body).unwrap();
        assert!(parsed.active);
        assert_eq!(
            parsed.mounts,
            vec!["/live/a".to_string(), "/live/b".to_string()]
        );
        assert_eq!(parsed.digest.as_deref(), Some("abc123"));
        assert_eq!(parsed.epoch, 42);
        assert_eq!(parsed.node_id.as_deref(), Some("node-1"));
        assert_eq!(parsed.rtsp_port, 8554);
        assert_eq!(parsed.sessions_active, 3);
        assert_eq!(parsed.version, 1);
        assert_eq!(parsed.mounts_digest, "abc123");
        assert!(!parsed.mounts_unchanged);
        assert_eq!(parsed.term, 0);
        assert_eq!(parsed.members, vec!["http://10.0.0.2:13080".to_string()]);
        let body =
            "{\"active\":false,\"mounts\":0,\"mount_list\":[],\"config_digest\":\"\",\"epoch\":0}";
        let parsed = parse_peer_body(body).unwrap();
        assert!(!parsed.active);
        assert!(parsed.mounts.is_empty());
        assert_eq!(parsed.digest, None);
        assert_eq!(parsed.version, 0);
    }

    #[test]
    fn cluster_table_selects_least_loaded_active_node() {
        let table = ClusterTable::default();
        let mk = |node: &str, active: bool, sessions: i64, mounts: &[&str]| PeerStatus {
            active,
            mounts: mounts.iter().map(|m| m.to_string()).collect(),
            digest: None,
            epoch: 0,
            node_id: Some(node.to_string()),
            rtsp_port: 8554,
            sessions_active: sessions,
            version: 0,
            term: 0,
            members: Vec::new(),
            mounts_digest: String::new(),
            mounts_unchanged: false,
            origins: Vec::new(),
            pulling: Vec::new(),
        };
        table.observe("http://10.0.0.1:13080", mk("n1", true, 9, &["/live/a"]));
        table.observe("http://10.0.0.2:13080", mk("n2", true, 2, &["/live/a"]));
        table.observe("http://10.0.0.3:13080", mk("n3", false, 0, &["/live/a"]));
        let ttl = Duration::from_secs(30);
        assert_eq!(
            table.select_for_mount("/live/a", ttl).unwrap().node_id,
            "n2"
        );
        assert_eq!(table.select_active(ttl).unwrap().node_id, "n2");
        assert!(table.select_for_mount("/live/missing", ttl).is_none());
        let info = table
            .alive(ttl)
            .into_iter()
            .find(|n| n.node_id == "n1")
            .unwrap();
        assert_eq!(info.host, "10.0.0.1");
        table.prune(Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(5));
        table.prune(Duration::from_millis(1));
        assert!(table.alive(Duration::from_millis(1)).is_empty());
    }
    #[test]
    fn persisted_epoch_strictly_increases_across_calls() {
        let root =
            std::env::temp_dir().join(format!("rtflow-ha-epoch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let first = persisted_boot_epoch(&root);
        let second = persisted_boot_epoch(&root);
        assert!(second > first);
        let stored = std::fs::read_to_string(root.join("ha-state.toml")).expect("state file");
        assert!(
            stored.contains(&format!("epoch = {}", second.saturating_add(1))),
            "{stored}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn persisted_node_id_is_stable_across_calls() {
        let root =
            std::env::temp_dir().join(format!("rtflow-ha-nodeid-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let first = persisted_node_id(&root);
        let second = persisted_node_id(&root);
        assert_eq!(first, second);
        assert!(first.starts_with("node-"));
        let _ = std::fs::remove_dir_all(&root);
    }
    #[test]
    fn load_peer_bases_merges_file_entries_and_dedupes() {
        let root =
            std::env::temp_dir().join(format!("rtflow-ha-peerfile-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp dir");
        let file = root.join("peers.txt");
        let entries = [
            "# cluster members",
            "http://10.0.0.2:13080",
            "",
            "http://10.0.0.1:13080/",
            "http://10.0.0.2:13080",
        ];
        {
            use std::io::Write as _;
            let mut handle = std::fs::File::create(&file).expect("create peer file");
            for entry in entries {
                writeln!(handle, "{entry}").expect("write peer entry");
            }
        }
        let bases = load_peer_bases(&["http://10.0.0.1:13080".to_string()], Some(&file));
        assert_eq!(
            bases,
            vec![
                "http://10.0.0.1:13080".to_string(),
                "http://10.0.0.2:13080".to_string()
            ]
        );
        let missing = load_peer_bases(&[], Some(&root.join("missing.txt")));
        assert!(missing.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn watchdog_quorum_blocks_minority_promotion() {
        let mounts = Arc::new(MountRegistry::new(16));
        mounts.set_publish_active(false);
        let counters = Arc::new(MetricsRegistry::default());
        let probe_mounts = mounts.clone();
        let handle = tokio::spawn(async move {
            watch_loop(
                move || async move { vec![None, None] },
                LoopParams {
                    mounts: probe_mounts,
                    interval: Duration::from_millis(10),
                    failover_timeout: Duration::from_millis(35),
                    counters,
                    own_digest: "digest-a".to_string(),
                    own_epoch: 100,
                    own_node_id: "node-100".to_string(),
                    quorum: Some(true),
                    vote: Arc::new(Mutex::new(VoteState {
                        term: 0,
                        voted_for: None,
                    })),
                    vote_transport: Arc::new(|_, _| Vec::new()),
                    members: Arc::new(Mutex::new(Vec::new())),
                    sharded: false,
                    term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    state_dir: std::env::temp_dir(),
                },
            )
            .await;
        });
        // Without quorum this would promote after ~4 rounds; with a
        // 1-of-3 minority it must stay standby indefinitely.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!mounts.publish_active());
        handle.abort();
    }

    #[tokio::test]
    async fn watchdog_quorum_allows_majority_promotion() {
        let mounts = Arc::new(MountRegistry::new(16));
        mounts.set_publish_active(false);
        let counters = Arc::new(MetricsRegistry::default());
        let probe_mounts = mounts.clone();
        let handle = tokio::spawn(async move {
            watch_loop(
                move || async move { vec![None, status(false)] },
                LoopParams {
                    mounts: probe_mounts,
                    interval: Duration::from_millis(10),
                    failover_timeout: Duration::from_millis(35),
                    counters,
                    own_digest: "digest-a".to_string(),
                    own_epoch: 100,
                    own_node_id: "node-100".to_string(),
                    quorum: Some(true),
                    vote: Arc::new(Mutex::new(VoteState {
                        term: 0,
                        voted_for: None,
                    })),
                    vote_transport: Arc::new(|_, _| {
                        vec![
                            ("node-b".to_string(), true, 1),
                            ("node-c".to_string(), true, 1),
                        ]
                    }),
                    members: Arc::new(Mutex::new(Vec::new())),
                    sharded: false,
                    term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    state_dir: std::env::temp_dir(),
                },
            )
            .await;
        });
        for _ in 0..40 {
            if mounts.publish_active() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(mounts.publish_active());
        handle.abort();
    }
    #[tokio::test]
    async fn watchdog_learns_members_from_peer_heartbeats() {
        let mounts = Arc::new(MountRegistry::new(16));
        mounts.set_publish_active(false);
        let counters = Arc::new(MetricsRegistry::default());
        let members = Arc::new(Mutex::new(Vec::new()));
        let mut advertised = status(false).expect("status fixture");
        advertised.members = vec![
            "http://10.0.0.9:13080".to_string(),
            "http://10.0.0.10:13080".to_string(),
        ];
        let probe_mounts = mounts.clone();
        let learn_mounts = members.clone();
        let handle = tokio::spawn(async move {
            watch_loop(
                move || {
                    let advertised = advertised.clone();
                    async move { vec![Some(advertised)] }
                },
                LoopParams {
                    mounts: probe_mounts,
                    interval: Duration::from_millis(10),
                    failover_timeout: Duration::from_millis(35),
                    counters,
                    own_digest: "digest-a".to_string(),
                    own_epoch: 100,
                    own_node_id: "node-100".to_string(),
                    quorum: Some(false),
                    vote: Arc::new(Mutex::new(VoteState {
                        term: 0,
                        voted_for: None,
                    })),
                    vote_transport: Arc::new(|_, _| Vec::new()),
                    members: learn_mounts,
                    sharded: false,
                    term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    state_dir: std::env::temp_dir(),
                },
            )
            .await;
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        let known = members
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(known.contains(&"http://10.0.0.9:13080".to_string()));
        assert!(known.contains(&"http://10.0.0.10:13080".to_string()));
        handle.abort();
    }

    #[tokio::test]
    async fn watchdog_quorum_lease_demotes_isolated_leader() {
        let mounts = Arc::new(MountRegistry::new(16));
        // Starts active (registry default), quorum on, peers
        // unreachable: the lease expires after failover_timeout and
        // the isolated leader demotes itself.
        let counters = Arc::new(MetricsRegistry::default());
        let probe_mounts = mounts.clone();
        let handle = tokio::spawn(async move {
            watch_loop(
                move || async move { vec![None, None] },
                LoopParams {
                    mounts: probe_mounts,
                    interval: Duration::from_millis(10),
                    failover_timeout: Duration::from_millis(35),
                    counters,
                    own_digest: "digest-a".to_string(),
                    own_epoch: 100,
                    own_node_id: "node-100".to_string(),
                    quorum: Some(true),
                    vote: Arc::new(Mutex::new(VoteState {
                        term: 0,
                        voted_for: None,
                    })),
                    vote_transport: Arc::new(|_, _| Vec::new()),
                    members: Arc::new(Mutex::new(Vec::new())),
                    sharded: false,
                    term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    state_dir: std::env::temp_dir(),
                },
            )
            .await;
        });
        for _ in 0..40 {
            if !mounts.publish_active() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!mounts.publish_active());
        handle.abort();
    }
    #[test]
    fn grant_vote_one_vote_per_term_and_persists() {
        let mut record = VoteState {
            term: 0,
            voted_for: None,
        };
        assert!(grant_vote(&mut record, 1, "node-a"));
        assert!(grant_vote(&mut record, 1, "node-a"));
        assert!(!grant_vote(&mut record, 1, "node-b"));
        assert!(!grant_vote(&mut record, 0, "node-b"));
        assert!(grant_vote(&mut record, 2, "node-b"));
        assert_eq!(record.term, 2);
        assert_eq!(record.voted_for.as_deref(), Some("node-b"));
        let root = std::env::temp_dir().join(format!("rtflow-vote-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        persist_vote(&root, &record);
        let loaded = persisted_vote(&root);
        assert_eq!(loaded.term, 2);
        assert_eq!(loaded.voted_for.as_deref(), Some("node-b"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn watchdog_quorum_vote_blocks_without_majority() {
        let mounts = Arc::new(MountRegistry::new(16));
        mounts.set_publish_active(false);
        let counters = Arc::new(MetricsRegistry::default());
        let record = Arc::new(Mutex::new(VoteState {
            term: 0,
            voted_for: None,
        }));
        let probe_mounts = mounts.clone();
        let probe_record = record.clone();
        let handle = tokio::spawn(async move {
            watch_loop(
                move || async move { vec![None, status(false)] },
                LoopParams {
                    mounts: probe_mounts,
                    interval: Duration::from_millis(10),
                    failover_timeout: Duration::from_millis(35),
                    counters,
                    own_digest: "digest-a".to_string(),
                    own_epoch: 100,
                    own_node_id: "node-100".to_string(),
                    quorum: Some(true),
                    vote: probe_record,
                    vote_transport: Arc::new(|_, _| vec![("node-b".to_string(), false, 1)]),
                    members: Arc::new(Mutex::new(Vec::new())),
                    sharded: false,
                    term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    state_dir: std::env::temp_dir(),
                },
            )
            .await;
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!mounts.publish_active());
        {
            let record = record
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(record.term >= 1);
            assert_eq!(record.voted_for.as_deref(), Some("node-100"));
        }
        handle.abort();
    }

    #[tokio::test]
    async fn watchdog_quorum_vote_adopts_higher_seen_term() {
        let mounts = Arc::new(MountRegistry::new(16));
        mounts.set_publish_active(false);
        let counters = Arc::new(MetricsRegistry::default());
        let record = Arc::new(Mutex::new(VoteState {
            term: 0,
            voted_for: None,
        }));
        let probe_mounts = mounts.clone();
        let probe_record = record.clone();
        let handle = tokio::spawn(async move {
            watch_loop(
                move || async move { vec![None, status(false)] },
                LoopParams {
                    mounts: probe_mounts,
                    interval: Duration::from_millis(10),
                    failover_timeout: Duration::from_millis(35),
                    counters,
                    own_digest: "digest-a".to_string(),
                    own_epoch: 100,
                    own_node_id: "node-100".to_string(),
                    quorum: Some(true),
                    vote: probe_record,
                    vote_transport: Arc::new(|_, _| vec![("node-b".to_string(), false, 41)]),
                    members: Arc::new(Mutex::new(Vec::new())),
                    sharded: false,
                    term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    state_dir: std::env::temp_dir(),
                },
            )
            .await;
        });
        // The peer always rejects at term 41. Without adoption the
        // local vote term would creep 1, 2, 3...; with adoption the
        // next attempt jumps past 41 (and still never promotes).
        // Poll with a deadline instead of one fixed sleep: under
        // full-suite load a single vote cycle can exceed 200ms.
        let mut adopted = false;
        for _ in 0..200 {
            {
                let record = record
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                adopted = record.term >= 41;
            }
            if adopted {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!mounts.publish_active());
        assert!(adopted, "seen ballot term not adopted within deadline");
        handle.abort();
    }

    #[test]
    fn ha_state_concurrent_mutations_do_not_clobber() {
        let root =
            std::env::temp_dir().join(format!("rtflow-ha-state-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let node_id = persisted_node_id(&root);
        let mut handles = Vec::new();
        for i in 0..8u64 {
            let dir = root.clone();
            handles.push(std::thread::spawn(move || {
                persist_cluster_term(&dir, 10 + i);
            }));
            let dir = root.clone();
            handles.push(std::thread::spawn(move || {
                persist_vote(
                    &dir,
                    &VoteState {
                        term: 27,
                        voted_for: Some("node-7".to_string()),
                    },
                );
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        persist_cluster_term(&root, 17);
        assert_eq!(persisted_term(&root), 17);
        let vote = persisted_vote(&root);
        assert_eq!(vote.term, 27);
        assert_eq!(vote.voted_for.as_deref(), Some("node-7"));
        assert_eq!(persisted_node_id(&root), node_id);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rendezvous_owner_is_stable_and_deterministic() {
        let members = ["node-a", "node-b", "node-c"];
        let owner = rendezvous_owner(&members, "/live/cam").expect("owner");
        assert_eq!(owner, rendezvous_owner(&members, "/live/cam").unwrap());
        assert!(members.contains(&owner));
        // Removing a non-owner member does not change ownership.
        let non_owner = members.iter().find(|id| **id != owner).unwrap();
        let shrunk: Vec<&str> = members
            .iter()
            .copied()
            .filter(|id| id != non_owner)
            .collect();
        assert_eq!(rendezvous_owner(&shrunk, "/live/cam"), Some(owner));
        // Removing the owner reassigns to the best remaining member.
        let ownerless: Vec<&str> = members.iter().copied().filter(|id| *id != owner).collect();
        let new_owner = rendezvous_owner(&ownerless, "/live/cam").unwrap();
        assert_ne!(new_owner, owner);
        assert!(ownerless.contains(&new_owner));
        assert!(rendezvous_owner(&[], "/live/cam").is_none());
    }
}

#[cfg(test)]
mod probe_http_tests {
    use super::*;

    #[tokio::test]
    async fn probe_peer_parses_real_http_response() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(String::new()));
        let captured_in_task = captured.clone();
        let server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf).await;
                if let Ok(text) = std::str::from_utf8(&buf) {
                    *captured_in_task
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = text.to_string();
                }
                let body = "{\"active\":true,\"mounts\":1,\"mount_list\":[\"/live/a\"],\"config_digest\":\"deadbeef\",\"epoch\":7,\"node_id\":\"node-9\",\"rtsp_port\":8554,\"sessions_active\":4,\"version\":1,\"members\":[\"http://10.0.0.5:13080\"]}";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });
        let status = probe_peer(
            &format!("http://{addr}"),
            Duration::from_secs(2),
            Some("secret-token"),
            None,
        )
        .await
        .expect("probe parses response");
        assert!(
            captured
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains("X-Rtflow-Heartbeat-Token: secret-token")
        );
        assert!(status.active);
        assert_eq!(status.mounts, vec!["/live/a".to_string()]);
        assert_eq!(status.digest.as_deref(), Some("deadbeef"));
        assert_eq!(status.epoch, 7);
        assert_eq!(status.node_id.as_deref(), Some("node-9"));
        assert_eq!(status.rtsp_port, 8554);
        assert_eq!(status.sessions_active, 4);
        assert_eq!(status.version, 1);
        assert_eq!(status.members, vec!["http://10.0.0.5:13080".to_string()]);
        server.abort();
        let gone = probe_peer(
            &format!("http://{addr}"),
            Duration::from_millis(300),
            None,
            None,
        )
        .await;
        assert!(gone.is_none());
    }
    #[test]
    fn probe_vote_parses_granted_response() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"granted\":true,\"term\":7,\"voter\":\"node-9\"}";
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let (voter, granted, voter_term) = probe_vote(
            &format!("http://{addr}"),
            7,
            "node-100",
            Some("secret-token"),
            Duration::from_secs(2),
        );
        assert!(granted);
        assert_eq!(voter, "node-9");
        assert_eq!(voter_term, 7);
        let _ = server.join();
    }
}
