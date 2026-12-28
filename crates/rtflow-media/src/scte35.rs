//! SCTE-35 splice information parsing (ANSI/SCTE 35 section syntax).
//!
//! Parses splice_insert and time_signal commands plus segmentation
//! descriptors out of a section (the PES payload form carried on TS
//! stream_type 0x86). All reads are bounds-checked; malformed input
//! yields None instead of panicking.

use std::time::Duration;

/// One segmentation_descriptor (tag 0x02) subset.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SegmentationDescriptor {
    pub segmentation_event_id: u32,
    pub cancelled: bool,
    pub segmentation_type_id: u8,
    pub segment_num: u32,
    pub segments_expected: u32,
    pub duration: Option<Duration>,
}

/// A splice_insert command worth surfacing to segmenters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpliceInsert {
    pub event_id: u32,
    pub out_of_network: bool,
    pub pts_time: Option<Duration>,
    pub duration: Option<Duration>,
    pub unique_program_id: u16,
    pub avail_num: u16,
    pub avails_expected: u8,
    pub segmentation: Vec<SegmentationDescriptor>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Scte35Command {
    SpliceInsert(SpliceInsert),
    TimeSignal {
        pts_time: Option<Duration>,
        segmentation: Vec<SegmentationDescriptor>,
    },
    /// splice_null and any other command type (value = command type).
    Other(u8),
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).and_then(|s| s.first().copied())
    }
    fn u16(&mut self) -> Option<u16> {
        let b = self.take(2)?;
        let bytes: [u8; 2] = b.try_into().ok()?;
        Some(u16::from_be_bytes(bytes))
    }
    fn u32(&mut self) -> Option<u32> {
        let b = self.take(4)?;
        let bytes: [u8; 4] = b.try_into().ok()?;
        Some(u32::from_be_bytes(bytes))
    }
}

fn ticks33(bytes: &[u8]) -> u64 {
    // 33-bit PTS-style value packed as [1 bit][6 reserved][33 bits]
    // over 5 bytes (or the duration variant with the same shape).
    let hi = u64::from(bytes.first().copied().unwrap_or(0) & 0x01) << 32;
    let lo = u32::from_be_bytes([
        bytes.get(1).copied().unwrap_or(0),
        bytes.get(2).copied().unwrap_or(0),
        bytes.get(3).copied().unwrap_or(0),
        bytes.get(4).copied().unwrap_or(0),
    ]);
    hi | u64::from(lo)
}

fn parse_splice_time(cursor: &mut Cursor<'_>) -> Option<Option<Duration>> {
    let first = cursor.u8()?;
    if first & 0x80 == 0 {
        return Some(None);
    }
    let rest = cursor.take(4)?;
    let mut buf = [0u8; 5];
    if let Some(dst) = buf.first_mut() {
        *dst = first;
    }
    if let Some(dst) = buf.get_mut(1..) {
        dst.copy_from_slice(rest);
    }
    Some(Some(crate::clock::ticks_to_duration(ticks33(&buf), 90_000)))
}

fn parse_segmentation_descriptor(body: &[u8]) -> Option<SegmentationDescriptor> {
    let mut cursor = Cursor { data: body, pos: 4 };
    let event_id = cursor.u32()?;
    let cancel_byte = cursor.u8()?;
    let mut descriptor = SegmentationDescriptor {
        segmentation_event_id: event_id,
        cancelled: cancel_byte & 0x80 != 0,
        segmentation_type_id: 0,
        segment_num: 0,
        segments_expected: 0,
        duration: None,
    };
    if descriptor.cancelled {
        return Some(descriptor);
    }
    let flags = cursor.u8()?;
    let program_segmentation = flags & 0x80 != 0;
    let duration_flag = flags & 0x40 != 0;
    descriptor.segmentation_type_id = cursor.u8()?;
    descriptor.segment_num = cursor.u32()?;
    descriptor.segments_expected = cursor.u32()?;
    if !program_segmentation {
        let count = cursor.u8()?;
        for _ in 0..count {
            cursor.take(6)?;
        }
    }
    if duration_flag {
        let raw = cursor.take(5)?;
        let first = raw.first().copied().unwrap_or(0);
        let lo_bytes: [u8; 4] = raw
            .get(1..5)
            .and_then(|slice| slice.try_into().ok())
            .unwrap_or_default();
        let ticks = (u64::from(first & 0x1f) << 32) | u64::from(u32::from_be_bytes(lo_bytes));
        descriptor.duration = Some(crate::clock::ticks_to_duration(ticks, 90_000));
    }
    Some(descriptor)
}

