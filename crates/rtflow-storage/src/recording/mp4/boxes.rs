use super::*;

pub(super) fn bx(out: &mut Vec<u8>, typ: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len().saturating_add(8) as u32).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(payload);
}

pub(super) fn full_bx(out: &mut Vec<u8>, typ: &[u8; 4], version: u8, flags: u32, payload: &[u8]) {
    let mut body = Vec::with_capacity(payload.len().saturating_add(4));
    body.push(version);
    body.extend_from_slice(&flags.to_be_bytes()[1..]);
    body.extend_from_slice(payload);
    bx(out, typ, &body);
}

pub(super) fn ticks(value: Duration, clock: u32) -> u64 {
    let t = value
        .as_micros()
        .saturating_mul(u128::from(clock))
        .checked_div(1_000_000)
        .unwrap_or(0);
    u64::try_from(t).unwrap_or(u64::MAX)
}

pub(super) fn mp4_time() -> u32 {
    (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_add(2_082_848_800)) as u32
}

pub(super) fn fmtp_param<'a>(fmtp: &'a str, key: &str) -> Option<&'a str> {
    fmtp.split(';').find_map(|part| {
        let part = part.trim();
        part.strip_prefix(key).map(str::trim)
    })
}

pub(super) fn decode_b64(text: &str) -> Option<Vec<u8>> {
    // Minimal standard-alphabet base64 for sprop values.
    fn val(b: u8) -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some(u32::from(b.saturating_sub(b'A'))),
            b'a'..=b'z' => Some(u32::from(b.saturating_sub(b'a').saturating_add(26))),
            b'0'..=b'9' => Some(u32::from(b.saturating_sub(b'0').saturating_add(52))),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = text.bytes().filter(|b| *b != b'=').collect();
    let mut out = Vec::with_capacity(
        bytes
            .len()
            .checked_mul(3)
            .and_then(|v| v.checked_div(4))
            .unwrap_or(0),
    );
    for chunk in bytes.chunks(4) {
        let mut acc = 0u32;
        for &b in chunk {
            acc = (acc << 6) | val(b)?;
        }
        acc = acc.wrapping_shl((6usize.saturating_mul(4usize.saturating_sub(chunk.len()))) as u32);
        let acc_bytes = acc.to_be_bytes();
        out.extend_from_slice(
            acc_bytes
                .get(
                    1..1usize.saturating_add(
                        chunk
                            .len()
                            .checked_mul(3)
                            .and_then(|v| v.checked_div(4))
                            .unwrap_or(0),
                    ),
                )
                .unwrap_or(&[]),
        );
    }
    Some(out)
}

pub(super) fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let byte = |pair: &str| u8::from_str_radix(pair, 16).ok();
    text.as_bytes()
        .chunks(2)
        .map(|chunk| byte(std::str::from_utf8(chunk).ok()?))
        .collect()
}
