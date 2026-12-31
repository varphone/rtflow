//! HA cluster admin endpoints: status snapshot and manual
//! switchover (promote/demote). Registered only when [ha] is
//! enabled; every route sits behind the admin authorization of
//! api_json/api_write.
use super::*;
use std::time::Duration;

pub(super) async fn register(http: &HttpServer, state: Arc<ApiState>) {
    if !state.config.ha.enabled {
        // Always answer status so the console can show a clear
        // "HA disabled" state instead of an api_not_found error.
        http.add_route(
            Method::Get,
            &state.admin_path("/ha/status"),
            api_json(state.clone(), |state, _req| async move {
                Ok(json!({
                    "ha_enabled": false,
                    "ha_role": "disabled",
                    "mode": "disabled",
                    "node_id": state.config.ha.node_id.clone().unwrap_or_default(),
                    "publish_active": state.mounts.publish_active(),
                    "heartbeat_version": rtflow::ha::HEARTBEAT_VERSION,
                    "term": 0,
                    "quorum": state.config.ha.quorum,
                    "members": [],
                }))
            }),
        )
        .await;
        return;
    }
    http.add_route(
        Method::Get,
        &state.admin_path("/ha/status"),
        api_json(state.clone(), |state, _req| async move {
            let members: Vec<serde_json::Value> =
                state.ha_cluster.as_ref().map_or_else(Vec::new, |cluster| {
                    let mut nodes = cluster.alive(Duration::from_secs(30));
                    nodes.sort_by(|a, b| a.node_id.cmp(&b.node_id));
                    nodes
                        .into_iter()
                        .map(|node| {
                            json!({
                                "node_id": node.node_id,
                                "base_url": node.base_url,
                                "host": node.host,
                                "active": node.status.active,
                                "rtsp_port": node.status.rtsp_port,
                                "sessions_active": node.status.sessions_active,
                                "version": node.status.version,
                                "term": node.status.term,
                                "epoch": node.status.epoch,
                                "last_seen_secs_ago": node.last_seen.elapsed().as_secs(),
                                "mounts": node.status.mounts,
                            })
                        })
                        .collect()
                });
            let node_id = state.ha_identity.as_ref().map_or_else(
                || state.config.ha.node_id.clone(),
                |(_, id)| Some(id.clone()),
            );
            Ok(json!({
                "ha_enabled": true,
                "ha_role": state.config.ha.role,
                "mode": if state.config.ha.sharded() {
                    "sharded"
                } else {
                    "primary-standby"
                },
                "node_id": node_id,
                "publish_active": state.mounts.publish_active(),
                "heartbeat_version": rtflow::ha::HEARTBEAT_VERSION,
                "term": state
                    .ha_term
                    .as_ref()
                    .map_or(0, |term| term.load(std::sync::atomic::Ordering::Relaxed)),
                "quorum": state.config.ha.quorum,
                "members": members,
            }))
        }),
    )
    .await;
    // Manual switchover, step 1 of 2: demote the old active node
    // first (its watchdog would otherwise demote this node again if
    // the peer still wins the (epoch, node_id) tie-break), then
    // promote the new one. Demotion schedules the same 10s publisher
    // drain the watchdog uses.
    http.add_route(
        Method::Post,
        &state.admin_path("/ha/promote"),
        api_write(state.clone(), |state, _req| async move {
            // Safety gate: refuse to promote over a higher-order
            // active peer (demote that peer first). A lower-order
            // active peer is legitimately outranked and allowed.
            if state.config.ha.sharded() {
                return Err((409, "sharded mode: promotion is not applicable".to_string()));
            }
            let own_term = state
                .ha_term
                .as_ref()
                .map_or(0, |term| term.load(std::sync::atomic::Ordering::Relaxed));
            if let (Some(cluster), Some((epoch, node_id))) = (&state.ha_cluster, &state.ha_identity)
            {
                let blocker = cluster
                    .alive(Duration::from_secs(30))
                    .into_iter()
                    .find(|peer| {
                        peer.status.active
                            && (peer.status.term, peer.status.epoch, &peer.node_id)
                                > (own_term, *epoch, node_id)
                    });
                if let Some(peer) = blocker {
                    return Err((
                        409,
                        format!(
                            "higher-order peer {} is active; demote it first",
                            peer.node_id
                        ),
                    ));
                }
            }
            state.mounts.set_publish_active(true);
            audit(&state, AuditEvent::new("ha.promote", "ok"));
            tracing::warn!("HA switchover: promoted by admin API");
            Ok(json!({
                "publish_active": true,
                "ha_role": state.config.ha.role,
            }))
        }),
    )
    .await;
    http.add_route(
        Method::Post,
        &state.admin_path("/ha/demote"),
        api_write(state.clone(), |state, _req| async move {
            if state.config.ha.sharded() {
                return Err((409, "sharded mode: demotion is not applicable".to_string()));
            }
            state.mounts.set_publish_active(false);
            let drain_mounts = state.mounts.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let drained = drain_mounts.drain_publishers();
                if drained > 0 {
                    tracing::warn!(
                        drained,
                        "HA switchover demote drain: cancelled publisher mounts"
                    );
                }
            });
            audit(&state, AuditEvent::new("ha.demote", "ok"));
            tracing::warn!("HA switchover: demoted by admin API (publisher drain in 10s)");
            Ok(json!({
                "publish_active": false,
                "ha_role": state.config.ha.role,
            }))
        }),
    )
    .await;
}
