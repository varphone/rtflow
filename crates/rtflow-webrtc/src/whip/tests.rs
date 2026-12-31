use super::{description_from_whip_offer, section_track_groups, wait_for_tracks};
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn track_wait_consumes_early_notify_permit() {
    let notify = tokio::sync::Notify::new();
    let cancel = tokio_util::sync::CancellationToken::new();
    let calls = AtomicUsize::new(0);
    let notify_ref = &notify;
    let result = wait_for_tracks(&notify, &cancel, || {
        let call = calls.fetch_add(1, Ordering::SeqCst);
        async move {
            if call == 0 {
                // Arrives between the fetch and the wait: Notify must store it.
                notify_ref.notify_one();
                Vec::new()
            } else {
                vec![42u32]
            }
        }
    })
    .await;
    assert_eq!(result, Some(vec![42]));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
#[test]
fn whip_offer_simulcast_expands_to_layer_tracks() {
    let offer = [
        "v=0",
        "o=- 0 0 IN IP4 127.0.0.1",
        "s=-",
        "c=IN IP4 127.0.0.1",
        "t=0 0",
        "m=video 9 UDP/TLS/RTP/SAVPF 96",
        "a=rtpmap:96 H264/90000",
        "a=ssrc-group:FID 1111 1112",
        "a=ssrc-group:SIM 2222 3333",
        "a=ssrc:2222 cname:abc",
        "a=ssrc:3333 cname:abc",
        "a=rid:h send",
        "a=rid:l send",
        "a=simulcast:send h;l",
        "m=audio 9 UDP/TLS/RTP/SAVPF 111",
        "a=rtpmap:111 opus/48000/2",
        "a=ssrc:4444 cname:abc",
    ]
    .join(
        "
",
    );
    let description = description_from_whip_offer(&offer).expect("description");
    assert_eq!(description.tracks.len(), 3);
    assert_eq!(description.tracks[0].id, 0);
    assert_eq!(description.tracks[1].id, 1);
    assert_eq!(description.tracks[2].id, 2);
    let sim0 = description.tracks[0].simulcast_id.clone();
    assert!(sim0.is_some());
    assert_eq!(description.tracks[1].simulcast_id, sim0);
    assert!(description.tracks[2].simulcast_id.is_none());
    assert_eq!(description.tracks[2].kind, rtflow_media::MediaKind::Audio);
    assert_eq!(
        section_track_groups(&description),
        vec![vec![0, 1], vec![2]]
    );
}
