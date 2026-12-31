//! RTMP session state machine.
//!
//! Handles a single RTMP connection through its lifecycle:
//! Handshake -> Command (connect/createStream) -> Publish or Play.
mod description;
mod writer;

pub(crate) use writer::{RTMP_WRITER_BYTE_BUDGET, RtmpWriterHandle};
mod publish_auth;
mod state;
pub use publish_auth::{AsyncPublishAuthenticator, PublishAuthenticator, StreamKeyAuthenticator};
pub use state::RtmpSessionConfig;

use super::chunk::{
    Dechunker, MessageType, RtmpMessage, set_chunk_size_message, set_peer_bandwidth_message,
    user_control_message, window_ack_size_message,
};
use super::command::{self, RtmpCommand};
use super::flv::{self, AudioData, VideoData};
use super::handshake;
mod authz;
use bytes::Bytes;
#[cfg(feature = "metrics")]
use state::RtmpSessionMetrics;
use state::{SessionState, expand_aggregate, publish_frame, publish_g711};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use rtflow_core::error::{Error, Result};
use rtflow_media::{AccessUnit, Codec, MediaDescription, MediaKind};
use rtflow_mount::{MountConfig, MountHandle, MountRegistry};

/// Session state.
///
/// Fields not read yet belong to the experimental RTMP session machine
/// (publish/play wiring is partially implemented); kept so the shape is
/// complete for the remaining work.
#[allow(dead_code)]
pub async fn serve_rtmp_session<S>(
    mut stream: S,
    peer: Option<std::net::SocketAddr>,
    mounts: Arc<MountRegistry>,
    config: RtmpSessionConfig,
    cancel: CancellationToken,
    #[cfg(feature = "metrics")] metrics: Option<Arc<rtflow_core::metrics::MetricsRegistry>>,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    debug!(?peer, "RTMP: new connection");

    // Handshake with a hard timeout so idle peers cannot hold a
    // connection slot forever (the accept loop is connection-bounded).
    let handshake_timeout = Duration::from_secs(10);
    if let Err(e) =
        tokio::time::timeout(handshake_timeout, handshake::server_handshake(&mut stream)).await
    {
        debug!(?peer, "RTMP: handshake timed out or failed: {e}");
        return Err(Error::Rtmp(format!("handshake failed: {e}")));
    }
    debug!(?peer, "RTMP: handshake complete");

    // Split the stream: read half stays here, write half goes to writer task
    let (mut read_half, write_half) = tokio::io::split(stream);

    // Channel for outgoing messages (command responses + media frames)
    let (tx_raw, rx) = mpsc::channel::<RtmpMessage>(256);
    let writer_permits = Arc::new(tokio::sync::Semaphore::new(RTMP_WRITER_BYTE_BUDGET));
    let tx = RtmpWriterHandle {
        tx: tx_raw,
        permits: writer_permits.clone(),
        cancel: cancel.clone(),
    };
    let writer_permits_task = writer_permits.clone();
    let writer_cancel = cancel.clone();
    let (writer_task, mut writer_done_rx) = writer::spawn_writer(
        write_half,
        config.chunk_size,
        config.write_timeout,
        rx,
        writer_cancel,
        writer_permits_task,
    );
    let mut dechunker = Dechunker::new();
    let mut state = SessionState::Init;
    #[cfg(feature = "metrics")]
    let mut active_metrics: Option<RtmpSessionMetrics> = None;
    let mut msg_stream_id: u32 = 1;
    let mut read_buf = vec![0u8; 8192];
    let mut subscriber_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut bytes_received: u64 = 0;
    let mut last_ack_sent: u64 = 0;
    let idle_timeout = Duration::from_secs(30);

    loop {
        let mount_cancel = match &state {
            SessionState::Publishing { mount_handle, .. }
            | SessionState::Playing { mount_handle, .. } => {
                Some(mount_handle.mount().cancel_token())
            }
            _ => None,
        };
        tokio::select! {
            _ = cancel.cancelled() => {
                debug!(?peer, "RTMP: server shutdown");
                break;
            }
            _ = async {
                match &mount_cancel {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                debug!(?peer, "RTMP: mount removed");
                break;
            }
            _ = &mut writer_done_rx => {
                debug!(?peer, "RTMP: writer stopped");
                break;
            }
            result = async {
                if matches!(state, SessionState::Playing { .. }) {
                    // Playing clients send no data (ACKs only above 2.5MB),
                    // so an idle timeout would disconnect every low-bitrate
                    // stream.
                    read_half.read(&mut read_buf).await
                } else {
                    match tokio::time::timeout(idle_timeout, read_half.read(&mut read_buf)).await {
                        Ok(result) => result,
                        Err(_) => Err(tokio::io::Error::new(
                            tokio::io::ErrorKind::TimedOut,
                            "idle",
                        )),
                    }
                }
            } => {
                let n = match result {
                    Err(e) if e.kind() == tokio::io::ErrorKind::TimedOut => {
                        debug!(?peer, "RTMP: idle timeout");
                        break;
                    }
                    Err(e) => {
                        debug!(?peer, "RTMP: read error: {e}");
                        break;
                    }
                    Ok(0) => {
                        debug!(?peer, "RTMP: connection closed by peer");
                        break;
                    }
                    Ok(n) => n,
                };
                bytes_received = bytes_received.saturating_add(n as u64);
                dechunker.feed(read_buf.get(..n).unwrap_or(&[]));
                if dechunker.overflowed() {
                    debug!(?peer, "RTMP: dechunker overflow, dropping connection");
                    break;
                }

                // Send ACK if we've received enough data
                if bytes_received.saturating_sub(last_ack_sent) >= config.window_ack_size as u64 {
                    last_ack_sent = bytes_received;
                    let mut ack_payload = bytes::BytesMut::with_capacity(4);
                    ack_payload.extend_from_slice(&(bytes_received as u32).to_be_bytes());
                    let _ = tx.send(RtmpMessage {
                        chunk_stream_id: 2,
                        timestamp: 0,
                        msg_type: MessageType::Acknowledgement as u8,
                        msg_stream_id: 0,
                        payload: ack_payload.freeze(),
                    }).await;
                }
            }
        }

        // Process all complete messages, expanding RTMP Aggregate payloads.
        let messages = dechunker.poll_messages();
        let mut expanded = Vec::new();
        for msg in messages {
            expanded.extend(expand_aggregate(msg));
        }
        let mut overloaded = false;
        for msg in expanded {
            // Handle protocol control messages
            if msg.msg_type == MessageType::Abort as u8 {
                if msg.payload.len() >= 4 {
                    let chunk_stream_id = u32::from_be_bytes([
                        msg.payload.first().copied().unwrap_or(0),
                        msg.payload.get(1).copied().unwrap_or(0),
                        msg.payload.get(2).copied().unwrap_or(0),
                        msg.payload.get(3).copied().unwrap_or(0),
                    ]);
                    dechunker.abort_stream(chunk_stream_id);
                }
                continue;
            }
            if msg.msg_type == MessageType::SetChunkSize as u8 {
                if msg.payload.len() >= 4 {
                    let size = u32::from_be_bytes([
                        msg.payload.first().copied().unwrap_or(0),
                        msg.payload.get(1).copied().unwrap_or(0),
                        msg.payload.get(2).copied().unwrap_or(0),
                        msg.payload.get(3).copied().unwrap_or(0),
                    ]) & 0x7FFF_FFFF;
                    dechunker.set_chunk_size(size);
                    debug!(?peer, "RTMP: peer chunk size = {size}");
                }
                continue;
            }

            if msg.msg_type == MessageType::WindowAckSize as u8
                || msg.msg_type == MessageType::Acknowledgement as u8
            {
                continue;
            }

            match msg.msg_type {
                t if t == MessageType::CommandAmf0 as u8 || t == MessageType::CommandAmf3 as u8 => {
                    let payload: &[u8] =
                        if t == MessageType::CommandAmf3 as u8 && !msg.payload.is_empty() {
                            msg.payload.get(1..).unwrap_or(&[])
                        } else {
                            &msg.payload
                        };

                    if let Some(cmd) = RtmpCommand::parse(payload) {
                        let response = handle_command(
                            &cmd,
                            &mut state,
                            &mounts,
                            &config,
                            &mut msg_stream_id,
                            &tx,
                            &mut subscriber_task,
                            &cancel,
                            peer,
                        )
                        .await;

                        if let Some(response_msgs) = response {
                            for resp in response_msgs {
                                if tx.send(resp).await.is_err() {
                                    return Ok(());
                                }
                            }
                        }
                    }
                }
                t if t == MessageType::Video as u8 => {
                    if media::handle_video_message(&msg, &mut state) {
                        overloaded = true;
                        break;
                    }
                }
                t if t == MessageType::Audio as u8 => {
                    if media::handle_audio_message(&msg, &mut state) {
                        overloaded = true;
                        break;
                    }
                }
                t if t == MessageType::DataAmf0 as u8 || t == MessageType::DataAmf3 as u8 => {
                    let payload: &[u8] =
                        if t == MessageType::DataAmf3 as u8 && !msg.payload.is_empty() {
                            msg.payload.get(1..).unwrap_or(&[])
                        } else {
                            &msg.payload
                        };
                    if let Some(RtmpCommand::MetaData {
                        data: Some(data), ..
                    }) = RtmpCommand::parse(payload)
                    {
                        commands::apply_metadata(&mut state, &data);
                    }
                }
                _ => {}
            }
        }
        #[cfg(feature = "metrics")]
        sync_active_metrics(&metrics, &state, &mut active_metrics);
        if overloaded {
            warn!("RTMP: publisher persistently overloaded, closing session");
            break;
        }
    }

    // Cleanup
    if let Some(task) = subscriber_task {
        task.abort();
    }
    drop(tx); // close channel so writer task exits
    let _ = writer_task.await;

    // If this session registered its own publisher mount and no other
    // publisher remains, unregister it so distinct stream paths do not
    // permanently consume registry slots.
    let registered_path = match &state {
        SessionState::Publishing {
            mount_handle,
            registered_here: true,
            ..
        } => Some(Arc::from(mount_handle.path.as_str())),
        _ => None,
    };
    drop(state); // releases the LocalPublisher
    if let Some(path) = registered_path
        && let Some(handle) = mounts.get_handle(&path)
        && handle
            .mount()
            .publishers
            .load(std::sync::atomic::Ordering::Acquire)
            == 0
    {
        mounts.unregister(&path);
        debug!(?peer, "RTMP: unregistered publisher mount {path}");
    }

    Ok(())
}

fn aac_audio_config(data: &[u8]) -> Option<(u32, u8)> {
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    let first = *data.first()?;
    let second = *data.get(1)?;
    let index = (((first & 0x07) as usize) << 1) | ((second as usize) >> 7);
    let rate = *RATES.get(index)?;
    let channels = (second >> 3) & 0x0F;
    Some((rate, channels.max(1)))
}

mod commands;
mod media;
#[cfg(test)]
mod tests;

#[cfg(feature = "metrics")]
fn sync_active_metrics(
    metrics: &Option<Arc<rtflow_core::metrics::MetricsRegistry>>,
    state: &SessionState,
    active: &mut Option<RtmpSessionMetrics>,
) {
    let desired = match state {
        SessionState::Publishing { .. } => Some(true),
        SessionState::Playing { .. } => Some(false),
        _ => None,
    };
    let current = active.as_ref().map(|guard| guard.is_publisher);
    if current != desired {
        *active = None; // drops the old guard, decrementing its counter
        *active = desired.map(|role| RtmpSessionMetrics::register(metrics.clone(), role));
    }
}

use commands::handle_command;
