//! CEA-708 (DTVCC) caption decoding: A/53 cc_type 2/3 triples are
//! reassembled into DTVCC packets, split into per-service blocks, and
//! decoded with a window/screen model producing plain-text cues.
//!
//! The scope is deliberately text-only: window visibility, pen
//! position and print/scroll direction are tracked because they
//! affect the extracted text; colors, fonts, edges and display
//! effects are consumed and ignored (as in VLC's text path).
//! Extended C2/C3 control sets are skipped; G2/G3 characters map
//! through the common subset table below, everything else becomes
//! '?'. Timing (DLY) is ignored: cues follow frame boundaries.

use crate::caption::a53_cc_pairs;
use std::collections::VecDeque;

const MAX_ROWS: usize = 15;
const MAX_COLS: usize = 42;
const WINDOWS: usize = 8;
const MAX_SERVICES: usize = 64;
const MAX_BUFFER: usize = 4096;
const DTVCC_MAX_PACKET: usize = 127;

// Print/scroll directions (CEA-708 window-attribute values).
const DIR_LTR: u8 = 0;
const DIR_RTL: u8 = 1;
const DIR_TB: u8 = 2;
const DIR_BT: u8 = 3;

#[derive(Clone)]
struct Window708 {
    defined: bool,
    visible: bool,
    row_count: usize,
    col_count: usize,
    print_dir: u8,
    scroll_dir: u8,
    row: usize,
    col: usize,
    cells: Vec<Vec<String>>,
}

impl Window708 {
    fn new() -> Self {
        Self {
            defined: false,
            visible: false,
            row_count: 2,
            col_count: MAX_COLS,
            print_dir: DIR_LTR,
            scroll_dir: DIR_BT,
            row: 0,
            col: 0,
            cells: vec![vec![" ".to_string(); MAX_COLS]; MAX_ROWS],
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    fn clear_text(&mut self) {
        for row in self.cells.iter_mut() {
            for cell in row.iter_mut() {
                *cell = " ".to_string();
            }
        }
    }

    fn eff_rows(&self) -> usize {
        self.row_count.clamp(1, MAX_ROWS)
    }

    fn eff_cols(&self) -> usize {
        self.col_count.clamp(1, MAX_COLS)
    }

    fn text(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for row in self.cells.iter() {
            let joined: String = row.iter().cloned().collect();
            let trimmed = joined.trim();
            if !trimmed.is_empty() {
                lines.push(trimmed.to_string());
            }
        }
        lines.join("\n")
    }
}

fn scroll_up(window: &mut Window708) {
    let eff = window.eff_rows();
    for r in 0..eff.saturating_sub(1) {
        let src = window.cells.get(r.saturating_add(1)).cloned();
        if let (Some(dst), Some(src)) = (window.cells.get_mut(r), src) {
            *dst = src;
        }
    }
    if let Some(last) = window.cells.get_mut(eff.saturating_sub(1)) {
        *last = vec![" ".to_string(); MAX_COLS];
    }
}

fn scroll_down(window: &mut Window708) {
    let eff = window.eff_rows();
    for r in (1..eff).rev() {
        let src = window.cells.get(r.saturating_sub(1)).cloned();
        if let (Some(dst), Some(src)) = (window.cells.get_mut(r), src) {
            *dst = src;
        }
    }
    if let Some(first) = window.cells.get_mut(0) {
        *first = vec![" ".to_string(); MAX_COLS];
    }
}

fn scroll_left(window: &mut Window708) {
    for row in window.cells.iter_mut() {
        if row.len() > 1 {
            row.remove(0);
            row.push(" ".to_string());
        }
    }
}

fn scroll_right(window: &mut Window708) {
    for row in window.cells.iter_mut() {
        if row.len() > 1 {
            row.pop();
            row.insert(0, " ".to_string());
        }
    }
}

struct Service708 {
    buffer: VecDeque<u8>,
    windows: Vec<Window708>,
    current: usize,
    last_text: String,
}

impl Service708 {
    fn new() -> Self {
        Self {
            buffer: VecDeque::new(),
            windows: (0..WINDOWS).map(|_| Window708::new()).collect(),
            current: 0,
            last_text: String::new(),
        }
    }

    fn window_defined(&self, index: usize) -> bool {
        self.windows.get(index).is_some_and(|window| window.defined)
    }

    fn visible_text(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for window in self.windows.iter() {
            if window.defined && window.visible {
                let text = window.text();
                if !text.is_empty() {
                    parts.push(text);
                }
            }
        }
        parts.join("\n")
    }

    fn feed(&mut self, data: &[u8]) {
        if self.buffer.len().saturating_add(data.len()) > MAX_BUFFER {
            self.buffer.clear();
        }
        self.buffer.extend(data.iter().copied());
        self.decode_buffer();
    }
}

impl Service708 {
    /// Pop the first \`n\` bytes if available; \`false\` (leaving the
    /// buffer untouched) when the command is starved.
    fn take(&mut self, n: usize) -> Option<Vec<u8>> {
        if self.buffer.len() < n {
            return None;
        }
        let mut out: Vec<u8> = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.buffer.pop_front()?);
        }
        Some(out)
    }

