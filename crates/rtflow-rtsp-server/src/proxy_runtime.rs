//! On-demand proxy task lifecycle owned by a server mount.
use rtflow_core::{
    error::{ErrorCode, Operation},
    observe::{FrameworkEvent, ProxyEvent, emit},
};
use rtflow_mount::continuity::{TimelineNormalizer, TrackCompatibility};
use rtflow_mount::upstream::{
    PolicySelector, ProxyState, UpstreamConfig, UpstreamEndpoint, UpstreamHealth, UpstreamSelector,
};
use rtflow_mount::{Mount, MountConfig};
use rtflow_rtsp_client::{
    ClientOptions, ConnectFailure, PlaySession, ReconnectConnector, RtspClient, SessionOutcome,
    run_reconnect_loop,
};
use rtflow_runtime::{TaskSpec, TaskSupervisor};

/// Window during which a freshly started proxy ignores the no-subscriber
/// grace, so a SETUP-phase warmup survives until the session issues PLAY.
const PROXY_WARMUP_HOLDOFF: std::time::Duration = std::time::Duration::from_secs(2);

/// Minimum spacing between forwarded keyframe requests per track. A burst of
/// viewers joining together must not turn into a PLI storm at the camera.
const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(300);
use rtflow_runtime::Clock;
use std::{
    collections::HashMap,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

/// Keep an on-demand proxy aware of subscribers from ANY protocol (RTSP,
/// HLS, HTTP-FLV). Protocol handlers only touch the shared broadcast bus, so
/// the server-side watcher is what actually starts the upstream pull.
pub(super) fn watch_proxy(
    mount: Arc<Mount>,
    server_cancel: CancellationToken,
    supervisor: TaskSupervisor,
    no_subscriber_grace: Duration,
    always: bool,
) {
    let task_name = format!("proxy-watch-{}", mount.id);
    supervisor.clone().spawn(
        TaskSpec::new(task_name, Operation::ProxyConnect),
        async move {
            let mut tick = tokio::time::interval(Duration::from_millis(250));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = server_cancel.cancelled() => return Ok(()),
                    _ = mount.cancel.cancelled() => return Ok(()),
                    _ = tick.tick() => {
                        if always || mount.frames.receiver_count() > 0 {
                            start_proxy_if_idle(
                                mount.clone(),
                                server_cancel.clone(),
                                supervisor.clone(),
                                no_subscriber_grace,
                                always,
                            );
                        }
                    }
                }
            }
        },
    );
}

pub(super) fn start_proxy_if_idle(
    mount: Arc<Mount>,
    server_cancel: CancellationToken,
    supervisor: TaskSupervisor,
    no_subscriber_grace: Duration,
    always: bool,
) {
    if let MountConfig::Proxy { upstream } = &mount.config
        && mount
            .proxy_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    {
        upstream.set_state(ProxyState::Connecting);
        spawn_proxy(
            mount.clone(),
            (**upstream).clone(),
            server_cancel,
            supervisor,
            no_subscriber_grace,
            always,
        );
    }
}

fn finish_proxy(mount: &Mount, upstream: &UpstreamConfig, state: ProxyState) {
    upstream.set_state(state);
    mount.proxy_running.store(false, Ordering::Release);
}

struct ProxyRunGuard {
    mount: Arc<Mount>,
    upstream: UpstreamConfig,
}

impl Drop for ProxyRunGuard {
    fn drop(&mut self) {
        if self.mount.proxy_running.swap(false, Ordering::AcqRel) {
            self.upstream.set_state(ProxyState::Stopped);
        }
    }
}

