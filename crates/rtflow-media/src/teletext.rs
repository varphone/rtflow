//! EBU teletext subtitle extraction (EN 300 472): PES packets
//! carrying teletext data units are reassembled into magazine
//! subtitle pages (rows 20-23) and emitted as plain-text cues.
//!
//! Wire format (EN 300 472 / EN 301 775): the PES payload starts
//! with a data_identifier (0x10-0x1F), followed by 46-byte data
//! units: data_unit_id(1) + data_unit_length(1)=44 +
//! line_offset/field_parity(1) + framing_code 0xE4(1) + 42 bytes.
//! The 42 bytes are bit-reversed relative to the teletext
//! transmission order and hold the magazine/row address group
//! (2 Hamming-8/4 bytes) plus 40 character bytes. Only subtitle
//! units (data_unit_id 0x03) are decoded; 0x02 (non-subtitle
//! teletext), stuffing (0xFF) and everything else is skipped.
//!
//! Scope: G0 primary charset mapped as ASCII (0x20-0x7E; teletext
//! control codes become spaces), national subsets and enhancement
//! rows are not mapped. A page is emitted when its row 20 repeats
//! (next transmission cycle) or a new page header (row 0) for the
//! same magazine arrives.

const UNIT_TOTAL: usize = 46;
const ROWS_BASE: usize = 20;

fn hamm84_nibble(wire: u8) -> u8 {
    // Wire bytes are bit-reversed; in teletext order the Hamming
    // 8/4 data bits sit at positions 1, 3, 5, 7.
    let b = wire.reverse_bits();
    ((b >> 1) & 1) | (((b >> 3) & 1) << 1) | (((b >> 5) & 1) << 2) | (((b >> 7) & 1) << 3)
}

fn teletext_char(wire: u8) -> char {
    let byte = wire.reverse_bits() & 0x7f;
    if (0x20..=0x7e).contains(&byte) {
        char::from(byte)
    } else {
        ' '
    }
}

fn page_text(page: &[String; 4]) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in page.iter() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            lines.push(trimmed.to_string());
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

/// Realtime teletext subtitle decoder: feed PES payloads (starting
/// at the data_identifier), collect completed page texts as cues.
pub struct TeletextDecoder {
    pages: [Option<[String; 4]>; 8],
}

impl TeletextDecoder {
    pub fn new() -> Self {
        Self {
            pages: std::array::from_fn(|_| None),
        }
    }

    pub fn push_pes(&mut self, payload: &[u8]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let Some(&identifier) = payload.first() else {
            return out;
        };
        if !(0x10..=0x1f).contains(&identifier) {
            return out;
        }
        let mut pos: usize = 1;
        while pos.saturating_add(UNIT_TOTAL) <= payload.len() {
            let Some(unit) = payload.get(pos..pos.saturating_add(UNIT_TOTAL)) else {
                break;
            };
            pos = pos.saturating_add(UNIT_TOTAL);
            let (Some(&unit_id), Some(&unit_len)) = (unit.first(), unit.get(1)) else {
                continue;
            };
            if unit_id == 0xff {
                break;
            }
            if unit_id != 0x03 || unit_len != 44 {
                continue;
            }
            if unit.get(3) != Some(&0xe4) {
                continue;
            }
            let (Some(&mrag1), Some(&mrag2)) = (unit.get(4), unit.get(5)) else {
                continue;
            };
            let nibble1 = hamm84_nibble(mrag1);
            let nibble2 = hamm84_nibble(mrag2);
            let magazine = usize::from(nibble1 & 0x07);
            let row = usize::from(((nibble2 & 0x0f) << 1) | ((nibble1 >> 3) & 1));
            let Some(slot) = self.pages.get_mut(magazine) else {
                continue;
            };
            if row == 0 || row == ROWS_BASE {
                if let Some(previous) = slot.take()
                    && let Some(text) = page_text(&previous)
                {
                    out.push(text);
                }
                if row == 0 {
                    continue;
                }
            }
            let Some(index) = row.checked_sub(ROWS_BASE).filter(|i| *i < 4) else {
                continue;
            };
            let line: String = (6..UNIT_TOTAL)
                .filter_map(|i| unit.get(i))
                .map(|&byte| teletext_char(byte))
                .collect();
            let page = slot.get_or_insert_with(|| {
                [String::new(), String::new(), String::new(), String::new()]
            });
            if let Some(cell) = page.get_mut(index) {
                *cell = line;
            }
        }
        out
    }
}

