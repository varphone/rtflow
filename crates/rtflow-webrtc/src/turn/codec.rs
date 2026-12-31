use super::*;

pub(super) fn deadline_after(duration: Duration) -> Instant {
    Instant::now()
        .checked_add(duration)
        .unwrap_or_else(Instant::now)
}

pub(super) fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = file.read_exact(&mut buf);
    }
    if buf.iter().all(|byte| *byte == 0) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as u64);
        let mut state = nanos ^ 0x9E37_79B9_7F4A_7C15;
        for byte in buf.iter_mut() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = (state >> 32) as u8;
        }
    }
    buf
}

pub(super) fn long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    use md5::Digest;
    let material = format!("{username}:{realm}:{password}");
    let digest = md5::Md5::digest(material.as_bytes());
    let mut key = [0u8; 16];
    key.copy_from_slice(&digest);
    key
}

pub(super) fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    // HMAC accepts any key length (short keys are zero-padded, long keys
    // hashed), so new_from_slice cannot fail in practice; on the
    // unreachable error path return a zero MAC, which fails closed on
    // both the signing (peers reject) and verifying (mismatch) paths.
    let Ok(mut mac) = HmacSha1::new_from_slice(key) else {
        return [0u8; 20];
    };
    mac.update(data);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 20];
    out.copy_from_slice(&result);
    out
}

pub(super) fn xor_encode_addr(addr: SocketAddr, txn: &[u8; 12]) -> Option<Vec<u8>> {
    let SocketAddr::V4(v4) = addr else {
        return None;
    };
    let _ = txn;
    let mut out = Vec::with_capacity(8);
    out.push(0);
    out.push(1);
    out.extend_from_slice(&((v4.port()) ^ 0x2112).to_be_bytes());
    out.extend_from_slice(&(u32::from(*v4.ip()) ^ STUN_COOKIE).to_be_bytes());
    Some(out)
}

pub(super) fn xor_decode_addr(value: &[u8], txn: &[u8; 12]) -> Option<SocketAddr> {
    let _ = txn;
    if value.len() < 8 || value.get(1) != Some(&1) {
        return None;
    }
    let port_bytes: [u8; 2] = value.get(2..4)?.try_into().ok()?;
    let ip_bytes: [u8; 4] = value.get(4..8)?.try_into().ok()?;
    let port = u16::from_be_bytes(port_bytes) ^ 0x2112;
    let ip = std::net::Ipv4Addr::from(u32::from_be_bytes(ip_bytes) ^ STUN_COOKIE);
    Some(SocketAddr::new(IpAddr::V4(ip), port))
}

pub(super) struct StunMessage<'a> {
    pub(super) msg_type: u16,
    pub(super) txn: [u8; 12],
    pub(super) attrs: Vec<(u16, &'a [u8])>,
    pub(super) raw: &'a [u8],
}

pub(super) fn parse_stun(data: &[u8]) -> Option<StunMessage<'_>> {
    if data.len() < 20 || data.first().map_or(0, |byte| byte >> 6) != 0 {
        return None;
    }
    let msg_type = u16::from_be_bytes([data.first().copied()?, *data.get(1)?]);
    let length = usize::from(u16::from_be_bytes([*data.get(2)?, *data.get(3)?]));
    if u32::from_be_bytes([*data.get(4)?, *data.get(5)?, *data.get(6)?, *data.get(7)?])
        != STUN_COOKIE
    {
        return None;
    }
    let total = length.saturating_add(20);
    if total > data.len() {
        return None;
    }
    let mut txn = [0u8; 12];
    txn.copy_from_slice(data.get(8..20)?);
    let mut attrs = Vec::new();
    let mut pos = 20usize;
    while pos.saturating_add(4) <= total {
        let atype = u16::from_be_bytes([*data.get(pos)?, *data.get(pos.saturating_add(1))?]);
        let alen = usize::from(u16::from_be_bytes([
            *data.get(pos.saturating_add(2))?,
            *data.get(pos.saturating_add(3))?,
        ]));
        let vstart = pos.saturating_add(4);
        let vend = vstart.saturating_add(alen);
        if vend > total {
            return None;
        }
        attrs.push((atype, data.get(vstart..vend)?));
        pos = vend.saturating_add((4usize).saturating_sub(alen % 4) % 4);
    }
    Some(StunMessage {
        msg_type,
        txn,
        attrs,
        raw: data,
    })
}

pub(super) fn find_attr<'a>(msg: &StunMessage<'a>, attr_type: u16) -> Option<&'a [u8]> {
    msg.attrs
        .iter()
        .find(|(kind, _)| *kind == attr_type)
        .map(|(_, value)| *value)
}

pub(super) fn build_message(
    msg_type: u16,
    txn: &[u8; 12],
    attrs: &[(u16, &[u8])],
    integrity_key: Option<&[u8; 16]>,
) -> Vec<u8> {
    let mut body = BytesMut::new();
    for (kind, value) in attrs {
        body.put_u16(*kind);
        body.put_u16(u16::try_from(value.len()).unwrap_or(u16::MAX));
        body.put_slice(value);
        let pad = (4usize).saturating_sub(value.len() % 4) % 4;
        body.put_slice([0u8; 3].get(..pad).unwrap_or(&[]));
    }
    let mut out = BytesMut::new();
    let integrity_len = if integrity_key.is_some() { 24 } else { 0 };
    let total_len = body.len().saturating_add(integrity_len);
    out.put_u16(msg_type);
    out.put_u16(u16::try_from(total_len).unwrap_or(u16::MAX));
    out.put_u32(STUN_COOKIE);
    out.put_slice(txn);
    out.put_slice(&body);
    if let Some(key) = integrity_key {
        let mac = hmac_sha1(key, &out);
        out.put_u16(ATTR_MESSAGE_INTEGRITY);
        out.put_u16(20);
        out.put_slice(&mac);
    }
    out.to_vec()
}

pub(super) fn verify_integrity(msg: &StunMessage<'_>, key: &[u8; 16]) -> bool {
    // Locate the MESSAGE-INTEGRITY attribute offset in the raw message.
    let mut pos = 20usize;
    let total = msg.raw.len();
    while pos.saturating_add(4) <= total {
        let Some(&type_hi) = msg.raw.get(pos) else {
            return false;
        };
        let Some(&type_lo) = msg.raw.get(pos.saturating_add(1)) else {
            return false;
        };
        let atype = u16::from_be_bytes([type_hi, type_lo]);
        let alen = usize::from(u16::from_be_bytes([
            msg.raw.get(pos.saturating_add(2)).copied().unwrap_or(0),
            msg.raw.get(pos.saturating_add(3)).copied().unwrap_or(0),
        ]));
        if atype == ATTR_MESSAGE_INTEGRITY {
            let Some(expected) = msg.raw.get(pos.saturating_add(4)..pos.saturating_add(24)) else {
                return false;
            };
            let mut adjusted = msg.raw.get(..pos).unwrap_or(&[]).to_vec();
            let adjusted_len = pos.saturating_sub(20).saturating_add(24);
            if let Some(len_bytes) = adjusted.get_mut(2..4) {
                len_bytes.copy_from_slice(
                    &u16::try_from(adjusted_len)
                        .unwrap_or(u16::MAX)
                        .to_be_bytes(),
                );
            }
            return hmac_sha1(key, &adjusted).as_slice() == expected;
        }
        pos = pos
            .saturating_add(4)
            .saturating_add(alen)
            .saturating_add((4usize).saturating_sub(alen % 4) % 4);
    }
    false
}
