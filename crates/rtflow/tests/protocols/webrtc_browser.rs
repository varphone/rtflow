#![cfg(all(feature = "webrtc", feature = "http-server", feature = "rtsp-server"))]

//! Shared browser-side peer-connection helpers for the WebRTC e2e tests.

use std::sync::Arc;

use webrtc::media_stream::track_remote::TrackRemote;
use webrtc::peer_connection::{
    PeerConnectionEventHandler, RTCIceConnectionState, RTCIceGatheringState,
    RTCPeerConnectionIceEvent, RTCPeerConnectionState,
};

/// Browser-side handler: collects local candidates, records the incoming
/// track, and signals ICE connection state.
#[derive(Clone)]
pub(crate) struct BrowserHandler {
    pub(crate) candidates: Arc<tokio::sync::Mutex<Vec<String>>>,
    pub(crate) track: Arc<tokio::sync::Mutex<Option<Arc<dyn TrackRemote>>>>,
    pub(crate) connected: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for BrowserHandler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(init) = event.candidate.to_json() {
            let mut line = format!("a={}", init.candidate);
            if let Some(mid) = init.sdp_mid {
                line.push_str(&format!("\r\na=mid:{mid}"));
            }
            self.candidates.lock().await.push(line);
        }
    }

    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.connected.notify_waiters();
        }
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        *self.track.lock().await = Some(track);
    }

    async fn on_ice_connection_state_change(&self, _state: RTCIceConnectionState) {}

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        // RTCPeerConnectionState::Connected means ICE *and* DTLS are done
        // and SRTP contexts are installed — only then is it safe to push
        // media packets.
        if state == RTCPeerConnectionState::Connected {
            self.connected.notify_waiters();
        }
    }
}

/// Simple HTTP POST helper returning (status, headers, body).
pub(crate) async fn http_post(
    addr: std::net::SocketAddr,
    path: &str,
    body: &str,
) -> (u16, String, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         Content-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, head.to_string(), body.to_string())
}