impl Default for TeletextDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rev8(byte: u8) -> u8 {
        byte.reverse_bits()
    }

    fn hamm84_wire(nibble: u8) -> u8 {
        // Data bits at internal positions 1,3,5,7 (parity bits zero;
        // the decoder reads data bits only), then bit-reverse.
        let internal = ((nibble & 1) << 1)
            | (((nibble >> 1) & 1) << 3)
            | (((nibble >> 2) & 1) << 5)
            | (((nibble >> 3) & 1) << 7);
        rev8(internal)
    }

    fn unit(unit_id: u8, magazine: u8, row: u8, text: &str) -> Vec<u8> {
        let mut out: Vec<u8> = vec![unit_id, 44, 0, 0xe4];
        out.push(hamm84_wire(magazine | ((row & 1) << 3)));
        out.push(hamm84_wire(row >> 1));
        let mut chars: Vec<u8> = text.bytes().take(40).collect();
        while chars.len() < 40 {
            chars.push(b' ');
        }
        for byte in chars {
            out.push(rev8(byte));
        }
        assert_eq!(out.len(), UNIT_TOTAL);
        out
    }

    fn pes(units: &[Vec<u8>]) -> Vec<u8> {
        let mut out: Vec<u8> = vec![0x10];
        for unit in units {
            out.extend_from_slice(unit);
        }
        out
    }

    #[test]
    fn subtitle_page_emits_on_next_cycle() {
        let mut dec = TeletextDecoder::new();
        let page1 = pes(&[
            unit(0x03, 1, 20, "Hello teletext"),
            unit(0x03, 1, 21, "second line"),
        ]);
        assert!(dec.push_pes(&page1).is_empty());
        let page2 = pes(&[unit(0x03, 1, 20, "Next cue")]);
        assert_eq!(
            dec.push_pes(&page2),
            vec!["Hello teletext\nsecond line".to_string()]
        );
        let header = pes(&[unit(0x03, 1, 0, "")]);
        assert_eq!(dec.push_pes(&header), vec!["Next cue".to_string()]);
    }

    #[test]
    fn non_subtitle_and_bad_identifier_ignored() {
        let mut dec = TeletextDecoder::new();
        let plain = pes(&[unit(0x02, 1, 20, "Not subtitles")]);
        assert!(dec.push_pes(&plain).is_empty());
        let bad = {
            let mut bytes = pes(&[unit(0x03, 1, 20, "Wrong id")]);
            bytes[0] = 0x99;
            bytes
        };
        assert!(dec.push_pes(&bad).is_empty());
    }

    #[test]
    fn control_codes_become_spaces_and_trim() {
        let mut dec = TeletextDecoder::new();
        let mut text_bytes: Vec<u8> = vec![0x01, 0x04];
        text_bytes.extend_from_slice(b"Colour start");
        let mut row: Vec<u8> = vec![0x03, 44, 0, 0xe4];
        row.push(hamm84_wire(1));
        row.push(hamm84_wire(10));
        let mut chars: Vec<u8> = text_bytes.clone();
        while chars.len() < 40 {
            chars.push(b' ');
        }
        for byte in chars {
            row.push(rev8(byte));
        }
        let first = pes(&[row]);
        assert!(dec.push_pes(&first).is_empty());
        let header = pes(&[unit(0x03, 1, 0, "")]);
        assert_eq!(dec.push_pes(&header), vec!["Colour start".to_string()]);
    }
}
