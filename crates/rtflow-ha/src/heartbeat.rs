use super::*;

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

pub(crate) fn json_escape(value: &str, out: &mut String) {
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
