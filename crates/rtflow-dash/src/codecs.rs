/// Extract the H.264 codec string (e.g., "avc1.640028") from an init segment's avcC box.
///
/// Searches for the `avcC` box marker and reads profile/compat/level bytes.
pub(crate) fn extract_h264_codec_string(init: &[u8]) -> Option<String> {
    // Find "avcC" marker in the init segment
    let marker = b"avcC";
    let pos = init.windows(4).position(|window| window == marker)?;
    // avcC payload starts right after the 4-byte marker
    let payload = init.get(pos.saturating_add(4)..)?;
    if payload.len() < 4 {
        return None;
    }
    // payload[0] = configurationVersion (should be 1)
    // payload[1] = AVCProfileIndication
    // payload[2] = profile_compatibility
    // payload[3] = AVCLevelIndication
    if payload.first() != Some(&1) {
        return None;
    }
    Some(format!(
        "avc1.{:02X}{:02X}{:02X}",
        payload.get(1).copied().unwrap_or(0),
        payload.get(2).copied().unwrap_or(0),
        payload.get(3).copied().unwrap_or(0)
    ))
}

/// Extract an HEVC codec string from an init segment's hvcC box.
///
/// Format follows ISO/IEC 14496-15 Annex E: profile space/idc, reversed
/// compatibility flags, tier/level and the non-zero constraint bytes. The
/// sample entry written by the segmenter is hvc1, so the codec prefix is hvc1.
pub(crate) fn extract_h265_codec_string(init: &[u8]) -> Option<String> {
    let position = init.windows(4).position(|window| window == b"hvcC")?;
    let payload = init.get(position.saturating_add(4)..)?;
    if payload.len() < 13 || payload.first() != Some(&1) {
        return None;
    }
    let byte1 = payload.get(1).copied().unwrap_or(0);
    let profile_space = (byte1 >> 6) & 0x03;
    let tier = (byte1 >> 5) & 0x01;
    let profile_idc = byte1 & 0x1f;
    let compatibility = u32::from_be_bytes([
        payload.get(2).copied().unwrap_or(0),
        payload.get(3).copied().unwrap_or(0),
        payload.get(4).copied().unwrap_or(0),
        payload.get(5).copied().unwrap_or(0),
    ]);
    let compatibility = compatibility.reverse_bits();
    let level = payload.get(12).copied().unwrap_or(0);
    let space = if profile_space > 0 {
        ((b'A'.saturating_add(profile_space).saturating_sub(1)) as char).to_string()
    } else {
        String::new()
    };
    let mut codec = format!(
        "hvc1.{space}{profile_idc}.{compatibility:X}.{}{level}",
        if tier == 1 { 'H' } else { 'L' }
    );
    let mut constraint_end = 6;
    for (index, byte) in payload.get(6..12).unwrap_or(&[]).iter().enumerate() {
        if *byte != 0 {
            constraint_end = 6usize.saturating_add(index).saturating_add(1);
        }
    }
    for byte in payload.get(6..constraint_end).unwrap_or(&[]) {
        codec.push_str(&format!(".{byte:X}"));
    }
    Some(codec)
}

/// Extract video dimensions (width, height) from an init segment's avc1/hvc1 box.
///
/// The width/height fields are at fixed offsets within the visual sample entry:
/// offset 32 = width (u16), offset 34 = height (u16) from the box start.
pub(crate) fn extract_video_dimensions(init: &[u8]) -> Option<(u16, u16)> {
    // Search for "avc1" or "hvc1" marker
    let pos = init.windows(4).position(|w| w == b"avc1" || w == b"hvc1")?;
    // The box starts 4 bytes before the marker (size field)
    // width is at offset 32 from box start = pos - 4 + 32 = pos + 28
    // height is at offset 34 from box start = pos + 30
    let width_offset = pos.saturating_add(28);
    let height_offset = pos.saturating_add(30);
    if init.len() < height_offset.saturating_add(2) {
        return None;
    }
    let width = u16::from_be_bytes([
        init.get(width_offset).copied().unwrap_or(0),
        init.get(width_offset.saturating_add(1))
            .copied()
            .unwrap_or(0),
    ]);
    let height = u16::from_be_bytes([
        init.get(height_offset).copied().unwrap_or(0),
        init.get(height_offset.saturating_add(1))
            .copied()
            .unwrap_or(0),
    ]);
    if width > 0 && height > 0 {
        Some((width, height))
    } else {
        None
    }
}
