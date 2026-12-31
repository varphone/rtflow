use super::*;

fn sei_frame(triples: &[(u8, u8, u8)]) -> Vec<u8> {
    let mut payload: Vec<u8> = vec![0xb5, 0x00, 0x31, 0x03];
    payload.push(triples.len() as u8);
    payload.push(0x00);
    for &(b0, b1, b2) in triples {
        payload.push(b0);
        payload.push(b1);
        payload.push(b2);
    }
    let mut nal: Vec<u8> = vec![0x00, 0x00, 0x01, 0x06, 0x04];
    nal.push(payload.len() as u8);
    nal.extend_from_slice(&payload);
    nal.push(0x80);
    nal
}

fn service_block(sid: u8, data: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    if sid >= 7 {
        out.push((7u8 << 5) | (data.len() as u8));
        out.push(sid);
    } else {
        out.push((sid << 5) | (data.len() as u8));
    }
    out.extend_from_slice(data);
    out
}

/// Wrap service-block bytes in one DTVCC packet (seq 0) and
/// return its cc triples (header type 3, data type 2).
fn dtvcc_triples(service_bytes: &[u8]) -> Vec<(u8, u8, u8)> {
    let mut bytes: Vec<u8> = service_bytes.to_vec();
    bytes.push(0x00);
    while bytes.len().is_multiple_of(2) {
        bytes.push(0x00);
    }
    let size_code = bytes.len().div_ceil(2) as u8;
    let first = bytes.first().copied().unwrap_or(0);
    let mut triples: Vec<(u8, u8, u8)> = vec![(0xff, size_code, first)];
    let mut i = 1usize;
    while i.saturating_add(1) < bytes.len() {
        let (Some(&hi), Some(&lo)) = (bytes.get(i), bytes.get(i.saturating_add(1))) else {
            break;
        };
        triples.push((0xfe, hi, lo));
        i = i.saturating_add(2);
    }
    triples
}

fn df0_service(visible: bool, text: &[u8]) -> Vec<u8> {
    let mut data: Vec<u8> = vec![
        0x98,
        if visible { 0x20 } else { 0x00 },
        0x00,
        0x00,
        0x73,
        32,
        0x00,
        0x92,
        0x02,
        0x00,
    ];
    data.extend_from_slice(text);
    data.push(0x03);
    data
}

#[test]
fn popon_708_decodes_to_text() {
    let mut dec = Caption708Decoder::new();
    let frame = sei_frame(&dtvcc_triples(&service_block(
        1,
        &df0_service(true, b"Hello"),
    )));
    assert!(has_708_captions(&frame, false));
    let cues = dec.push_frame(&frame, false);
    assert_eq!(cues, vec!["Hello".to_string()]);
}

#[test]
fn hidden_window_shows_then_clears() {
    let mut dec = Caption708Decoder::new();
    let mut data = df0_service(false, b"Hidden");
    data.push(0x89);
    data.push(0x01);
    let frame = sei_frame(&dtvcc_triples(&service_block(1, &data)));
    assert_eq!(dec.push_frame(&frame, false), vec!["Hidden".to_string()]);
    let mut clear: Vec<u8> = vec![0x88, 0x01];
    clear.push(0x03);
    let frame = sei_frame(&dtvcc_triples(&service_block(1, &clear)));
    assert_eq!(dec.push_frame(&frame, false), vec![String::new()]);
}

#[test]
fn rollup_cr_advances_row() {
    let mut dec = Caption708Decoder::new();
    let mut text: Vec<u8> = b"Line1".to_vec();
    text.push(0x0d);
    text.extend_from_slice(b"Line2");
    let frame = sei_frame(&dtvcc_triples(&service_block(1, &df0_service(true, &text))));
    assert_eq!(
        dec.push_frame(&frame, false),
        vec!["Line1\nLine2".to_string()]
    );
}

#[test]
fn g1_char_decodes_latin1() {
    let mut dec = Caption708Decoder::new();
    let frame = sei_frame(&dtvcc_triples(&service_block(
        1,
        &df0_service(true, &[0xe9]),
    )));
    assert_eq!(dec.push_frame(&frame, false), vec!["\u{e9}".to_string()]);
}

#[test]
fn packet_split_across_frames() {
    let mut dec = Caption708Decoder::new();
    let triples = dtvcc_triples(&service_block(1, &df0_service(true, b"Split")));
    let first = sei_frame(triples.get(..3).unwrap_or(&[]));
    assert!(dec.push_frame(&first, false).is_empty());
    let rest = sei_frame(triples.get(3..).unwrap_or(&[]));
    assert_eq!(dec.push_frame(&rest, false), vec!["Split".to_string()]);
}

#[test]
fn extended_service_number_decodes() {
    let mut dec = Caption708Decoder::new();
    let frame = sei_frame(&dtvcc_triples(&service_block(
        8,
        &df0_service(true, b"Extsvc"),
    )));
    assert_eq!(dec.push_frame(&frame, false), vec!["Extsvc".to_string()]);
}
