use super::*;
use rtflow_core::error::Error;

fn config() -> ClientDataChannelConfig {
    ClientDataChannelConfig {
        max_channels: 4,
        max_message_bytes: 8,
        max_queued_events: 4,
        accept_remote: true,
    }
}

#[tokio::test]
async fn missing_channel_errors_and_limits_are_reported() {
    let runtime = ClientDataChannels::new(config(), CancellationToken::new());
    assert!(matches!(
        runtime.send_text("missing", "hi").await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        runtime.send_text_by_id(9, "hi").await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        runtime.send_binary("missing", b"hi").await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        runtime.send_text("missing", "too long message").await,
        Err(Error::Limit(_))
    ));
    assert!(matches!(
        runtime.close_channel(3).await,
        Err(Error::NotFound(_))
    ));
    assert!(runtime.labels().is_empty());
    assert!(runtime.channels().await.is_empty());
}

#[tokio::test]
async fn closed_runtime_rejects_sends_and_ends_event_stream() {
    let runtime = ClientDataChannels::new(config(), CancellationToken::new());
    runtime.close();
    assert!(runtime.stream_closed());
    assert!(matches!(
        runtime.send_text("missing", "hi").await,
        Err(Error::Closed)
    ));
    assert!(runtime.next_event().await.is_none());
    assert!(
        runtime
            .next_event_timeout(Duration::from_millis(5))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn wait_open_reports_closed_and_times_out_for_unknown_label() {
    let runtime = ClientDataChannels::new(config(), CancellationToken::new());
    let error = runtime
        .wait_open("missing", Duration::from_millis(10))
        .await
        .expect_err("unknown label should time out");
    assert!(error.to_string().contains("timed out"));
    runtime.close();
    assert!(matches!(
        runtime
            .wait_open("missing", Duration::from_millis(10))
            .await,
        Err(Error::Closed)
    ));
}