    fn decode_buffer(&mut self) {
        while let Some(&code) = self.buffer.front() {
            match code {
                0x00 | 0x03 => {
                    self.buffer.pop_front();
                }
                0x08 => {
                    self.buffer.pop_front();
                    self.backward();
                }
                0x0c => {
                    self.buffer.pop_front();
                    if let Some(window) = self.windows.get_mut(self.current) {
                        window.clear_text();
                        window.row = 0;
                        window.col = 0;
                    }
                }
                0x0d => {
                    self.buffer.pop_front();
                    let horizontal = self
                        .windows
                        .get(self.current)
                        .is_some_and(|w| w.print_dir <= DIR_RTL);
                    if horizontal {
                        self.carriage_return();
                    }
                }
                0x0e => {
                    self.buffer.pop_front();
                    let vertical = self
                        .windows
                        .get(self.current)
                        .is_some_and(|w| w.print_dir > DIR_RTL);
                    if vertical {
                        self.carriage_return();
                    }
                }
                0x10 => {
                    if !self.decode_ext1() {
                        break;
                    }
                }
                0x18 => {
                    let Some(bytes) = self.take(3) else {
                        break;
                    };
                    let (Some(&hi), Some(&lo)) = (bytes.get(1), bytes.get(2)) else {
                        break;
                    };
                    let codepoint = (u32::from(hi) << 8) | u32::from(lo);
                    let ch = char::from_u32(codepoint).unwrap_or('?');
                    self.write_char(ch);
                }
                0x20..=0x7f => {
                    self.buffer.pop_front();
                    let ch = if code == 0x7f {
                        char::from_u32(0x266a).unwrap_or('?')
                    } else {
                        char::from(code)
                    };
                    self.write_char(ch);
                }
                0x80..=0x9f => {
                    if !self.decode_c1(code) {
                        break;
                    }
                }
                _ => {
                    self.buffer.pop_front();
                    self.write_char(char::from(code));
                }
            }
        }
    }

    fn decode_ext1(&mut self) -> bool {
        let Some(&next) = self.buffer.get(1) else {
            return false;
        };
        if next < 0x20 {
            // C2 extended control set: consume and ignore.
            let extra: usize = if next > 0x17 {
                3
            } else if next > 0x0f {
                2
            } else if next > 0x07 {
                1
            } else {
                0
            };
            if self.buffer.len() < extra.saturating_add(2) {
                return false;
            }
            for _ in 0..extra.saturating_add(2) {
                self.buffer.pop_front();
            }
        } else if (0x80..0xa0).contains(&next) {
            // C3 extended control set: consume and ignore.
            let extra: usize = if next > 0x87 { 5 } else { 4 };
            if self.buffer.len() < extra.saturating_add(2) {
                return false;
            }
            for _ in 0..extra.saturating_add(2) {
                self.buffer.pop_front();
            }
        } else {
            self.buffer.pop_front();
            self.buffer.pop_front();
            self.write_char(g2g3_char(next));
        }
        true
    }

