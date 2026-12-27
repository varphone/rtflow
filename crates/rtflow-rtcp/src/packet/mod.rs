mod feedback;
use bytes::{Buf, Bytes, BytesMut};
pub use feedback::{NackEntry, XrBlock};
use feedback::{feedback_body, parse_extended_report, parse_feedback};
use rtflow_core::error::{Error, Result};

const MAX_REPORT_BLOCKS: usize = 31;
const MIN_SIGNED_24: i32 = -8_388_608;
const MAX_SIGNED_24: i32 = 8_388_607;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportBlock {
    pub source_ssrc: u32,
    pub fraction_lost: u8,
    pub cumulative_lost: i32,
    pub extended_highest_sequence: u32,
    pub interarrival_jitter: u32,
    pub last_sender_report: u32,
    pub delay_since_last_sender_report: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SdesItem {
    pub kind: u8,
    pub value: Bytes,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SdesChunk {
    pub ssrc: u32,
    pub items: Vec<SdesItem>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Packet {
    SenderReport {
        ssrc: u32,
        ntp: u64,
        rtp_timestamp: u32,
        packets: u32,
        octets: u32,
    },
    SenderReportWithReports {
        ssrc: u32,
        ntp: u64,
        rtp_timestamp: u32,
        packets: u32,
        octets: u32,
        reports: Vec<ReportBlock>,
    },
    ReceiverReport {
        ssrc: u32,
    },
    ReceiverReportWithReports {
        ssrc: u32,
        reports: Vec<ReportBlock>,
    },
    SourceDescription {
        chunks: Vec<SdesChunk>,
    },
    Bye {
        ssrc: u32,
    },
    ByeSources {
        sources: Vec<u32>,
        reason: Option<String>,
    },
    /// RFC 3550 APP packet.
    App {
        subtype: u8,
        name: [u8; 4],
        data: Bytes,
    },
    /// RFC 4585 RTPFB (PT 205), e.g. NACK (FMT 1), TMMBR (FMT 3).
    RtpFeedback {
        fmt: u8,
        sender_ssrc: u32,
        media_ssrc: u32,
        fci: Bytes,
    },
    /// RFC 4585 PSFB (PT 206): PLI (FMT 1), FIR (FMT 4), REMB (FMT 15).
    PayloadFeedback {
        fmt: u8,
        sender_ssrc: u32,
        media_ssrc: u32,
        fci: Bytes,
    },
    /// RFC 3611 Extended Report (PT 207).
    ExtendedReport {
        ssrc: u32,
        blocks: Vec<XrBlock>,
    },
    Unknown {
        packet_type: u8,
        count: u8,
        payload: Bytes,
    },
}

impl Packet {
    /// Encode the packet, returning an error instead of silently producing an
    /// empty buffer for invalid input.
    pub fn try_encode(&self) -> Result<Bytes> {
        let (count, packet_type, body) = match self {
            Self::SenderReport {
                ssrc,
                ntp,
                rtp_timestamp,
                packets,
                octets,
            } => (
                0,
                200,
                sender_body(*ssrc, *ntp, *rtp_timestamp, *packets, *octets),
            ),
            Self::SenderReportWithReports {
                ssrc,
                ntp,
                rtp_timestamp,
                packets,
                octets,
                reports,
            } => {
                validate_count(reports.len(), "RTCP sender report blocks")?;
                let mut body = sender_body(*ssrc, *ntp, *rtp_timestamp, *packets, *octets);
                encode_reports(&mut body, reports)?;
                (reports.len() as u8, 200, body)
            }
            Self::ReceiverReport { ssrc } => (0, 201, BytesMut::from(&ssrc.to_be_bytes()[..])),
            Self::ReceiverReportWithReports { ssrc, reports } => {
                validate_count(reports.len(), "RTCP receiver report blocks")?;
                let mut body = BytesMut::from(&ssrc.to_be_bytes()[..]);
                encode_reports(&mut body, reports)?;
                (reports.len() as u8, 201, body)
            }
            Self::SourceDescription { chunks } => {
                validate_count(chunks.len(), "RTCP SDES chunks")?;
                (chunks.len() as u8, 202, encode_sdes(chunks)?)
            }
            Self::Bye { ssrc } => (1, 203, BytesMut::from(&ssrc.to_be_bytes()[..])),
            Self::ByeSources { sources, reason } => {
                validate_count(sources.len(), "RTCP BYE sources")?;
                if sources.is_empty() {
                    return Err(Error::Media("RTCP BYE has no sources".into()));
                }
                let mut body = BytesMut::with_capacity(
                    sources
                        .len()
                        .checked_mul(4)
                        .and_then(|v| v.checked_add(256))
                        .unwrap_or(0),
                );
                for source in sources {
                    body.extend_from_slice(&source.to_be_bytes());
                }
                if let Some(reason) = reason {
                    let reason = reason.as_bytes();
                    let length =
                        u8::try_from(reason.len()).map_err(|_| Error::Limit("RTCP BYE reason"))?;
                    body.extend_from_slice(&[length]);
                    body.extend_from_slice(reason);
                    pad_word(&mut body);
                }
                (sources.len() as u8, 203, body)
            }
            Self::App {
                subtype,
                name,
                data,
            } => {
                if *subtype > 31 || data.len() % 4 != 0 {
                    return Err(Error::Media("invalid RTCP APP packet".into()));
                }
                let mut body = BytesMut::with_capacity(4usize.saturating_add(data.len()));
                body.extend_from_slice(name);
                body.extend_from_slice(data);
                (*subtype, 204, body)
            }
            Self::RtpFeedback {
                fmt,
                sender_ssrc,
                media_ssrc,
                fci,
            } => (*fmt, 205, feedback_body(*sender_ssrc, *media_ssrc, fci)?),
            Self::PayloadFeedback {
                fmt,
                sender_ssrc,
                media_ssrc,
                fci,
            } => (*fmt, 206, feedback_body(*sender_ssrc, *media_ssrc, fci)?),
            Self::ExtendedReport { ssrc, blocks } => {
                let mut body = BytesMut::new();
                body.extend_from_slice(&ssrc.to_be_bytes());
                for block in blocks {
                    if block.data.len() % 4 != 0 {
                        return Err(Error::Media("RTCP XR block is not 32-bit aligned".into()));
                    }
                    let words = u16::try_from(block.data.len() / 4)
                        .map_err(|_| Error::Limit("RTCP XR block"))?;
                    body.extend_from_slice(&[block.block_type, 0]);
                    body.extend_from_slice(&words.to_be_bytes());
                    body.extend_from_slice(&block.data);
                }
                (0, 207, body)
            }
            Self::Unknown {
                packet_type,
                count,
                payload,
            } => {
                if *count > 31 || payload.len() % 4 != 0 {
                    return Err(Error::Media("invalid unknown RTCP packet".into()));
                }
                (*count, *packet_type, BytesMut::from(payload.as_ref()))
            }
        };
        encode_packet(count, packet_type, body)
    }

    pub fn parse(mut data: Bytes) -> Result<Vec<Self>> {
        let mut packets = Vec::new();
        while !data.is_empty() {
            if data.len() < 4 {
                return Err(Error::Media("short RTCP header".into()));
            }
            let first = data.first().copied().unwrap_or(0);
            if first >> 6 != 2 {
                return Err(Error::Media("unsupported RTCP version".into()));
            }
            let padded = first & 0x20 != 0;
            let count = first & 0x1f;
            let packet_type = data.get(1).copied().unwrap_or(0);
            let length = (usize::from(u16::from_be_bytes([
                data.get(2).copied().unwrap_or(0),
                data.get(3).copied().unwrap_or(0),
            ])) + 1)
                .checked_mul(4)
                .ok_or(Error::Limit("RTCP packet length"))?;
            if length < 4 || length > data.len() {
                return Err(Error::Media("truncated RTCP packet".into()));
            }
            let mut body = data.slice(4..length);
            data.advance(length);
            if padded {
                let padding = body
                    .last()
                    .copied()
                    .map(usize::from)
                    .ok_or_else(|| Error::Media("invalid RTCP padding".into()))?;
                if padding == 0 || padding > body.len() {
                    return Err(Error::Media("invalid RTCP padding".into()));
                }
                body = body.slice(..body.len().saturating_sub(padding));
            }
            packets.push(parse_packet(packet_type, count, body)?);
        }
        Ok(packets)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CompoundPacket {
    pub packets: Vec<Packet>,
    /// RFC 5506 reduced-size form: no leading SR/RR requirement.
    reduced: bool,
}

impl CompoundPacket {
    pub fn new(packets: Vec<Packet>) -> Result<Self> {
        if packets.is_empty() {
            return Err(Error::Media("empty RTCP compound packet".into()));
        }
        if !matches!(
            packets.first(),
            Some(
                Packet::SenderReport { .. }
                    | Packet::SenderReportWithReports { .. }
                    | Packet::ReceiverReport { .. }
                    | Packet::ReceiverReportWithReports { .. }
            )
        ) {
            return Err(Error::Media(
                "RTCP compound packet must start with SR or RR".into(),
            ));
        }
        Ok(Self {
            packets,
            reduced: false,
        })
    }

    /// RFC 5506 reduced-size RTCP: feedback/XR may be sent without an
    /// leading SR/RR. The packet list must still be non-empty and encode to
    /// 32-bit aligned packets.
    pub fn new_reduced(packets: Vec<Packet>) -> Result<Self> {
        if packets.is_empty() {
            return Err(Error::Media("empty reduced-size RTCP packet".into()));
        }
        Ok(Self {
            packets,
            reduced: true,
        })
    }

    pub fn try_encode(&self) -> Result<Bytes> {
        if self.packets.is_empty() {
            return Err(Error::Media("empty RTCP compound packet".into()));
        }
        if !self.reduced
            && !matches!(
                self.packets.first(),
                Some(
                    Packet::SenderReport { .. }
                        | Packet::SenderReportWithReports { .. }
                        | Packet::ReceiverReport { .. }
                        | Packet::ReceiverReportWithReports { .. }
                )
            )
        {
            return Err(Error::Media(
                "RTCP compound packet must start with SR or RR".into(),
            ));
        }
        let mut output = BytesMut::new();
        for packet in &self.packets {
            output.extend_from_slice(&packet.try_encode()?);
        }
        Ok(output.freeze())
    }

    pub fn parse(data: Bytes) -> Result<Self> {
        Self::new(Packet::parse(data)?)
    }

    /// Parse a reduced-size RTCP packet (RFC 5506) that may not start with
    /// an SR/RR report.
    pub fn parse_reduced(data: Bytes) -> Result<Self> {
        Self::new_reduced(Packet::parse(data)?)
    }
}

fn sender_body(ssrc: u32, ntp: u64, timestamp: u32, packets: u32, octets: u32) -> BytesMut {
    let mut body = BytesMut::with_capacity(24);
    body.extend_from_slice(&ssrc.to_be_bytes());
    body.extend_from_slice(&ntp.to_be_bytes());
    body.extend_from_slice(&timestamp.to_be_bytes());
    body.extend_from_slice(&packets.to_be_bytes());
    body.extend_from_slice(&octets.to_be_bytes());
    body
}

fn validate_count(count: usize, name: &'static str) -> Result<()> {
    if count > MAX_REPORT_BLOCKS {
        Err(Error::Limit(name))
    } else {
        Ok(())
    }
}

fn encode_packet(count: u8, packet_type: u8, body: BytesMut) -> Result<Bytes> {
    if !body.len().is_multiple_of(4) {
        return Err(Error::Media("RTCP body is not 32-bit aligned".into()));
    }
    let words = u16::try_from(body.len().checked_div(4).unwrap_or(0))
        .map_err(|_| Error::Limit("RTCP packet length"))?;
    let mut output = BytesMut::with_capacity(body.len().saturating_add(4));
    output.extend_from_slice(&[0x80 | count, packet_type]);
    output.extend_from_slice(&words.to_be_bytes());
    output.extend_from_slice(&body);
    Ok(output.freeze())
}

fn encode_reports(output: &mut BytesMut, reports: &[ReportBlock]) -> Result<()> {
    for report in reports {
        if !(MIN_SIGNED_24..=MAX_SIGNED_24).contains(&report.cumulative_lost) {
            return Err(Error::Limit("RTCP cumulative packet loss"));
        }
        output.extend_from_slice(&report.source_ssrc.to_be_bytes());
        output.extend_from_slice(&[report.fraction_lost]);
        let lost = report.cumulative_lost as u32;
        output.extend_from_slice(&[(lost >> 16) as u8, (lost >> 8) as u8, lost as u8]);
        output.extend_from_slice(&report.extended_highest_sequence.to_be_bytes());
        output.extend_from_slice(&report.interarrival_jitter.to_be_bytes());
        output.extend_from_slice(&report.last_sender_report.to_be_bytes());
        output.extend_from_slice(&report.delay_since_last_sender_report.to_be_bytes());
    }
    Ok(())
}

fn parse_packet(packet_type: u8, count: u8, body: Bytes) -> Result<Packet> {
    match packet_type {
        200 => {
            let expected = 24usize.saturating_add(usize::from(count).saturating_mul(24));
            if body.len() != expected {
                return Err(Error::Media("invalid RTCP sender report length".into()));
            }
            let reports = parse_reports(
                body.get(24..)
                    .ok_or_else(|| Error::Media("invalid RTCP sender report length".into()))?,
                count,
            )?;
            let fields = (
                read_u32(&body, 0)?,
                read_u64(&body, 4)?,
                read_u32(&body, 12)?,
                read_u32(&body, 16)?,
                read_u32(&body, 20)?,
            );
            if reports.is_empty() {
                Ok(Packet::SenderReport {
                    ssrc: fields.0,
                    ntp: fields.1,
                    rtp_timestamp: fields.2,
                    packets: fields.3,
                    octets: fields.4,
                })
            } else {
                Ok(Packet::SenderReportWithReports {
                    ssrc: fields.0,
                    ntp: fields.1,
                    rtp_timestamp: fields.2,
                    packets: fields.3,
                    octets: fields.4,
                    reports,
                })
            }
        }
        201 => {
            let expected = 4usize.saturating_add(usize::from(count).saturating_mul(24));
            if body.len() != expected {
                return Err(Error::Media("invalid RTCP receiver report length".into()));
            }
            let ssrc = read_u32(&body, 0)?;
            let reports = parse_reports(
                body.get(4..)
                    .ok_or_else(|| Error::Media("invalid RTCP receiver report length".into()))?,
                count,
            )?;
            if reports.is_empty() {
                Ok(Packet::ReceiverReport { ssrc })
            } else {
                Ok(Packet::ReceiverReportWithReports { ssrc, reports })
            }
        }
        202 => Ok(Packet::SourceDescription {
            chunks: parse_sdes(body, count)?,
        }),
        203 => parse_bye(body, count),
        204 => {
            if body.len() < 4 || !(body.len().saturating_sub(4)).is_multiple_of(4) {
                return Err(Error::Media("invalid RTCP APP length".into()));
            }
            Ok(Packet::App {
                subtype: count,
                name: [
                    body.first().copied().unwrap_or(0),
                    body.get(1).copied().unwrap_or(0),
                    body.get(2).copied().unwrap_or(0),
                    body.get(3).copied().unwrap_or(0),
                ],
                data: body.slice(4..),
            })
        }
        205 => parse_feedback(body, count, true),
        206 => parse_feedback(body, count, false),
        207 => parse_extended_report(body),
        _ => Ok(Packet::Unknown {
            packet_type,
            count,
            payload: body,
        }),
    }
}

fn parse_reports(data: &[u8], count: u8) -> Result<Vec<ReportBlock>> {
    if data.len() != usize::from(count) * 24 {
        return Err(Error::Media("invalid RTCP report blocks".into()));
    }
    let mut reports = Vec::with_capacity(usize::from(count));
    // The length is validated above, so every block is exactly 24 bytes.
    let (blocks, _) = data.as_chunks::<24>();
    for block in blocks {
        let raw_lost =
            (u32::from(block[5]) << 16) | (u32::from(block[6]) << 8) | u32::from(block[7]);
        let cumulative_lost = if raw_lost & 0x80_0000 != 0 {
            (raw_lost | 0xff00_0000) as i32
        } else {
            raw_lost as i32
        };
        reports.push(ReportBlock {
            source_ssrc: read_u32(block, 0)?,
            fraction_lost: block[4],
            cumulative_lost,
            extended_highest_sequence: read_u32(block, 8)?,
            interarrival_jitter: read_u32(block, 12)?,
            last_sender_report: read_u32(block, 16)?,
            delay_since_last_sender_report: read_u32(block, 20)?,
        });
    }
    Ok(reports)
}

fn encode_sdes(chunks: &[SdesChunk]) -> Result<BytesMut> {
    let mut output = BytesMut::new();
    for chunk in chunks {
        output.extend_from_slice(&chunk.ssrc.to_be_bytes());
        for item in &chunk.items {
            if item.kind == 0 {
                return Err(Error::Media("RTCP SDES item type zero is reserved".into()));
            }
            let length =
                u8::try_from(item.value.len()).map_err(|_| Error::Limit("RTCP SDES item"))?;
            output.extend_from_slice(&[item.kind, length]);
            output.extend_from_slice(&item.value);
        }
        output.extend_from_slice(&[0]);
        pad_word(&mut output);
    }
    Ok(output)
}

fn parse_sdes(body: Bytes, count: u8) -> Result<Vec<SdesChunk>> {
    let mut position = 0usize;
    let mut chunks = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let chunk_start = position;
        let ssrc = read_u32(&body, position)?;
        position = position.saturating_add(4);
        let mut items = Vec::new();
        loop {
            let kind = *body
                .get(position)
                .ok_or_else(|| Error::Media("truncated RTCP SDES chunk".into()))?;
            position = position.saturating_add(1);
            if kind == 0 {
                break;
            }
            let length = usize::from(
                *body
                    .get(position)
                    .ok_or_else(|| Error::Media("truncated RTCP SDES item".into()))?,
            );
            position = position.saturating_add(1);
            let end = position
                .checked_add(length)
                .ok_or(Error::Limit("RTCP SDES item"))?;
            if end > body.len() {
                return Err(Error::Media("truncated RTCP SDES item".into()));
            }
            items.push(SdesItem {
                kind,
                value: body.slice(position..end),
            });
            position = end;
        }
        let chunk_length = position.saturating_sub(chunk_start);
        position = position
            .checked_add(
                (4usize.saturating_sub(chunk_length.checked_rem(4).unwrap_or(0)))
                    .checked_rem(4)
                    .unwrap_or(0),
            )
            .ok_or(Error::Limit("RTCP SDES padding"))?;
        if position > body.len() {
            return Err(Error::Media("truncated RTCP SDES padding".into()));
        }
        chunks.push(SdesChunk { ssrc, items });
    }
    if position != body.len() {
        return Err(Error::Media("trailing RTCP SDES data".into()));
    }
    Ok(chunks)
}

fn parse_bye(body: Bytes, count: u8) -> Result<Packet> {
    if count == 0 {
        return Err(Error::Media("RTCP BYE has no sources".into()));
    }
    let source_bytes = usize::from(count) * 4;
    if body.len() < source_bytes {
        return Err(Error::Media("truncated RTCP BYE sources".into()));
    }
    let mut sources = Vec::with_capacity(usize::from(count));
    for offset in (0..source_bytes).step_by(4) {
        sources.push(read_u32(&body, offset)?);
    }
    let reason = if body.len() == source_bytes {
        None
    } else {
        let length = match body.get(source_bytes) {
            Some(byte) => usize::from(*byte),
            None => return Err(Error::Media("truncated RTCP BYE reason".into())),
        };
        let start = source_bytes.saturating_add(1);
        let end = start
            .checked_add(length)
            .ok_or(Error::Limit("RTCP BYE reason"))?;
        if end > body.len() {
            return Err(Error::Media("truncated RTCP BYE reason".into()));
        }
        Some(
            std::str::from_utf8(
                body.get(start..end)
                    .ok_or_else(|| Error::Media("truncated RTCP BYE reason".into()))?,
            )
            .map_err(|_| Error::Media("RTCP BYE reason is not UTF-8".into()))?
            .to_owned(),
        )
    };
    if sources.len() == 1 && reason.is_none() {
        match sources.first().copied() {
            Some(ssrc) => Ok(Packet::Bye { ssrc }),
            None => Ok(Packet::ByeSources { sources, reason }),
        }
    } else {
        Ok(Packet::ByeSources { sources, reason })
    }
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32> {
    let bytes = data
        .get(offset..offset.saturating_add(4))
        .ok_or_else(|| Error::Media("truncated RTCP field".into()))?;
    Ok(u32::from_be_bytes([
        bytes.first().copied().unwrap_or(0),
        bytes.get(1).copied().unwrap_or(0),
        bytes.get(2).copied().unwrap_or(0),
        bytes.get(3).copied().unwrap_or(0),
    ]))
}

fn read_u64(data: &[u8], offset: usize) -> Result<u64> {
    let bytes = data
        .get(offset..offset.saturating_add(8))
        .ok_or_else(|| Error::Media("truncated RTCP field".into()))?;
    Ok(u64::from_be_bytes([
        bytes.first().copied().unwrap_or(0),
        bytes.get(1).copied().unwrap_or(0),
        bytes.get(2).copied().unwrap_or(0),
        bytes.get(3).copied().unwrap_or(0),
        bytes.get(4).copied().unwrap_or(0),
        bytes.get(5).copied().unwrap_or(0),
        bytes.get(6).copied().unwrap_or(0),
        bytes.get(7).copied().unwrap_or(0),
    ]))
}

fn pad_word(output: &mut BytesMut) {
    let padding = (4usize.saturating_sub(output.len().checked_rem(4).unwrap_or(0)))
        .checked_rem(4)
        .unwrap_or(0);
    output.extend_from_slice([0u8; 3].get(..padding).unwrap_or(&[]));
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncations_and_mutations_never_panic() {
        // Sender Report: V=2, RC=0, PT=200, length=6 words-1 (28 bytes).
        let mut wire = vec![0x80u8, 200, 0, 6];
        wire.extend_from_slice(&[0u8; 24]);
        for len in 0..=wire.len() {
            let _ = Packet::parse(Bytes::copy_from_slice(&wire[..len]));
        }
        for pos in 0..wire.len() {
            for xor in [0xFFu8, 0x80, 0x01] {
                let mut mutated = wire.clone();
                mutated[pos] ^= xor;
                let _ = Packet::parse(Bytes::from(mutated));
            }
        }
        // Padding-bit and report-count variants exercise body parsing.
        for first in [0x81u8, 0xA0, 0xBE, 0xFF] {
            let mut variant = wire.clone();
            variant[0] = first;
            for len in 0..=variant.len() {
                let _ = Packet::parse(Bytes::copy_from_slice(&variant[..len]));
            }
        }
    }
}
