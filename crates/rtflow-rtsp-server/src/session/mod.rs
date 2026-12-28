//! Per-connection RTSP state machine and media task ownership.
use super::vod_runtime::{VodPlayback, VodPlaybackParams, spawn_vod_playback};
use super::{
    ConnectionPhase, State,
    proxy_runtime::start_proxy_if_idle,
    tasks::{
        MediaCrypto, SenderInput, spawn_interleaved_sender_from, spawn_udp_receiver,
        spawn_udp_sender_from,
    },
};
use rtflow_core::{
    error::{Error, Result},
    identity::MountId,
    observe::{FrameworkEvent, SecurityEvent, SessionEvent, emit},
};
use rtflow_media::MediaDescription;
use rtflow_mount::{Mount, MountConfig, NackRequest};
use rtflow_rtcp::{Packet as RtcpPacket, RtcpSession};
use rtflow_rtp::{Depacketizer, RtpPacket};
use rtflow_rtsp::range::{NptPosition, NptRange};
use rtflow_rtsp::transport::{TransportSpec, UdpPair};
use rtflow_rtsp::{self as rtsp, Message, Method, Response, sdp};
use rtflow_rtsp_framing::{ConnectionFramer, InboundFrame};
use rtflow_runtime::io::ControlConnection;
use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU16, AtomicU64, Ordering},
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Mutex, Notify},
};

/// 慢速攻击（slowloris）防护：半截 RTSP 请求最多挂这么久。
const PARTIAL_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

mod announce;
mod frames;
mod gate;
mod helpers;
mod pause;
mod play;
mod record;
mod setup;
mod teardown;

use self::announce::handle_announce;
use self::frames::{handle_incoming_interleaved, send_interleaved_receiver_reports};
use self::gate::gate_request;
use self::helpers::*;
use self::pause::handle_pause;
use self::play::handle_play;
use self::record::handle_record;
use self::setup::handle_setup;
use self::teardown::handle_teardown;
use crate::timed_writer::TimedWriter;

/// Generate an unguessable wire-level session identifier (RFC 2326 §3.4).
fn new_session_token() -> String {
    static FALLBACK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // RNG failure must not panic a live RTSP connection: mix the clock
        // and a process-local counter as a best-effort fallback.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .to_le_bytes();
        bytes[..16].copy_from_slice(&now[..16]);
        let counter = FALLBACK.fetch_add(1, Ordering::Relaxed);
        for (slot, byte) in bytes[..8].iter_mut().zip(counter.to_le_bytes()) {
            *slot ^= byte;
        }
    }
    let mut out = String::with_capacity(32);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Per-track sender identity, created on the first SETUP for that track.
///
/// Both values appear in the control plane before any media flows: the SETUP
/// response advertises the SSRC (`ssrc=`) and RTP-Info reports the sequence
/// the sender is about to use. Creating them here — instead of inside the
/// sender task at PLAY — keeps the advertised values identical to the wire.
/// The SSRC itself comes from the mount (already advertised by DESCRIBE);
/// only the sequence is freshly random per session (RFC 3550 §5.1).
#[derive(Clone)]
struct TrackRuntime {
    sequence: Arc<AtomicU16>,
    ssrc: u32,
}

impl TrackRuntime {
    /// `ssrc` comes from the mount (`Mount::ssrc_for`), not from a fresh
    /// random draw: the DESCRIBE SDP advertised it (`a=ssrc`, RFC 5576), the
    /// SETUP response echoes it and the sender writes it into every RTP
    /// header, so it must not change between those steps.
    fn new(ssrc: u32) -> Self {
        Self {
            sequence: Arc::new(AtomicU16::new(crate::tasks::random_sequence())),
            ssrc,
        }
    }
}

