//! WHEP (WebRTC-HTTP Egress Protocol) playback.
//!
//! The browser POSTs an SDP offer; the server creates a peer connection,
//! answers with the negotiated SDP (including gathered ICE candidates),
//! and streams the mount's media as RTP (H.264 video; Opus audio when the
//! source provides it — WebRTC has no AAC/G.711, so other audio codecs
//! are skipped until transcoding exists).

mod control;
mod handler;
mod media;
mod sdp;

pub use control::{handle_whep_delete, handle_whep_options, handle_whep_patch};
pub use handler::handle_whep_post;

use rtflow_core::error::Result;
use rtflow_http::ResponseWriter;

/// WHEP endpoint configuration.
#[derive(Clone, Debug)]
pub struct WhepConfig {
    /// ICE server URLs (STUN/TURN). Empty for LAN host-candidate only.
    pub ice_servers: Vec<String>,
    /// TURN username/credential.
    pub ice_username: String,
    pub ice_credential: String,
    /// `all` or `relay`.
    pub ice_transport_policy: String,
    /// Maximum media tracks accepted for one session.
    pub max_tracks: usize,
    /// Maximum local ICE candidates kept for the answer.
    pub max_ice_candidates: usize,
    /// Local UDP addresses to bind (e.g. `["0.0.0.0:0"]`).
    pub udp_addrs: Vec<String>,
    /// RTP packetization MTU (bytes, including headers).
    pub mtu: usize,
}

impl Default for WhepConfig {
    fn default() -> Self {
        Self {
            ice_servers: vec![],
            ice_username: String::new(),
            ice_credential: String::new(),
            ice_transport_policy: "all".into(),
            max_tracks: 2,
            max_ice_candidates: 64,
            udp_addrs: vec!["0.0.0.0:0".to_string()],
            mtu: 1200,
        }
    }
}

pub(super) fn session_id_from_path(path: &str) -> Option<String> {
    path.rsplit('/')
        .next()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

pub(super) async fn respond_plain(
    mut writer: ResponseWriter<rtflow_http::ConnWriter>,
    status: u16,
    msg: &str,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    writer
        .write_body(status, "text/plain", msg.as_bytes())
        .await?;
    Ok(writer)
}
