//! Transmux elements packaged as pipeline nodes.
//!
//! The conversions here used to live as private helpers inside individual
//! muxers (HTTP-FLV, MP4 recording, file demux). As elements they can be
//! composed into a graph, and the synchronous core ([`SyncElement::process_sync`])
//! can also be called directly on hot paths without async allocation.

use super::element::{Element, ElementOutput};
use bytes::{Bytes, BytesMut};
use futures::future::BoxFuture;
use rtflow_core::error::Result;
use rtflow_media::{AccessUnit, Codec};

/// Synchronous pipeline element. The blanket [`Element`] impl adapts it for
/// graph use; hot paths that cannot tolerate a boxed future per unit may call
/// [`SyncElement::process_sync`] directly.
pub trait SyncElement: Send + Sync {
    fn name(&self) -> &str;
    fn process_sync(&self, unit: AccessUnit) -> Result<ElementOutput>;
}

impl<T: SyncElement> Element for T {
    fn name(&self) -> &str {
        SyncElement::name(self)
    }

    fn process<'a>(&'a self, input: AccessUnit) -> BoxFuture<'a, Result<ElementOutput>> {
        Box::pin(async move { self.process_sync(input) })
    }
}

fn drop_parameter_nal(codec: Codec, nal: &[u8]) -> bool {
    match codec {
        Codec::H264 => matches!(rtflow_media::bitstream::nal_type_h264(nal), Some(7..=9)),
        Codec::H265 => matches!(rtflow_media::bitstream::nal_type_h265(nal), Some(32..=35)),
        _ => false,
    }
}

/// Annex-B → AVCC/HVCC conversion for H.264/H.265 access units: parameter
/// sets and access-unit delimiters are dropped (they travel in the decoder
/// configuration record instead), remaining NALs are length-prefixed with
/// 4-byte lengths. Data without start codes (already length-prefixed) and
/// non-video codecs pass through unchanged.
#[derive(Clone, Copy, Debug, Default)]
pub struct AnnexbToAvccElement;

impl AnnexbToAvccElement {
    /// Convert one access unit's payload. Returns a copy of the input when
    /// no start codes are present or every NAL was dropped.
    pub fn convert(data: &[u8], codec: Codec) -> Bytes {
        if !matches!(codec, Codec::H264 | Codec::H265) {
            return Bytes::copy_from_slice(data);
        }
        let mut out = BytesMut::new();
        for nal in rtflow_media::bitstream::annex_b_nals(data) {
            if nal.is_empty() || drop_parameter_nal(codec, nal) {
                continue;
            }
            out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            out.extend_from_slice(nal);
        }
        if out.is_empty() {
            Bytes::copy_from_slice(data)
        } else {
            out.freeze()
        }
    }
}

impl SyncElement for AnnexbToAvccElement {
    fn name(&self) -> &str {
        "annexb-to-avcc"
    }

    fn process_sync(&self, mut unit: AccessUnit) -> Result<ElementOutput> {
        unit.data = Self::convert(&unit.data, unit.codec);
        Ok(ElementOutput::One(unit))
    }
}

/// AVCC/HVCC → Annex-B conversion for H.264/H.265 access units.
/// Malformed length chains and non-video codecs pass through unchanged.
#[derive(Clone, Debug)]
pub struct AvccToAnnexbElement {
    length_size: usize,
    parameter_sets: Option<Bytes>,
}

impl Default for AvccToAnnexbElement {
    fn default() -> Self {
        Self::new(4, None)
    }
}

impl AvccToAnnexbElement {
    /// `length_size` is the AVCC length-prefix size (1, 2 or 4; anything
    /// else falls back to 4). `parameter_sets`, when set, is Annex-B framed
    /// parameter-set bytes prepended on keyframes before the slices.
    pub fn new(length_size: usize, parameter_sets: Option<Bytes>) -> Self {
        Self {
            length_size: match length_size {
                1 | 2 | 4 => length_size,
                _ => 4,
            },
            parameter_sets,
        }
    }

