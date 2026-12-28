//! WebRTC protocol support with WHIP/WHEP endpoints.
//!
//! Provides WebRTC ingestion (WHIP) and egress (WHEP) over HTTP,
//! using webrtc-ice and webrtc-dtls for connectivity and security.
//!
//! # Architecture
//!
//! - **Signaling**: WHIP/WHEP over HTTP (SDP offer/answer)
//! - **ICE**: Host candidates via webrtc-ice (LAN/embedded scenarios)
//! - **DTLS**: DTLS 1.2 via webrtc-dtls with SRTP extension
//! - **SRTP**: Reuses rtflow's `src/srtp/` module
//! - **RTP**: Reuses rtflow's `src/rtp/` packetizer/depacketizer
//! - **Data channels**: SCTP/DCEP via `m=application`; see [`data_channel`]
//!
//! # Example
//!
//! ```no_run
//! use rtflow_webrtc::{WebRtcConfig, create_webrtc_handlers};
//! use rtflow_mount::MountRegistry;
//! use std::sync::Arc;
//!
//! # async fn example() {
//! let mounts = Arc::new(MountRegistry::new(100));
//! let config = WebRtcConfig::default();
//! let (whip_handler, whep_handler) = create_webrtc_handlers(config, mounts);
//! // Register handlers with HTTP server router...
//! # }
//! ```
#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
pub mod data_channel;
pub mod session;
pub mod talkback;
pub mod transport;
#[cfg(feature = "turn")]
pub mod turn;
pub mod whep;
pub mod whip;

pub use data_channel::{
    DataChannelConfig, DataChannelError, DataChannelErrorKind, DataChannelEvent,
    DataChannelEventKind, DataChannelInfo, DataChannelMessage, DataChannelSpec, DataChannelState,
};
use rtflow_http::Handler;
use rtflow_mount::MountRegistry;
use session::SessionRegistry;
use std::sync::Arc;
use std::time::Duration;
use whep::WhepConfig;
use whip::WhipConfig;

/// WebRTC configuration.
#[derive(Clone, Debug)]
pub struct WebRtcConfig {
    /// WHIP (ingest) configuration.
    pub whip: WhipConfig,
    /// WHEP (playback) configuration.
    pub whep: WhepConfig,
    /// Session timeout duration.
    pub session_timeout: Duration,
    /// Maximum concurrent WebRTC sessions (0 = unlimited).
    pub max_sessions: usize,
    /// Maximum concurrent sessions per mount (0 = unlimited).
    pub max_sessions_per_mount: usize,
    /// Maximum lifetime of an active session.
    pub session_max_lifetime: Duration,
    /// Optional metrics registry for protocol-level counters.
    #[cfg(feature = "metrics")]
    pub metrics: Option<Arc<rtflow_core::metrics::MetricsRegistry>>,
    /// Data channel (SCTP/DCEP) configuration shared by WHIP and WHEP sessions.
    pub data_channels: DataChannelConfig,
}

impl Default for WebRtcConfig {
    fn default() -> Self {
        Self {
            whip: WhipConfig::default(),
            whep: WhepConfig::default(),
            session_timeout: Duration::from_secs(60),
            max_sessions: 64,
            max_sessions_per_mount: 16,
            session_max_lifetime: Duration::from_secs(12 * 60 * 60),
            #[cfg(feature = "metrics")]
            metrics: None,
            data_channels: DataChannelConfig::default(),
        }
    }
}

/// Create WebRTC HTTP handlers for WHIP and WHEP.
///
/// Returns two handlers:
/// 1. WHIP handler (for `/whip/*` routes)
/// 2. WHEP handler (for `/whep/*` routes)
///
/// Named WHIP/WHEP handler set. Prefer this over positional tuples.
pub struct WebRtcHandlers {
    pub whip: Handler,
    pub whep: Handler,
    /// 会话表：调用方可查某挂载点上在线的 WebRTC 会话数。
    pub sessions: Arc<SessionRegistry>,
}

/// Named-constructor variant of [`create_webrtc_handlers`].
pub fn create_webrtc_router(config: WebRtcConfig, mounts: Arc<MountRegistry>) -> WebRtcHandlers {
    let (whip, whep, sessions) = create_webrtc_handlers_with_registry(config, mounts);
    WebRtcHandlers {
        whip,
        whep,
        sessions,
    }
}

