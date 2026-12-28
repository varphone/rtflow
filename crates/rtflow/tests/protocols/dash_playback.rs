#![cfg(all(feature = "dash", feature = "http-server", feature = "rtsp-server"))]

//! DASH playback integration tests.
//!
//! Verifies the DASH HTTP endpoints (MPD, init segment, media segments)
//! by publishing frames directly to a mount and querying via HTTP.

use bytes::Bytes;
use rtflow::dash::ll::{LlDashConfig, create_ll_dash_handlers};
use rtflow::dash::{DashConfig, create_dash_handlers};
use rtflow::http::{HttpConfig, HttpServer, Method};
use rtflow::media::{AccessUnit, Codec, MediaDescription, MediaKind, TrackDescription};
use rtflow::mount::MountRegistry;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn h264_description() -> MediaDescription {
    MediaDescription {
        session_name: Arc::from("dash-test"),
        tracks: vec![TrackDescription {
            simulcast_id: None,
            extradata: Default::default(),
            id: 0,
            kind: MediaKind::Video,
            codec: Codec::H264,
            clock_rate: 90_000,
            channels: None,
            payload_type: 96,
            fmtp: Some(Arc::from("packetization-mode=1")),
            control: Arc::from("trackID=0"),
            crypto: None,
            width: Some(1280),
            height: Some(720),
            frame_rate: Some((25, 1)),
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
        }],
        connection: None,
    }
}

fn ll_h264_description() -> MediaDescription {
    let mut description = h264_description();
    description.tracks[0].fmtp = Some(Arc::from(
        "packetization-mode=1; sprop-parameter-sets=Z0IAHqtAUA==,aM44gA==",
    ));
    description
}

fn h264_keyframe(seq: u32) -> AccessUnit {
    // Minimal Annex-B H.264 keyframe (SPS + PPS + IDR)
    let mut data = Vec::new();
    data.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]); // start code
    data.extend_from_slice(&[0x67, 0x42, 0x00, 0x1e, 0xab, 0x40, 0x50]); // SPS
    data.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    data.extend_from_slice(&[0x68, 0xce, 0x38, 0x80]); // PPS
    data.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    data.extend_from_slice(&[0x65, 0x88, 0x80, 0x40, 0x00, 0x01, 0x02]); // IDR
    AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec: Codec::H264,
        pts: Duration::from_millis(seq as u64 * 40),
        dts: None,
        rtp_timestamp: seq * 3600,
        is_keyframe: true,
        data: Bytes::from(data),
    }
}

fn h264_keyframe_track(track_id: u8, seq: u32) -> AccessUnit {
    let mut frame = h264_keyframe(seq);
    frame.track_id = track_id;
    frame
}

fn h264_interframe_track(track_id: u8, seq: u32) -> AccessUnit {
    let mut frame = h264_interframe(seq);
    frame.track_id = track_id;
    frame
}

fn h264_interframe(seq: u32) -> AccessUnit {
    let mut data = Vec::new();
    data.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    data.extend_from_slice(&[0x41, 0x9a, 0x00, 0x10, 0x00, 0x01]);
    AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec: Codec::H264,
        pts: Duration::from_millis(seq as u64 * 40),
        dts: None,
        rtp_timestamp: seq * 3600,
        is_keyframe: false,
        data: Bytes::from(data),
    }
}

/// Simple HTTP GET request, returns (status_code, body).
async fn http_get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8_lossy(&response).to_string();

    let status = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);

    // Body is after \r\n\r\n
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();

    (status, body)
}

