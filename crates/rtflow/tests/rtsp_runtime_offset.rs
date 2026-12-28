//! A timezone change must take effect at runtime, without rebinding the
//! server: the RTSP `Date` header, the RTSP `Range: npt` of a
//! `TimelineMode::Unix` live stream and the RTCP sender-report NTP anchor all
//! read the process-wide correction when they are produced.
//!
//! This lives in its own test binary because that correction is process-wide
//! (one device, one clock), exactly like the C server's `util_tz_offset()`.

use bytes::{Bytes, BytesMut};
use rtflow::media::{AccessUnit, Codec, MediaDescription, MediaKind, TrackDescription};
use rtflow::rtsp::{self as wire_rtsp, Message, TimelineMode};
use rtflow::transport::InterleavedFrame;
use rtflow::{MountConfig, RtspServer, ServerConfig};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_FRAME: usize = 1 << 20;
const OFFSET_SECS: i64 = 8 * 3_600;
const NTP_UNIX_EPOCH_OFFSET: i64 = 2_208_988_800;

fn description() -> MediaDescription {
    MediaDescription {
        session_name: Arc::from("tz"),
        connection: None,
        tracks: vec![TrackDescription {
            simulcast_id: None,
            extradata: Default::default(),
            id: 0,
            kind: MediaKind::Video,
            codec: Codec::H264,
            clock_rate: 90_000,
            channels: None,
            payload_type: 96,
            fmtp: None,
            control: Arc::from("trackID=1"),
            width: Some(640),
            height: Some(360),
            frame_rate: Some((25, 1)),
            crypto: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
        }],
    }
}

fn frame(index: u64) -> AccessUnit {
    let keyframe = index.is_multiple_of(25);
    let mut data = vec![0, 0, 0, 1, if keyframe { 0x65 } else { 0x41 }];
    data.extend(std::iter::repeat_n(0x88u8, 200));
    AccessUnit::video(
        0,
        Codec::H264,
        Duration::from_millis(index * 40),
        (index as u32) * 3_600,
        keyframe,
        Bytes::from(data),
    )
}

fn utc_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Unix seconds from an RFC 1123 date (`Sat, 05 Dec 2026 12:00:00 GMT`).
fn parse_http_date(value: &str) -> i64 {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut parts = value.split_whitespace();
    parts.next().expect("weekday");
    let day: i64 = parts.next().expect("day").parse().expect("numeric day");
    let month_name = parts.next().expect("month");
    let month = MONTHS
        .iter()
        .position(|name| *name == month_name)
        .map(|index| index as i64 + 1)
        .expect("month name");
    let year: i64 = parts.next().expect("year").parse().expect("numeric year");
    let clock = parts.next().expect("time");
    assert_eq!(parts.next(), Some("GMT"), "Date must say GMT: {value}");
    let mut hms = clock.split(':');
    let hour: i64 = hms.next().unwrap().parse().unwrap();
    let minute: i64 = hms.next().unwrap().parse().unwrap();
    let second: i64 = hms.next().unwrap().parse().unwrap();
    days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second
}

/// Start of an `npt=<seconds>-...` Range value.
fn parse_npt_start(range: &str) -> f64 {
    range
        .trim()
        .strip_prefix("npt=")
        .expect("npt range")
        .split('-')
        .next()
        .expect("npt start")
        .parse()
        .expect("npt number")
}

struct RtspConn {
    stream: TcpStream,
    input: BytesMut,
    buffer: [u8; 4096],
    media: Vec<(u8, Bytes)>,
}

impl RtspConn {
    async fn connect(addr: std::net::SocketAddr) -> Self {
        Self {
            stream: TcpStream::connect(addr).await.unwrap(),
            input: BytesMut::new(),
            buffer: [0u8; 4096],
            media: Vec::new(),
        }
    }

    async fn send(&mut self, wire: &str) {
        self.stream.write_all(wire.as_bytes()).await.unwrap();
    }

    async fn fill(&mut self) -> bool {
        let read =
            tokio::time::timeout(Duration::from_secs(10), self.stream.read(&mut self.buffer))
                .await
                .expect("server went silent");
        match read {
            Ok(0) => false,
            Ok(n) => {
                self.input.extend_from_slice(&self.buffer[..n]);
                true
            }
            Err(error) => panic!("read failed: {error}"),
        }
    }

    async fn response(&mut self) -> wire_rtsp::Response {
        loop {
            if self.input.first() == Some(&b'$') {
                if let Some(frame) = InterleavedFrame::parse(&mut self.input, MAX_FRAME).unwrap() {
                    self.media.push((frame.channel, frame.payload));
                    continue;
                }
            } else {
                match wire_rtsp::parse(&mut self.input, 16 * 1024, 64 * 1024).unwrap() {
                    Some(Message::Response(response)) => return response,
                    Some(Message::Request(_)) => panic!("server sent a request"),
                    Some(_) => panic!("unexpected message from server"),
                    None => {}
                }
            }
            assert!(self.fill().await, "connection closed before a response");
        }
    }