pub fn create_webrtc_handlers(
    config: WebRtcConfig,
    mounts: Arc<MountRegistry>,
) -> (Handler, Handler) {
    let (whip, whep, _sessions) = create_webrtc_handlers_with_registry(config, mounts);
    (whip, whep)
}

/// 同上，但把会话表一并交出来。
pub fn create_webrtc_handlers_with_registry(
    config: WebRtcConfig,
    mounts: Arc<MountRegistry>,
) -> (Handler, Handler, Arc<SessionRegistry>) {
    // Create shared session registry
    let sessions = match SessionRegistry::new_with_limits(
        config.session_timeout,
        config.max_sessions,
        config.max_sessions_per_mount,
        config.session_max_lifetime,
    ) {
        Ok(sessions) => {
            let sessions = sessions.with_data_channels(config.data_channels.clone());
            #[cfg(feature = "metrics")]
            let sessions = if let Some(metrics) = config.metrics.clone() {
                sessions.with_metrics(metrics)
            } else {
                sessions
            };
            Arc::new(sessions)
        }
        Err(e) => {
            tracing::error!("Failed to create WebRTC session registry: {e}");
            // Return dummy handlers that return 500
            let error_handler: Handler = Arc::new(|_req, mut writer| {
                Box::pin(async move {
                    writer
                        .write_body(500, "text/plain", b"WebRTC initialization failed")
                        .await?;
                    Ok(writer)
                })
            });
            return (
                error_handler.clone(),
                error_handler,
                Arc::new(SessionRegistry::new_infallible(Duration::from_secs(60))),
            );
        }
    };

    // Periodically reap expired sessions so abandoned WHIP/WHEP sessions
    // cannot accumulate in the registry. The task exits when the last
    // strong reference to the registry is dropped (server shutdown), so
    // it does not leak a worker slot indefinitely.
    {
        let cleanup_sessions = Arc::downgrade(&sessions);
        let cleanup_interval = config
            .session_timeout
            .checked_div(2)
            .unwrap_or_default()
            .max(Duration::from_secs(1));
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(cleanup_interval);
            loop {
                ticker.tick().await;
                let Some(sessions) = cleanup_sessions.upgrade() else {
                    break; // registry dropped: nothing left to reap
                };
                let removed = sessions.cleanup_expired().await;
                if removed > 0 {
                    tracing::info!("WebRTC: reaped {removed} expired session(s)");
                }
            }
        });
    }

    // WHIP handler
    let whip_config = config.whip.clone();
    let whip_mounts = mounts.clone();
    let whip_sessions = sessions.clone();
    let whip_handler: Handler = Arc::new(move |req, writer| {
        let mounts = whip_mounts.clone();
        let config = whip_config.clone();
        let sessions = whip_sessions.clone();
        let body = req.body.clone();
        Box::pin(async move {
            match req.method {
                rtflow_http::Method::Post => {
                    whip::handle_whip_post(&req, writer, &body, mounts, &config, sessions).await
                }
                rtflow_http::Method::Delete => {
                    whip::handle_whip_delete(&req, writer, sessions).await
                }
                rtflow_http::Method::Patch => {
                    whip::handle_whip_patch(&req, writer, &body, sessions).await
                }
                _ => whip::handle_whip_options(&req, writer).await,
            }
        })
    });

    // WHEP handler
    let whep_config = config.whep.clone();
    let whep_mounts = mounts.clone();
    let whep_sessions = sessions.clone();
    let whep_handler: Handler = Arc::new(move |req, writer| {
        let mounts = whep_mounts.clone();
        let config = whep_config.clone();
        let sessions = whep_sessions.clone();
        let body = req.body.clone();
        Box::pin(async move {
            match req.method {
                rtflow_http::Method::Post => {
                    whep::handle_whep_post(&req, writer, &body, mounts, &config, sessions).await
                }
                rtflow_http::Method::Delete => {
                    whep::handle_whep_delete(&req, writer, sessions).await
                }
                rtflow_http::Method::Patch => {
                    whep::handle_whep_patch(&req, writer, &body, sessions).await
                }
                _ => whep::handle_whep_options(&req, writer).await,
            }
        })
    });

    (whip_handler, whep_handler, sessions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults() {
        let config = WebRtcConfig::default();
        assert_eq!(config.whip.udp_addrs, vec!["0.0.0.0:0".to_string()]);
        assert_eq!(config.whep.udp_addrs, vec!["0.0.0.0:0".to_string()]);
        assert_eq!(config.session_timeout, Duration::from_secs(60));
    }
}
