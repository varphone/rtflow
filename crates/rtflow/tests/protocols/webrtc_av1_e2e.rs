#![cfg(all(feature = "webrtc", feature = "http-server", feature = "rtsp-server"))]

//! AV1 end-to-end WebRTC tests: WHIP publish and WHEP playback of AV1 RTP
//! over real ICE/DTLS/SRTP sessions on loopback UDP.

use std::sync::Arc;
use std::time::Duration;

use rtc::rtp_transceiver::rtp_sender::RtpCodecKind;
use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
use rtflow::http::{HttpConfig, HttpServer, Method};
use rtflow::media::{AccessUnit, Codec, MediaDescription, MediaKind, TrackDescription};
use rtflow::mount::{MountConfig, MountRegistry};
use rtflow::webrtc::{WebRtcConfig, create_webrtc_handlers};
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_remote::TrackRemoteEvent;
use webrtc::media_stream::{MediaStreamId, MediaStreamTrack, MediaStreamTrackId};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, RTCConfigurationBuilder, RTCSessionDescription,
};

use super::webrtc_browser::{BrowserHandler, http_post};

fn av1_description(fmtp: Option<&str>) -> MediaDescription {
    MediaDescription {
        session_name: Arc::from("av1-e2e"),
        tracks: vec![TrackDescription {
            simulcast_id: None,
            extradata: Default::default(),
            id: 0,
            kind: MediaKind::Video,
            codec: Codec::AV1,
            clock_rate: 90_000,
            channels: None,
            payload_type: 96,
            fmtp: fmtp.map(Arc::from),
            control: Arc::from("trackID=0"),
            crypto: None,
            width: Some(640),
            height: Some(360),
            frame_rate: Some((30, 1)),
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
        }],
        connection: None,
    }
}

/// Minimal structurally valid AV1 access unit: sequence-header OBU,
/// metadata OBU and a small frame OBU (same shape as the RTP packetizer
/// unit tests use).
fn av1_frame() -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&[0x0a, 0x02, 0xaa, 0xbb]);
    v.extend_from_slice(&[0x1a, 0x03, 0x01, 0x02, 0x03]);
    v.extend_from_slice(&[0x32, 0x06, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55]);
    v
}

pub(crate) async fn browser_pc() -> (impl PeerConnection, BrowserHandler) {
    let mut media_engine = webrtc::peer_connection::MediaEngine::default();
    media_engine.register_default_codecs().unwrap();
    let handler = BrowserHandler {
        candidates: Arc::new(tokio::sync::Mutex::new(Vec::new())),
        track: Arc::new(tokio::sync::Mutex::new(None)),
        connected: Arc::new(tokio::sync::Notify::new()),
    };
    let browser = PeerConnectionBuilder::new()
        .with_configuration(RTCConfigurationBuilder::default().build())
        .with_media_engine(media_engine)
        .with_handler(Arc::new(handler.clone()))
        .with_udp_addrs(vec!["127.0.0.1:0".to_string()])
        .build()
        .await
        .unwrap();
    (browser, handler)
}

