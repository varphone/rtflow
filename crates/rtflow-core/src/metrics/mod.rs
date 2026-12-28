//! Metrics primitives shared by the whole crate.
//!
//! [`MetricsRegistry`] is a passive, lock-free counter/histogram container and
//! [`MetricsEventSink`] fills it from [`crate::observe::FrameworkEvent`]s. Both
//! live at the bottom of the dependency graph so low layers (mounts, HTTP) can
//! update or expose counters without depending on the exporter built on top of
//! them ([`crate::metrics`]).

mod histogram;
pub use histogram::Histogram;

use crate::error::ErrorCode;
use crate::observe::{
    ClientEvent, EventSink, FrameworkEvent, MountEvent, PipelineEvent, ProxyEvent, RejectReason,
    RuntimeEvent, SecurityEvent, ServerEvent, SessionEvent,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

/// Number of error code variants for the error counter array.
const ERROR_CODE_COUNT: usize = 12;

/// Cache-line padded wrapper for hot atomics.
///
/// A counter updated from every worker thread must not share a cache line with
/// counters other threads write: each update would invalidate the line for
/// them (false sharing). `Deref` keeps `counter.load(..)` / `fetch_add(..)`
/// call sites unchanged.
#[derive(Debug, Default)]
#[repr(align(64))]
pub struct CachePadded<T>(pub T);

impl<T> CachePadded<T> {
    pub const fn new(value: T) -> Self {
        Self(value)
    }
}

impl<T> std::ops::Deref for CachePadded<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// Metrics registry containing all server-level counters and histograms.
///
/// All fields use atomic types for lock-free access. Recording is designed
/// to have minimal impact on the hot path.
pub struct MetricsRegistry {
    // Connection layer
    pub connections_total: CachePadded<AtomicU64>,
    pub connections_active: CachePadded<AtomicI64>,
    pub connections_rejected: CachePadded<AtomicU64>,

    // Session layer
    pub sessions_total: CachePadded<AtomicU64>,
    pub sessions_active: CachePadded<AtomicI64>,
    pub session_duration: Histogram,

    // Mount layer
    pub mounts_active: CachePadded<AtomicI64>,
    pub frames_accepted: CachePadded<AtomicU64>,
    pub frames_dropped: CachePadded<AtomicU64>,

    // RTP layer
    pub rtp_packets_sent: CachePadded<AtomicU64>,
    pub rtp_octets_sent: CachePadded<AtomicU64>,
    pub rtp_packets_received: CachePadded<AtomicU64>,

    // RTCP quality
    pub rtcp_loss_ratio: Histogram,
    pub rtcp_jitter_ms: Histogram,
    pub rtcp_rtt_ms: Histogram,

    // Errors by code
    pub errors_by_code: [CachePadded<AtomicU64>; ERROR_CODE_COUNT],

    // Proxy
    pub proxy_reconnects: CachePadded<AtomicU64>,
    pub proxy_failovers: CachePadded<AtomicU64>,
    /// Configured proxy mounts.
    pub proxy_configured: CachePadded<AtomicI64>,
    /// Proxy mounts currently streaming.
    pub proxy_streaming: CachePadded<AtomicI64>,

    // Client (outbound RTSP play sessions)
    pub client_sessions_total: CachePadded<AtomicU64>,
    pub client_sessions_active: CachePadded<AtomicI64>,
    pub client_reconnect_attempts: CachePadded<AtomicU64>,
    pub client_keep_alive_failures: CachePadded<AtomicU64>,
    pub client_fallbacks: CachePadded<AtomicU64>,

    // Protocol-level: RTMP
    pub rtmp_connections_total: CachePadded<AtomicU64>,
    pub rtmp_publishers_active: CachePadded<AtomicI64>,
    pub rtmp_players_active: CachePadded<AtomicI64>,

    // Protocol-level: SRT
    pub srt_connections_total: CachePadded<AtomicU64>,
    pub srt_streams_active: CachePadded<AtomicI64>,
    /// Last measured SRT round-trip time, microseconds.
    pub srt_rtt_us: CachePadded<AtomicU64>,
    /// Packets declared lost by NAK/TSBPD gap detection.
    pub srt_loss_packets: CachePadded<AtomicU64>,
    /// Packets skipped by TLPKTDROP.
    pub srt_skipped_packets: CachePadded<AtomicU64>,
    /// Rejected SRT handshakes (any reason).
    pub srt_handshake_failures: CachePadded<AtomicU64>,

    // Protocol-level: WebRTC
    pub webrtc_sessions_total: CachePadded<AtomicU64>,
    pub webrtc_sessions_active: CachePadded<AtomicI64>,
    pub webrtc_data_channels_active: CachePadded<AtomicI64>,
    pub webrtc_data_channel_messages_sent: CachePadded<AtomicU64>,
    pub webrtc_data_channel_bytes_sent: CachePadded<AtomicU64>,
    pub webrtc_data_channel_messages_received: CachePadded<AtomicU64>,
    pub webrtc_data_channel_bytes_received: CachePadded<AtomicU64>,
    pub webrtc_data_channel_messages_dropped: CachePadded<AtomicU64>,
    pub webrtc_data_channel_errors_total: CachePadded<AtomicU64>,

    // Protocol-level: HTTP
    pub http_requests_total: CachePadded<AtomicU64>,
    pub hls_segments_served: CachePadded<AtomicU64>,
    pub dash_segments_served: CachePadded<AtomicU64>,
    pub flv_streams_active: CachePadded<AtomicI64>,

    // HA (primary/standby watchdog, rtflow-ha)
    pub ha_promotions_total: CachePadded<AtomicU64>,
    pub ha_demotions_total: CachePadded<AtomicU64>,
    pub ha_lease_lost_total: CachePadded<AtomicU64>,
    pub ha_last_failover_unix: CachePadded<AtomicU64>,
    pub ha_config_drift: CachePadded<std::sync::atomic::AtomicBool>,
}

impl MetricsRegistry {
    /// Create a new metrics registry with all counters at zero.
    pub fn new() -> Self {
        Self {
            connections_total: CachePadded::new(AtomicU64::new(0)),
            connections_active: CachePadded::new(AtomicI64::new(0)),
            connections_rejected: CachePadded::new(AtomicU64::new(0)),
            sessions_total: CachePadded::new(AtomicU64::new(0)),
            sessions_active: CachePadded::new(AtomicI64::new(0)),
            session_duration: Histogram::latency_ms(),
            mounts_active: CachePadded::new(AtomicI64::new(0)),
            frames_accepted: CachePadded::new(AtomicU64::new(0)),
            frames_dropped: CachePadded::new(AtomicU64::new(0)),
            rtp_packets_sent: CachePadded::new(AtomicU64::new(0)),
            rtp_octets_sent: CachePadded::new(AtomicU64::new(0)),
            rtp_packets_received: CachePadded::new(AtomicU64::new(0)),
            rtcp_loss_ratio: Histogram::new(&[
                0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0,
            ]),
            rtcp_jitter_ms: Histogram::latency_ms(),
            rtcp_rtt_ms: Histogram::latency_ms(),
            errors_by_code: std::array::from_fn(|_| CachePadded::new(AtomicU64::new(0))),
            proxy_reconnects: CachePadded::new(AtomicU64::new(0)),
            proxy_failovers: CachePadded::new(AtomicU64::new(0)),
            proxy_configured: CachePadded::new(AtomicI64::new(0)),
            proxy_streaming: CachePadded::new(AtomicI64::new(0)),
            client_sessions_total: CachePadded::new(AtomicU64::new(0)),
            client_sessions_active: CachePadded::new(AtomicI64::new(0)),
            client_reconnect_attempts: CachePadded::new(AtomicU64::new(0)),
            client_keep_alive_failures: CachePadded::new(AtomicU64::new(0)),
            client_fallbacks: CachePadded::new(AtomicU64::new(0)),
            rtmp_connections_total: CachePadded::new(AtomicU64::new(0)),
            rtmp_publishers_active: CachePadded::new(AtomicI64::new(0)),
            rtmp_players_active: CachePadded::new(AtomicI64::new(0)),
            srt_connections_total: CachePadded::new(AtomicU64::new(0)),
            srt_streams_active: CachePadded::new(AtomicI64::new(0)),
            srt_rtt_us: CachePadded::new(AtomicU64::new(0)),
            srt_loss_packets: CachePadded::new(AtomicU64::new(0)),
            srt_skipped_packets: CachePadded::new(AtomicU64::new(0)),
            srt_handshake_failures: CachePadded::new(AtomicU64::new(0)),
            webrtc_sessions_total: CachePadded::new(AtomicU64::new(0)),
            webrtc_sessions_active: CachePadded::new(AtomicI64::new(0)),
            webrtc_data_channels_active: CachePadded::new(AtomicI64::new(0)),
            webrtc_data_channel_messages_sent: CachePadded::new(AtomicU64::new(0)),
            webrtc_data_channel_bytes_sent: CachePadded::new(AtomicU64::new(0)),
            webrtc_data_channel_messages_received: CachePadded::new(AtomicU64::new(0)),
            webrtc_data_channel_bytes_received: CachePadded::new(AtomicU64::new(0)),
            webrtc_data_channel_messages_dropped: CachePadded::new(AtomicU64::new(0)),
            webrtc_data_channel_errors_total: CachePadded::new(AtomicU64::new(0)),
            http_requests_total: CachePadded::new(AtomicU64::new(0)),
            hls_segments_served: CachePadded::new(AtomicU64::new(0)),
            dash_segments_served: CachePadded::new(AtomicU64::new(0)),
            flv_streams_active: CachePadded::new(AtomicI64::new(0)),
            ha_promotions_total: CachePadded::new(AtomicU64::new(0)),
            ha_demotions_total: CachePadded::new(AtomicU64::new(0)),
            ha_lease_lost_total: CachePadded::new(AtomicU64::new(0)),
            ha_last_failover_unix: CachePadded::new(AtomicU64::new(0)),
            ha_config_drift: CachePadded::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub fn record_ha_promotion(&self) {
        self.ha_promotions_total.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        self.ha_last_failover_unix.store(now, Ordering::Relaxed);
    }

    pub fn record_ha_demotion(&self) {
        self.ha_demotions_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_ha_lease_lost(&self) {
        self.ha_lease_lost_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn ha_config_drift(&self) -> bool {
        self.ha_config_drift.load(Ordering::Relaxed)
    }

    pub fn set_ha_config_drift(&self, drifted: bool) {
        self.ha_config_drift.store(drifted, Ordering::Relaxed);
    }

    /// Record an error code into the errors_by_code counter.
    pub fn record_error(&self, code: ErrorCode) {
        let index = error_code_index(code);
        if let Some(counter) = self.errors_by_code.get(index) {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Default for MetricsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for MetricsRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetricsRegistry")
            .field(
                "connections_total",
                &self.connections_total.load(Ordering::Relaxed),
            )
            .field(
                "sessions_active",
                &self.sessions_active.load(Ordering::Relaxed),
            )
            .field("mounts_active", &self.mounts_active.load(Ordering::Relaxed))
            .finish()
    }
}

/// Map an ErrorCode to an array index (0..ERROR_CODE_COUNT).
fn error_code_index(code: ErrorCode) -> usize {
    match code {
        ErrorCode::InvalidProtocol => 0,
        ErrorCode::InvalidMedia => 1,
        ErrorCode::InvalidState => 2,
        ErrorCode::Timeout => 3,
        ErrorCode::ResourceExhausted => 4,
        ErrorCode::Unauthorized => 5,
        ErrorCode::Forbidden => 6,
        ErrorCode::Unsupported => 7,
        ErrorCode::UpstreamUnavailable => 8,
        ErrorCode::Io => 9,
        ErrorCode::Closed => 10,
        ErrorCode::Internal => 11,
        ErrorCode::SrtpAuthenticationFailed | ErrorCode::SrtpReplayDetected => 11,
    }
}

/// EventSink implementation that records events into a MetricsRegistry.
pub struct MetricsEventSink {
    registry: Arc<MetricsRegistry>,
}

impl MetricsEventSink {
    pub fn new(registry: Arc<MetricsRegistry>) -> Self {
        Self { registry }
    }

    pub fn registry(&self) -> &Arc<MetricsRegistry> {
        &self.registry
    }
}

/// Extract the metrics registry from an event sink, if the sink is a
/// [`MetricsEventSink`]. Used to wire per-mount frame counters into the
/// global registry.
pub fn registry_from_sink(
    sink: &Arc<dyn crate::observe::EventSink>,
) -> Option<Arc<MetricsRegistry>> {
    sink.as_any()
        .downcast_ref::<MetricsEventSink>()
        .map(|sink| sink.registry.clone())
}

impl EventSink for MetricsEventSink {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn record(&self, event: &FrameworkEvent) {
        match event {
            FrameworkEvent::Server(server_event) => match server_event {
                ServerEvent::Started { .. } => {}
                ServerEvent::Stopping | ServerEvent::Stopped => {}
                ServerEvent::AcceptFailed { .. } => {
                    self.registry
                        .connections_rejected
                        .fetch_add(1, Ordering::Relaxed);
                }
            },
            FrameworkEvent::Session(session_event) => match session_event {
                SessionEvent::Accepted { .. } => {
                    self.registry
                        .connections_total
                        .fetch_add(1, Ordering::Relaxed);
                    self.registry
                        .connections_active
                        .fetch_add(1, Ordering::Relaxed);
                    self.registry.sessions_total.fetch_add(1, Ordering::Relaxed);
                    self.registry
                        .sessions_active
                        .fetch_add(1, Ordering::Relaxed);
                }
                SessionEvent::Rejected { reason, .. } => {
                    self.registry
                        .connections_rejected
                        .fetch_add(1, Ordering::Relaxed);
                    match reason {
                        RejectReason::GlobalLimit | RejectReason::PeerLimit => {
                            self.registry.record_error(ErrorCode::ResourceExhausted);
                        }
                        RejectReason::AccessDenied => {
                            self.registry.record_error(ErrorCode::Unauthorized);
                        }
                        RejectReason::RateLimited => {
                            self.registry.record_error(ErrorCode::ResourceExhausted);
                        }
                        RejectReason::ShuttingDown => {
                            self.registry.record_error(ErrorCode::Closed);
                        }
                    }
                }
                SessionEvent::PlaybackStopped { .. } => {}
                SessionEvent::Closed { elapsed, error, .. } => {
                    self.registry
                        .connections_active
                        .fetch_sub(1, Ordering::Relaxed);
                    self.registry
                        .sessions_active
                        .fetch_sub(1, Ordering::Relaxed);
                    self.registry
                        .session_duration
                        .record(elapsed.as_secs_f64() * 1000.0);
                    if let Some(code) = error {
                        self.registry.record_error(*code);
                    }
                }
            },
            FrameworkEvent::Mount(mount_event) => match mount_event {
                MountEvent::Registered { .. } => {
                    self.registry.mounts_active.fetch_add(1, Ordering::Relaxed);
                }
                MountEvent::Unregistered { .. } => {
                    self.registry.mounts_active.fetch_sub(1, Ordering::Relaxed);
                }
            },
            FrameworkEvent::Proxy(proxy_event) => match proxy_event {
                ProxyEvent::Connecting { .. } => {
                    self.registry
                        .proxy_reconnects
                        .fetch_add(1, Ordering::Relaxed);
                }
                ProxyEvent::Failed { .. } => {
                    self.registry
                        .proxy_failovers
                        .fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            },
            FrameworkEvent::Client(client_event) => match client_event {
                ClientEvent::Connected { .. } => {
                    self.registry
                        .client_sessions_total
                        .fetch_add(1, Ordering::Relaxed);
                    self.registry
                        .client_sessions_active
                        .fetch_add(1, Ordering::Relaxed);
                }
                ClientEvent::Closed { error, .. } => {
                    self.registry
                        .client_sessions_active
                        .fetch_sub(1, Ordering::Relaxed);
                    if let Some(code) = error {
                        self.registry.record_error(*code);
                    }
                }
                ClientEvent::ReconnectBackoff { .. } => {
                    self.registry
                        .client_reconnect_attempts
                        .fetch_add(1, Ordering::Relaxed);
                }
                ClientEvent::KeepAliveFailed { .. } => {
                    self.registry
                        .client_keep_alive_failures
                        .fetch_add(1, Ordering::Relaxed);
                }
                ClientEvent::Fallback { .. } => {
                    self.registry
                        .client_fallbacks
                        .fetch_add(1, Ordering::Relaxed);
                }
                ClientEvent::Failed { code, .. } => {
                    self.registry.record_error(*code);
                }
                ClientEvent::Redirect { .. } => {}
            },
            FrameworkEvent::Runtime(RuntimeEvent::TaskFailed { code, .. }) => {
                self.registry.record_error(*code);
            }
            FrameworkEvent::Runtime(_) => {}
            FrameworkEvent::Pipeline(PipelineEvent::ElementFailed { code, .. }) => {
                self.registry.record_error(*code);
            }
            FrameworkEvent::Security(security_event) => match security_event {
                SecurityEvent::RateLimited { .. } => {
                    self.registry
                        .connections_rejected
                        .fetch_add(1, Ordering::Relaxed);
                }
                SecurityEvent::AuthenticationFailed { .. } => {
                    self.registry.record_error(ErrorCode::Unauthorized);
                }
                SecurityEvent::TlsHandshakeFailed { .. } => {
                    self.registry.record_error(ErrorCode::Io);
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::SessionEvent;
    use std::sync::atomic::Ordering;

    #[test]
    fn metrics_registry_new() {
        let reg = MetricsRegistry::new();
        assert_eq!(reg.connections_total.load(Ordering::Relaxed), 0);
        assert_eq!(reg.sessions_active.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn error_code_index_mapping() {
        assert_eq!(error_code_index(ErrorCode::InvalidProtocol), 0);
        assert_eq!(error_code_index(ErrorCode::Internal), 11);
    }

    #[test]
    fn metrics_event_sink_records_session() {
        let registry = Arc::new(MetricsRegistry::new());
        let sink = MetricsEventSink::new(registry.clone());

        use crate::identity::SessionId;
        use std::net::SocketAddr;

        sink.record(&FrameworkEvent::Session(SessionEvent::Accepted {
            id: SessionId::new(1),
            peer: "127.0.0.1:1234".parse::<SocketAddr>().unwrap(),
        }));

        assert_eq!(registry.sessions_total.load(Ordering::Relaxed), 1);
        assert_eq!(registry.sessions_active.load(Ordering::Relaxed), 1);
    }
}
