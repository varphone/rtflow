use super::*;

/// TEARDOWN: release every resource owned by the session.
pub(super) async fn handle_teardown(
    writer: &ConnWriter,
    session_id: &str,
    peer: SocketAddr,
    cseq: String,
    resources: &mut ConnectionResources,
    depacketizers: &mut HashMap<u8, Depacketizer>,
) -> Result<()> {
    // Symmetric with "RTSP PLAY started": a session lifecycle event is logged
    // at INFO so an operator sees both ends of the same session.
    tracing::info!(
        session = %session_id,
        %peer,
        elapsed_ms = resources.started.elapsed().as_millis() as u64,
        udp_tracks = resources.senders.len(),
        publisher_claims = resources.claims.len(),
        "RTSP TEARDOWN"
    );
    release_recording_mounts(&mut resources.recording_mounts);
    release_remote_publishers(&mut resources.claims, true);
    depacketizers.clear();
    for task in resources.senders.drain(..) {
        task.abort();
        // Wait for the old sender to actually stop before a new
        // one starts, so the two never interleave on the wire.
        let _ = task.await;
    }
    writer
        .lock()
        .await
        .write_all(&rtsp::encode_response(&simple_response(200, "OK", cseq)))
        .await?;
    Ok(())
}
