//! RTMP (Real-Time Messaging Protocol) server support.
//!
//! Provides an RTMP server that accepts publish and play connections,
//! integrating with the shared mount registry for cross-protocol interop.
//!
//! # Features
//!
//! - Simple handshake (C0/C1/C2 + S0/S1/S2)
//! - Chunk stream protocol (fmt 0-3, configurable chunk size)
//! - AMF0 command encoding/decoding
//! - H.264/H.265 video + AAC audio via FLV tag format
//! - Publish: RTMP -> AccessUnit -> mount (playable via RTSP/HLS/FLV)
//! - Play: mount -> AccessUnit -> FLV tags -> RTMP (viewable via FFmpeg)
//!
//! # Example
//!
//! ```no_run
//! use rtflow_rtmp::RtmpServer;
//! use rtflow_mount::MountRegistry;
//! use std::sync::Arc;
//!
//! # async fn example() -> rtflow_core::error::Result<()> {
//! let mounts = Arc::new(MountRegistry::new(100));
//! let server = RtmpServer::bind("0.0.0.0:1935", mounts).await?;
//! server.run().await?;
//! # Ok(())
//! # }
//! ```
#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
pub mod amf;
pub mod chunk;
pub mod client;
pub mod command;
pub mod flv;
pub mod handshake;
pub mod session;

use session::{RtmpSessionConfig, serve_rtmp_session};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use rtflow_core::error::{Error, Result as RtflowResult};
use rtflow_mount::MountRegistry;

/// RTMP server configuration.
#[derive(Clone, Debug)]
pub struct RtmpConfig {
    /// Bind address.
    pub bind_addr: SocketAddr,
    /// Session configuration.
    pub session: RtmpSessionConfig,
    /// Maximum concurrent connections.
    pub max_connections: usize,
    /// Optional metrics registry for protocol-level counters.
    #[cfg(feature = "metrics")]
    pub metrics: Option<Arc<rtflow_core::metrics::MetricsRegistry>>,
    /// TLS configuration (RTMPS); `None` serves plaintext RTMP.
    #[cfg(feature = "tls")]
    pub tls: Option<Arc<rtflow_security::TlsServerConfig>>,
}

impl Default for RtmpConfig {
    fn default() -> Self {
        Self {
            bind_addr: std::net::SocketAddr::from(([0, 0, 0, 0], 1935)),
            session: RtmpSessionConfig::default(),
            max_connections: 100,
            #[cfg(feature = "metrics")]
            metrics: None,
            #[cfg(feature = "tls")]
            tls: None,
        }
    }
}

/// RTMP server that accepts publish/play connections.
pub struct RtmpServer {
    listener: TcpListener,
    mounts: Arc<MountRegistry>,
    config: RtmpConfig,
    cancel: CancellationToken,
}

impl Drop for RtmpServer {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl RtmpServer {
    /// Bind an RTMP server to the given address.
    pub async fn bind(
        addr: impl tokio::net::ToSocketAddrs,
        mounts: Arc<MountRegistry>,
    ) -> RtflowResult<Self> {
        let listener = TcpListener::bind(&addr)
            .await
            .map_err(|e| Error::Rtmp(format!("bind: {e}")))?;

        let local_addr = listener.local_addr().ok();
        info!("RTMP server listening on {:?}", local_addr);

        Ok(Self {
            listener,
            mounts,
            config: RtmpConfig::default(),
            cancel: CancellationToken::new(),
        })
    }

    /// Create an RTMP server with full configuration.
    pub async fn with_config(config: RtmpConfig, mounts: Arc<MountRegistry>) -> RtflowResult<Self> {
        let listener = TcpListener::bind(config.bind_addr)
            .await
            .map_err(|e| Error::Rtmp(format!("bind {}: {e}", config.bind_addr)))?;

        info!("RTMP server listening on {}", config.bind_addr);

        Ok(Self {
            listener,
            mounts,
            config,
            cancel: CancellationToken::new(),
        })
    }