    fn decode_c1(&mut self, code: u8) -> bool {
        match code {
            0x80..=0x87 => {
                self.buffer.pop_front();
                let index = usize::from(code.saturating_sub(0x80));
                if self.window_defined(index) {
                    self.current = index;
                }
                true
            }
            0x88..=0x8c => {
                let Some(args) = self.take(2) else {
                    return false;
                };
                let mask = args.get(1).copied().unwrap_or(0);
                for (i, window) in self.windows.iter_mut().enumerate() {
                    if mask & (1u8 << i) == 0 || !window.defined {
                        continue;
                    }
                    match code {
                        0x88 => window.clear_text(),
                        0x89 => window.visible = true,
                        0x8a => window.visible = false,
                        0x8b => window.visible = !window.visible,
                        _ => window.reset(),
                    }
                }
                true
            }
            0x8d => self.take(2).is_some(),
            0x8e => {
                self.buffer.pop_front();
                true
            }
            0x8f => {
                self.buffer.pop_front();
                for window in self.windows.iter_mut() {
                    window.reset();
                }
                self.current = 0;
                true
            }
            0x90 => self.take(3).is_some(),
            0x91 => self.take(4).is_some(),
            0x92 => {
                let Some(args) = self.take(3) else {
                    return false;
                };
                let row_byte = args.get(1).copied().unwrap_or(0);
                let col_byte = args.get(2).copied().unwrap_or(0);
                if let Some(window) = self.windows.get_mut(self.current)
                    && window.defined
                {
                    window.row = usize::from(row_byte & 0x0f) % MAX_ROWS;
                    window.col = usize::from(col_byte & 0x3f) % MAX_COLS;
                }
                true
            }
            0x97 => {
                let Some(args) = self.take(5) else {
                    return false;
                };
                let style_byte = args.get(2).copied().unwrap_or(0);
                if let Some(window) = self.windows.get_mut(self.current)
                    && window.defined
                {
                    window.print_dir = (style_byte >> 4) & 0x03;
                    window.scroll_dir = (style_byte >> 2) & 0x03;
                }
                true
            }
            0x98..=0x9f => {
                let Some(args) = self.take(7) else {
                    return false;
                };
                let index = usize::from(code.saturating_sub(0x98));
                let vis_byte = args.get(1).copied().unwrap_or(0);
                let anchor_byte = args.get(4).copied().unwrap_or(0);
                let cols_byte = args.get(5).copied().unwrap_or(0);
                if let Some(window) = self.windows.get_mut(index) {
                    window.visible = vis_byte & 0x20 != 0;
                    window.row_count = usize::from(anchor_byte & 0x0f).saturating_add(1);
                    window.col_count = usize::from(cols_byte & 0x3f);
                    window.defined = true;
                    self.current = index;
                }
                true
            }
            _ => {
                self.buffer.pop_front();
                true
            }
        }
    }

    fn write_char(&mut self, ch: char) {
        let Some(window) = self.windows.get_mut(self.current) else {
            return;
        };
        if !window.defined || window.row >= MAX_ROWS || window.col >= MAX_COLS {
            return;
        }
        if let Some(cell) = window
            .cells
            .get_mut(window.row)
            .and_then(|row| row.get_mut(window.col))
        {
            *cell = ch.to_string();
        }
        self.forward();
    }

    fn forward(&mut self) {
        let Some(window) = self.windows.get_mut(self.current) else {
            return;
        };
        match window.print_dir {
            DIR_LTR => {
                if window.col.saturating_add(1) < MAX_COLS {
                    window.col = window.col.saturating_add(1);
                } else {
                    self.carriage_return();
                }
            }
            DIR_RTL => {
                if window.col > 0 {
                    window.col = window.col.saturating_sub(1);
                } else {
                    self.carriage_return();
                }
            }
            DIR_TB => {
                if window.row.saturating_add(1) < MAX_ROWS {
                    window.row = window.row.saturating_add(1);
                } else {
                    self.carriage_return();
                }
            }
            _ => {
                if window.row > 0 {
                    window.row = window.row.saturating_sub(1);
                } else {
                    self.carriage_return();
                }
            }
        }
    }

    fn backward(&mut self) {
        let Some(window) = self.windows.get_mut(self.current) else {
            return;
        };
        if !window.defined {
            return;
        }
        match window.print_dir {
            DIR_LTR => window.col = window.col.saturating_sub(1),
            DIR_RTL => window.col = window.col.saturating_add(1).min(MAX_COLS - 1),
            DIR_TB => window.row = window.row.saturating_sub(1),
            _ => window.row = window.row.saturating_add(1).min(MAX_ROWS - 1),
        }
    }

