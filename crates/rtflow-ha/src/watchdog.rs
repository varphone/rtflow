use super::*;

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
pub(crate) fn peer_beats(
    peer: &PeerStatus,
    own_term: u64,
    own_epoch: u64,
    own_node_id: &str,
) -> bool {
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

pub(crate) struct LoopParams {
    pub(crate) mounts: Arc<MountRegistry>,
    pub(crate) interval: Duration,
    pub(crate) failover_timeout: Duration,
    pub(crate) counters: Arc<MetricsRegistry>,
    pub(crate) own_digest: String,
    pub(crate) own_epoch: u64,
    pub(crate) own_node_id: String,
    pub(crate) quorum: Option<bool>,
    pub(crate) members: Arc<Mutex<Vec<String>>>,
    pub(crate) term: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) vote: Arc<Mutex<VoteState>>,
    pub(crate) vote_transport: VoteTransport,
    pub(crate) state_dir: std::path::PathBuf,
    pub(crate) sharded: bool,
}

pub(crate) fn demote_self(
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
pub(crate) fn learn_members(members: &Arc<Mutex<Vec<String>>>, alive: &[&PeerStatus]) {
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

pub(crate) async fn watch_loop<F, Fut>(mut probe: F, params: LoopParams)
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

pub(crate) fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = file.read_exact(&mut buf);
    }
    buf
}

pub(crate) fn probe_vote(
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

pub(crate) async fn probe_peer(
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

mod parse;
pub(crate) use parse::*;