fn parse_descriptors(cursor: &mut Cursor<'_>, out: &mut Vec<SegmentationDescriptor>) -> Option<()> {
    let loop_len = usize::from(cursor.u16()?);
    let loop_end = cursor.pos.checked_add(loop_len)?;
    while cursor.pos < loop_end {
        let tag = cursor.u8()?;
        let len = usize::from(cursor.u8()?);
        let body = cursor.take(len)?;
        if tag == 0x02
            && body.get(..4) == Some([0x43, 0x55, 0x45, 0x49].as_slice())
            && let Some(descriptor) = parse_segmentation_descriptor(body)
        {
            out.push(descriptor);
        }
    }
    Some(())
}

/// Parse one SCTE-35 section (table_id 0xFC) into a command.
pub fn parse_scte35_section(data: &[u8]) -> Option<Scte35Command> {
    let mut cursor = Cursor { data, pos: 0 };
    if cursor.u8()? != 0xfc {
        return None;
    }
    cursor.take(2)?; // syntax/flags + section_length
    cursor.u8()?; // protocol_version
    cursor.take(5)?; // encrypted/algorithm/pts_adjustment
    cursor.u8()?; // cw_index
    cursor.take(3)?; // tier + splice_command_length
    let command_type = cursor.u8()?;
    match command_type {
        0x04 => {
            let event_id = cursor.u32()?;
            let cancel_byte = cursor.u8()?;
            if cancel_byte & 0x80 != 0 {
                return Some(Scte35Command::SpliceInsert(SpliceInsert {
                    event_id,
                    ..Default::default()
                }));
            }
            let flags = cursor.u8()?;
            let program_splice = flags & 0x40 != 0;
            let duration_flag = flags & 0x20 != 0;
            let immediate = flags & 0x10 != 0;
            let mut pts_time = None;
            if program_splice {
                if !immediate {
                    pts_time = parse_splice_time(&mut cursor)?;
                }
            } else {
                let count = cursor.u8()?;
                for _ in 0..count {
                    cursor.take(6)?;
                }
                pts_time = parse_splice_time(&mut cursor)?;
            }
            let duration = if duration_flag {
                let first = cursor.u8()?;
                let rest = cursor.take(4)?;
                let mut buf = [0u8; 5];
                if let Some(dst) = buf.first_mut() {
                    *dst = first;
                }
                if let Some(dst) = buf.get_mut(1..) {
                    dst.copy_from_slice(rest);
                }
                Some(crate::clock::ticks_to_duration(ticks33(&buf), 90_000))
            } else {
                None
            };
            let unique_program_id = cursor.u16()?;
            let avail_num = cursor.u16()?;
            let avails_expected = cursor.u8()?;
            let mut segmentation = Vec::new();
            parse_descriptors(&mut cursor, &mut segmentation)?;
            Some(Scte35Command::SpliceInsert(SpliceInsert {
                event_id,
                out_of_network: flags & 0x80 != 0,
                pts_time,
                duration,
                unique_program_id,
                avail_num,
                avails_expected,
                segmentation,
            }))
        }
        0x05 => {
            let pts_time = parse_splice_time(&mut cursor)?;
            let mut segmentation = Vec::new();
            parse_descriptors(&mut cursor, &mut segmentation)?;
            Some(Scte35Command::TimeSignal {
                pts_time,
                segmentation,
            })
        }
        other => Some(Scte35Command::Other(other)),
    }
}

