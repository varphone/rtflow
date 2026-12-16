use super::*;

#[test]
fn stream_key_auth_open_mode() {
    let auth = StreamKeyAuthenticator::default();
    // Empty list = allow all
    assert!(auth.authorize_publish("live", "stream1"));
    assert!(auth.authorize_publish("any", "thing"));
}

#[test]
fn stream_key_auth_restricts() {
    let auth =
        StreamKeyAuthenticator::new(vec!["live/stream1".to_string(), "live/cam2".to_string()]);
    assert!(auth.authorize_publish("live", "stream1"));
    assert!(auth.authorize_publish("live", "cam2"));
    assert!(!auth.authorize_publish("live", "unknown"));
    assert!(!auth.authorize_publish("other", "stream1"));
}

#[test]
fn stream_key_auth_allow_method() {
    let mut auth = StreamKeyAuthenticator::default();
    auth.allow("live/test");
    assert!(auth.authorize_publish("live", "test"));
    assert!(!auth.authorize_publish("live", "other"));
}

#[test]
fn rtmp_url_token_is_verified_against_app_and_stream() {
    let token = rtflow_rtsp::token_auth::TokenConfig::new(b"secret".to_vec());
    let value = rtflow_rtsp::token_auth::generate_token(&token, "/live/cam");
    let stream = format!("cam?token={value}");
    let (name, parsed) = super::authz::split_stream_token(&stream, &token);
    assert_eq!(name, "cam");
    assert_eq!(parsed, Some(value.as_str()));
    assert!(super::authz::token_allows(
        Some(&token),
        "live",
        name,
        parsed
    ));
    assert!(!super::authz::token_allows(
        Some(&token),
        "live",
        name,
        Some("invalid")
    ));
    assert!(!super::authz::token_allows(
        Some(&token),
        "live",
        name,
        None
    ));
}

#[test]
fn aggregate_message_expands_into_ordered_sub_messages() {
    let mut payload = Vec::new();
    for (msg_type, timestamp, body) in [(9u8, 100u32, b"video".as_slice()), (8, 120, b"audio")] {
        payload.push(msg_type);
        payload.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        payload.extend_from_slice(&timestamp.to_be_bytes()[1..]);
        payload.push((timestamp >> 24) as u8);
        payload.extend_from_slice(&[0, 0, 0]);
        payload.extend_from_slice(body);
        payload.extend_from_slice(&[0, 0, 0, 11]);
    }
    let aggregate = RtmpMessage {
        chunk_stream_id: 6,
        timestamp: 0,
        msg_type: MessageType::Aggregate as u8,
        msg_stream_id: 1,
        payload: Bytes::from(payload),
    };
    let parts = expand_aggregate(aggregate);
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].msg_type, 9);
    assert_eq!(parts[0].timestamp, 100);
    assert_eq!(&parts[0].payload[..], b"video");
    assert_eq!(parts[1].msg_type, 8);
    assert_eq!(parts[1].timestamp, 120);
    assert_eq!(&parts[1].payload[..], b"audio");
}
