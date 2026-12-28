use futures::future::BoxFuture;
use rtflow::{
    AccessUnit, AuthDecision, Authenticator, Codec, Credentials, MediaDescription, MediaKind,
    MountConfig, RtspServer, ServerConfig, TrackDescription,
    auth::{AuthRequest, verify_basic},
    client::{ClientOptions, RtspClient},
};
use std::sync::Arc;

struct BasicAuthenticator {
    credentials: Credentials,
}
impl Authenticator for BasicAuthenticator {
    fn authorize<'a>(&'a self, request: AuthRequest<'a>) -> BoxFuture<'a, AuthDecision> {
        Box::pin(async move {
            if request
                .authorization
                .is_some_and(|value| verify_basic(value, &self.credentials))
            {
                AuthDecision::Allow
            } else {
                AuthDecision::Challenge {
                    realm: "camera".into(),
                }
            }
        })
    }
}

fn description() -> MediaDescription {
    MediaDescription {
        session_name: Arc::from("secured"),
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
            control: Arc::from("trackID=0"),
            crypto: None,
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
        }],
        connection: None,
    }
}

#[tokio::test]
async fn credentials_protect_describe_setup_and_play() {
    let credentials = Credentials {
        username: "operator".into(),
        password: "secret".into(),
    };
    let mut config = ServerConfig::new("127.0.0.1:0".parse().unwrap());
    config.authenticator = Arc::new(BasicAuthenticator {
        credentials: credentials.clone(),
    });
    let server = RtspServer::bind(config).await.unwrap();
    let mount = server
        .register_mount(
            Arc::from("/secured"),
            MountConfig::Local {
                description: description(),
            },
        )
        .await
        .unwrap();
    let url = url::Url::parse(&format!("rtsp://{}/secured", server.local_addr())).unwrap();
    let unauthorized = RtspClient::connect(url.clone(), ClientOptions::default()).await;
    assert!(matches!(unauthorized, Err(rtflow::Error::Unauthorized)));
    let mut session = RtspClient::connect(
        url,
        ClientOptions::builder()
            .credentials(credentials)
            .build()
            .unwrap(),
    )
    .await
    .unwrap();
    let publisher = mount.publisher().unwrap();
    publisher
        .try_push(AccessUnit {
            nal_offsets: None,
            track_id: 0,
            codec: Codec::H264,
            pts: std::time::Duration::ZERO,
            dts: None,
            rtp_timestamp: 1,
            is_keyframe: true,
            data: bytes::Bytes::from_static(&[0x65, 1]),
        })
        .unwrap();
    let frame = tokio::time::timeout(std::time::Duration::from_secs(1), session.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        frame.data,
        bytes::Bytes::from_static(&[0, 0, 0, 1, 0x65, 1])
    );
    server.shutdown().await.unwrap();
}
struct RoleAuthenticator;

impl Authenticator for RoleAuthenticator {
    fn authorize<'a>(&'a self, request: AuthRequest<'a>) -> BoxFuture<'a, AuthDecision> {
        Box::pin(async move {
            // Read is open; Publish requires some Authorization header.
            if format!("{:?}", request.role) == "Publish" && request.authorization.is_none() {
                AuthDecision::Challenge {
                    realm: "publish".into(),
                }
            } else {
                AuthDecision::Allow
            }
        })
    }
}

#[tokio::test]
async fn read_grant_does_not_authorise_publish_on_same_connection() {
    use bytes::BytesMut;
    use rtflow::rtsp::{self as wire_rtsp, Message};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    async fn raw_request(stream: &mut TcpStream, wire: &str) -> wire_rtsp::Response {
        stream.write_all(wire.as_bytes()).await.unwrap();
        let mut input = BytesMut::new();
        let mut buffer = [0u8; 4096];
        loop {
            if let Some(Message::Response(response)) =
                wire_rtsp::parse(&mut input, 16 * 1024, 64 * 1024).unwrap()
            {
                return response;
            }
            let size = stream.read(&mut buffer).await.unwrap();
            assert!(size > 0, "connection closed before a response");
            input.extend_from_slice(&buffer[..size]);
        }
    }

    let mut config = ServerConfig::new("127.0.0.1:0".parse().unwrap());
    config.authenticator = Arc::new(RoleAuthenticator);
    let server = RtspServer::bind(config).await.unwrap();
    let _mount = server
        .register_mount(
            Arc::from("/secured"),
            MountConfig::Local {
                description: description(),
            },
        )
        .await
        .unwrap();
    let base = format!("rtsp://{}/secured", server.local_addr());
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();

    // OPTIONS is unauthenticated capability discovery and must not grant
    // anything (the old connection latch turned its Allow into a blanket
    // bypass for the rest of the connection).
    let options = raw_request(
        &mut stream,
        &format!("OPTIONS {base} RTSP/1.0\r\nCSeq: 1\r\n\r\n"),
    )
    .await;
    assert_eq!(options.status, 200);

    let describe = raw_request(
        &mut stream,
        &format!("DESCRIBE {base} RTSP/1.0\r\nCSeq: 2\r\nAccept: application/sdp\r\n\r\n"),
    )
    .await;
    assert_eq!(describe.status, 200);

    // Same connection, no credentials: publishing must still be challenged.
    // (The connection-latch bug let the Read grant cover ANNOUNCE.)
    let announce = raw_request(
        &mut stream,
        &format!(
            "ANNOUNCE {base} RTSP/1.0\r\nCSeq: 3\r\nContent-Type: application/sdp\r\nContent-Length: 0\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(
        announce.status, 401,
        "publish on a read-only connection must be challenged"
    );

    // The Read grant still covers SETUP for the interactive flow.
    let setup = raw_request(
        &mut stream,
        &format!(
            "SETUP {base}/trackID=0 RTSP/1.0\r\nCSeq: 4\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(setup.status, 200);

    server.shutdown().await.unwrap();
}