/// Create an offer, exchange it with the WHIP/WHEP endpoint and feed the
/// answer candidates back. Returns the answer SDP; waits until the
/// peer connection reports Connected (ICE and DTLS done).
pub(crate) async fn exchange_offer_answer(
    browser: &impl PeerConnection,
    handler: &BrowserHandler,
    addr: std::net::SocketAddr,
    path: &str,
) -> String {
    let offer = browser.create_offer(None).await.unwrap();
    browser.set_local_description(offer.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), handler.connected.notified())
        .await
        .expect("browser ICE gathering timeout");
    let mut offer_sdp = offer.sdp.clone();
    if !offer_sdp.contains("a=candidate") {
        let candidates = handler.candidates.lock().await;
        for line in candidates.iter() {
            offer_sdp.push_str("\r\n");
            offer_sdp.push_str(line);
            offer_sdp.push_str("\r\n");
        }
    }
    let (status, _headers, answer) = http_post(addr, path, &offer_sdp).await;
    assert_eq!(status, 201, "signaling POST {path} failed: {answer}");

    let answer_sdp = answer.clone();
    let answer_desc = RTCSessionDescription::answer(answer).unwrap();
    browser.set_remote_description(answer_desc).await.unwrap();
    let mut section = 0u16;
    let mut mid: Option<String> = None;
    for line in answer_sdp.lines() {
        if line.starts_with("m=") {
            section += 1;
            mid = None;
        } else if let Some(m) = line.strip_prefix("a=mid:") {
            mid = Some(m.trim().to_string());
        } else if let Some(c) = line.strip_prefix("a=candidate:") {
            let init = webrtc::peer_connection::RTCIceCandidateInit {
                candidate: format!("candidate:{c}"),
                sdp_mid: mid.clone(),
                sdp_mline_index: Some(section),
                username_fragment: None,
                url: None,
            };
            if let Err(e) = browser.add_ice_candidate(init).await {
                tracing::debug!("browser add_ice_candidate failed: {e}");
            }
        }
    }

    tokio::time::timeout(Duration::from_secs(5), handler.connected.notified())
        .await
        .expect("browser ICE never connected");
    answer_sdp
}

