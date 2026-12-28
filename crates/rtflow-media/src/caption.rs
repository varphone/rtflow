//! Closed-caption extraction from video bitstreams: ATSC A/53 caption
//! data carried in H.264/H.265 SEI user_data_registered messages, and a
//! CEA-608 field-1 screen decoder producing plain-text cues.
//!
//! Only CEA-608 is decoded (the dominant legacy caption channel in ATSC
//! streams); CEA-708 service blocks (cc_type 2/3) are passed through by
//! a53_cc_pairs but not decoded, matching FFmpeg's ccaption decoder.
//! DVB bitmap subtitles and teletext are not handled here.

/// One A/53 cc_data triple reduced to (cc_type, [hi, lo]) with the
/// 608 parity bit stripped.
pub type CcPair = (u8, [u8; 2]);

fn parity_odd(byte: u8) -> bool {
    byte.count_ones() % 2 == 1
}

fn read_sei_len(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut value: usize = 0;
    let mut consumed: usize = 0;
    for byte in bytes {
        consumed = consumed.saturating_add(1);
        value = value.saturating_add(usize::from(*byte));
        if *byte != 0xff {
            return Some((value, consumed));
        }
    }
    None
}

/// Extract A/53 cc triples from an Annex-B access unit: scan SEI NALs
/// (H.264 type 6, H.265 types 39/40) for user_data_registered with
/// country 0xB5, provider GA94 (0x0031) and type code 0x03, then decode
/// the cc_data header and triples. Invalid/parity-failed 608 pairs are
/// dropped or repaired the way FFmpeg validation does.
pub fn a53_cc_pairs(data: &[u8], hevc: bool) -> Vec<CcPair> {
    let mut out = Vec::new();
    for nal in crate::bitstream::annex_b_nals(data) {
        let (header_len, is_sei) = if hevc {
            let nal_type = nal.first().map_or(0, |b| (b >> 1) & 0x3f);
            (2usize, nal_type == 39 || nal_type == 40)
        } else {
            let nal_type = nal.first().map_or(0, |b| b & 0x1f);
            (1usize, nal_type == 6)
        };
        if !is_sei {
            continue;
        }
        let Some(mut payload) = nal.get(header_len..) else {
            continue;
        };
        while let Some((payload_type, type_len)) = read_sei_len(payload) {
            let Some(after_type) = payload.get(type_len..) else {
                break;
            };
            let Some((payload_size, size_len)) = read_sei_len(after_type) else {
                break;
            };
            let Some(body) = after_type.get(size_len..) else {
                break;
            };
            let Some(message) = body.get(..payload_size.min(body.len())) else {
                break;
            };
            if payload_type == 4 {
                parse_a53_user_data(message, &mut out);
            }
            let Some(rest) = body.get(payload_size..) else {
                break;
            };
            payload = rest;
            if payload.is_empty() {
                break;
            }
        }
    }
    out
}

fn parse_a53_user_data(message: &[u8], out: &mut Vec<CcPair>) {
    // country(1) provider(2) type_code(1) cc_header(1) em_data(1) triples.
    if message.first() != Some(&0xb5)
        || message.get(1..3) != Some([0x00, 0x31].as_slice())
        || message.get(3) != Some(&0x03)
    {
        return;
    }
    let Some(&header) = message.get(4) else {
        return;
    };
    let cc_count = usize::from(header & 0x1f);
    let mut offset = 6usize;
    for _ in 0..cc_count {
        let Some(triple) = message.get(offset..offset.saturating_add(3)) else {
            return;
        };
        if triple.len() < 3 {
            return;
        }
        let (Some(&b0), Some(&b1), Some(&b2)) = (triple.first(), triple.get(1), triple.get(2))
        else {
            return;
        };
        offset = offset.saturating_add(3);
        // Patch-welcome / non-data patterns are not caption data.
        if matches!(b0, 0xfa | 0xfc | 0xfd) && b1 & 0x7f == 0 && b2 & 0x7f == 0 {
            continue;
        }
        let valid = (b0 >> 2) & 1 != 0;
        if !valid {
            continue;
        }
        let cc_type = b0 & 0x03;
        let mut hi = b1;
        if cc_type <= 1 {
            // 608 parity: second byte must be odd-parity; first byte is
            // repaired to 0x7F when its parity fails (FFmpeg behaviour).
            if !parity_odd(b2) {
                continue;
            }
            if !parity_odd(b1) {
                hi = 0x7f;
            }
            out.push((cc_type, [hi & 0x7f, b2 & 0x7f]));
        } else {
            // 708 / DTVCC channel packets: surfaced, not decoded here.
            out.push((cc_type, [b1, b2]));
        }
    }
}

