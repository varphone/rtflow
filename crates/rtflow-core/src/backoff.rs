//! Exponential backoff math shared by the RTSP client reconnect loop
//! and the server proxy failover loop, so both converge on one
//! jitter implementation instead of drifting copies.

use std::time::Duration;

/// Uniform per-mille sample in -1000..=1000 (0 = no jitter).
fn jitter_per_mille() -> i32 {
    let mut bytes = [0u8; 2];
    let raw = if getrandom::fill(&mut bytes).is_ok() {
        u16::from_le_bytes(bytes)
    } else {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.subsec_nanos() as u16)
    };
    i32::from(raw % 2001).saturating_sub(1000)
}

/// Delay before retry number `attempts` (1 = first retry):
/// `initial * multiplier^(attempts-1)` capped at `max`, then scaled
/// by `1 +/- jitter_ratio` (ratio clamped to 0..=1) and re-clamped
/// to `max`. `attempts == 0` behaves like the first retry.
pub fn exponential_backoff(
    initial: Duration,
    multiplier: f32,
    max: Duration,
    jitter_ratio: f32,
    attempts: u32,
) -> Duration {
    let exponent = attempts.saturating_sub(1).min(30);
    let grown_us = (initial.as_micros() as f32 * multiplier.powi(exponent as i32)) as u128;
    let capped_us = grown_us.min(max.as_micros());
    let ratio = jitter_ratio.clamp(0.0, 1.0);
    let centered = f32::from(jitter_per_mille() as i16) / 1000.0;
    let jittered = capped_us as f32 * (1.0 + centered * ratio);
    let clamped = jittered.max(0.0).min(max.as_micros() as f32);
    Duration::from_micros(clamped as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_retry_is_initial_jittered_and_growth_capped() {
        let initial = Duration::from_millis(100);
        let max = Duration::from_millis(500);
        let first = exponential_backoff(initial, 2.0, max, 0.2, 1);
        assert!((80..=120).contains(&first.as_millis()), "{first:?}");
        let zero = exponential_backoff(initial, 2.0, max, 0.2, 0);
        assert!((80..=120).contains(&zero.as_millis()), "{zero:?}");
        assert!(exponential_backoff(initial, 2.0, max, 0.2, 20) <= max);
        let exact = exponential_backoff(initial, 2.0, max, 0.0, 3);
        assert_eq!(exact, Duration::from_millis(400));
    }
}
