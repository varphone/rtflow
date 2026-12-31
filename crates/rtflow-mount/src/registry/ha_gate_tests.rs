use super::*;

fn publisher_config() -> MountConfig {
    MountConfig::Publisher {
        description: rtflow_media::MediaDescription {
            session_name: "ha-test".into(),
            connection: None,
            tracks: Vec::new(),
        },
        allow_replace_after_disconnect: false,
    }
}

#[test]
fn standby_gate_rejects_publisher_registration() {
    let registry = MountRegistry::new(16);
    registry.set_publish_active(false);
    let err = match registry.register("/live/x".into(), publisher_config()) {
        Ok(_) => panic!("standby registration must fail"),
        Err(error) => error,
    };
    assert!(err.to_string().contains("standby"), "gate error: {err}");
    registry.set_publish_active(true);
    let handle = registry.register("/live/x".into(), publisher_config());
    assert!(
        handle.is_ok(),
        "active registration should succeed: {:?}",
        handle.err()
    );
}

#[test]
fn drain_publishers_cancels_connected_publisher_mounts() {
    let registry = MountRegistry::new(16);
    let handle = registry
        .register("/live/drain".into(), publisher_config())
        .unwrap();
    let _publisher = handle.publisher().unwrap();
    assert_eq!(registry.drain_publishers(), 1);
    assert!(handle.mount().cancel.is_cancelled());
    assert_eq!(registry.drain_publishers(), 1);
}

#[test]
fn mount_lifecycle_events_pair_up() {
    use rtflow_core::observe::{EventSink, FrameworkEvent, MountEvent};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct CountingSink {
        registered: AtomicUsize,
        unregistered: AtomicUsize,
    }
    impl EventSink for CountingSink {
        fn record(&self, event: &FrameworkEvent) {
            match event {
                FrameworkEvent::Mount(MountEvent::Registered { .. }) => {
                    self.registered.fetch_add(1, Ordering::Relaxed);
                }
                FrameworkEvent::Mount(MountEvent::Unregistered { .. }) => {
                    self.unregistered.fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            }
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    let sink = Arc::new(CountingSink::default());
    let registry = MountRegistry::new(16);
    registry.set_event_sink(sink.clone());
    let handle = registry
        .register("/live/lifecycle".into(), publisher_config())
        .unwrap();
    let _publisher = handle.publisher().unwrap();
    assert_eq!(sink.registered.load(Ordering::Relaxed), 1);
    assert_eq!(sink.unregistered.load(Ordering::Relaxed), 0);
    assert!(registry.unregister("/live/lifecycle").is_some());
    assert!(registry.unregister("/live/lifecycle").is_none());
    assert_eq!(sink.unregistered.load(Ordering::Relaxed), 1);
    drop(handle);
}

#[test]
fn publish_fence_rejects_only_fenced_paths() {
    let registry = MountRegistry::new(16);
    registry.set_publish_fence(Arc::new(|path: &str| path == "/live/fenced"));
    match registry.register("/live/fenced".into(), publisher_config()) {
        Ok(_) => panic!("fenced registration must fail"),
        Err(error) => assert!(
            error.to_string().contains("fenced"),
            "gate error must mention fence: {error}"
        ),
    }
    assert!(registry.publish_fenced("/live/fenced"));
    assert!(!registry.publish_fenced("/live/open"));
    assert!(
        registry
            .register("/live/open".into(), publisher_config())
            .is_ok()
    );
}
