//! Post-connect WHEP SDP renegotiation and ICE restart.

use rtflow_core::error::{Error, Result};
use webrtc::peer_connection::RTCSessionDescription;

use super::{WhepClientSession, candidates_from_sdp, wait_for};

impl WhepClientSession {
    /// Renegotiate the session with a fresh SDP offer using WHEP PATCH
    /// (`application/sdp`) and apply the returned answer.
    ///
    /// Existing media and data channels remain in place. For an ICE restart use
    /// [`Self::restart_ice`]; adding SCTP/data channels after the initial
    /// exchange is not supported by the peer-connection stack, so keep
    /// `pre_negotiate_data_channels` (default) or configure `data_channels`.
    pub async fn renegotiate(&self) -> Result<()> {
        if self.closed {
            return Err(Error::Closed);
        }
        let session_url = self
            .session_url
            .clone()
            .ok_or_else(|| Error::Http("WHEP session has no URL for renegotiation".into()))?;
        let offer =
            self.pc.create_offer(None).await.map_err(|error| {
                Error::Media(format!("WHEP renegotiation create_offer: {error}"))
            })?;
        self.pc
            .set_local_description(offer.clone())
            .await
            .map_err(|error| {
                Error::Media(format!("WHEP renegotiation set_local_description: {error}"))
            })?;
        let offer_sdp = self.append_current_candidates(offer.sdp).await;
        self.send_renegotiation_offer(offer_sdp, session_url).await
    }

    /// Restart ICE for the session: gather fresh candidates, send a new offer
    /// through WHEP PATCH, apply the answer and refresh remote candidates.
    ///
    /// Data channels stay registered across the restart and are usable again
    /// once ICE/DTLS reconnects.
    pub async fn restart_ice(&self) -> Result<()> {
        if self.closed {
            return Err(Error::Closed);
        }
        let session_url = self
            .session_url
            .clone()
            .ok_or_else(|| Error::Http("WHEP session has no URL for ICE restart".into()))?;
        self.handler.reset_gathering().await;
        self.pc
            .restart_ice()
            .await
            .map_err(|error| Error::Media(format!("WHEP ICE restart: {error}")))?;
        let offer = self
            .pc
            .create_offer(None)
            .await
            .map_err(|error| Error::Media(format!("WHEP ICE restart create_offer: {error}")))?;
        self.pc
            .set_local_description(offer.clone())
            .await
            .map_err(|error| {
                Error::Media(format!("WHEP ICE restart set_local_description: {error}"))
            })?;
        if !wait_for(
            &self.handler.gathered_flag,
            &self.handler.gathered,
            self.request_timeout,
        )
        .await
        {
            return Err(Error::Media(
                "WHEP ICE restart candidate gathering timeout".into(),
            ));
        }
        let offer_sdp = self.append_current_candidates(offer.sdp).await;
        self.send_renegotiation_offer(offer_sdp, session_url).await
    }

    async fn append_current_candidates(&self, mut sdp: String) -> String {
        if !sdp.contains("a=candidate") {
            let candidates = self.handler.candidates.lock().await;
            for line in candidates.iter() {
                sdp.push_str("\r\n");
                sdp.push_str(line);
                sdp.push_str("\r\n");
            }
        }
        sdp
    }

    async fn send_renegotiation_offer(&self, offer_sdp: String, session_url: String) -> Result<()> {
        let mut request = self
            .http
            .patch(session_url)
            .header("Content-Type", "application/sdp")
            .header("Accept", "application/sdp");
        if let Some(authorization) = &self.authorization {
            request = request.header("Authorization", authorization);
        }
        if let Some(etag) = &self.etag {
            request = request.header("If-Match", etag);
        }
        let response = request
            .body(offer_sdp)
            .send()
            .await
            .map_err(|error| Error::Http(format!("WHEP PATCH renegotiation: {error}")))?;
        let status = response.status();
        let answer_sdp = response
            .text()
            .await
            .map_err(|error| Error::Http(format!("WHEP PATCH answer body: {error}")))?;
        if !status.is_success() {
            return Err(Error::Http(format!(
                "WHEP PATCH renegotiation failed: {} {}",
                status.as_u16(),
                answer_sdp.trim()
            )));
        }
        let answer = RTCSessionDescription::answer(answer_sdp.clone())
            .map_err(|error| Error::Http(format!("WHEP PATCH answer SDP: {error}")))?;
        self.pc
            .set_remote_description(answer)
            .await
            .map_err(|error| Error::Media(format!("WHEP PATCH set_remote_description: {error}")))?;
        for candidate in candidates_from_sdp(&answer_sdp) {
            let _ = self.pc.add_ice_candidate(candidate).await;
        }
        Ok(())
    }
}