/// Put the proxy into BackingOff, emit the event, and wait for the retry
/// delay. Returns true when the server or mount was cancelled during the wait.
async fn proxy_backoff(
    mount: &Mount,
    upstream: &UpstreamConfig,
    server_cancel: &CancellationToken,
    attempts: u32,
    delay: Duration,
    clock: &Arc<dyn Clock>,
) -> bool {
    upstream.set_state(ProxyState::BackingOff {
        retry_at: clock
            .now()
            .into_std()
            .checked_add(delay)
            .unwrap_or_else(|| clock.now().into_std()),
        attempts,
    });
    emit(
        &mount.event_sink,
        FrameworkEvent::Proxy(ProxyEvent::Backoff {
            mount: mount.id.clone(),
            attempt: attempts,
            delay,
        }),
    );
    tokio::select! {
        _ = server_cancel.cancelled() => true,
        _ = mount.cancel.cancelled() => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

fn spawn_proxy(
    mount: Arc<Mount>,
    upstream: UpstreamConfig,
    server_cancel: CancellationToken,
    supervisor: TaskSupervisor,
    no_subscriber_grace: Duration,
    always: bool,
) {
    let task_name = format!("proxy-{}", mount.id);
    let clock = supervisor.clock();
    supervisor.spawn(
        TaskSpec::new(task_name, Operation::ProxyConnect),
        async move {
            run_proxy(
                mount,
                upstream,
                server_cancel,
                no_subscriber_grace,
                always,
                clock,
            )
            .await
        },
    );
}

/// Why a proxy connector run ended on its own (the driver exit alone
/// cannot distinguish idle-grace expiry from shutdown).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ProxyExit {
    Idle,
    Stopped,
}

/// Proxy-specific connector for the shared reconnect driver
/// (`rtflow_rtsp_client::run_reconnect_loop`). The driver owns attempt
/// counting, failure dispatch, and backoff waiting; this connector
/// owns everything that made the hand-rolled proxy loop distinct:
/// multi-endpoint selection with per-endpoint circuit health, the
/// on-demand subscriber lifecycle (warmup holdoff + idle grace),
/// the cached-description fast path plus track-compatibility gate,
/// cross-reconnect PTS continuity (one TimelineNormalizer and output
/// PTS high-water mark living across attempts), keyframe-request
/// forwarding, and the media idle watchdog.
struct ProxyConnector {
    mount: Arc<Mount>,
    upstream: UpstreamConfig,
    server_cancel: CancellationToken,
    endpoints: Vec<UpstreamEndpoint>,
    health: Vec<UpstreamHealth>,
    selector: PolicySelector,
    expected_description: Arc<rtflow_media::MediaDescription>,
    timeline: TimelineNormalizer,
    last_output_pts: HashMap<u8, Duration>,
    no_subscriber_grace: Duration,
    always: bool,
    clock: Arc<dyn Clock>,
    no_subscriber_since: Option<Instant>,
    had_subscriber: bool,
    selected: Option<usize>,
    endpoint: Option<UpstreamEndpoint>,
    keyframe_cancel: CancellationToken,
    exit: ProxyExit,
}

impl ProxyConnector {
    /// On-demand lifecycle gate, checked before every attempt. The
    /// warmup holdoff applies only before the first subscriber ever
    /// appears (SETUP-phase warmup); afterwards the proxy stops once
    /// subscribers stay away for the grace period.
    fn lifecycle_gate(&mut self) -> bool {
        if self.mount.frames.receiver_count() == 0 {
            if self.no_subscriber_since.is_none() {
                let now = self.clock.now().into_std();
                self.no_subscriber_since = Some(if self.had_subscriber {
                    now
                } else {
                    now.checked_add(PROXY_WARMUP_HOLDOFF).unwrap_or(now)
                });
            }
            let expired = self
                .no_subscriber_since
                .is_some_and(|since| since.elapsed() >= self.no_subscriber_grace);
            if !self.always && expired {
                self.exit = ProxyExit::Idle;
                return false;
            }
        } else {
            self.had_subscriber = true;
            self.no_subscriber_since = None;
        }
        true
    }

    async fn connect_inner(&mut self, attempts: u32) -> Result<PlaySession, ConnectFailure> {
        self.upstream.set_state(ProxyState::Connecting);
        let now = self.clock.now().into_std();
        let Some(endpoint_index) =
            self.selector
                .select(&self.endpoints, &self.health, attempts, now)
        else {
            let delay = self
                .health
                .iter()
                .filter_map(|state| state.circuit_open_until)
                .min()
                .map(|until| until.saturating_duration_since(now))
                .unwrap_or_else(|| self.upstream.next_retry(attempts.saturating_add(1)));
            return Err(ConnectFailure::RetryAfter(delay));
        };
        let Some(endpoint) = self.endpoints.get(endpoint_index).cloned() else {
            return Err(ConnectFailure::RetryAfter(
                self.upstream.next_retry(attempts.saturating_add(1)),
            ));
        };
        self.selected = Some(endpoint_index);
        self.endpoint = Some(endpoint.clone());
        self.keyframe_cancel = CancellationToken::new();
        emit(
            &self.mount.event_sink,
            FrameworkEvent::Proxy(ProxyEvent::Connecting {
                mount: self.mount.id.clone(),
                attempt: attempts.saturating_add(1),
            }),
        );
        let mut builder = ClientOptions::builder()
            .transport(endpoint.transport)
            .request_timeout(endpoint.request_timeout)
            .follow_redirects(endpoint.follow_redirects)
            .allow_cross_origin_redirect(endpoint.allow_cross_origin_redirect)
            .jitter(endpoint.jitter.clone());
        if let Some(address) = endpoint.resolved {
            builder = builder.peer_addr(address);
        }
        if let Some(credentials) = endpoint.credentials.clone() {
            builder = builder.credentials(credentials);
        }
        #[cfg(feature = "tls")]
        if let Some(tls) = endpoint.tls.clone() {
            builder = builder.tls(tls);
        }
        let options = match builder.build() {
            Ok(options) => options,
            Err(_) => {
                self.exit = ProxyExit::Stopped;
                return Err(ConnectFailure::Stop);
            }
        };
        let connected = tokio::select! {
            _ = self.server_cancel.cancelled() => {
                self.exit = ProxyExit::Stopped;
                return Err(ConnectFailure::Stop);
            }
            _ = self.mount.cancel.cancelled() => {
                self.exit = ProxyExit::Stopped;
                return Err(ConnectFailure::Stop);
            }
            result = async {
                if let Some(description) = self.upstream.cached_description.clone() {
                    match RtspClient::connect_with_description(
                        endpoint.url.clone(),
                        (*description).clone(),
                        options.clone(),
                    )
                    .await
                    {
                        Ok(session) => return Ok(session),
                        Err(error) => {
                            tracing::debug!(%error, "cached SDP reconnect failed; re-describing");
                        }
                    }
                }
                RtspClient::connect(endpoint.url.clone(), options).await
            } => result,
        };
        match connected {
            Ok(session) => {
                let compatibility =
                    TrackCompatibility::compare(&self.expected_description, &session.description);
                if compatibility.compatible {
                    Ok(session)
                } else {
                    Err(ConnectFailure::Code(ErrorCode::InvalidMedia))
                }
            }
            Err(error) => Err(ConnectFailure::Error(error)),
        }
    }

    fn on_connected_inner(&mut self, session: &mut PlaySession) {
        if let Some(state) = self.selected.and_then(|index| self.health.get_mut(index)) {
            state.record_success();
        }
        self.timeline.begin_epoch();
        self.upstream.set_state(ProxyState::Streaming);
        emit(
            &self.mount.event_sink,
            FrameworkEvent::Proxy(ProxyEvent::Streaming {
                mount: self.mount.id.clone(),
            }),
        );
        // Viewers joining this mount (RTSP/HLS/HTTP-FLV/WHEP) ask
        // for a keyframe through the mount; forward it upstream as
        // an RTCP PLI so the first frame does not wait a full GOP.
        if let Some(handle) = session.keyframe_handle() {
            let cancel = self.keyframe_cancel.clone();
            let mount_cancel = self.mount.cancel.clone();
            let server = self.server_cancel.clone();
            let mut requests = self.mount.keyframe_requests.subscribe();
            let clock = self.clock.clone();
            tokio::spawn(async move {
                let mut last: HashMap<u8, Instant> = HashMap::new();
                loop {
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = mount_cancel.cancelled() => return,
                        _ = server.cancelled() => return,
                        request = requests.recv() => match request {
                            Ok(track) => {
                                let now = clock.now().into_std();
                                if last
                                    .get(&track)
                                    .is_some_and(|at| now.duration_since(*at) < KEYFRAME_REQUEST_INTERVAL)
                                {
                                    continue;
                                }
                                last.insert(track, now);
                                tracing::debug!(track, "proxy: forwarding keyframe request upstream");
                                handle.request(track);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(_) => return,
                        },
                    }
                }
            });
        }
    }
    async fn run_session_inner(&mut self, session: &mut PlaySession) -> SessionOutcome {
        let Some(endpoint) = self.endpoint.clone() else {
            return SessionOutcome::Stop;
        };
        let mut idle_since: Option<Instant> = None;
        let mut had_subscriber = false;
        let interval_duration = self
            .no_subscriber_grace
            .min(Duration::from_millis(250))
            .max(Duration::from_millis(10));
        let mut idle_check = tokio::time::interval(interval_duration);
        let mut idle_watchdog = tokio::time::interval(Duration::from_secs(1));
        idle_watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_frame = self.clock.now().into_std();
        let mut last_sync = self.clock.now().into_std();
        let mut sync_anchors: SyncAnchors = HashMap::new();
        let mut sync_epoch: Option<i128> = None;
        let mut epoch_shift: Option<i128> = None;
        loop {
            tokio::select! {
                _ = self.server_cancel.cancelled() => {
                    self.keyframe_cancel.cancel();
                    self.exit = ProxyExit::Stopped;
                    return SessionOutcome::Stop;
                }
                _ = self.mount.cancel.cancelled() => {
                    self.keyframe_cancel.cancel();
                    self.exit = ProxyExit::Stopped;
                    return SessionOutcome::Stop;
                }
                _ = idle_check.tick() => {
                    if self.mount.frames.receiver_count() == 0 {
                        if idle_since.is_none() {
                            let now = self.clock.now().into_std();
                            idle_since = Some(if had_subscriber {
                                now
                            } else {
                                now.checked_add(PROXY_WARMUP_HOLDOFF).unwrap_or(now)
                            });
                        }
                        let expired = idle_since
                            .is_some_and(|since| since.elapsed() >= self.no_subscriber_grace);
                        if !self.always && expired {
                            self.keyframe_cancel.cancel();
                            self.exit = ProxyExit::Idle;
                            return SessionOutcome::Stop;
                        }
                    } else {
                        had_subscriber = true;
                        idle_since = None;
                    }
                }
                // A half-open upstream (peer died without FIN)
                // leaves `session.next()` pending forever; a
                // media idle watchdog turns that into a stream
                // failure so the retry/failover path runs.
                _ = idle_watchdog.tick() => {
                    if last_frame.elapsed() >= endpoint.media_idle_timeout {
                        return SessionOutcome::Ended {
                            code: ErrorCode::UpstreamUnavailable,
                            count_failure: true,
                            report: true,
                        };
                    }
                }
                frame = session.next() => match frame {
                    Some(Ok(mut frame)) => {
                        last_frame = self.clock.now().into_std();
                        if last_sync.elapsed() >= Duration::from_secs(1) {
                            let snapshot = session.quality_snapshot().await;
                            (sync_anchors, sync_epoch) = sender_sync_anchors(
                                &snapshot,
                                &self.expected_description,
                            );
                            last_sync = self.clock.now().into_std();
                        }
                        if let (Some(anchor), Some(epoch)) =
                            (sync_anchors.get(&frame.track_id), sync_epoch)
                        {
                            let (_, _, clock) = *anchor;
                            if let Some(pts) = synced_pts(
                                *anchor,
                                epoch,
                                frame.rtp_timestamp,
                            ) {
                                let dts_delta = frame
                                    .dts
                                    .map(|dts| dts.saturating_sub(frame.pts));
                                frame.pts = pts;
                                frame.dts =
                                    Some(frame.pts.checked_add(dts_delta.unwrap_or_default()).unwrap_or(frame.pts));
                                frame.rtp_timestamp = (i128::try_from(pts.as_micros()).unwrap_or(0).saturating_mul(i128::from(clock)).checked_div(1_000_000).unwrap_or(0)) as u32;
                            }
                        }
                        let shift = *epoch_shift.get_or_insert_with(|| {
                            let base = self
                                .last_output_pts
                                .values()
                                .max()
                                .copied()
                                .unwrap_or(Duration::ZERO);
                            let desired = if self.last_output_pts.is_empty() {
                                frame.pts
                            } else {
                                base.checked_add(Duration::from_millis(1)).unwrap_or(base)
                            };
                            i128::try_from(desired.as_micros()).unwrap_or(i128::MAX)
                                .saturating_sub(i128::try_from(frame.pts.as_micros()).unwrap_or(i128::MAX))
                        });
                        if shift != 0 {
                            frame.pts = shift_duration(frame.pts, shift);
                            if let Some(dts) = frame.dts {
                                frame.dts = Some(shift_duration(dts, shift));
                            }
                        }
                        if self.timeline.normalize(&mut frame).is_err() {
                            self.mount.stats.add_dropped(1);
                            return SessionOutcome::Ended {
                                code: ErrorCode::UpstreamUnavailable,
                                count_failure: true,
                                report: false,
                            };
                        }
                        self.last_output_pts.insert(frame.track_id, frame.pts);
                        if self.mount.publish_cached(frame).is_ok() {
                            self.mount.stats.add_accepted(1);
                        } else {
                            self.mount.stats.add_dropped(1);
                        }
                    }
                    Some(Err(error)) => {
                        return SessionOutcome::Ended {
                            code: error.code(),
                            count_failure: true,
                            report: true,
                        };
                    }
                    None => {
                        return SessionOutcome::Ended {
                            code: ErrorCode::UpstreamUnavailable,
                            count_failure: true,
                            report: false,
                        };
                    }
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl ReconnectConnector for ProxyConnector {
    type Session = PlaySession;

    async fn connect(&mut self, attempts: u32) -> Result<Self::Session, ConnectFailure> {
        self.connect_inner(attempts).await
    }

    async fn run_session(&mut self, session: &mut Self::Session) -> SessionOutcome {
        self.run_session_inner(session).await
    }

    fn before_attempt(&mut self) -> bool {
        self.lifecycle_gate()
    }

    fn on_connected(&mut self, session: &mut Self::Session) {
        self.on_connected_inner(session);
    }

    fn on_failure(&mut self, code: ErrorCode, report: bool) {
        // Per-attempt token: the keyframe forwarder must stop when this
        // session ends, not linger until the next reconnect.
        self.keyframe_cancel.cancel();
        if report {
            emit(
                &self.mount.event_sink,
                FrameworkEvent::Proxy(ProxyEvent::Failed {
                    mount: self.mount.id.clone(),
                    code,
                }),
            );
        }
        if let Some(state) = self.selected.and_then(|index| self.health.get_mut(index)) {
            state.record_failure(code, &self.upstream.failover, self.clock.now().into_std());
            if self.endpoints.len() == 1 {
                state.circuit_open_until = None;
            }
        }
    }

    fn delay_for(&mut self, attempts: u32) -> Duration {
        self.upstream.next_retry(attempts)
    }

    async fn wait_backoff(&mut self, attempts: u32, delay: Duration) -> bool {
        proxy_backoff(
            &self.mount,
            &self.upstream,
            &self.server_cancel,
            attempts,
            delay,
            &self.clock,
        )
        .await
    }
}

async fn run_proxy(
    mount: Arc<Mount>,
    upstream: UpstreamConfig,
    server_cancel: CancellationToken,
    no_subscriber_grace: Duration,
    always: bool,
    clock: Arc<dyn Clock>,
) -> rtflow_core::error::Result<()> {
    let _guard = ProxyRunGuard {
        mount: mount.clone(),
        upstream: upstream.clone(),
    };
    let Some(expected_description) = upstream.cached_description.clone() else {
        finish_proxy(&mount, &upstream, ProxyState::Stopped);
        return Ok(());
    };
    let mut continuity = upstream.continuity;
    // PTS continuity across reconnects is handled below with one global shift
    // so Sender-Report track offsets survive the new epoch.
    continuity.preserve_presentation_time = false;
    let Ok(timeline) = TimelineNormalizer::new(&expected_description, continuity) else {
        finish_proxy(&mount, &upstream, ProxyState::Stopped);
        return Ok(());
    };
    let endpoints = upstream.endpoints();
    let mut connector = ProxyConnector {
        mount: mount.clone(),
        upstream: upstream.clone(),
        server_cancel,
        health: vec![UpstreamHealth::default(); endpoints.len()],
        selector: PolicySelector {
            strategy: upstream.failover.strategy,
        },
        endpoints,
        expected_description,
        timeline,
        last_output_pts: HashMap::new(),
        no_subscriber_grace,
        always,
        clock,
        no_subscriber_since: None,
        had_subscriber: false,
        selected: None,
        endpoint: None,
        keyframe_cancel: CancellationToken::new(),
        exit: ProxyExit::Stopped,
    };
    run_reconnect_loop(&mut connector, None).await;
    let final_state = match connector.exit {
        ProxyExit::Idle => ProxyState::Idle,
        ProxyExit::Stopped => ProxyState::Stopped,
    };
    finish_proxy(&mount, &upstream, final_state);
    Ok(())
}

fn synced_pts(anchor: (i128, u32, u32), epoch: i128, rtp_timestamp: u32) -> Option<Duration> {
    let (ntp_us, rtp, clock) = anchor;
    if clock == 0 {
        return None;
    }
    let delta = rtp_timestamp.wrapping_sub(rtp) as i32 as i128;
    let wall = ntp_us.saturating_add(
        delta
            .saturating_mul(1_000_000)
            .checked_div(i128::from(clock))
            .unwrap_or(0),
    );
    let relative = wall.saturating_sub(epoch);
    (relative >= 0).then(|| Duration::from_micros(relative as u64))
}

fn shift_duration(duration: Duration, delta_us: i128) -> Duration {
    let current = i128::try_from(duration.as_micros()).unwrap_or(i128::MAX);
    let clamped = current
        .saturating_add(delta_us)
        .clamp(0, i128::from(u64::MAX));
    Duration::from_micros(clamped as u64)
}

type SyncAnchors = HashMap<u8, (i128, u32, u32)>;

/// Sender-report anchors and the common wall-clock epoch (earliest RTP-0
/// instant) used to map every track onto one absolute timeline.
fn sender_sync_anchors(
    quality: &rtflow_rtsp_client::ClientQualitySnapshot,
    description: &rtflow_media::MediaDescription,
) -> (SyncAnchors, Option<i128>) {
    let mut anchors = HashMap::new();
    let mut epoch: Option<i128> = None;
    for (track_id, snapshot) in &quality.tracks {
        let (Some(ntp), Some(rtp)) = (snapshot.sender_ntp, snapshot.sender_rtp_timestamp) else {
            continue;
        };
        let Some(track) = description
            .tracks
            .iter()
            .find(|track| track.id == *track_id)
        else {
            continue;
        };
        if track.clock_rate == 0 {
            continue;
        }
        let ntp_us = i128::from(ntp >> 32)
            .saturating_mul(1_000_000)
            .saturating_add(
                i128::from(ntp & 0xFFFF_FFFF)
                    .saturating_mul(1_000_000)
                    .checked_div((1i128).wrapping_shl(32))
                    .unwrap_or(0),
            );
        let wall_zero = ntp_us.saturating_sub(
            i128::from(rtp)
                .saturating_mul(1_000_000)
                .checked_div(i128::from(track.clock_rate))
                .unwrap_or(0),
        );
        anchors.insert(*track_id, (ntp_us, rtp, track.clock_rate));
        epoch = Some(epoch.map_or(wall_zero, |current| current.min(wall_zero)));
    }
    (anchors, epoch)
}

#[cfg(test)]
mod sync_tests {
    use super::*;
    use rtflow_media::{Codec, MediaDescription, MediaKind, TrackDescription};
    use rtflow_rtcp::ReceptionSnapshot;
    use rtflow_rtsp_client::ClientQualitySnapshot;

    fn snapshot(ntp: u64, rtp: u32) -> ReceptionSnapshot {
        ReceptionSnapshot {
            packets_received: 0,
            packets_expected: 0,
            packets_lost: 0,
            extended_highest_sequence: 0,
            interarrival_jitter: 0,
            last_rtt: None,
            sender_ntp: Some(ntp),
            sender_rtp_timestamp: Some(rtp),
        }
    }

    fn track(id: u8, codec: Codec, rate: u32) -> TrackDescription {
        TrackDescription {
            simulcast_id: None,
            extradata: Default::default(),
            id,
            kind: if codec == Codec::H264 {
                MediaKind::Video
            } else {
                MediaKind::Audio
            },
            codec,
            clock_rate: rate,
            channels: None,
            payload_type: 96u8.saturating_add(id),
            fmtp: None,
            control: format!("trackID={id}").into(),
            crypto: None,
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
        }
    }

    #[test]
    fn sender_reports_align_same_wall_instant() {
        let description = MediaDescription {
            session_name: "sync".into(),
            tracks: vec![track(0, Codec::H264, 90_000), track(1, Codec::PCMA, 48_000)],
            connection: None,
        };
        let mut tracks = std::collections::BTreeMap::new();
        tracks.insert(0, snapshot(1_000_000_000, 90_000));
        tracks.insert(1, snapshot(1_000_000_000, 48_000));
        let mut quality = ClientQualitySnapshot::default();
        quality.tracks = tracks;
        let (anchors, epoch) = sender_sync_anchors(&quality, &description);
        let epoch = epoch.expect("epoch");
        let video = synced_pts(anchors[&0], epoch, 180_000).unwrap();
        let audio = synced_pts(anchors[&1], epoch, 96_000).unwrap();
        assert_eq!(video, audio);
    }
}