    /// Get the local address the server is bound to.
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Get a cancellation token for graceful shutdown.
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// Run the server accept loop until cancelled.
    pub async fn run(self) -> RtflowResult<()> {
        let semaphore = Arc::new(tokio::sync::Semaphore::new(self.config.max_connections));
        #[cfg(feature = "tls")]
        let tls_acceptor = self
            .config
            .tls
            .as_ref()
            .map(|tls| tokio_rustls::TlsAcceptor::from(tls.server_config()));
        #[cfg(feature = "tls")]
        let tls_timeout = self
            .config
            .tls
            .as_ref()
            .map(|tls| tls.handshake_timeout)
            .unwrap_or(std::time::Duration::from_secs(5));

        loop {
            tokio::select! {
                _ = self.cancel.cancelled() => {
                    info!("RTMP server shutting down");
                    break;
                }
                result = self.listener.accept() => {
                    let (stream, peer) = match result {
                        Ok(conn) => conn,
                        Err(e) => {
                            warn!("RTMP accept error: {e}");
                            continue;
                        }
                    };
                    // RTMP carries many small control messages interleaved
                    // with media; Nagle would add up to 40ms of latency.
                    let _ = stream.set_nodelay(true);

                    let permit = match semaphore.clone().try_acquire_owned() {
                        Ok(p) => p,
                        Err(_) => {
                            debug!("RTMP: connection limit reached, rejecting {peer}");
                            continue;
                        }
                    };

                    let mounts = self.mounts.clone();
                    let config = self.config.session.clone();
                    let cancel = self.cancel.clone();
                    #[cfg(feature = "metrics")]
                    let metrics = self.config.metrics.clone();

                    #[cfg(feature = "tls")]
                    let tls_acceptor = tls_acceptor.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        #[cfg(feature = "metrics")]
                        if let Some(ref m) = metrics {
                            use std::sync::atomic::Ordering;
                            m.rtmp_connections_total.fetch_add(1, Ordering::Relaxed);
                        }
                        #[cfg(feature = "tls")]
                        let conn_stream = if let Some(acceptor) = tls_acceptor {
                            match tokio::time::timeout(tls_timeout, acceptor.accept(stream)).await {
                                Ok(Ok(tls_stream)) => ConnStream::Tls(Box::new(tls_stream)),
                                Ok(Err(error)) => {
                                    debug!("RTMP: TLS handshake failed from {peer}: {error}");
                                    return;
                                }
                                Err(_) => {
                                    debug!("RTMP: TLS handshake timed out from {peer}");
                                    return;
                                }
                            }
                        } else {
                            ConnStream::Plain(stream)
                        };
                        #[cfg(not(feature = "tls"))]
                        let conn_stream = ConnStream::Plain(stream);
                        let result = serve_rtmp_session(
                            conn_stream,
                            Some(peer),
                            mounts,
                            config,
                            cancel,
                            #[cfg(feature = "metrics")]
                            metrics.clone(),
                        )
                        .await;
                        if let Err(e) = result {
                            debug!("RTMP session error from {peer}: {e}");
                        }
                    });
                }
            }
        }

        Ok(())
    }

    /// Shutdown the server.
    pub fn shutdown(&self) {
        self.cancel.cancel();
    }
}

enum ConnStream {
    Plain(tokio::net::TcpStream),
    #[cfg(feature = "tls")]
    Tls(Box<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>),
}

impl tokio::io::AsyncRead for ConnStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            ConnStream::Plain(stream) => std::pin::Pin::new(stream).poll_read(cx, buf),
            #[cfg(feature = "tls")]
            ConnStream::Tls(stream) => std::pin::Pin::new(stream.as_mut()).poll_read(cx, buf),
        }
    }
}

impl tokio::io::AsyncWrite for ConnStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            ConnStream::Plain(stream) => std::pin::Pin::new(stream).poll_write(cx, buf),
            #[cfg(feature = "tls")]
            ConnStream::Tls(stream) => std::pin::Pin::new(stream.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            ConnStream::Plain(stream) => std::pin::Pin::new(stream).poll_flush(cx),
            #[cfg(feature = "tls")]
            ConnStream::Tls(stream) => std::pin::Pin::new(stream.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            ConnStream::Plain(stream) => std::pin::Pin::new(stream).poll_shutdown(cx),
            #[cfg(feature = "tls")]
            ConnStream::Tls(stream) => std::pin::Pin::new(stream.as_mut()).poll_shutdown(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn server_binds_and_shuts_down() {
        let mounts = Arc::new(MountRegistry::new(10));
        let config = RtmpConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            ..Default::default()
        };
        let server = RtmpServer::with_config(config, mounts).await.unwrap();
        let addr = server.local_addr().unwrap();
        assert_ne!(addr.port(), 0);

        let cancel = server.cancellation_token();
        let handle = tokio::spawn(server.run());

        // Give it a moment to start
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        cancel.cancel();

        handle.await.unwrap().unwrap();
    }
}
