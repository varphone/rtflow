//! AC-3 (RFC 4184) / E-AC-3 (RFC 4598) RTP fragmentation planning.
//!
//! Both formats share the two-octet payload header shape:
//! AC-3: MBZ(6) | FT(2) | NF(8); E-AC-3: MBZ(7) | F(1) | NF(8).
//! Complete frames travel as FT/F=0 with NF=frame count (we emit NF=1);
//! oversized frames fragment at any byte boundary with a consistent NF
//! (= fragment count) and the RTP marker on the final fragment. For AC-3
//! the first fragment uses FT=1 when it carries at least the first 5/8 of
//! the frame (RFC 4184 §4.2), FT=2 when MTU limits it below that.

pub(super) struct Ac3Chunk {
    pub offset: usize,
    pub len: usize,
    pub header: [u8; 2],
    pub marker: bool,
}

fn header_word(ft_or_f: u16, nf: u16) -> [u8; 2] {
    let word = (ft_or_f << 8) | (nf & 0xff);
    [(word >> 8) as u8, word as u8]
}

/// Split one syncframe into RTP payloads fitting `budget` bytes per packet
/// (including the 2-byte AC-3 header). Caller guarantees `budget >= 3`.
pub(super) fn ac3_plan(frame_len: usize, budget: usize, eac3: bool) -> Vec<Ac3Chunk> {
    let data_budget = budget.saturating_sub(2).max(1);
    if frame_len.saturating_add(2) <= budget {
        return vec![Ac3Chunk {
            offset: 0,
            len: frame_len,
            header: header_word(0, 1),
            marker: true,
        }];
    }
    let total = frame_len.div_ceil(data_budget).max(1);
    let nf = total.min(255) as u16;
    let mut chunks = Vec::with_capacity(total);
    let mut offset = 0usize;
    while offset < frame_len {
        let len = data_budget.min(frame_len.saturating_sub(offset));
        let last = offset.saturating_add(len) >= frame_len;
        let ft = if eac3 {
            1
        } else if offset == 0 {
            // FT=1 only when the first fragment reaches the 5/8 mark.
            if len.saturating_mul(8) >= frame_len.saturating_mul(5) {
                1
            } else {
                2
            }
        } else {
            3
        };
        chunks.push(Ac3Chunk {
            offset,
            len,
            header: header_word(ft, nf),
            marker: last,
        });
        offset = offset.saturating_add(len);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_frame_single_packet() {
        let plan = ac3_plan(384, 1200, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].header, [0x00, 0x01]);
        assert!(plan[0].marker);
        let plan = ac3_plan(384, 1200, true);
        assert_eq!(plan[0].header, [0x00, 0x01]);
    }

    #[test]
    fn fragmented_headers_and_markers() {
        // 3840-byte frame, 1200-byte budget: data budget 1198 ->
        // first fragment 1198 < 5/8*3840=2400 so FT=2; E-AC-3 F=1.
        let plan = ac3_plan(3840, 1200, false);
        assert_eq!(plan.len(), 4);
        assert_eq!(plan[0].header, [0x02, 4]);
        assert_eq!(plan[1].header, [0x03, 4]);
        assert!(!plan[0].marker && plan[3].marker);
        assert_eq!(plan.iter().map(|c| c.len).sum::<usize>(), 3840);
        let plan = ac3_plan(3840, 1200, true);
        assert_eq!(plan[0].header, [0x01, 4]);
        assert_eq!(plan[1].header, [0x01, 4]);
    }

    #[test]
    fn first_fragment_reaching_five_eighths_uses_ft1() {
        // budget 3000 -> data 2998 >= 5/8 * 3840 = 2400 -> FT=1, 2 fragments.
        let plan = ac3_plan(3840, 3000, false);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].header, [0x01, 2]);
    }
}