    fn carriage_return(&mut self) {
        let Some(window) = self.windows.get_mut(self.current) else {
            return;
        };
        if !window.defined {
            return;
        }
        match window.print_dir {
            DIR_LTR | DIR_RTL => {
                match window.scroll_dir {
                    DIR_BT => {
                        let eff = window.eff_rows();
                        if window.row.saturating_add(1) < eff {
                            window.row = window.row.saturating_add(1);
                        } else {
                            scroll_up(window);
                            window.row = eff.saturating_sub(1);
                        }
                    }
                    DIR_TB => {
                        if window.row > 0 {
                            window.row = window.row.saturating_sub(1);
                        } else {
                            scroll_down(window);
                            window.row = 0;
                        }
                    }
                    DIR_LTR => scroll_left(window),
                    _ => scroll_right(window),
                }
                window.col = if window.print_dir == DIR_LTR {
                    0
                } else {
                    MAX_COLS - 1
                };
            }
            _ => {
                match window.scroll_dir {
                    DIR_LTR => {
                        let eff = window.eff_cols();
                        if window.col.saturating_add(1) < eff {
                            window.col = window.col.saturating_add(1);
                        } else {
                            scroll_left(window);
                            window.col = eff.saturating_sub(1);
                        }
                    }
                    DIR_RTL => {
                        if window.col > 0 {
                            window.col = window.col.saturating_sub(1);
                        } else {
                            scroll_right(window);
                            window.col = 0;
                        }
                    }
                    DIR_TB => {
                        if window.row > 0 {
                            window.row = window.row.saturating_sub(1);
                        } else {
                            scroll_down(window);
                            window.row = 0;
                        }
                    }
                    _ => {
                        if window.row.saturating_add(1) < MAX_ROWS {
                            window.row = window.row.saturating_add(1);
                        } else {
                            scroll_up(window);
                            window.row = MAX_ROWS - 1;
                        }
                    }
                }
                window.row = if window.print_dir == DIR_TB {
                    0
                } else {
                    MAX_ROWS - 1
                };
            }
        }
    }
}

fn g2g3_char(code: u8) -> char {
    match code {
        0x20 | 0x21 => ' ',
        0x25 => '\u{2026}',
        0x2a => '\u{0160}',
        0x2c => '\u{0152}',
        0x30 => '\u{2588}',
        0x31 => '\u{2018}',
        0x32 => '\u{2019}',
        0x33 => '\u{201c}',
        0x34 => '\u{201d}',
        0x35 => '\u{2022}',
        0x39 => '\u{2122}',
        0x3a => '\u{0161}',
        0x3c => '\u{0153}',
        0x3d => '\u{2120}',
        0x3f => '\u{0178}',
        0x76 => '\u{215b}',
        0x77 => '\u{215c}',
        0x78 => '\u{215d}',
        0x79 => '\u{215e}',
        0x7a => '\u{2502}',
        0x7b => '\u{2510}',
        0x7c => '\u{2514}',
        0x7d => '\u{2500}',
        0x7e => '\u{2518}',
        0x7f => '\u{250c}',
        0xa0 => '\u{1f132}',
        _ => '?',
    }
}

/// Does this access unit carry any DTVCC (cc_type 2/3) caption data?
pub fn has_708_captions(data: &[u8], hevc: bool) -> bool {
    a53_cc_pairs(data, hevc)
        .iter()
        .any(|(cc_type, _)| *cc_type >= 2)
}

/// Realtime CEA-708 decoder: feed A/53 cc_type 2/3 triples (via
/// access units), collect visible-text changes per service as cues
/// ("" means the service display became empty).
pub struct Caption708Decoder {
    seq: Option<u8>,
    packet_total: usize,
    packet: Vec<u8>,
    services: Vec<Service708>,
}

impl Caption708Decoder {
    pub fn new() -> Self {
        Self {
            seq: None,
            packet_total: 0,
            packet: Vec::new(),
            services: (0..MAX_SERVICES).map(|_| Service708::new()).collect(),
        }
    }

