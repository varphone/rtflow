#![cfg(all(feature = "webrtc", feature = "http", feature = "server"))]

//! WHEP client end-to-end: the client connects to this repository WHEP server
//! over real ICE/DTLS/SRTP and receives H.264 access units.

use rtflow::client::whep::{WhepClient, WhepClientOptions};
use rtflow::http::{HttpConfig, HttpServer, Method};
use rtflow::media::{AccessUnit, Codec, MediaDescription, MediaKind, TrackDescription};
use rtflow::mount::{MountConfig, MountRegistry};
use rtflow::webrtc::{WebRtcConfig, create_webrtc_handlers};
use std::sync::Arc;
use std::time::Duration;

fn description() -> MediaDescription {
    MediaDescription {
        session_name: Arc::from("whep-client"),
        tracks: vec![TrackDescription {
            id: 0,
            kind: MediaKind::Video,
            codec: Codec::H264,
            clock_rate: 90_000,
            channels: None,
            payload_type: 96,
            fmtp: None,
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

fn idr_frame() -> Vec<u8> {
    let mut frame = Vec::new();
    frame.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x0a, 0xe9, 0x40]);
    frame.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80]);
    frame.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x00, 0x00]);
    frame
}

#[tokio::test]
async fn whep_client_receives_h264_access_units() {
    let mounts = Arc::new(MountRegistry::new(10));
    mounts
        .register(
            Arc::from("/live/stream"),
            MountConfig::Publisher {
                description: description(),
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();
    let publisher = mounts
        .get_handle("/live/stream")
        .unwrap()
        .publisher()
        .unwrap();

    let (_whip_handler, whep_handler) =
        create_webrtc_handlers(WebRtcConfig::default(), mounts.clone());
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    for method in [Method::Post, Method::Patch, Method::Delete] {
        http.add_route(method, "/whep/*", whep_handler.clone())
            .await;
    }
    http.run().await.unwrap();

    let mut session = WhepClient::connect(
        format!("http://{addr}/whep/live/stream"),
        WhepClientOptions::default(),
    )
    .await
    .expect("WHEP connect");

    // Publish a keyframe-led burst; the WHEP play task packetizes it.
    let frame = idr_frame();
    for index in 0..30u32 {
        publisher
            .push(AccessUnit {
                nal_offsets: None,
                track_id: 0,
                codec: Codec::H264,
                pts: Duration::from_millis(u64::from(index) * 33),
                dts: None,
                rtp_timestamp: index * 3000,
                is_keyframe: index == 0,
                data: frame.clone().into(),
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let mut units = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while units.len() < 3 && tokio::time::Instant::now() < deadline {
        if let Some(unit) = session.next_timeout(Duration::from_secs(2)).await.unwrap() {
            units.push(unit);
        }
    }
    assert!(
        units.len() >= 3,
        "WHEP client received {} access units",
        units.len()
    );
    assert!(
        units.iter().all(|unit| unit.codec == Codec::H264),
        "every unit must be H.264"
    );
    for pair in units.windows(2) {
        assert!(
            pair[1].pts >= pair[0].pts,
            "timestamps must not go backwards"
        );
    }
    session.close().await.unwrap();
}
