use super::*;

#[tokio::test]
async fn send_reports_missing_disabled_and_close_missing() {
    let (events, _) = broadcast::channel(8);
    let enabled = SessionDataChannels::new(
        "session".into(),
        "/live/test".into(),
        SessionType::Play,
        DataChannelConfig::default(),
        events.clone(),
        CancellationToken::new(),
    );
    assert!(matches!(
        enabled.send_text("missing", "hi").await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        enabled.send_text_by_id(7, "hi").await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        enabled.close_channel(7).await,
        Err(Error::NotFound(_))
    ));
    assert!(enabled.labels().is_empty());
    assert!(enabled.channels().await.is_empty());
    let disabled = SessionDataChannels::new(
        "session".into(),
        "/live/test".into(),
        SessionType::Play,
        DataChannelConfig {
            enabled: false,
            ..DataChannelConfig::default()
        },
        events,
        CancellationToken::new(),
    );
    assert!(matches!(
        disabled.send_binary("control", &[1, 2]).await,
        Err(Error::Unsupported(_))
    ));
    assert!(disabled.labels().is_empty());
}

#[tokio::test]
async fn message_size_limit_is_enforced_before_lookup() {
    let (events, _) = broadcast::channel(8);
    let runtime = SessionDataChannels::new(
        "session".into(),
        "/live/test".into(),
        SessionType::Play,
        DataChannelConfig {
            max_message_bytes: 4,
            ..DataChannelConfig::default()
        },
        events,
        CancellationToken::new(),
    );
    assert!(matches!(
        runtime.send_text("missing", "12345").await,
        Err(Error::Limit(_))
    ));
    assert!(matches!(
        runtime.send_text_by_id(1, "12345").await,
        Err(Error::Limit(_))
    ));
}
#[cfg(feature = "metrics")]
#[tokio::test]
async fn metrics_record_channel_messages_and_errors() {
    let metrics = Arc::new(rtflow_core::metrics::MetricsRegistry::new());
    let (events, _) = broadcast::channel(8);
    let runtime = SessionDataChannels::new(
        "session".into(),
        "/live/test".into(),
        SessionType::Play,
        DataChannelConfig::default(),
        events,
        CancellationToken::new(),
    );
    runtime.set_metrics(metrics.clone());
    runtime.metric_channel_added();
    runtime.metric_messages_sent(7);
    runtime.metric_messages_received(9);
    runtime.metric_messages_dropped();
    runtime.emit_error(
        1,
        "control".into(),
        DataChannelErrorKind::MessageTooLarge,
        "too big".into(),
    );
    runtime.metric_channel_removed();
    use std::sync::atomic::Ordering;
    assert_eq!(
        metrics.webrtc_data_channels_active.load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        metrics
            .webrtc_data_channel_messages_sent
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        metrics
            .webrtc_data_channel_bytes_sent
            .load(Ordering::Relaxed),
        7
    );
    assert_eq!(
        metrics
            .webrtc_data_channel_messages_received
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        metrics
            .webrtc_data_channel_bytes_received
            .load(Ordering::Relaxed),
        9
    );
    assert_eq!(
        metrics
            .webrtc_data_channel_messages_dropped
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        metrics
            .webrtc_data_channel_errors_total
            .load(Ordering::Relaxed),
        1
    );
}
