use super::*;

#[test]
fn chunk_stream_state_is_bounded() {
    let chunker = Chunker::new();
    let mut dechunker = Dechunker::new();
    for csid in 0..(MAX_CHUNK_STREAMS as u32 + 2) {
        let msg = RtmpMessage {
            chunk_stream_id: csid + 4,
            timestamp: 0,
            msg_type: MessageType::CommandAmf0 as u8,
            msg_stream_id: 1,
            payload: Bytes::from_static(&[0]),
        };
        dechunker.feed(&chunker.encode(&msg));
        let _ = dechunker.poll_messages();
    }
    assert!(dechunker.overflowed);
}

#[test]
fn chunk_and_dechunk_roundtrip() {
    let msg = RtmpMessage {
        chunk_stream_id: 3,
        timestamp: 1000,
        msg_type: MessageType::CommandAmf0 as u8,
        msg_stream_id: 1,
        payload: Bytes::from(vec![0u8; 300]), // larger than default chunk size
    };

    let chunker = Chunker::new();
    let encoded = chunker.encode(&msg);

    let mut dechunker = Dechunker::new();
    dechunker.feed(&encoded);
    let messages = dechunker.poll_messages();

    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].chunk_stream_id, 3);
    assert_eq!(messages[0].timestamp, 1000);
    assert_eq!(messages[0].msg_type, MessageType::CommandAmf0 as u8);
    assert_eq!(messages[0].msg_stream_id, 1);
    assert_eq!(messages[0].payload.len(), 300);
}

#[test]
fn multi_chunk_reassembly_preserves_content_across_split_reads() {
    // Uneven feeds keep a partially consumed `pending` buffer between
    // calls, which is the path where the old dechunker copied each chunk
    // twice (`to_vec` + `extend_from_slice`) and reallocated on growth.
    let payload: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
    let msg = RtmpMessage {
        chunk_stream_id: 5,
        timestamp: 7,
        msg_type: MessageType::Video as u8,
        msg_stream_id: 1,
        payload: Bytes::from(payload.clone()),
    };
    let encoded = Chunker::new().encode(&msg);

    let mut dechunker = Dechunker::new();
    let mut messages = Vec::new();
    for slice in encoded.chunks(37) {
        dechunker.feed(slice);
        messages.extend(dechunker.poll_messages());
    }
    assert_eq!(messages.len(), 1);
    assert_eq!(&messages[0].payload[..], &payload[..]);
    assert_eq!(messages[0].timestamp, 7);
}

#[test]
fn single_chunk_message_is_delivered_verbatim() {
    let payload = Bytes::from(vec![0xABu8; 100]);
    let msg = RtmpMessage {
        chunk_stream_id: 6,
        timestamp: 1,
        msg_type: MessageType::Audio as u8,
        msg_stream_id: 1,
        payload: payload.clone(),
    };
    let encoded = Chunker::new().encode(&msg);
    let mut dechunker = Dechunker::new();
    dechunker.feed(&encoded);
    let messages = dechunker.poll_messages();
    assert_eq!(messages.len(), 1);
    assert_eq!(&messages[0].payload[..], &payload[..]);
}
#[test]
fn fmt3_new_messages_advance_by_delta() {
    let payload = vec![0u8; 20];
    let mut encoded = bytes::BytesMut::new();
    // fmt0, csid 4, ts 0, len 20, type audio, stream 1
    encoded.extend_from_slice(&[0x04, 0, 0, 0, 0, 0, 20, 8, 0, 0, 0, 1]);
    encoded.extend_from_slice(&payload);
    // fmt1, delta 21
    encoded.extend_from_slice(&[0x44, 0, 0, 21, 0, 0, 20, 8]);
    encoded.extend_from_slice(&payload);
    // fmt3 x2
    encoded.extend_from_slice(&[0xC4]);
    encoded.extend_from_slice(&payload);
    encoded.extend_from_slice(&[0xC4]);
    encoded.extend_from_slice(&payload);

    let mut dechunker = Dechunker::new();
    dechunker.feed(&encoded);
    let messages = dechunker.poll_messages();
    let stamps: Vec<u32> = messages.iter().map(|m| m.timestamp).collect();
    assert_eq!(stamps, vec![0, 21, 42, 63]);
}