/// Render a splice_insert as the SCTE-35 XML document carried by
/// DASH/HLS emsg boxes (scheme urn:scte:scte35:2013:xml).
pub fn splice_insert_xml(event: &SpliceInsert) -> String {
    let mut xml = String::from("<SCTE35:Insert xmlns:SCTE35=\"http://www.scte.org/schemas/35\">");
    xml.push_str(&format!(
        "<SCTE35:EventID>{}</SCTE35:EventID>",
        event.event_id
    ));
    xml.push_str(&format!(
        "<SCTE35:EventNum>{}</SCTE35:EventNum>",
        event.avail_num
    ));
    if let Some(duration) = event.duration {
        xml.push_str(&format!(
            "<SCTE35:Duration>{:.3}</SCTE35:Duration>",
            duration.as_secs_f64()
        ));
    }
    if event.out_of_network {
        xml.push_str("<SCTE35:CueOutStart/>");
    }
    xml.push_str(&format!(
        "<SCTE35:UniqueProgramID>{}</SCTE35:UniqueProgramID>",
        event.unique_program_id
    ));
    xml.push_str(&format!(
        "<SCTE35:AvailNum>{}</SCTE35:AvailNum>",
        event.avail_num
    ));
    xml.push_str(&format!(
        "<SCTE35:AvailsExpected>{}</SCTE35:AvailsExpected>",
        event.avails_expected
    ));
    xml.push_str("</SCTE35:Insert>");
    xml
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(command_body: &[u8], command_type: u8) -> Vec<u8> {
        // section: FC | len(2) | ver | enc/pts(5) | cw | tier+len(3) | type | body
        let mut section = vec![0xfc, 0x30, 0x00, 0x00];
        section.extend_from_slice(&[0u8; 5]);
        section.push(0);
        section.extend_from_slice(&[0x00, 0x00, 0x00]);
        section.push(command_type);
        section.extend_from_slice(command_body);
        let total = section.len();
        let declared = total.saturating_sub(3) as u16;
        if let Some(dst) = section.get_mut(1..3) {
            dst[0] = 0x30 | ((declared >> 8) as u8 & 0x0f);
            dst[1] = (declared & 0xff) as u8;
        }
        section
    }

    fn splice_time_bytes(ticks: u64) -> Vec<u8> {
        let mut out = vec![0x80 | (((ticks >> 32) as u8) & 0x01)];
        out.extend_from_slice(&(ticks as u32).to_be_bytes());
        out
    }

    #[test]
    fn parses_splice_insert_with_segmentation() {
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(&42u32.to_be_bytes()); // event_id
        body.push(0x00); // not cancelled
        body.push(0xe0); // out_of_network + program + duration, not immediate
        body.extend_from_slice(&splice_time_bytes(90_000 * 10)); // pts 10s
        body.extend_from_slice(&splice_time_bytes(90_000 * 30)); // duration 30s
        body.extend_from_slice(&7u16.to_be_bytes()); // unique_program_id
        body.extend_from_slice(&3u16.to_be_bytes()); // avail_num
        body.push(5); // avails_expected
        // descriptor loop: one segmentation descriptor (no duration flag)
        let mut desc: Vec<u8> = vec![0x02];
        let mut desc_body: Vec<u8> = vec![0x43, 0x55, 0x45, 0x49];
        desc_body.extend_from_slice(&99u32.to_be_bytes());
        desc_body.push(0x00); // not cancelled
        desc_body.push(0x80); // program segmentation, no duration, unrestricted
        desc_body.push(0x22); // segmentation_type_id = affiliate break
        desc_body.extend_from_slice(&2u32.to_be_bytes()); // segment_num
        desc_body.extend_from_slice(&4u32.to_be_bytes()); // segments_expected
        desc.push(desc_body.len() as u8);
        desc.extend_from_slice(&desc_body);
        body.extend_from_slice(&(desc.len() as u16).to_be_bytes());
        body.extend_from_slice(&desc);
        let parsed = parse_scte35_section(&section(&body, 0x04)).expect("parsed");
        let Scte35Command::SpliceInsert(insert) = parsed else {
            panic!("expected splice_insert");
        };
        assert_eq!(insert.event_id, 42);
        assert!(insert.out_of_network);
        assert_eq!(insert.pts_time, Some(Duration::from_secs(10)));
        assert_eq!(insert.duration, Some(Duration::from_secs(30)));
        assert_eq!(insert.unique_program_id, 7);
        assert_eq!(insert.avail_num, 3);
        assert_eq!(insert.avails_expected, 5);
        assert_eq!(insert.segmentation.len(), 1);
        assert_eq!(insert.segmentation[0].segmentation_event_id, 99);
        assert_eq!(insert.segmentation[0].segmentation_type_id, 0x22);
        assert_eq!(insert.segmentation[0].segment_num, 2);
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_scte35_section(&[0x00, 0x01, 0x02]).is_none());
        assert!(parse_scte35_section(&[]).is_none());
        assert!(parse_scte35_section(&[0xfc, 0x30]).is_none());
    }
}