#[tokio::test]
async fn whep_streams_av1_rtp_over_real_ice_dtls_srtp() {
    // Server: mount + WHEP handler.
    let mounts = Arc::new(MountRegistry::new(10));
    mounts
        .register(
            Arc::from("/live/av1"),
            MountConfig::Publisher {
                description: av1_description(Some("profile-id=0")),
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();
    let publisher = mounts.get_handle("/live/av1").unwrap().publisher().unwrap();

    let (_whip_handler, whep_handler) =
        create_webrtc_handlers(WebRtcConfig::default(), mounts.clone());
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Post, "/whep/live/av1", whep_handler)
        .await;
    http.run().await.unwrap();

    // Browser: recvonly peer connection.
    let (browser, handler) = browser_pc().await;
    browser
        .add_transceiver_from_kind(
            RtpCodecKind::Video,
            Some(RTCRtpTransceiverInit {
                direction: RTCRtpTransceiverDirection::Recvonly,
                streams: vec![],
                send_encodings: vec![],
            }),
        )
        .await
        .unwrap();

    let answer = exchange_offer_answer(&browser, &handler, addr, "/whep/live/av1").await;
    assert!(
        answer.to_ascii_lowercase().contains("av1"),
        "WHEP answer must negotiate AV1: {answer}"
    );

    // Publish AV1 access units from the mount side.
    let frame = av1_frame();
    for i in 0..30u32 {
        publisher
            .push(AccessUnit {
                nal_offsets: None,
                track_id: 0,
                codec: Codec::AV1,
                pts: Duration::from_millis(u64::from(i) * 33),
                dts: None,
                rtp_timestamp: i * 3000,
                is_keyframe: i == 0,
                data: frame.clone().into(),
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let track = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(track) = handler.track.lock().await.clone() {
                return track;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("remote track never arrived");

    let mut received = 0usize;
    let mut negotiated_mime = String::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match track.poll().await {
                Some(TrackRemoteEvent::OnRtpPacket(packet)) => {
                    if negotiated_mime.is_empty()
                        && let Some(codec) = track.codec(packet.header.ssrc).await
                    {
                        negotiated_mime = codec.mime_type.clone();
                    }
                    received += 1;
                    if received >= 3 {
                        return;
                    }
                }
                Some(_) => {}
                None => return,
            }
        }
    })
    .await;
    assert!(received >= 3, "browser received {received} AV1 packets");
    assert!(
        negotiated_mime.to_ascii_lowercase().contains("av1"),
        "negotiated codec must be AV1, got {negotiated_mime}"
    );

    browser.close().await.unwrap();
}

#[tokio::test]
async fn whip_receives_av1_rtp_over_real_ice_dtls_srtp() {
    // Server: publisher mount + WHIP handler.
    let mounts = Arc::new(MountRegistry::new(10));
    mounts
        .register(
            Arc::from("/live/av1cam"),
            MountConfig::Publisher {
                description: av1_description(None),
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();
    let mount = mounts.get_handle("/live/av1cam").unwrap();
    let mut frames_rx = mount.subscribe();

    let (whip_handler, _whep_handler) =
        create_webrtc_handlers(WebRtcConfig::default(), mounts.clone());
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Post, "/whip/live/av1cam", whip_handler)
        .await;
    http.run().await.unwrap();

    // Browser: sendonly AV1 peer connection.
    let (browser, handler) = browser_pc().await;
    let send_ssrc: u32 = 0x1a2b_3c4d;
    let track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
        MediaStreamId::from("browser-av1cam".to_string()),
        MediaStreamTrackId::from("video-0".to_string()),
        "browser av1 video".to_string(),
        RtpCodecKind::Video,
        vec![rtc::rtp_transceiver::rtp_sender::RTCRtpEncodingParameters {
            rtp_coding_parameters: rtc::rtp_transceiver::rtp_sender::RTCRtpCodingParameters {
                ssrc: Some(send_ssrc),
                ..Default::default()
            },
            active: true,
            codec: rtc::rtp_transceiver::rtp_sender::RTCRtpCodec {
                mime_type: "video/AV1".to_string(),
                clock_rate: 90_000,
                channels: 0,
                sdp_fmtp_line: "profile-id=0".to_string(),
                rtcp_feedback: vec![],
            },
            ..Default::default()
        }],
    )));
    let sender = browser.add_track(track.clone()).await.unwrap();

    let _answer = exchange_offer_answer(&browser, &handler, addr, "/whip/live/av1cam").await;

    // Send AV1 RTP packets (packetized by rtflow, so the server sees the
    // real AV1 aggregation-header payload format).
    let send_params = sender.get_parameters().await.unwrap();
    let send_pt = send_params
        .rtp_parameters
        .codecs
        .iter()
        .find(|c| c.rtp_codec.mime_type.to_ascii_uppercase().contains("AV1"))
        .map(|c| c.payload_type)
        .unwrap_or(96);
    let frame = av1_frame();
    let mut packetizer =
        rtflow::rtp::Packetizer::new(Codec::AV1, send_pt, send_ssrc, 1200).unwrap();
    for i in 0..20u32 {
        let units = packetizer
            .packetize(&AccessUnit {
                nal_offsets: None,
                track_id: 0,
                codec: Codec::AV1,
                pts: Duration::from_millis(u64::from(i) * 33),
                dts: None,
                rtp_timestamp: i * 3000,
                is_keyframe: i == 0,
                data: frame.clone().into(),
            })
            .unwrap();
        for p in units {
            let rtp = rtc::rtp::packet::Packet {
                header: rtc::rtp::Header {
                    version: 2,
                    marker: p.header.marker,
                    payload_type: p.header.payload_type,
                    sequence_number: p.header.sequence,
                    timestamp: p.header.timestamp,
                    ssrc: p.header.ssrc,
                    ..Default::default()
                },
                payload: p.payload,
            };
            if track.write_rtp(rtp).await.is_err() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // The server must depacketize and push AV1 frames to the mount.
    let mut received = 0usize;
    let mut saw_exact_frame = false;
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match frames_rx.recv().await {
                Ok(unit) => {
                    if unit.codec == Codec::AV1 {
                        received += 1;
                        if unit.data[..] == frame[..] {
                            saw_exact_frame = true;
                        }
                        if received >= 3 {
                            return;
                        }
                    }
                }
                Err(_) => return,
            }
        }
    })
    .await;
    assert!(
        received >= 3,
        "server received {received} AV1 frames (expected >= 3)"
    );
    assert!(saw_exact_frame, "depacketized payload must round-trip");

    let _ = sender;
    browser.close().await.unwrap();
}