    /// Convert one length-prefixed payload to Annex-B. Returns `None` when
    /// the chain is malformed or empty (caller keeps the original bytes).
    pub fn convert(data: &[u8], length_size: usize) -> Option<Bytes> {
        let mut out = BytesMut::new();
        let mut pos = 0usize;
        while pos < data.len() {
            if data.len().saturating_sub(pos) < length_size {
                return None;
            }
            let nal_header = pos
                .checked_add(length_size)
                .and_then(|end| data.get(pos..end))?;
            let nal_len = length_size_to_usize(nal_header);
            pos = pos.checked_add(length_size)?;
            if nal_len == 0 || data.len().saturating_sub(pos) < nal_len {
                return None;
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            let nal = pos
                .checked_add(nal_len)
                .and_then(|end| data.get(pos..end))?;
            out.extend_from_slice(nal);
            pos = pos.checked_add(nal_len)?;
        }
        if out.is_empty() {
            None
        } else {
            Some(out.freeze())
        }
    }
}

fn length_size_to_usize(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .fold(0usize, |acc, &b| (acc << 8) | usize::from(b))
}

impl SyncElement for AvccToAnnexbElement {
    fn name(&self) -> &str {
        "avcc-to-annexb"
    }

    fn process_sync(&self, mut unit: AccessUnit) -> Result<ElementOutput> {
        if matches!(unit.codec, Codec::H264 | Codec::H265)
            && let Some(converted) = Self::convert(&unit.data, self.length_size)
        {
            let mut out = BytesMut::new();
            if unit.is_keyframe
                && let Some(parameter_sets) = &self.parameter_sets
            {
                out.extend_from_slice(parameter_sets);
            }
            out.extend_from_slice(&converted);
            unit.data = out.freeze();
        }
        Ok(ElementOutput::One(unit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn unit(codec: Codec, data: Bytes, keyframe: bool) -> AccessUnit {
        AccessUnit {
            nal_offsets: None,
            track_id: 0,
            codec,
            pts: Duration::ZERO,
            dts: None,
            rtp_timestamp: 0,
            is_keyframe: keyframe,
            data,
        }
    }

    #[test]
    fn annexb_to_avcc_drops_parameter_sets_and_aud() {
        let mut annexb = Vec::new();
        annexb.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0x00]); // SPS
        annexb.extend_from_slice(&[0, 0, 0, 1, 0x09, 0x10]); // AUD
        annexb.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84]); // IDR
        let converted = AnnexbToAvccElement::convert(&annexb, Codec::H264);
        assert_eq!(
            converted,
            Bytes::from_static(&[0, 0, 0, 3, 0x65, 0x88, 0x84])
        );
    }

    #[test]
    fn annexb_to_avcc_passes_through_without_start_codes() {
        let data = Bytes::from_static(&[0, 0, 0, 2, 0x65, 0x88]);
        assert_eq!(AnnexbToAvccElement::convert(&data, Codec::H264), data);
        let audio = Bytes::from_static(&[1, 2, 3]);
        assert_eq!(AnnexbToAvccElement::convert(&audio, Codec::AAC), audio);
    }

    #[test]
    fn avcc_roundtrip_and_malformed_passthrough() {
        let annexb = Bytes::from_static(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21]);
        let avcc = AnnexbToAvccElement::convert(&annexb, Codec::H264);
        let back = AvccToAnnexbElement::convert(&avcc, 4).unwrap();
        assert_eq!(back, annexb);
        // Malformed chain (length beyond payload) converts to None.
        assert!(AvccToAnnexbElement::convert(&[0, 0, 0, 9, 0x65], 4).is_none());
        // Keyframe parameter-set prepend via the element.
        let element =
            AvccToAnnexbElement::new(4, Some(Bytes::from_static(&[0, 0, 0, 1, 0x67, 0x42])));
        let out = element.process_sync(unit(Codec::H264, avcc, true)).unwrap();
        let ElementOutput::One(converted) = out else {
            panic!("expected One output");
        };
        assert!(converted.data.starts_with(&[0, 0, 0, 1, 0x67]));
        assert!(converted.data.ends_with(&[0x65, 0x88, 0x84, 0x21]));
    }
}
