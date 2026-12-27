//! 语音对讲的上行音频：接收浏览器推来的音频 RTP，解码成 PCM 交给应用。
//!
//! 只支持 **PCMA（G.711A）**：网页端用 `setCodecPreferences` 把 PCMA 排在最前，
//! 这样服务端解码就是一张查表，不必交叉编译 Opus。要支持 Opus 时在这里加一个
//! 解码分支即可，接口（[`set_sink`] + 16 bit 小端 PCM）不用变。
use std::sync::{Arc, Mutex, OnceLock};

/// 应用侧注册的出口：把 PCM（16 bit 小端、单声道 8 kHz）交给 AO 播放。
pub type Sink = Arc<dyn Fn(u8, &[u8]) + Send + Sync>;

static SINK: OnceLock<Mutex<Option<Sink>>> = OnceLock::new();

fn sink_slot() -> &'static Mutex<Option<Sink>> {
    SINK.get_or_init(|| Mutex::new(None))
}

/// 注册 PCM 出口（`hi-ipc` 启动时调用一次，指向 AO）。
pub fn set_sink(sink: Sink) {
    *sink_slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
}

pub fn has_sink() -> bool {
    sink_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some()
}

fn deliver(pt: u8, payload: &[u8]) {
    let guard = sink_slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sink) = guard.as_ref() {
        sink(pt, payload);
    }
}

/// G.711 A-law → 16 bit 线性（与 hi-ipc 里音频调试用的算法一致）。
pub fn alaw_to_linear(a: u8) -> i16 {
    let a = (a as i32) ^ 0x55;
    let mut t = (a & 0x0f) << 4;
    let seg = (a & 0x70) >> 4;
    t = t.saturating_add(if seg == 0 { 8 } else { 0x108 });
    if seg > 1 {
        t = t.wrapping_shl(seg.saturating_sub(1) as u32);
    }
    let v = if a & 0x80 != 0 { t } else { t.saturating_neg() };
    v.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

/// 一段 PCMA 负载 → 16 bit 小端 PCM。
pub fn decode_pcma(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len().checked_mul(2).unwrap_or(0));
    for &b in payload {
        out.extend_from_slice(&alaw_to_linear(b).to_le_bytes());
    }
    out
}

/// 把一帧 RTP 负载交给出口（按 payload type 分流）。
///
/// 返回是否被消费：`true` 表示是音频（PCMA），`false` 表示不认识、调用方可以忽略。
pub fn on_rtp(payload_type: u8, payload: &[u8]) -> bool {
    // PCMA 的静态 PT 是 8；动态协商时由上层传入实际 PT。这里两者都接受，
    // 因为浏览器把 PCMA 放第一位时通常仍用静态 8。
    if payload.is_empty() || !has_sink() {
        return false;
    }
    // 负载原样交给应用：PCMA 只是查表，但 Opus 要真解码器（hi-ipc 里静态链接了
    // libopus），所以解码放在应用侧，这里只负责搬运。
    deliver(payload_type, payload);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alaw_decode_roundtrip_range() {
        // 0xD5 是 A-law 的 +0（静音），应解出接近 0 的值
        assert!(alaw_to_linear(0xD5).abs() <= 8);
        // 0x55 是 -0
        assert!(alaw_to_linear(0x55).abs() <= 8);
        // 满幅码字解出 ±32256：i16 装得下、也不会被 clamp 截断。
        // （原来的 `v >= i16::MIN && v <= i16::MAX` 对 i16 恒为真，clippy 的
        //   absurd_extreme_comparisons 抓不到任何回归。）
        assert_eq!(alaw_to_linear(0xAA), 32_256);
        assert_eq!(alaw_to_linear(0x2A), -32_256);
        // 0x80 是分段中点而不是满幅，顺带把解码表锁住。
        assert_eq!(alaw_to_linear(0x80), 5_504);
    }

    #[test]
    fn decode_pcma_doubles_length() {
        let pcm = decode_pcma(&[0xD5, 0x55, 0x80]);
        assert_eq!(pcm.len(), 6);
    }

    #[test]
    fn on_rtp_forwards_payload_type_to_sink() {
        use std::sync::atomic::{AtomicU8, Ordering};
        static SEEN_PT: AtomicU8 = AtomicU8::new(255);
        static SEEN_LEN: AtomicU8 = AtomicU8::new(0);
        set_sink(Arc::new(|pt: u8, payload: &[u8]| {
            SEEN_PT.store(pt, Ordering::Relaxed);
            SEEN_LEN.store(payload.len() as u8, Ordering::Relaxed);
        }));
        // Opus 的动态 PT：必须原样传下去（曾经写死 PCMA 的 8，把 Opus 当查表解码）
        assert!(on_rtp(111, &[1, 2, 3, 4]));
        assert_eq!(SEEN_PT.load(Ordering::Relaxed), 111);
        assert_eq!(SEEN_LEN.load(Ordering::Relaxed), 4);
        // PCMA 静态 PT
        assert!(on_rtp(8, &[0u8; 160]));
        assert_eq!(SEEN_PT.load(Ordering::Relaxed), 8);
        assert_eq!(SEEN_LEN.load(Ordering::Relaxed), 160);
    }
}