    /// Extract A/53 pairs from one access unit and process the
    /// DTVCC ones; returns emitted cue texts in order (at most one
    /// per service touched by this frame).
    pub fn push_frame(&mut self, data: &[u8], hevc: bool) -> Vec<String> {
        let mut touched: Vec<u8> = Vec::new();
        for (cc_type, pair) in a53_cc_pairs(data, hevc) {
            match cc_type {
                3 => self.feed_header(pair, &mut touched),
                2 => self.feed_data(pair, &mut touched),
                _ => {}
            }
        }
        let mut out: Vec<String> = Vec::new();
        for sid in touched {
            let Some(service) = self.services.get_mut(usize::from(sid)) else {
                continue;
            };
            let text = service.visible_text();
            if text != service.last_text {
                service.last_text = text.clone();
                out.push(text);
            }
        }
        out
    }

    fn feed_header(&mut self, pair: [u8; 2], touched: &mut Vec<u8>) {
        let seq = (pair[0] >> 6) & 0x03;
        let size_code = pair[0] & 0x3f;
        if seq > 0
            && let Some(prev) = self.seq
            && prev.saturating_add(1) % 4 != seq
        {
            // Packet-sequence discontinuity: trash the partial packet
            // (and this header's first byte), matching VLC.
            self.packet.clear();
            self.packet_total = 0;
            self.seq = Some(seq);
            return;
        }
        self.seq = Some(seq);
        self.packet_total = if size_code == 0 {
            DTVCC_MAX_PACKET
        } else {
            usize::from(size_code).saturating_mul(2).saturating_sub(1)
        };
        self.packet.clear();
        self.packet.push(pair[1]);
        self.maybe_complete(touched);
    }

    fn feed_data(&mut self, pair: [u8; 2], touched: &mut Vec<u8>) {
        if self.packet_total == 0 {
            return;
        }
        self.packet.push(pair[0]);
        self.packet.push(pair[1]);
        self.maybe_complete(touched);
    }

    fn maybe_complete(&mut self, touched: &mut Vec<u8>) {
        if self.packet_total == 0 || self.packet.len() < self.packet_total {
            return;
        }
        let bytes: Vec<u8> = self.packet.drain(..self.packet_total).collect();
        self.packet_total = 0;
        self.demux_service_blocks(&bytes, touched);
    }

    fn demux_service_blocks(&mut self, bytes: &[u8], touched: &mut Vec<u8>) {
        let mut pos: usize = 0;
        while pos < bytes.len() {
            let Some(&header) = bytes.get(pos) else {
                break;
            };
            pos = pos.saturating_add(1);
            let mut sid = header >> 5;
            let size = usize::from(header & 0x1f);
            if size == 0 {
                break;
            }
            if sid == 7 {
                let Some(&ext) = bytes.get(pos) else {
                    break;
                };
                pos = pos.saturating_add(1);
                sid = ext & 0x3f;
                if sid < 7 {
                    break;
                }
            }
            if size > bytes.len().saturating_sub(pos) {
                break;
            }
            let Some(block) = bytes.get(pos..pos.saturating_add(size)) else {
                break;
            };
            pos = pos.saturating_add(size);
            if (1..=63).contains(&sid) {
                if let Some(service) = self.services.get_mut(usize::from(sid)) {
                    service.feed(block);
                }
                if !touched.contains(&sid) {
                    touched.push(sid);
                }
            }
        }
    }
}