/// Does this access unit carry any field-1/field-2 608 caption data?
pub fn has_608_captions(data: &[u8], hevc: bool) -> bool {
    a53_cc_pairs(data, hevc)
        .iter()
        .any(|(cc_type, _)| *cc_type <= 1)
}

const ROWS: usize = 15;
const COLS: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    PopOn,
    PaintOn,
    RollUp,
    Text,
}

#[derive(Clone)]
struct Screen {
    cells: Vec<Vec<String>>,
    used: Vec<bool>,
}

impl Screen {
    fn new() -> Self {
        Self {
            cells: vec![vec![" ".to_string(); COLS]; ROWS],
            used: vec![false; ROWS],
        }
    }
    fn clear(&mut self) {
        for row in self.cells.iter_mut() {
            for cell in row.iter_mut() {
                *cell = " ".to_string();
            }
        }
        for slot in self.used.iter_mut() {
            *slot = false;
        }
    }
    fn text(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for (row_cells, row_used) in self.cells.iter().zip(self.used.iter()) {
            if !*row_used {
                continue;
            }
            let joined: String = row_cells.iter().cloned().collect();
            let trimmed = joined.trim();
            if !trimmed.is_empty() {
                lines.push(trimmed.to_string());
            }
        }
        lines.join("\n")
    }
}

/// Realtime CEA-608 field decoder: feed cc pairs (field 1), collect
/// screen captures (cue texts; "" means the display was erased).
pub struct Caption608Decoder {
    screens: [Screen; 2],
    active: usize,
    mode: Mode,
    cursor_row: usize,
    cursor_col: usize,
    rollup_rows: usize,
    prev_cmd: [u8; 2],
}

impl Caption608Decoder {
    pub fn new() -> Self {
        Self {
            screens: [Screen::new(), Screen::new()],
            active: 0,
            mode: Mode::PopOn,
            cursor_row: 0,
            cursor_col: 0,
            rollup_rows: 2,
            prev_cmd: [0, 0],
        }
    }

    /// Extract A/53 pairs from one access unit and process the field-1
    /// (cc_type 0) ones; returns emitted cue texts in order.
    pub fn push_frame(&mut self, data: &[u8], hevc: bool) -> Vec<String> {
        let mut out = Vec::new();
        for (cc_type, pair) in a53_cc_pairs(data, hevc) {
            if cc_type != 0 {
                continue;
            }
            if let Some(text) = self.process(pair[0], pair[1]) {
                out.push(text);
            }
        }
        out
    }

    fn writing_screen(&self) -> usize {
        if self.mode == Mode::PopOn {
            1usize.saturating_sub(self.active)
        } else {
            self.active
        }
    }

    fn write_char(&mut self, text: &str) {
        if self.cursor_row >= ROWS || self.cursor_col >= COLS {
            return;
        }
        let index = self.writing_screen();
        if let Some(screen) = self.screens.get_mut(index)
            && let Some(row) = screen.cells.get_mut(self.cursor_row)
            && let Some(cell) = row.get_mut(self.cursor_col)
        {
            *cell = text.to_string();
        }
        if let Some(screen) = self.screens.get_mut(index)
            && let Some(slot) = screen.used.get_mut(self.cursor_row)
        {
            *slot = true;
        }
        self.cursor_col = self.cursor_col.saturating_add(1).min(COLS);
    }

    fn capture_active(&self) -> String {
        self.screens
            .get(self.active)
            .map_or_else(String::new, Screen::text)
    }

