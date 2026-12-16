use super::session::parse_stream_id_string;
use super::*;
use crate::handshake::{Handshake, HandshakeType, SRT_VERSION_4, encode_handshake};
use crate::packet::{ControlPacket, ControlType};
use std::time::Duration;

#[tokio::test]
async fn server_binds_and_shuts_down() {
    let mounts = Arc::new(MountRegistry::new(10));
    let config = SrtConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..Default::default()
    };
    let server = SrtServer::with_config(config, mounts).await.unwrap();
    let addr = server.local_addr().unwrap();
    assert_ne!(addr.port(), 0);

    let cancel = server.cancellation_token();
    let handle = tokio::spawn(server.run());

    tokio::time::sleep(Duration::from_millis(10)).await;
    cancel.cancel();

    handle.await.unwrap().unwrap();
}

/// Induction answers are cheap to trigger from spoofed sources; the pending
/// cookie table must be capped so a flood cannot grow it without limit.
#[tokio::test]
async fn pending_cookie_table_is_bounded() {
    let mounts = Arc::new(MountRegistry::new(10));
    let config = SrtConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..Default::default()
    };
    let server = SrtServer::with_config(config, mounts).await.unwrap();
    let mut connections = HashMap::new();
    let mut next_socket_id = 1u32;
    for index in 0..=MAX_PENDING_COOKIES {
        let peer: SocketAddr = ([127, 0, 0, 1], 30_000 + index as u16).into();
        let handshake = Handshake {
            version: SRT_VERSION_4,
            encryption: 0,
            extension_field: 2,
            initial_sequence: 0,
            mtu: 1500,
            flow_window: 8192,
            handshake_type: HandshakeType::Induction,
            socket_id: 0x1000 + index as u32,
            cookie: 0,
            peer_ip: [0u8; 16],
            extensions: Vec::new(),
        };
        let ctrl = ControlPacket {
            control_type: ControlType::Handshake,
            type_specific: 0,
            additional_info: 0,
            timestamp: 0,
            socket_id: 0,
            data: encode_handshake(&handshake),
        };
        server
            .handle_control(&ctrl, peer, &mut connections, &mut next_socket_id)
            .await;
    }
    let pending = server
        .pending_cookies
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(
        pending.len(),
        MAX_PENDING_COOKIES,
        "pending induction table must stop at the cap"
    );
    assert!(connections.is_empty());
}

#[test]
fn stream_id_resource_is_extracted() {
    assert_eq!(
        parse_stream_id_string("#!::u=publisher,r=live/cam1"),
        "live/cam1"
    );
    assert_eq!(
        parse_stream_id_string("live/cam?token=abc"),
        "live/cam?token=abc"
    );
    assert_eq!(
        parse_stream_id_string("#!::r=live/cam?key=x,h=host"),
        "live/cam?key=x"
    );
    assert_eq!(parse_stream_id_string("#!::u=user"), "u=user");
}