impl Default for Caption708Decoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sei_frame(triples: &[(u8, u8, u8)]) -> Vec<u8> {
        let mut payload: Vec<u8> = vec![0xb5, 0x00, 0x31, 0x03];
        payload.push(triples.len() as u8);
        payload.push(0x00);
        for &(b0, b1, b2) in triples {
            payload.push(b0);
            payload.push(b1);
            payload.push(b2);
        }
        let mut nal: Vec<u8> = vec![0x00, 0x00, 0x01, 0x06, 0x04];
        nal.push(payload.len() as u8);
        nal.extend_from_slice(&payload);
        nal.push(0x80);
        nal
    }

    fn service_block(sid: u8, data: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        if sid >= 7 {
            out.push((7u8 << 5) | (data.len() as u8));
            out.push(sid);
        } else {
            out.push((sid << 5) | (data.len() as u8));
        }
        out.extend_from_slice(data);
        out
    }

    /// Wrap service-block bytes in one DTVCC packet (seq 0) and
    /// return its cc triples (header type 3, data type 2).
    fn dtvcc_triples(service_bytes: &[u8]) -> Vec<(u8, u8, u8)> {
        let mut bytes: Vec<u8> = service_bytes.to_vec();
        bytes.push(0x00);
        while bytes.len().is_multiple_of(2) {
            bytes.push(0x00);
        }
        let size_code = bytes.len().div_ceil(2) as u8;
        let first = bytes.first().copied().unwrap_or(0);
        let mut triples: Vec<(u8, u8, u8)> = vec![(0xff, size_code, first)];
        let mut i = 1usize;
        while i.saturating_add(1) < bytes.len() {
            let (Some(&hi), Some(&lo)) = (bytes.get(i), bytes.get(i.saturating_add(1))) else {
                break;
            };
            triples.push((0xfe, hi, lo));
            i = i.saturating_add(2);
        }
        triples
    }

    fn df0_service(visible: bool, text: &[u8]) -> Vec<u8> {
        let mut data: Vec<u8> = vec![
            0x98,
            if visible { 0x20 } else { 0x00 },
            0x00,
            0x00,
            0x73,
            32,
            0x00,
            0x92,
            0x02,
            0x00,
        ];
        data.extend_from_slice(text);
        data.push(0x03);
        data
    }

    #[test]
    fn popon_708_decodes_to_text() {
        let mut dec = Caption708Decoder::new();
        let frame = sei_frame(&dtvcc_triples(&service_block(
            1,
            &df0_service(true, b"Hello"),
        )));
        assert!(has_708_captions(&frame, false));
        let cues = dec.push_frame(&frame, false);
        assert_eq!(cues, vec!["Hello".to_string()]);
    }

    #[test]
    fn hidden_window_shows_then_clears() {
        let mut dec = Caption708Decoder::new();
        let mut data = df0_service(false, b"Hidden");
        data.push(0x89);
        data.push(0x01);
        let frame = sei_frame(&dtvcc_triples(&service_block(1, &data)));
        assert_eq!(dec.push_frame(&frame, false), vec!["Hidden".to_string()]);
        let mut clear: Vec<u8> = vec![0x88, 0x01];
        clear.push(0x03);
        let frame = sei_frame(&dtvcc_triples(&service_block(1, &clear)));
        assert_eq!(dec.push_frame(&frame, false), vec![String::new()]);
    }

    #[test]
    fn rollup_cr_advances_row() {
        let mut dec = Caption708Decoder::new();
        let mut text: Vec<u8> = b"Line1".to_vec();
        text.push(0x0d);
        text.extend_from_slice(b"Line2");
        let frame = sei_frame(&dtvcc_triples(&service_block(1, &df0_service(true, &text))));
        assert_eq!(
            dec.push_frame(&frame, false),
            vec!["Line1\nLine2".to_string()]
        );
    }

    #[test]
    fn g1_char_decodes_latin1() {
        let mut dec = Caption708Decoder::new();
        let frame = sei_frame(&dtvcc_triples(&service_block(
            1,
            &df0_service(true, &[0xe9]),
        )));
        assert_eq!(dec.push_frame(&frame, false), vec!["\u{e9}".to_string()]);
    }

    #[test]
    fn packet_split_across_frames() {
        let mut dec = Caption708Decoder::new();
        let triples = dtvcc_triples(&service_block(1, &df0_service(true, b"Split")));
        let first = sei_frame(triples.get(..3).unwrap_or(&[]));
        assert!(dec.push_frame(&first, false).is_empty());
        let rest = sei_frame(triples.get(3..).unwrap_or(&[]));
        assert_eq!(dec.push_frame(&rest, false), vec!["Split".to_string()]);
    }

    #[test]
    fn extended_service_number_decodes() {
        let mut dec = Caption708Decoder::new();
        let frame = sei_frame(&dtvcc_triples(&service_block(
            8,
            &df0_service(true, b"Extsvc"),
        )));
        assert_eq!(dec.push_frame(&frame, false), vec!["Extsvc".to_string()]);
    }
}