    fn roll_up(&mut self) {
        let keep = self
            .cursor_row
            .saturating_add(1)
            .min(self.rollup_rows.max(1));
        let start = self.cursor_row.saturating_add(1).saturating_sub(keep);
        let index = self.writing_screen();
        let Some(screen) = self.screens.get_mut(index) else {
            return;
        };
        let mut snapshot: Vec<(Vec<String>, bool)> = Vec::new();
        for r in start..=self.cursor_row {
            if let (Some(cells), Some(used)) = (screen.cells.get(r), screen.used.get(r)) {
                snapshot.push((cells.clone(), *used));
            }
        }
        for (offset, (cells, used)) in snapshot.into_iter().enumerate().skip(1) {
            let target = start.saturating_add(offset);
            if let (Some(dst), Some(slot)) =
                (screen.cells.get_mut(target), screen.used.get_mut(target))
            {
                *dst = cells;
                *slot = used;
            }
        }
        if let (Some(cells), Some(slot)) = (
            screen.cells.get_mut(self.cursor_row),
            screen.used.get_mut(self.cursor_row),
        ) {
            *cells = vec![" ".to_string(); COLS];
            *slot = false;
        }
    }

    fn handle_pac(&mut self, hi: u8, lo: u8) {
        const ROW_MAP: [i32; 16] = [11, -1, 1, 2, 3, 4, 12, 13, 14, 15, 5, 6, 7, 8, 9, 10];
        let index = usize::from(((hi << 1) & 0x0e) | ((lo >> 5) & 0x01));
        let row = ROW_MAP.get(index).copied().unwrap_or(-1);
        if row <= 0 {
            return;
        }
        self.cursor_row = (row as usize).saturating_sub(1);
        self.cursor_col = 0;
    }

    fn handle_char(&mut self, hi: u8, lo: u8) {
        match hi {
            0x11 => {
                let ch = special_char(lo);
                self.write_char(&ch);
            }
            0x12 => {
                if self.cursor_col > 0 {
                    self.cursor_col = self.cursor_col.saturating_sub(1);
                }
                let ch = extended_spanish(lo);
                self.write_char(&ch);
            }
            0x13 => {
                if self.cursor_col > 0 {
                    self.cursor_col = self.cursor_col.saturating_sub(1);
                }
                let ch = extended_portuguese(lo);
                self.write_char(&ch);
            }
            _ => {
                let first = basic_char(hi);
                self.write_char(&first);
                if lo != 0 {
                    let second = basic_char(lo);
                    self.write_char(&second);
                }
            }
        }
    }

    fn process(&mut self, hi: u8, lo: u8) -> Option<String> {
        if [hi, lo] == self.prev_cmd {
            return None;
        }
        self.prev_cmd = [hi, lo];
        // Predefined row commands (PAC).
        if (hi == 0x10 && (0x40..=0x5f).contains(&lo))
            || ((0x11..=0x17).contains(&hi) && (0x40..=0x7f).contains(&lo))
        {
            self.handle_pac(hi, lo);
            return None;
        }
        // Text/background attributes: no effect on plain-text extraction,
        // except tab offsets (0x17 / 0x21..0x23) which advance the cursor.
        if (hi == 0x11 && (0x20..=0x2f).contains(&lo))
            || (hi == 0x17 && ((0x21..=0x23).contains(&lo) || (0x2e..=0x2f).contains(&lo)))
        {
            if hi == 0x17 && (0x21..=0x23).contains(&lo) {
                self.cursor_col = self
                    .cursor_col
                    .saturating_add(usize::from(lo.saturating_sub(0x20)))
                    .min(COLS);
            }
            return None;
        }
        if hi == 0x10 && (0x20..=0x2f).contains(&lo) {
            return None;
        }
        if hi == 0x14 {
            return self.process_misc(lo);
        }
        if (0x11..=0x13).contains(&hi) || hi >= 0x20 {
            self.handle_char(hi, lo);
            if hi >= 0x20 {
                self.prev_cmd = [0, 0];
            }
            return None;
        }
        None
    }

