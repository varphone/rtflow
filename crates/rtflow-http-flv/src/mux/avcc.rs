use bytes::{BufMut, Bytes, BytesMut};

/// Framing of an access unit's NALs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Layout {
    /// Already length-prefixed (AVCC/HVCC, e.g. RTMP ingest).
    LengthPrefixed,
    /// Annex-B with start codes (the RTP/encoder path).
    AnnexB,
    /// Single NAL without framing: passes through unchanged.
    Opaque,
}

pub(super) fn is_length_prefixed_chain(data: &[u8]) -> bool {
    let mut pos = 0usize;
    while pos.saturating_add(4) <= data.len() {
        let len = u32::from_be_bytes([
            data.get(pos).copied().unwrap_or(0),
            data.get(pos.saturating_add(1)).copied().unwrap_or(0),
            data.get(pos.saturating_add(2)).copied().unwrap_or(0),
            data.get(pos.saturating_add(3)).copied().unwrap_or(0),
        ]) as usize;
        if len == 0 {
            return false; // empty NAL: not a valid AVCC chain
        }
        pos = pos.saturating_add(4).saturating_add(len);
        if pos == data.len() {
            return true;
        }
        if pos > data.len() {
            return false;
        }
    }
    false
}

/// Classify the framing once so size and conversion do not each re-detect it.
pub(super) fn classify(data: &[u8]) -> Layout {
    if is_length_prefixed_chain(data) {
        return Layout::LengthPrefixed;
    }
    let starts_with_start_code =
        data.len() >= 4 && (data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]));
    if starts_with_start_code {
        Layout::AnnexB
    } else {
        Layout::Opaque
    }
}

fn nal_range(data: &[u8], start: usize, nal_end: usize) -> Option<(usize, usize)> {
    let nal_data_start = if start.saturating_add(3) < data.len()
        && data.get(start.saturating_add(2)) == Some(&0x01)
    {
        start.saturating_add(3)
    } else if start.saturating_add(4) < data.len()
        && data.get(start.saturating_add(3)) == Some(&0x01)
    {
        start.saturating_add(4)
    } else {
        start.saturating_add(3)
    };
    (nal_data_start < nal_end).then_some((nal_data_start, nal_end))
}

/// Size of `data` once framed as length-prefixed NALs.
pub(super) fn converted_len(data: &[u8], layout: Layout) -> usize {
    if layout != Layout::AnnexB {
        return data.len();
    }
    let mut total = 0usize;
    let mut index = 0usize;
    while index < data.len() {
        let Some(start) = find_start_code(data, index) else {
            break;
        };
        let nal_end = find_start_code(data, start.saturating_add(3)).unwrap_or(data.len());
        if let Some((nal_start, nal_end)) = nal_range(data, start, nal_end) {
            total = total
                .saturating_add(4)
                .saturating_add(nal_end.saturating_sub(nal_start));
        }
        index = nal_end;
    }
    total
}

/// Append `data` as length-prefixed NALs (Annex-B) or verbatim.
pub(super) fn write_converted(buf: &mut BytesMut, data: &[u8], layout: Layout) {
    if layout != Layout::AnnexB {
        buf.put_slice(data);
        return;
    }
    let mut index = 0usize;
    while index < data.len() {
        let Some(start) = find_start_code(data, index) else {
            break;
        };
        let nal_end = find_start_code(data, start.saturating_add(3)).unwrap_or(data.len());
        if let Some((nal_start, nal_end)) = nal_range(data, start, nal_end) {
            buf.put_u32(nal_end.saturating_sub(nal_start) as u32);
            if let Some(nal) = data.get(nal_start..nal_end) {
                buf.put_slice(nal);
            }
        }
        index = nal_end;
    }
}

/// AVCC/HVCC payload of an access unit, built once per frame and then shared
/// by every subscriber of the mount.
pub(super) fn convert(data: &Bytes) -> Bytes {
    let layout = classify(data);
    let mut out = BytesMut::with_capacity(converted_len(data, layout));
    write_converted(&mut out, data, layout);
    out.freeze()
}

/// Converted size of `data`, or `None` when no conversion is needed.
#[cfg(test)]
pub(super) fn annex_b_avcc_size(data: &Bytes) -> Option<usize> {
    let layout = classify(data);
    (layout == Layout::AnnexB).then(|| converted_len(data, layout))
}

/// Append `data` to `buf` as length-prefixed NALs (Annex-B → AVCC).
#[cfg(test)]
pub(super) fn write_annex_b_avcc(buf: &mut BytesMut, data: &Bytes) {
    let layout = classify(data);
    write_converted(buf, data, layout);
}

// ---------------------------------------------------------------------------
// Test-only reference implementation (kept as the conversion oracle).
// ---------------------------------------------------------------------------

/// H.264 video tag payload with Annex-B → AVCC conversion, as one `Bytes`.
#[cfg(test)]
pub(super) fn annex_b_to_avcc(data: &Bytes) -> Bytes {
    if data.len() >= 4
        && u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize
            == data.len().saturating_sub(4)
    {
        return data.clone();
    }
    let ranges = annex_b_nal_ranges(data);
    if ranges.is_empty() {
        let mut buf = BytesMut::with_capacity(4usize.saturating_add(data.len()));
        buf.put_u32(data.len() as u32);
        buf.put_slice(data);
        return buf.freeze();
    }
    let total_size: usize = ranges
        .iter()
        .map(|(start, end)| 4usize.saturating_add(end.saturating_sub(*start)))
        .sum();
    let mut buf = BytesMut::with_capacity(total_size);
    for (start, end) in &ranges {
        buf.put_u32(end.saturating_sub(*start) as u32);
        buf.put_slice(&data[*start..*end]);
    }
    buf.freeze()
}

/// Locate Annex-B NAL boundaries as offset ranges (test helper).
#[cfg(test)]
pub(super) fn annex_b_nal_ranges(data: &Bytes) -> Vec<(usize, usize)> {
    let bytes = data.as_ref();
    let mut nals = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let Some(start) = find_start_code(bytes, index) else {
            break;
        };
        let nal_end = find_start_code(bytes, start.saturating_add(3)).unwrap_or(bytes.len());
        if let Some(range) = nal_range(bytes, start, nal_end) {
            nals.push(range);
        }
        index = nal_end;
    }
    nals
}

/// Locate the next Annex-B start code (00 00 01 or 00 00 00 01) at or after
/// `start`.
pub(super) fn find_start_code(data: &[u8], start: usize) -> Option<usize> {
    let len = data.len();
    if start.saturating_add(2) >= len {
        return None;
    }
    for index in start..len.saturating_sub(2) {
        if data.get(index) == Some(&0) && data.get(index.saturating_add(1)) == Some(&0) {
            if data.get(index.saturating_add(2)) == Some(&1) {
                return Some(index);
            }
            if index.saturating_add(3) < len
                && data.get(index.saturating_add(2)) == Some(&0)
                && data.get(index.saturating_add(3)) == Some(&1)
            {
                return Some(index);
            }
        }
    }
    None
}
