use super::*;

/// Normalize the decoder configuration record from the track fmtp once at
/// parse time (avcC from sprop-parameter-sets, hvcC from sprop-vps/sps/pps,
/// AAC AudioSpecificConfig from `config=`), so muxers never re-derive it.
/// Empty bytes when the fmtp carries no usable parameters.
pub(super) fn extradata_from_fmtp(track: &TrackDescription) -> bytes::Bytes {
    use base64::Engine as _;
    let Some(fmtp) = track.fmtp.as_deref() else {
        return bytes::Bytes::new();
    };
    let param = |key: &str| -> Option<&str> {
        fmtp.split(';').find_map(|part| {
            let (k, v) = part.trim().split_once('=')?;
            (k.trim() == key).then_some(v.trim())
        })
    };
    let decode = |value: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(value.trim())
            .ok()
    };
    match track.codec {
        Codec::H264 => {
            let Some(sprops) = param("sprop-parameter-sets") else {
                return bytes::Bytes::new();
            };
            let mut parts = sprops.split(',');
            let (Some(sps), Some(pps)) =
                (parts.next().and_then(decode), parts.next().and_then(decode))
            else {
                return bytes::Bytes::new();
            };
            rtflow_media::bitstream::build_avc_config_record(&sps, &pps).unwrap_or_default()
        }
        Codec::H265 => {
            let (Some(vps), Some(sps), Some(pps)) = (
                param("sprop-vps").and_then(decode),
                param("sprop-sps").and_then(decode),
                param("sprop-pps").and_then(decode),
            ) else {
                return bytes::Bytes::new();
            };
            rtflow_media::bitstream::build_hevc_config_record(&vps, &sps, &pps).unwrap_or_default()
        }
        Codec::AAC => {
            let Some(hex) = param("config") else {
                return bytes::Bytes::new();
            };
            let bytes: Option<Vec<u8>> = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(hex.get(i..i.saturating_add(2))?, 16).ok())
                .collect();
            bytes.map(bytes::Bytes::from).unwrap_or_default()
        }
        _ => bytes::Bytes::new(),
    }
}
