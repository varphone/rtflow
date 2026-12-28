use bytes::{BufMut, Bytes, BytesMut};
use rtflow_media::{AccessUnit, Codec};

pub(super) const FLV_HEADER_SIZE: usize = 9;
pub(super) const FLV_TAG_HEADER_SIZE: usize = 11;

pub(super) fn write_composition_time(buf: &mut BytesMut, unit: &AccessUnit) {
    let dts = unit.dts.unwrap_or(unit.pts);
    rtflow_media::flv::write_composition_time(
        buf,
        rtflow_media::flv::composition_time_ms(unit.pts, Some(dts)),
    );
}

/// Write the FLV video tag header.
pub(super) fn write_flv_tag_header(buf: &mut BytesMut, unit: &AccessUnit, body_size: usize) {
    let timestamp = unit.dts.unwrap_or(unit.pts).as_millis() as u32;
    rtflow_media::flv::write_tag_header(
        buf,
        rtflow_media::flv::TAG_TYPE_VIDEO,
        body_size,
        timestamp,
    );
}

/// Write an audio FLV tag (AAC).
pub(super) fn write_audio_tag(
    buf: &mut BytesMut,
    unit: &AccessUnit,
    data: &Bytes,
    is_sequence_header: bool,
) {
    let timestamp = unit.pts.as_millis() as u32;
    let data_size = data.len().saturating_add(2); // +2 for audio tag header bytes
    rtflow_media::flv::write_tag_header(
        buf,
        rtflow_media::flv::TAG_TYPE_AUDIO,
        data_size,
        timestamp,
    );

    // AAC: sound_format=10, rate=3 (44 kHz), size=1 (16-bit), type=1 (stereo).
    buf.put_u8(rtflow_media::flv::AAC_SOUND_HEADER);
    buf.put_u8(if is_sequence_header { 0 } else { 1 });
    buf.put_slice(data);

    let tag_total_size = rtflow_media::flv::FLV_TAG_HEADER_SIZE.saturating_add(data_size);
    buf.put_u32(tag_total_size as u32);
}

/// Write an MP3 audio FLV tag (classic sound format 2).
pub(super) fn write_mp3_audio_tag(buf: &mut BytesMut, unit: &AccessUnit) {
    let timestamp = unit.pts.as_millis() as u32;
    let data_size = unit.data.len().saturating_add(1);
    rtflow_media::flv::write_tag_header(
        buf,
        rtflow_media::flv::TAG_TYPE_AUDIO,
        data_size,
        timestamp,
    );
    buf.put_u8((rtflow_media::flv::SOUND_FORMAT_MP3 << 4) | 0x0F);
    buf.put_slice(&unit.data);
    let tag_total_size = rtflow_media::flv::FLV_TAG_HEADER_SIZE.saturating_add(data_size);
    buf.put_u32(tag_total_size as u32);
}

/// Write a G.711 audio FLV tag.
pub(super) fn write_g711_audio_tag(buf: &mut BytesMut, unit: &AccessUnit) {
    let timestamp = unit.pts.as_millis() as u32;
    let data_size = unit.data.len().saturating_add(1); // +1 for audio tag header byte
    rtflow_media::flv::write_tag_header(
        buf,
        rtflow_media::flv::TAG_TYPE_AUDIO,
        data_size,
        timestamp,
    );

    let sound_format = match unit.codec {
        Codec::PCMU => rtflow_media::flv::SOUND_FORMAT_ULAW,
        // Caller guarantees G.711; degrade to A-law instead of panicking.
        _ => rtflow_media::flv::SOUND_FORMAT_ALAW,
    };
    // Sound rate/size/type bits: 44kHz (3), 16-bit (1), stereo (1).
    buf.put_u8((sound_format << 4) | 0x0F);
    buf.put_slice(&unit.data);

    let tag_total_size = rtflow_media::flv::FLV_TAG_HEADER_SIZE.saturating_add(data_size);
    buf.put_u32(tag_total_size as u32);
}