pub(super) async fn serve_connection(
    stream: ControlConnection,
    peer: SocketAddr,
    state: Arc<State>,
) -> Result<()> {
    let local_addr = stream.local_addr();
    #[cfg(feature = "tls")]
    let scheme = if state.config.tls.is_some() {
        "rtsps"
    } else {
        "rtsp"
    };
    #[cfg(not(feature = "tls"))]
    let scheme = "rtsp";
    let (mut reader, write_half) = tokio::io::split(stream);
    let writer = Arc::new(Mutex::new(TimedWriter::new(write_half)));
    let mut framer = ConnectionFramer::new(
        state.config.max_rtsp_header_bytes,
        state.config.max_rtsp_body_bytes,
        state.config.resource_limits.max_interleaved_frame_bytes,
    );
    let mut scratch = [0u8; 4096];
    let mut setups: Vec<(
        Arc<Mount>,
        UdpPair,
        SocketAddr,
        SocketAddr,
        rtflow_media::TrackDescription,
    )> = Vec::new();
    let mut resources = ConnectionResources::default();
    let mut interleaved: Vec<(Arc<Mount>, u8, u8, rtflow_media::TrackDescription)> = Vec::new();
    let mut multicast_tracks: Vec<(Arc<Mount>, rtflow_media::TrackDescription)> = Vec::new();
    let mut interleaved_crypto: HashMap<u8, MediaCrypto> = HashMap::new();
    let session_id = new_session_token();
    let mut phase = ConnectionPhase::Init;
    let mut has_announced = false;
    // 连接级认证：本连接有一次认证通过后，后续请求免认证（RTSP 会话绑定连接）
    let mut authed_grants: std::collections::HashSet<(rtflow_rtsp::auth::AccessRole, String)> =
        std::collections::HashSet::new();
    let mut selected_mount: Option<String> = None;
    let mut interleaved_depacketizers: HashMap<u8, Depacketizer> = HashMap::new();
    let mut interleaved_ssrcs: HashMap<u8, u32> = HashMap::new();
    let mut interleaved_rtcp_sessions: HashMap<u8, RtcpSession> = HashMap::new();
    let mut vod_cursor = std::time::Duration::ZERO;
    let vod_end = Arc::new(Notify::new());
    let mut rtp_tracks: HashMap<u8, TrackRuntime> = HashMap::new();
    let mut rtcp_tick = tokio::time::interval(state.config.rtcp_report_interval);
    rtcp_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    rtcp_tick.tick().await;
    let mut last_activity = tokio::time::Instant::now();
    // Session header advertises `timeout=60`; keep the same 5 s grace as the
    // C implementation (RTSP_KEEPALIVE_MS=65 s). VLC sends GET_PARAMETER just
    // before the advertised timeout, and a strict 60 s read deadline can close
    // a healthy session before that keep-alive reaches us.
    let control_timeout = state
        .config
        .session_timeout
        .checked_add(std::time::Duration::from_secs(5))
        .unwrap_or(state.config.session_timeout);
    let mut partial_since: Option<tokio::time::Instant> = None;
    let publisher_activity = Arc::new(AtomicU64::new(epoch_millis()));
    let mut publisher_activity_mark = tokio::time::Instant::now();
    let mut version_checked = false;
    let mut teardown_requested = false;
    let outcome: Result<()> = async {
    loop {
        // 半截请求（有字节但凑不出完整帧）超过 10 秒没有进展就断开：
        // 否则客户端每个字节挤一次就能永久占住会话与 peer 名额。
        if framer.pending_bytes() > 0 {
            let started = *partial_since.get_or_insert_with(tokio::time::Instant::now);
            if started.elapsed() >= PARTIAL_REQUEST_TIMEOUT {
                tracing::warn!(
                    peer = %peer,
                    pending = framer.pending_bytes(),
                    "RTSP 请求不完整（10 秒无进展），断开"
                );
                break;
            }
        } else {
            partial_since = None;
        }
        let mount_cancel = if phase == ConnectionPhase::Recording {
            resources
                .claims
                .first()
                .map(|mount| mount.cancel.clone())
                .or_else(|| {
                    resources
                        .dynamic_mounts
                        .first()
                        .map(|handle| handle.mount().cancel_token())
                })
        } else {
            None
        };
        let n = if phase == ConnectionPhase::Recording {
            tokio::select! {
                _ = state.cancel.cancelled() => break,
                _ = async {
                    match &mount_cancel {
                        Some(token) => token.cancelled().await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    tracing::debug!("RTSP publisher mount removed");
                    break;
                }
                _ = rtcp_tick.tick() => {
                    // The RTCP tick must not keep a stalled publisher's
                    // control connection alive forever.
                    let timeout_ms = state.config.session_timeout.as_millis() as u64;
                    let publisher_idle =
                        epoch_millis().saturating_sub(publisher_activity.load(Ordering::Relaxed))
                            >= timeout_ms;
                    if last_activity.elapsed() >= state.config.session_timeout && publisher_idle {
                        break;
                    }
                    send_interleaved_receiver_reports(
                        &interleaved,
                        &mut interleaved_rtcp_sessions,
                        &mut interleaved_crypto,
                        &writer,
                    ).await?;
                    continue;
                }
                result = tokio::time::timeout(control_timeout, reader.read(&mut scratch)) => result.map_err(|_| Error::Closed)??,
            }
        } else {
            tokio::select! {
                _ = state.cancel.cancelled() => break,
                result = tokio::time::timeout(control_timeout, reader.read(&mut scratch)) => result.map_err(|_| Error::Closed)??,
            }
        };
        if n == 0 {
            break;
        }
        last_activity = tokio::time::Instant::now();
        // The publisher watchdog is fine with 100ms resolution; avoid a
        // SystemTime clock read on every interleaved media frame.
        if publisher_activity_mark.elapsed() >= tokio::time::Duration::from_millis(100) {
            publisher_activity.store(epoch_millis(), Ordering::Relaxed);
            publisher_activity_mark = tokio::time::Instant::now();
        }
        framer.push(scratch.get(..n).unwrap_or(&[]));
        // RTSP/2.0 clients get 505 instead of a parse error and a dropped
        // connection (RFC 2326 §12.36). Peek through the framer so a first
        // line split across socket reads is still recognized.
        if !version_checked && let Some(version) = framer.peek_version() {
            version_checked = true;
            if version != "RTSP/1.0" {
                writer
                    .lock()
                    .await
                    .write_all(&rtsp::encode_response(&simple_response(
                        505,
                        "RTSP Version Not Supported",
                        String::new(),
                    )))
                    .await?;
                break;
            }
        }
        loop {
            let frame = match framer.next_frame() {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(error) => {
                    // A malformed request line (`GARBAGE\r\n\r\n`) used to
                    // close the connection without a word. RFC 2326 clients
                    // expect a status line, and the C implementation answers
                    // 501 for the same input; reply 400 and close, because
                    // after a framing failure the byte stream cannot be
                    // trusted any more.
                    tracing::debug!(
                        session = %session_id,
                        %error,
                        "RTSP request parse error"
                    );
                    let _ = writer
                        .lock()
                        .await
                        .write_all(&rtsp::encode_response(&simple_response(
                            400,
                            "Bad Request",
                            String::new(),
                        )))
                        .await;
                    return Ok(());
                }
            };
            let msg = match frame {
                InboundFrame::Rtsp(message) => message,
                InboundFrame::Interleaved(frame) => {
                    handle_incoming_interleaved(
                        frame,
                        phase,
                        &interleaved,
                        &mut interleaved_depacketizers,
                        &mut interleaved_ssrcs,
                        &mut interleaved_crypto,
                        &mut interleaved_rtcp_sessions,
                        state.config.rtcp_report_interval,
                    )
                    .await?;
                    continue;
                }
                _ => continue,
            };
            let Message::Request(req) = msg else {
                return Err(Error::Rtsp("client sent response".into()));
            };
            tracing::debug!(
                session = %session_id,
                method = ?req.method,
                uri = %req.uri.split('?').next().unwrap_or(&req.uri),
                "RTSP request"
            );
            let Some(cseq) = req
                .headers
                .get("cseq")
                .filter(|value| value.parse::<u32>().is_ok())
                .cloned()
            else {
                writer
                    .lock()
                    .await
                    .write_all(&rtsp::encode_response(&simple_response(
                        400,
                        "Bad Request",
                        String::new(),
                    )))
                    .await?;
                continue;
            };
            if !gate_request(
                &req,
                peer,
                &state,
                &writer,
                &session_id,
                phase,
                has_announced,
                &mut authed_grants,
                cseq.clone(),
            )
            .await?
            {
                continue;
            }
            if req.method == Method::Announce {
                handle_announce(
                    &req,
                    &state,
                    &writer,
                    &mut has_announced,
                    &mut resources,
                    cseq.clone(),
                )
                .await?;
                continue;
            }
            if req.method == Method::Setup {
                handle_setup(
                    &req,
                    &state,
                    &writer,
                    &session_id,
                    peer,
                    cseq.clone(),
                    &mut setups,
                    &mut interleaved,
                    &mut selected_mount,
                    &mut multicast_tracks,
                    &mut interleaved_crypto,
                    &mut rtp_tracks,
                    &mut phase,
                )
                .await?;
            } else if req.method == Method::Play {
                handle_play(
                    &req,
                    &state,
                    &writer,
                    &session_id,
                    cseq.clone(),
                    &setups,
                    &interleaved,
                    &multicast_tracks,
                    &mut resources,
                    &mut rtp_tracks,
                    &mut vod_cursor,
                    &mut phase,
                    &vod_end,
                )
                .await?;
            } else if req.method == Method::Record {
                handle_record(
                    &req,
                    &state,
                    &writer,
                    &session_id,
                    cseq.clone(),
                    &setups,
                    &interleaved,
                    &mut resources,
                    &mut interleaved_depacketizers,
                    &mut interleaved_ssrcs,
                    &mut vod_cursor,
                    &mut phase,
                    &publisher_activity,
                )
                .await?;
            } else if req.method == Method::Pause {
                handle_pause(
                    &writer,
                    cseq.clone(),
                    &mut resources,
                    &mut interleaved_depacketizers,
                    &mut vod_cursor,
                    &mut phase,
                )
                .await?;
            } else if req.method == Method::Teardown {
                // Recorded before the handler runs: the client did send
                // TEARDOWN even if writing the 200 OK fails because it closed
                // the socket immediately afterwards.
                teardown_requested = true;
                handle_teardown(
                    &writer,
                    &session_id,
                    peer,
                    cseq,
                    &mut resources,
                    &mut interleaved_depacketizers,
                )
                .await?;
                return Ok(());
            } else {
                let response = handle_request(req, &state, local_addr, scheme).await;
                writer
                    .lock()
                    .await
                    .write_all(&rtsp::encode_response(&response))
                    .await?;
            }
        }
        }
        Ok(())
    }
    .await;

    // Release the session's resources on every path (TEARDOWN, peer hang-up,
    // protocol error): a dropped connection must not leak mounted senders,
    // publisher claims, dynamic mounts or the unique-client counter.
    let played = !resources.played_mounts.is_empty();
    let elapsed_ms = resources.started.elapsed().as_millis() as u64;
    cleanup_session(&state, peer, &mut resources).await;

    match outcome {
        Ok(()) => {
            // A TEARDOWN already logged the end of the session at INFO.
            if played && !teardown_requested {
                tracing::info!(
                    session = %session_id,
                    %peer,
                    elapsed_ms,
                    reason = "peer-closed",
                    "RTSP session closed"
                );
            } else {
                tracing::debug!(session = %session_id, %peer, elapsed_ms, "RTSP session closed");
            }
            Ok(())
        }
        // A peer that closes the connection without TEARDOWN, or an idle
        // session, is a normal end (RFC 2326 clients do this constantly) — not
        // a failure that should reach the supervisor as an error.
        Err(error) if is_graceful_close(&error) => {
            let reason = close_reason(&error);
            // The TEARDOWN log already reported this session's end; only log
            // again when the client did not ask for one.
            if played && !teardown_requested {
                tracing::info!(
                    session = %session_id,
                    %peer,
                    elapsed_ms,
                    reason,
                    "RTSP session closed"
                );
            } else {
                tracing::debug!(
                    session = %session_id,
                    %peer,
                    elapsed_ms,
                    reason,
                    "RTSP session closed"
                );
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Human-readable close reason for a graceful end.
fn close_reason(error: &Error) -> &'static str {
    match error {
        Error::Closed => "idle-timeout",
        Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => "timeout",
        _ => "peer-closed",
    }
}

/// True when an error only means "the peer went away" (or the session went
/// idle), which ends a session normally.
fn is_graceful_close(error: &Error) -> bool {
    match error {
        Error::Closed => true,
        Error::Io(io) => matches!(
            io.kind(),
            std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::NotConnected
        ),
        _ => false,
    }
}

fn epoch_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Release session resources and remove idle dynamic publisher mounts.
async fn cleanup_session(
    state: &Arc<State>,
    peer: SocketAddr,
    resources: &mut ConnectionResources,
) {
    // Report playback ends before releasing the mounts, so the hook sees the
    // same path the PLAY used.
    for mount in &resources.played_mounts {
        emit(
            &state.config.event_sink,
            FrameworkEvent::Session(SessionEvent::PlaybackStopped {
                peer,
                mount: mount.id.clone(),
                elapsed: resources.started.elapsed(),
            }),
        );
    }
    resources.cleanup();
    for handle in resources.dynamic_mounts.drain(..) {
        // Aborted receive tasks release their publisher lease asynchronously;
        // wait for the mount notification instead of polling every 10ms.
        let deadline = tokio::time::Instant::now()
            .checked_add(tokio::time::Duration::from_millis(500))
            .unwrap_or_else(tokio::time::Instant::now);
        while handle.snapshot().publisher_connected {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                break;
            }
            let notified = handle.mount().publishers_notify.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            if !handle.snapshot().publisher_connected {
                break;
            }
            let _ = tokio::time::timeout(left, notified).await;
        }
        let snapshot = handle.snapshot();
        if !snapshot.publisher_connected
            && snapshot.subscriber_count == 0
            && snapshot.broadcast_receivers == 0
            && state.mounts.unregister(handle.path.as_str()).is_some()
        {
            emit(
                &state.config.event_sink,
                FrameworkEvent::Mount(rtflow_core::observe::MountEvent::Unregistered {
                    id: MountId::from(handle.path.as_str()),
                }),
            );
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_disconnects_are_graceful() {
        for kind in [
            std::io::ErrorKind::BrokenPipe,
            std::io::ErrorKind::ConnectionReset,
            std::io::ErrorKind::ConnectionAborted,
            std::io::ErrorKind::UnexpectedEof,
            std::io::ErrorKind::TimedOut,
        ] {
            assert!(
                is_graceful_close(&Error::Io(std::io::Error::from(kind))),
                "{kind:?} must end the session normally"
            );
        }
        assert!(is_graceful_close(&Error::Closed));
        assert!(!is_graceful_close(&Error::Rtsp(
            "client sent response".into()
        )));
    }
}
