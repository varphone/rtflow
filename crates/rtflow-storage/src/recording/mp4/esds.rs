use super::full_bx;

fn descriptor(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    if payload.len() < 128 {
        out.push(payload.len() as u8);
    } else {
        out.push(0x81);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

pub(super) fn esds_box(es_id: u32, object_type: u8, specific_info: &[u8]) -> Vec<u8> {
    let mut specific = Vec::new();
    if !specific_info.is_empty() {
        specific = descriptor(0x05, specific_info);
    }
    let mut decoder_config = vec![object_type, 0x15];
    decoder_config.extend_from_slice(&[0u8; 11]); // bufferSizeDB + max/avg bitrate
    decoder_config.extend_from_slice(&specific);
    let decoder_config = descriptor(0x04, &decoder_config);
    let sl = descriptor(0x06, &[0x02]);
    let mut es = Vec::new();
    es.extend_from_slice(&(es_id as u16).to_be_bytes());
    es.push(0u8);
    es.extend_from_slice(&decoder_config);
    es.extend_from_slice(&sl);
    let es = descriptor(0x03, &es);
    let mut out: Vec<u8> = Vec::new();
    full_bx(&mut out, b"esds", 0, 0, &es);
    out
}
