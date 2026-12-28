//! RFC 5576 pre-anchored SSRC: the SDP a=ssrc advertised by DESCRIBE must be
//! the SSRC the SETUP response echoes and the one in the RTP header.
//!
//! A DESCRIBE can arrive before SETUP (many clients do exactly that), so the
//! server may not allocate the SSRC at SETUP time: it belongs to the mount and
//! is reused for every session and every packet.

use bytes::{Bytes, BytesMut};
use rtflow::media::{AccessUnit, Codec, MediaDescription, MediaKind, TrackDescription};
use rtflow::rtsp::{self as wire_rtsp, Message, sdp};
use rtflow::transport::InterleavedFrame;
use rtflow::{MountConfig, RtspServer, ServerConfig};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_FRAME: usize = 1 << 20;

fn description() -> MediaDescription {
    MediaDescription {
        session_name: Arc::from("ssrc"),
        connection: None,
        tracks: vec![
            TrackDescription {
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
            },
            TrackDescription {
                simulcast_id: None,
                extradata: Default::default(),
                id: 1,
                kind: MediaKind::Audio,
                codec: Codec::PCMA,
                clock_rate: 8_000,
                channels: Some(1),
                payload_type: 8,
                fmtp: None,
                control: Arc::from("trackID=2"),
                width: None,
                height: None,
                frame_rate: None,
                crypto: None,
                direction: None,
                ptime: None,
                rtcp: None,
                bandwidth_as: None,
                rtx: None,
            },
        ],
    }
}

fn video_frame(index: u64) -> AccessUnit {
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

fn audio_frame(index: u64) -> AccessUnit {
    AccessUnit::audio(
        1,
        Codec::PCMA,
        Duration::from_millis(index * 40),
        (index as u32) * 160,
        Bytes::from(vec![0xd5u8; 160]),
    )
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

    /// Next interleaved frame on `channel`, as raw RTP bytes.
    async fn next_frame(&mut self, channel: u8) -> Bytes {
        loop {
            if let Some(index) = self.media.iter().position(|(ch, _)| *ch == channel) {
                return self.media.remove(index).1;
            }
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
                "connection closed before frame {channel}"
            );
        }
    }
}

fn rtp_ssrc(packet: &[u8]) -> u32 {
    u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]])
}

/// `ssrc=<hex>` from a Transport header.
fn transport_ssrc(transport: &str) -> u32 {
    let value = transport
        .split(';')
        .find_map(|part| part.trim().strip_prefix("ssrc="))
        .unwrap_or_else(|| panic!("no ssrc in {transport}"));
    u32::from_str_radix(value, 16).expect("hex ssrc")
}

#[tokio::test]
async fn describe_advertises_the_ssrc_that_setup_echoes_and_the_wire_carries() {
    let server = RtspServer::bind(ServerConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let mount = server
        .register_mount(
            "/ssrc",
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
            if publisher.try_push(video_frame(index)).is_err() {
                break;
            }
            if publisher.try_push(audio_frame(index)).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    });
    tokio::time::sleep(Duration::from_millis(150)).await;

    let base = format!("rtsp://{}/ssrc", server.local_addr());
    let mut conn = RtspConn::connect(server.local_addr()).await;
    conn.send(&format!(
        "DESCRIBE {base} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
    ))
    .await;
    let describe = conn.response().await;
    assert_eq!(describe.status, 200);
    let sdp_text = String::from_utf8(describe.body.clone()).expect("SDP is UTF-8");
    let (_, extras) =
        sdp::parse_with_extras(&describe.body, sdp::SdpLimits::default()).expect("SDP parses");
    let video_ssrc = extras.ssrc_for(0).unwrap_or_else(|| {
        panic!("video track has no a=ssrc advertisement: {sdp_text}");
    });
    let audio_ssrc = extras.ssrc_for(1).unwrap_or_else(|| {
        panic!("audio track has no a=ssrc advertisement: {sdp_text}");
    });
    assert_ne!(video_ssrc, audio_ssrc, "tracks must not share an SSRC");
    // The CNAME is the RTCP SDES identity, so a receiver can correlate both.
    for ssrc in [video_ssrc, audio_ssrc] {
        assert!(
            sdp_text.contains(&format!("a=ssrc:{ssrc} cname:rtflow@")),
            "a=ssrc {ssrc} must carry a cname: {sdp_text}"
        );
    }
    // One advertisement per media section, on the right section.
    let video_section = sdp_text
        .split("m=audio")
        .next()
        .expect("video section before audio");
    assert!(
        video_section.contains(&format!("a=ssrc:{video_ssrc}")),
        "video a=ssrc must sit under m=video: {sdp_text}"
    );

    // SETUP video over TCP interleaved: the echoed ssrc must be the SDP's.
    conn.send(&format!(
        "SETUP {base}/trackID=1 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
    ))
    .await;
    let setup = conn.response().await;
    assert_eq!(setup.status, 200, "{setup:?}");
    let session = setup
        .headers
        .get("session")
        .expect("Session")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let video_setup_ssrc = transport_ssrc(setup.headers.get("transport").expect("Transport"));
    assert_eq!(
        video_setup_ssrc, video_ssrc,
        "SETUP must echo the SDP's video SSRC: {sdp_text}"
    );

    // SETUP audio on channels 2-3 of the same session.
    conn.send(&format!(
        "SETUP {base}/trackID=2 RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\nTransport: RTP/AVP/TCP;unicast;interleaved=2-3\r\n\r\n"
    ))
    .await;
    let setup = conn.response().await;
    assert_eq!(setup.status, 200, "{setup:?}");
    let audio_setup_ssrc = transport_ssrc(setup.headers.get("transport").expect("Transport"));
    assert_eq!(
        audio_setup_ssrc, audio_ssrc,
        "SETUP must echo the SDP's audio SSRC: {sdp_text}"
    );

    conn.send(&format!(
        "PLAY {base} RTSP/1.0\r\nCSeq: 4\r\nSession: {session}\r\nRange: npt=0.000-\r\n\r\n"
    ))
    .await;
    assert_eq!(conn.response().await.status, 200);

    let video = conn.next_frame(0).await;
    assert!(video.len() >= 12, "short RTP packet");
    assert_eq!(
        rtp_ssrc(&video),
        video_ssrc,
        "video RTP header must carry the advertised SSRC"
    );
    let audio = conn.next_frame(2).await;
    assert!(audio.len() >= 12, "short RTP packet");
    assert_eq!(
        rtp_ssrc(&audio),
        audio_ssrc,
        "audio RTP header must carry the advertised SSRC"
    );

    // A second DESCRIBE (fresh session) must advertise the same identity: the
    // SSRC belongs to the mount, not to a session.
    let mut again = RtspConn::connect(server.local_addr()).await;
    again
        .send(&format!(
            "DESCRIBE {base} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
        ))
        .await;
    let describe = again.response().await;
    assert_eq!(describe.status, 200);
    let (_, extras) = sdp::parse_with_extras(&describe.body, sdp::SdpLimits::default()).unwrap();
    assert_eq!(extras.ssrc_for(0), Some(video_ssrc));
    assert_eq!(extras.ssrc_for(1), Some(audio_ssrc));
}