#[test]
fn incremental_feed_preserves_timestamps() {
    let payload = vec![0u8; 20];
    let mut encoded = bytes::BytesMut::new();
    encoded.extend_from_slice(&[0x04, 0, 0, 0, 0, 0, 20, 8, 0, 0, 0, 1]);
    encoded.extend_from_slice(&payload);
    encoded.extend_from_slice(&[0x44, 0, 0, 21, 0, 0, 20, 8]);
    encoded.extend_from_slice(&payload);
    for _ in 0..5 {
        encoded.extend_from_slice(&[0xC4]);
        encoded.extend_from_slice(&payload);
    }

    // TCP may split headers and payloads at any byte boundary. The
    // dechunker must not commit a timestamp delta before the whole chunk
    // is available, or it applies the same delta again on the next poll.
    for step in [1usize, 3, 7, encoded.len()] {
        let mut dechunker = Dechunker::new();
        let mut messages = Vec::new();
        for part in encoded.chunks(step) {
            dechunker.feed(part);
            messages.extend(dechunker.poll_messages());
        }
        let stamps: Vec<u32> = messages.iter().map(|m| m.timestamp).collect();
        assert_eq!(
            stamps,
            vec![0, 21, 42, 63, 84, 105, 126],
            "incremental feed step {step}"
        );
        assert_eq!(messages.len(), 7);
    }
}

#[test]
fn chunk_small_message() {
    let msg = RtmpMessage {
        chunk_stream_id: 4,
        timestamp: 0,
        msg_type: MessageType::Audio as u8,
        msg_stream_id: 1,
        payload: Bytes::from(vec![1u8; 64]),
    };

    let chunker = Chunker::new();
    let encoded = chunker.encode(&msg);

    let mut dechunker = Dechunker::new();
    dechunker.feed(&encoded);
    let messages = dechunker.poll_messages();

    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].payload.len(), 64);
}

#[test]
fn set_chunk_size_message_encode() {
    let msg = set_chunk_size_message(4096);
    assert_eq!(msg.msg_type, MessageType::SetChunkSize as u8);
    assert_eq!(msg.payload.len(), 4);
    assert_eq!(
        u32::from_be_bytes([
            msg.payload[0],
            msg.payload[1],
            msg.payload[2],
            msg.payload[3]
        ]),
        4096
    );
}

#[test]
fn truncations_and_mutations_never_panic() {
    let payload: Vec<u8> = (0..=255u8).cycle().take(300).collect();
    let msg = RtmpMessage {
        chunk_stream_id: 3,
        timestamp: 1000,
        msg_type: MessageType::Video as u8,
        msg_stream_id: 1,
        payload: Bytes::from(payload),
    };
    let encoded = Chunker::new().encode(&msg);
    for len in 0..=encoded.len() {
        let mut dechunker = Dechunker::new();
        dechunker.feed(&encoded[..len]);
        let _ = dechunker.poll_messages();
    }
    for pos in 0..encoded.len() {
        for xor in [0xFFu8, 0x80, 0x01] {
            let mut mutated = encoded.to_vec();
            mutated[pos] ^= xor;
            let mut dechunker = Dechunker::new();
            dechunker.feed(&mutated);
            let _ = dechunker.poll_messages();
        }
    }
    for garbage in [vec![0xFFu8; 64], vec![0u8; 64], vec![0x03u8; 96]] {
        let mut dechunker = Dechunker::new();
        dechunker.feed(&garbage);
        let _ = dechunker.poll_messages();
    }
}