    fn process_misc(&mut self, lo: u8) -> Option<String> {
        match lo {
            0x20 => {
                self.mode = Mode::PopOn;
                None
            }
            0x21 => {
                // Backspace: step back and blank the cell.
                if self.cursor_col > 0 {
                    self.cursor_col = self.cursor_col.saturating_sub(1);
                    let index = self.writing_screen();
                    if let Some(screen) = self.screens.get_mut(index)
                        && let Some(row) = screen.cells.get_mut(self.cursor_row)
                        && let Some(cell) = row.get_mut(self.cursor_col)
                    {
                        *cell = " ".to_string();
                    }
                }
                None
            }
            0x24 => {
                // Delete to end of row.
                let index = self.writing_screen();
                if let Some(screen) = self.screens.get_mut(index)
                    && let Some(row) = screen.cells.get_mut(self.cursor_row)
                {
                    for cell in row.iter_mut().skip(self.cursor_col) {
                        *cell = " ".to_string();
                    }
                }
                None
            }
            0x25..=0x27 => {
                self.rollup_rows = usize::from(lo.saturating_sub(0x23));
                self.mode = Mode::RollUp;
                None
            }
            0x29 => {
                self.mode = Mode::PaintOn;
                None
            }
            0x2b => {
                self.mode = Mode::Text;
                None
            }
            0x2c => {
                // Erase displayed memory: capture, then clear.
                let text = self.capture_active();
                if let Some(screen) = self.screens.get_mut(self.active) {
                    screen.clear();
                }
                Some(text)
            }
            0x2d => {
                // Carriage return.
                self.cursor_col = 0;
                if self.mode == Mode::RollUp {
                    self.roll_up();
                    return Some(self.capture_active());
                }
                None
            }
            0x2f => {
                // End of caption: flip screens and capture the new active.
                self.active = 1usize.saturating_sub(self.active);
                self.cursor_col = 0;
                Some(self.capture_active())
            }
            _ => None,
        }
    }
}

impl Default for Caption608Decoder {
    fn default() -> Self {
        Self::new()
    }
}

fn basic_char(byte: u8) -> String {
    let ch = match byte {
        0x27 => '\u{2019}',
        0x2a => '\u{00e1}',
        0x5c => '\u{00e9}',
        0x5e => '\u{00ed}',
        0x5f => '\u{00f3}',
        0x60 => '\u{00fa}',
        0x7b => '\u{00e7}',
        0x7c => '\u{00f7}',
        0x7d => '\u{00d1}',
        0x7e => '\u{00f1}',
        0x7f => '\u{2588}',
        _ => char::from(byte),
    };
    ch.to_string()
}

fn special_char(byte: u8) -> String {
    let ch = match byte {
        0x30 => '\u{00ae}',
        0x31 => '\u{00b0}',
        0x32 => '\u{00bd}',
        0x33 => '\u{00bf}',
        0x34 => '\u{2122}',
        0x35 => '\u{00a2}',
        0x36 => '\u{00a3}',
        0x37 => '\u{266a}',
        0x38 => '\u{00e0}',
        0x39 => '\u{00a0}',
        0x3a => '\u{00e8}',
        0x3b => '\u{00e2}',
        0x3c => '\u{00ea}',
        0x3d => '\u{00ee}',
        0x3e => '\u{00f4}',
        0x3f => '\u{00fb}',
        _ => char::from(byte),
    };
    ch.to_string()
}

fn extended_spanish(byte: u8) -> String {
    let ch = match byte {
        0x20 => '\u{00c1}',
        0x21 => '\u{00c9}',
        0x22 => '\u{00d3}',
        0x23 => '\u{00da}',
        0x24 => '\u{00dc}',
        0x25 => '\u{00fc}',
        0x26 => '\u{00b4}',
        0x27 => '\u{00a1}',
        0x28 => '*',
        0x29 => '\u{2018}',
        0x2a => '-',
        0x2b => '\u{00a9}',
        0x2c => '\u{2120}',
        0x2d => '\u{00b7}',
        0x2e => '\u{201c}',
        0x2f => '\u{201d}',
        0x30 => '\u{00c0}',
        0x31 => '\u{00c2}',
        0x32 => '\u{00c7}',
        0x33 => '\u{00c8}',
        0x34 => '\u{00ca}',
        0x35 => '\u{00cb}',
        0x36 => '\u{00eb}',
        0x37 => '\u{00ce}',
        0x38 => '\u{00cf}',
        0x39 => '\u{00ef}',
        0x3a => '\u{00d4}',
        0x3b => '\u{00d9}',
        0x3c => '\u{00db}',
        0x3d => '\u{00e9}',
        0x3e => '\u{00ab}',
        0x3f => '\u{00bb}',
        _ => char::from(byte),
    };
    ch.to_string()
}