    /// Channel-1 (RTCP) payload of the first sender report, NTP seconds.
    async fn next_sender_report_ntp(&mut self) -> u32 {
        loop {
            for (channel, payload) in &self.media {
                if *channel == 1 && payload.len() >= 12 && payload[1] == 200 {
                    return u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]]);
                }
            }
            self.media.clear();
            if self.input.first() == Some(&b'$') {
                if let Some(frame) = InterleavedFrame::parse(&mut self.input, MAX_FRAME).unwrap() {
                    self.media.push((frame.channel, frame.payload));
                    continue;
                }
            } else if !self.input.is_empty() {
                let _ = wire_rtsp::parse(&mut self.input, 16 * 1024, 64 * 1024).unwrap();
            }
            assert!(
                self.fill().await,
                "connection closed before a sender report"
            );
        }
    }
}

async fn play(conn: &mut RtspConn, url: &str, session: &str) -> wire_rtsp::Response {
    conn.send(&format!(
        "PLAY {url} RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\nRange: npt=0.000-\r\n\r\n"
    ))
    .await;
    conn.response().await
}

async fn describe(conn: &mut RtspConn, url: &str) -> wire_rtsp::Response {
    conn.send(&format!(
        "DESCRIBE {url} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
    ))
    .await;
    conn.response().await
}

async fn setup(conn: &mut RtspConn, url: &str) -> String {
    conn.send(&format!(
        "SETUP {url}/trackID=1 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
    ))
    .await;
    let setup = conn.response().await;
    assert_eq!(setup.status, 200, "{setup:?}");
    setup
        .headers
        .get("session")
        .expect("Session")
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn timezone_change_applies_to_date_range_and_sender_reports_without_rebind() {
    // Bind as UTC (host clock): the test then moves the offset to UTC+8 while
    // the server is running, exactly like the web UI's time settings do.
    let server = RtspServer::bind(
        ServerConfig::builder("127.0.0.1:0".parse().unwrap())
            .utc_offset_secs(0)
            .timeline(TimelineMode::Unix)
            .rtcp_report_interval(Duration::from_millis(200))
            .build()
            .unwrap(),
    )
    .await
    .unwrap();
    let mount = server
        .register_mount(
            "/tz",
            MountConfig::Publisher {
                description: description(),
                allow_replace_after_disconnect: true,
            },
        )
        .await
        .unwrap();
    let publisher = mount.publisher().unwrap();
    tokio::spawn(async move {
        for index in 0..u64::MAX {
            if publisher.try_push(frame(index)).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    });
    tokio::time::sleep(Duration::from_millis(150)).await;

    let base = format!("rtsp://{}/tz", server.local_addr());
    let mut conn = RtspConn::connect(server.local_addr()).await;
    let describe_before = describe(&mut conn, &base).await;
    assert_eq!(describe_before.status, 200);
    let date_before = parse_http_date(describe_before.headers.get("date").expect("Date"));
    let drift = (date_before - utc_now_secs()).abs();
    assert!(drift <= 2, "offset 0: Date is {drift}s off UTC");

    let session = setup(&mut conn, &base).await;
    let play_before = play(&mut conn, &base, &session).await;
    assert_eq!(play_before.status, 200);
    let range_before = parse_npt_start(play_before.headers.get("range").expect("Range"));
    assert!(
        (range_before - utc_now_secs() as f64).abs() <= 5.0,
        "Unix timeline must report UTC NPT: {range_before}"
    );
    let sr_before = i64::from(conn.next_sender_report_ntp().await);
    let drift = (sr_before - (utc_now_secs() + NTP_UNIX_EPOCH_OFFSET)).abs();
    assert!(drift <= 2, "offset 0: SR NTP is {drift}s off UTC");

    // Runtime timezone change (what hi-ipc's PUT /api/time does):
    // the device clock now reads local time, UTC is 8h behind.
    wire_rtsp::set_utc_offset_secs(OFFSET_SECS);

    // The *same* connection's next Date header already reflects it.
    let describe_after = describe(&mut conn, &base).await;
    assert_eq!(describe_after.status, 200);
    let date_after = parse_http_date(describe_after.headers.get("date").expect("Date"));
    let drift = (date_after - (utc_now_secs() - OFFSET_SECS)).abs();
    assert!(
        drift <= 2,
        "after the runtime change Date must be UTC (offset 8h): {drift}s off"
    );
    let delta = date_before - date_after;
    assert!(
        (delta - OFFSET_SECS).abs() <= 2,
        "Date did not follow the runtime offset (delta {delta}s)"
    );

    // A new session PLAYs with the new value: the Unix timeline NPT and the
    // sender-report anchor both move by exactly the offset delta.
    let mut fresh = RtspConn::connect(server.local_addr()).await;
    let session = setup(&mut fresh, &base).await;
    let play_after = play(&mut fresh, &base, &session).await;
    assert_eq!(play_after.status, 200);
    let range_after = parse_npt_start(play_after.headers.get("range").expect("Range"));
    let moved = range_before - range_after;
    assert!(
        (moved - OFFSET_SECS as f64).abs() <= 5.0,
        "Unix timeline NPT did not follow the runtime offset (moved {moved}s)"
    );
    let sr_after = i64::from(fresh.next_sender_report_ntp().await);
    let drift = (sr_after - (utc_now_secs() - OFFSET_SECS + NTP_UNIX_EPOCH_OFFSET)).abs();
    assert!(
        drift <= 2,
        "after the runtime change SR NTP must be UTC (offset 8h): {drift}s off"
    );

    wire_rtsp::set_utc_offset_secs(0);
}