#[tokio::test]
async fn dash_mpd_returns_503_without_publisher() {
    let mounts = Arc::new(MountRegistry::new(10));
    let mount = mounts
        .register(
            Arc::from("/live/test"),
            rtflow::mount::MountConfig::Publisher {
                description: h264_description(),
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();

    let config = DashConfig {
        segment_duration: Duration::from_millis(200),
        segment_count: 3,
        ..Default::default()
    };
    let (mpd_handler, _seg_handler, _init_handler) = create_dash_handlers(config, &mount);

    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Get, "/live/test/manifest.mpd", mpd_handler)
        .await;
    http.run().await.unwrap();

    // No segments yet -> 503
    let (status, body) = http_get(addr, "/live/test/manifest.mpd").await;
    assert_eq!(status, 503);
    assert!(body.contains("MPD") || body.contains("No segments"));

    http.shutdown();
}

#[tokio::test]
async fn dash_mpd_and_segments_after_publish() {
    let mounts = Arc::new(MountRegistry::new(10));
    let mount = mounts
        .register(
            Arc::from("/live/cam"),
            rtflow::mount::MountConfig::Publisher {
                description: h264_description(),
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();

    let config = DashConfig {
        segment_duration: Duration::from_millis(200),
        segment_count: 5,
        ..Default::default()
    };
    let (mpd_handler, seg_handler, init_handler) = create_dash_handlers(config, &mount);

    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Get, "/live/cam/manifest.mpd", mpd_handler)
        .await;
    http.add_route(Method::Get, "/live/cam/init.mp4", init_handler)
        .await;
    http.add_route(Method::Get, "/live/cam/segment_{seq}.m4s", seg_handler)
        .await;
    http.run().await.unwrap();

    // Publish frames to generate segments
    let publisher = mount.publisher().unwrap();
    for i in 0..50 {
        let frame = if i % 10 == 0 {
            h264_keyframe(i)
        } else {
            h264_interframe(i)
        };
        let _ = publisher.push(frame);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Wait for segmenter to process
    tokio::time::sleep(Duration::from_millis(500)).await;

    // MPD should now be available
    let (status, body) = http_get(addr, "/live/cam/manifest.mpd").await;
    assert_eq!(status, 200, "MPD should return 200 after publishing");
    assert!(
        body.contains("MPD") || body.contains("mpd"),
        "Body should contain MPD XML"
    );
    assert!(
        body.contains("SegmentTemplate") || body.contains("Representation"),
        "MPD should contain segment info"
    );

    // Init segment should be available
    let (status, _body) = http_get(addr, "/live/cam/init.mp4").await;
    assert_eq!(status, 200, "Init segment should return 200");

    http.shutdown();
}

fn attribute<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let start = xml.find(&needle)? + needle.len();
    let rest = &xml[start..];
    Some(&rest[..rest.find('"')?])
}

fn last_segment_time(xml: &str) -> Option<u64> {
    xml.rsplit("<S t=\"")
        .next()?
        .split('"')
        .next()?
        .parse()
        .ok()
}

#[tokio::test]
async fn dash_timeline_continues_after_publisher_reconnect() {
    let mounts = Arc::new(MountRegistry::new(10));
    let mount = mounts
        .register(
            Arc::from("/live/reconnect"),
            rtflow::mount::MountConfig::Publisher {
                description: h264_description(),
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();
    let config = DashConfig {
        segment_duration: Duration::from_millis(200),
        segment_count: 5,
        ..Default::default()
    };
    let (mpd_handler, _seg_handler, _init_handler) = create_dash_handlers(config, &mount);
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Get, "/live/reconnect/manifest.mpd", mpd_handler)
        .await;
    http.run().await.unwrap();
    let publisher = mount.publisher().unwrap();
    for i in 0..400u32 {
        let frame = if i % 10 == 0 {
            h264_keyframe(i)
        } else {
            h264_interframe(i)
        };
        let _ = publisher.push(frame);
        tokio::time::sleep(Duration::from_millis(4)).await;
    }
    let mut first = String::new();
    for _ in 0..60 {
        let (status, body) = http_get(addr, "/live/reconnect/manifest.mpd").await;
        if status == 200 && last_segment_time(&body).is_some_and(|time| time > 0) {
            first = body;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!first.is_empty(), "no MPD before reconnect");
    let ast = attribute(&first, "availabilityStartTime")
        .unwrap_or_default()
        .to_owned();
    let before = last_segment_time(&first).unwrap();

    // New timestamp epoch with a keyframe: the segmenter resets, the DASH
    // timeline must continue after the previous segment.
    for i in 0..100u32 {
        let frame = if i % 10 == 0 {
            h264_keyframe(i)
        } else {
            h264_interframe(i)
        };
        let _ = publisher.push(frame);
        tokio::time::sleep(Duration::from_millis(4)).await;
    }
    let mut after = 0;
    for _ in 0..60 {
        let (status, body) = http_get(addr, "/live/reconnect/manifest.mpd").await;
        if status == 200 && last_segment_time(&body).is_some_and(|time| time > before) {
            after = last_segment_time(&body).unwrap();
            assert_eq!(
                attribute(&body, "availabilityStartTime"),
                Some(ast.as_str())
            );
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        after > before,
        "timeline did not continue: before={before} after={after}"
    );
    http.shutdown();
}

#[tokio::test]
async fn dash_multi_video_representations() {
    let mut description = h264_description();
    let mut second = description.tracks[0].clone();
    second.id = 1;
    second.width = Some(640);
    second.height = Some(360);
    second.control = Arc::from("trackID=1");
    description.tracks.push(second);

    let mounts = Arc::new(MountRegistry::new(10));
    let mount = mounts
        .register(
            Arc::from("/live/multi"),
            rtflow::mount::MountConfig::Publisher {
                description,
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();
    let config = DashConfig {
        segment_duration: Duration::from_millis(200),
        segment_count: 5,
        ..Default::default()
    };
    let (mpd_handler, seg_handler, init_handler) = create_dash_handlers(config, &mount);
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Get, "/live/multi/manifest.mpd", mpd_handler)
        .await;
    http.add_route(
        Method::Get,
        "/live/multi/video-0-init.mp4",
        init_handler.clone(),
    )
    .await;
    http.add_route(Method::Get, "/live/multi/video-1-init.mp4", init_handler)
        .await;
    http.add_route(
        Method::Get,
        "/live/multi/video-0-{seq}.m4s",
        seg_handler.clone(),
    )
    .await;
    http.add_route(Method::Get, "/live/multi/video-1-{seq}.m4s", seg_handler)
        .await;
    http.run().await.unwrap();

    let publisher = mount.publisher().unwrap();
    for i in 0..120u32 {
        for track in [0u8, 1] {
            let frame = if i % 10 == 0 {
                h264_keyframe_track(track, i)
            } else {
                h264_interframe_track(track, i)
            };
            let _ = publisher.push(frame);
        }
        tokio::time::sleep(Duration::from_millis(4)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;

    let (status, body) = http_get(addr, "/live/multi/manifest.mpd").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body.matches("<Representation id=\"video-").count(),
        2,
        "{body}"
    );
    assert!(body.contains("video-0-init.mp4"), "{body}");
    assert!(body.contains("video-1-init.mp4"), "{body}");
    let start = body
        .split("startNumber=\"")
        .nth(1)
        .and_then(|value| value.split('"').next())
        .unwrap_or("0");
    for path in [
        "/live/multi/video-0-init.mp4".to_string(),
        "/live/multi/video-1-init.mp4".to_string(),
        format!("/live/multi/video-0-{start}.m4s"),
        format!("/live/multi/video-1-{start}.m4s"),
    ] {
        let (status, _) = http_get(addr, &path).await;
        assert_eq!(status, 200, "{path}");
    }
    http.shutdown();
}

#[tokio::test]
async fn dash_hot_reconfigure_rewrites_manifest_urls() {
    let mounts = Arc::new(MountRegistry::new(10));
    let mount = mounts
        .register(
            Arc::from("/live/reconfig"),
            rtflow::mount::MountConfig::Publisher {
                description: h264_description(),
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();
    let config = DashConfig {
        segment_duration: Duration::from_millis(200),
        segment_count: 5,
        ..Default::default()
    };
    let (mpd_handler, _seg_handler, _init_handler) = create_dash_handlers(config, &mount);
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Get, "/live/reconfig/manifest.mpd", mpd_handler)
        .await;
    http.run().await.unwrap();

    let publisher = mount.publisher().unwrap();
    for i in 0..25 {
        let frame = if i % 10 == 0 {
            h264_keyframe(i)
        } else {
            h264_interframe(i)
        };
        let _ = publisher.push(frame);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (status, before) = http_get(addr, "/live/reconfig/manifest.mpd").await;
    assert_eq!(status, 200);
    assert!(
        !before.contains("g=1"),
        "initial manifest must not carry a reconfiguration token: {before}"
    );

    // Simulate a publisher changing resolution in place.
    let mut reconfigured = h264_description();
    reconfigured.tracks[0].width = Some(640);
    reconfigured.tracks[0].height = Some(360);
    mount.update_description(reconfigured).unwrap();
    for i in 100..135 {
        let frame = if i % 10 == 0 {
            h264_keyframe(i)
        } else {
            h264_interframe(i)
        };
        let _ = publisher.push(frame);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
    let (status, after) = http_get(addr, "/live/reconfig/manifest.mpd").await;
    assert_eq!(status, 200);
    assert!(
        after.contains("g=1"),
        "reconfigured manifest must use fresh init/segment URLs: {after}"
    );
    assert!(
        after.contains("640"),
        "MPD should advertise new width: {after}"
    );
    http.shutdown();
}

#[tokio::test]
async fn ll_dash_hot_reconfigure_updates_manifest() {
    let mounts = Arc::new(MountRegistry::new(10));
    let mount = mounts
        .register(
            Arc::from("/live/ll"),
            rtflow::mount::MountConfig::Publisher {
                description: ll_h264_description(),
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();
    let handlers = create_ll_dash_handlers(
        {
            let mut cfg = LlDashConfig::default();
            cfg.segment_duration = Duration::from_millis(400);
            cfg.chunk_duration = Duration::from_millis(100);
            cfg.time_shift = Duration::from_secs(2);
            cfg
        },
        &mount,
    );
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Get, "/live/ll/manifest.mpd", handlers.manifest)
        .await;
    http.add_route(Method::Get, "/live/ll/video-0-init.mp4", handlers.init)
        .await;
    http.add_route(Method::Get, "/live/ll/video-0-1.m4s", handlers.segment)
        .await;
    http.run().await.unwrap();

    let publisher = mount.publisher().unwrap();
    for i in 0..40 {
        let frame = if i % 10 == 0 {
            h264_keyframe(i)
        } else {
            h264_interframe(i)
        };
        let _ = publisher.push(frame);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut before = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        let (status, body) = http_get(addr, "/live/ll/manifest.mpd").await;
        if status == 200 {
            before = body;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        before.contains("SegmentTemplate"),
        "LL-DASH manifest missing: {before}"
    );

    let mut reconfigured = ll_h264_description();
    reconfigured.tracks[0].width = Some(640);
    reconfigured.tracks[0].height = Some(360);
    mount.update_description(reconfigured).unwrap();
    for i in 100..140 {
        let frame = if i % 10 == 0 {
            h264_keyframe(i)
        } else {
            h264_interframe(i)
        };
        let _ = publisher.push(frame);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut after = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        let (status, body) = http_get(addr, "/live/ll/manifest.mpd").await;
        if status == 200 && body.contains("g=1") {
            after = body;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        after.contains("g=1"),
        "LL-DASH reconfig token missing: {after}"
    );
    assert!(
        after.contains("width=\"640\""),
        "LL-DASH manifest should advertise new width: {after}"
    );
    http.shutdown();
}

#[tokio::test]
async fn dash_init_returns_404_without_segments() {
    let mounts = Arc::new(MountRegistry::new(10));
    let mount = mounts
        .register(
            Arc::from("/live/empty"),
            rtflow::mount::MountConfig::Publisher {
                description: h264_description(),
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();

    let config = DashConfig::default();
    let (_mpd_handler, _seg_handler, init_handler) = create_dash_handlers(config, &mount);

    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Get, "/live/empty/init.mp4", init_handler)
        .await;
    http.run().await.unwrap();

    let (status, _) = http_get(addr, "/live/empty/init.mp4").await;
    assert_eq!(status, 404, "Init segment should return 404 without data");

    http.shutdown();
}