fn extended_portuguese(byte: u8) -> String {
    let ch = match byte {
        0x20 => '\u{00c3}',
        0x21 => '\u{00e3}',
        0x22 => '\u{00cd}',
        0x23 => '\u{00cc}',
        0x24 => '\u{00ec}',
        0x25 => '\u{00d2}',
        0x26 => '\u{00f2}',
        0x27 => '\u{00d5}',
        0x28 => '\u{00f5}',
        0x29 => '{',
        0x2a => '}',
        0x2b => '\\',
        0x2c => '^',
        0x2d => '_',
        0x2e => '|',
        0x2f => '~',
        0x30 => '\u{00c4}',
        0x31 => '\u{00e4}',
        0x32 => '\u{2026}',
        0x33 => '\u{00f6}',
        0x34 => '\u{00df}',
        0x35 => '\u{00a5}',
        0x36 => '\u{00a4}',
        0x37 => '\u{00a6}',
        0x38 => '\u{00c5}',
        0x39 => '\u{00e5}',
        0x3a => '\u{00d8}',
        0x3b => '\u{00f8}',
        0x3c => '\u{250c}',
        0x3d => '\u{2510}',
        0x3e => '\u{2514}',
        0x3f => '\u{2518}',
        _ => char::from(byte),
    };
    ch.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parity(byte: u8) -> u8 {
        if byte.count_ones().is_multiple_of(2) {
            byte | 0x80
        } else {
            byte
        }
    }

    fn cc_frame(pairs: &[(u8, u8)]) -> Vec<u8> {
        // SEI user_data_registered (A/53) carrying the given 608 pairs.
        let mut payload: Vec<u8> = vec![0xb5, 0x00, 0x31, 0x03];
        payload.push(pairs.len() as u8);
        payload.push(0x00);
        for &(hi, lo) in pairs {
            payload.push(0xfc);
            payload.push(parity(hi));
            payload.push(parity(lo));
        }
        let mut nal: Vec<u8> = vec![0x00, 0x00, 0x01, 0x06, 0x04];
        nal.push(payload.len() as u8);
        nal.extend_from_slice(&payload);
        nal.push(0x80);
        nal
    }

    #[test]
    fn popon_caption_decodes_to_text() {
        let mut dec = Caption608Decoder::new();
        // RCL, PAC row 11, "Hello", EOC.
        let frame = cc_frame(&[
            (0x14, 0x20),
            (0x10, 0x40),
            (b'H', b'e'),
            (b'l', b'l'),
            (b'o', 0),
            (0x14, 0x2f),
        ]);
        let cues = dec.push_frame(&frame, false);
        assert_eq!(cues, vec!["Hello".to_string()]);
        // EDM captures the active screen again (demuxers dedupe) and
        // clears the display afterwards.
        let frame = cc_frame(&[(0x14, 0x2c)]);
        let cues = dec.push_frame(&frame, false);
        assert_eq!(cues, vec!["Hello".to_string()]);
        // A repeated EDM pair is deduped as a repeated command; a
        // different pair in between re-arms it and captures the now
        // empty (cleared) screen.
        let frame = cc_frame(&[(0x14, 0x2c)]);
        assert!(dec.push_frame(&frame, false).is_empty());
        let frame = cc_frame(&[(0x14, 0x20), (0x14, 0x2c)]);
        let cues = dec.push_frame(&frame, false);
        assert_eq!(cues, vec![String::new()]);
    }

    #[test]
    fn a53_without_captions_yields_nothing() {
        let mut dec = Caption608Decoder::new();
        let frame = cc_frame(&[(0x14, 0x20)]);
        assert!(dec.push_frame(&frame, false).is_empty());
        assert!(has_608_captions(&frame, false));
        let plain = [0x00, 0x00, 0x01, 0x65, 0x88, 0x84];
        assert!(dec.push_frame(&plain, false).is_empty());
        assert!(!has_608_captions(&plain, false));
    }
}
