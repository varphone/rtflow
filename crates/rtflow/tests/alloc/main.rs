//! Steady-state allocation budget for the RTP packetization path.

// 测试进程启动时放宽**进程级**接入防护：默认策略按现场 DoS 场景配置（单 IP 8 路并发、
// 每 IP 每秒 10 次建连），而这里的用例在同一个进程里并行开几十个连接（都来自 127.0.0.1），
// 会被判成攻击并收到 503「单 IP 并发连接已达上限」—— 表现为「单跑通过、整套失败」。
#[ctor::ctor]
fn relax_admission_guard_for_tests() {
    rtflow_testkit::relax_guard_for_tests();
}
use bytes::Bytes;
use rtflow::media::{AccessUnit, Codec};
use rtflow::rtp::Packetizer;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::Duration;

struct CountingAllocator;

// Count per allocating thread: the test binary runs several budget tests in
// parallel, and a process-wide counter would attribute another test allocations
// to the measured region (the source of a flaky 2.05 vs 2.00).
thread_local! {
    static THREAD_ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

fn note_allocation() {
    // try_with: a thread may be past TLS teardown when it deallocates.
    let _ = THREAD_ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

fn allocations() -> usize {
    THREAD_ALLOCATIONS.with(Cell::get)
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_allocation();
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_allocation();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

/// Budget tests share process-wide state, so keep them from overlapping; the
/// counts themselves are per thread.
fn serialized() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

fn video_frame(size: usize) -> AccessUnit {
    let mut data = vec![0u8; size];
    data[..4].copy_from_slice(&[0, 0, 0, 1]);
    data[4] = 0x65;
    AccessUnit::video(0, Codec::H264, Duration::ZERO, 0, true, Bytes::from(data))
}

#[test]
fn packetization_allocations_are_bounded_per_packet() {
    let _serial = serialized();
    let mut packetizer = Packetizer::new(Codec::H264, 96, 1, 1200).unwrap();
    let frame = video_frame(20_000);
    let mut wire = bytes::BytesMut::new();
    // Warm up lazily allocated buffers/dictionaries.
    for _ in 0..5 {
        for mut packet in packetizer.packetize(&frame).unwrap() {
            packet.header.sequence = 1;
            packet.encode_into(&mut wire);
        }
    }
    let before = allocations();
    let mut packets = 0usize;
    for _ in 0..50 {
        for mut packet in packetizer.packetize(&frame).unwrap() {
            packet.header.sequence = 1;
            packet.encode_into(&mut wire);
            packets += 1;
        }
    }
    let allocations = allocations() - before;
    let per_packet = allocations as f64 / packets as f64;
    eprintln!("packetizer: {packets} packets, {allocations} allocations, {per_packet:.2}/packet");
    assert!(
        per_packet <= 1.0,
        "packetization allocates {per_packet:.2} per RTP packet"
    );
}

/// Packetize a keyframe: the budget is per frame, not per packet.
#[test]
fn packetization_allocations_are_bounded_per_keyframe() {
    let _serial = serialized();
    let mut packetizer = Packetizer::new(Codec::H264, 96, 1, 1200).unwrap();
    let frame = video_frame(150_000);
    let mut wire = bytes::BytesMut::with_capacity(2048);
    for _ in 0..3 {
        for mut packet in packetizer.packetize(&frame).unwrap() {
            packet.header.sequence = 1;
            packet.encode_into(&mut wire);
        }
    }
    let before = allocations();
    let mut frames = 0usize;
    let mut packets = 0usize;
    for _ in 0..20 {
        let batch = packetizer.packetize(&frame).unwrap();
        packets += batch.len();
        for mut packet in batch {
            packet.header.sequence = 1;
            packet.encode_into(&mut wire);
        }
        frames += 1;
    }
    let allocations = allocations() - before;
    let per_frame = allocations as f64 / frames as f64;
    eprintln!(
        "keyframe packetizer: {packets} packets, {allocations} allocations, {per_frame:.2}/frame"
    );
    // One access unit may allocate its arena, the packet vector and that
    // buffer; it must not scale with fragment count (~126 fragments here).
    assert!(
        per_frame <= 20.0,
        "packetizing one keyframe allocates {per_frame:.2} times"
    );
}

/// The UDP/interleaved senders pack a whole frame into one `WireFrame`; the
/// per-packet `split().freeze()` pattern allocated once per packet.
#[test]
fn wire_frame_allocations_are_bounded_per_frame() {
    let _serial = serialized();
    use rtflow::rtp::{RtpHeader, RtpPacket, WireFrame};
    let payload = Bytes::from(vec![0x65u8; 1200]);
    let packets = (0..26u16)
        .map(|sequence| RtpPacket {
            header: RtpHeader {
                marker: sequence == 25,
                payload_type: 96,
                sequence,
                timestamp: 90_000,
                ssrc: 7,
            },
            payload: payload.clone(),
        })
        .collect::<Vec<_>>();
    let mut frame = WireFrame::new();
    for _ in 0..3 {
        frame.clear();
        for packet in &packets {
            frame.push_packet(packet);
        }
        let _ = frame.segments();
    }
    let before = allocations();
    let mut frames = 0usize;
    let mut segments = 0usize;
    for _ in 0..20 {
        frame.clear();
        for packet in &packets {
            frame.push_packet(packet);
        }
        segments += frame.segments().len();
        frames += 1;
    }
    let allocations = allocations() - before;
    let per_frame = allocations as f64 / frames as f64;
    eprintln!("wire frame: {segments} segments, {allocations} allocations, {per_frame:.2}/frame");
    assert!(
        per_frame <= 4.0,
        "packing one frame allocates {per_frame:.2} times for {segments} segments"
    );
}

/// HTTP-FLV: the AVCC conversion happens once per mount per frame; each
/// further subscriber only prepends a tag header and copies the payload.
#[test]
fn flv_tag_allocations_are_bounded_per_frame_and_subscriber() {
    let _serial = serialized();
    use rtflow::http_flv::mux::FlvMuxer;
    use rtflow::media::{MediaDescription, TrackDescription};
    use rtflow::mount::derived::DerivedPayloadCache;
    use std::sync::Arc;

    let description = MediaDescription::new(
        "flv",
        vec![TrackDescription::h264_video(0, &[], &[], 640, 360, 30)],
    );
    let cache = DerivedPayloadCache::new(2);
    let frame = Arc::new(video_frame(60_000));
    let mut first = FlvMuxer::new(&description);
    let mut second = FlvMuxer::new(&description);
    for _ in 0..3 {
        let _ = first.encode_cached(&frame, &cache);
        let _ = second.encode_cached(&frame, &cache);
    }
    let before = allocations();
    for _ in 0..20 {
        let _ = first.encode_cached(&frame, &cache);
    }
    let one_viewer = (allocations() - before) as f64 / 20.0;
    let before = allocations();
    for _ in 0..20 {
        let _ = first.encode_cached(&frame, &cache);
        let _ = second.encode_cached(&frame, &cache);
    }
    let two_viewers = (allocations() - before) as f64 / 20.0;
    eprintln!("flv: {one_viewer:.2} allocations/frame with 1 viewer, {two_viewers:.2} with 2");
    assert!(
        one_viewer <= 6.0,
        "flv encodes allocate {one_viewer:.2} per frame"
    );
    assert!(
        two_viewers <= one_viewer * 2.0 + 1.0,
        "a second viewer should cost only a tag copy, got {two_viewers:.2} vs {one_viewer:.2}"
    );
}

/// SRTP: protect/unprotect must stay at one output allocation per packet.
#[cfg(feature = "srtp")]
#[test]
fn srtp_allocations_are_bounded_per_packet() {
    let _serial = serialized();
    use rtflow::srtp::{SrtpContext, SrtpProfile};
    fn packet(sequence: u16) -> Vec<u8> {
        let mut rtp = Vec::with_capacity(12 + 1200);
        rtp.extend_from_slice(&[0x80, 0x60]);
        rtp.extend_from_slice(&sequence.to_be_bytes());
        rtp.extend_from_slice(&1_000u32.to_be_bytes());
        rtp.extend_from_slice(&0x1234_5678u32.to_be_bytes());
        rtp.extend_from_slice(&[0x65u8; 1200]);
        rtp
    }

    let mut sender = SrtpContext::new(
        SrtpProfile::AES_128_CM_HMAC_SHA1_80,
        &[0xABu8; 16],
        &[0xCDu8; 14],
    );
    let mut receiver = SrtpContext::new(
        SrtpProfile::AES_128_CM_HMAC_SHA1_80,
        &[0xABu8; 16],
        &[0xCDu8; 14],
    );

    // Warm up the lazily created per-SSRC state.
    for sequence in 0..4u16 {
        let protected = sender.protect_rtp(&packet(sequence)).unwrap();
        let _ = receiver.unprotect_rtp(&protected).unwrap();
    }

    // Build the inputs outside the measured window: `packet()` allocates its
    // own `Vec`, which must not be attributed to SRTP.
    let inputs = (100..200u16).map(packet).collect::<Vec<_>>();
    let mut protected_packets = Vec::with_capacity(inputs.len());
    let before = allocations();
    for input in &inputs {
        protected_packets.push(sender.protect_rtp(input).unwrap());
    }
    let protect_allocations = allocations() - before;
    let protect_per_packet = protect_allocations as f64 / protected_packets.len() as f64;

    let before = allocations();
    for protected in &protected_packets {
        let _ = receiver.unprotect_rtp(protected).unwrap();
    }
    let unprotect_per_packet = (allocations() - before) as f64 / protected_packets.len() as f64;

    eprintln!(
        "srtp: {protect_per_packet:.2} allocations/protect, {unprotect_per_packet:.2}/unprotect"
    );
    assert!(
        protect_per_packet <= 2.0,
        "SRTP protect allocates {protect_per_packet:.2} times per packet"
    );
    assert!(
        unprotect_per_packet <= 2.0,
        "SRTP unprotect allocates {unprotect_per_packet:.2} times per packet"
    );
}

/// Depacketization: one AU should cost a handful of allocations, not one per
/// packet. The previous design kept a `Vec<Bytes>` of NALs and copied the whole
/// frame again at the marker packet.
#[test]
fn depacketizer_allocations_are_bounded_per_access_unit() {
    let _serial = serialized();
    use rtflow::rtp::{Depacketizer, Packetizer, RtpPacket};

    let mut data = vec![0u8; 60_000];
    data[..5].copy_from_slice(&[0, 0, 0, 1, 0x65]);
    let frame = AccessUnit::video(
        0,
        Codec::H264,
        Duration::ZERO,
        90_000,
        true,
        Bytes::from(data),
    );
    let packets: Vec<RtpPacket> = Packetizer::new(Codec::H264, 96, 1, 1_200)
        .unwrap()
        .packetize(&frame)
        .unwrap();

    fn feed(depacketizer: &mut Depacketizer, packets: &[RtpPacket], round: u16) -> usize {
        let mut units = 0usize;
        for (index, packet) in packets.iter().enumerate() {
            let mut packet = packet.clone();
            packet.header.sequence = round.wrapping_mul(4096).wrapping_add(index as u16);
            packet.header.timestamp = 90_000 * (u32::from(round) + 1);
            if let Ok(ready) = depacketizer.push(packet) {
                units += ready.len();
            }
        }
        units
    }

    let mut depacketizer = Depacketizer::new(Codec::H264, 0, 90_000);
    for round in 0..3u16 {
        assert_eq!(feed(&mut depacketizer, &packets, round), 1);
    }
    let before = allocations();
    let mut frames = 0u32;
    for round in 3..23u16 {
        assert_eq!(feed(&mut depacketizer, &packets, round), 1);
        frames += 1;
    }
    let allocations = allocations() - before;
    let per_frame = allocations as f64 / f64::from(frames);
    eprintln!(
        "depacketizer: {} packets/AU, {allocations} allocations, {per_frame:.2}/AU",
        packets.len()
    );
    assert!(
        per_frame <= 4.0,
        "depacketizing one access unit allocates {per_frame:.2} times"
    );
}

/// RTSP request parsing is per control message (a handful per session plus a
/// keep-alive), not per frame: keep it from regressing but do not chase zero.
#[test]
fn rtsp_request_parse_allocations_are_bounded() {
    let _serial = serialized();
    const REQUEST: &[u8] = b"DESCRIBE rtsp://127.0.0.1:8554/live/cam RTSP/1.0\r\n\
CSeq: 2\r\n\
User-Agent: rtflow-test/0.1\r\n\
Accept: application/sdp\r\n\
Authorization: Digest username=\"u\", realm=\"rtflow\", nonce=\"abc\", uri=\"rtsp://127.0.0.1:8554/live/cam\", response=\"0123456789abcdef0123456789abcdef\"\r\n\
\r\n";
    let mut buffers = (0..20)
        .map(|_| bytes::BytesMut::from(REQUEST))
        .collect::<Vec<_>>();
    let before = allocations();
    let mut parsed = 0usize;
    for buffer in &mut buffers {
        let message = rtflow::rtsp::message::parse(buffer, 64 * 1024, 1024 * 1024)
            .expect("parse")
            .expect("complete message");
        std::hint::black_box(&message);
        parsed += 1;
    }
    let allocations = allocations() - before;
    let per_request = allocations as f64 / parsed as f64;
    eprintln!(
        "rtsp request parse: {allocations} allocations / {parsed} requests = {per_request:.2}/request"
    );
    assert!(
        per_request <= 40.0,
        "RTSP request parsing allocates {per_request:.2} per request"
    );
}
