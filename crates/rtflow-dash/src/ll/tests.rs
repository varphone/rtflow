use super::*;

fn chunk(box_type: &[u8; 4]) -> Bytes {
    let mut bytes = vec![0u8, 0, 0, 16];
    bytes.extend_from_slice(box_type);
    bytes.extend_from_slice(&[0u8; 8]);
    Bytes::from(bytes)
}

#[test]
fn styp_opens_a_new_segment_only_once_one_is_open() {
    let chunks = [
        chunk(b"styp"),
        chunk(b"moof"),
        chunk(b"styp"),
        chunk(b"moof"),
    ];
    // First batch: nothing is open yet, the opening chunk belongs to 1.
    assert_eq!(next_segments(1, false, &chunks[..2]), vec![1, 1]);
    // Later batch: the previous segment was open, so `styp` starts 2.
    assert_eq!(next_segments(1, true, &chunks[2..]), vec![2, 2]);
}

#[test]
fn chunk_starts_segment_requires_a_styp_at_the_head() {
    assert!(chunk_starts_segment(&chunk(b"styp")));
    assert!(!chunk_starts_segment(&chunk(b"moof")));
    assert!(!chunk_starts_segment(&Bytes::from_static(b"short")));
}
