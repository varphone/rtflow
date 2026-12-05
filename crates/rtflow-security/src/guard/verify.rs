//! Expensive-credential (Argon2) admission: per source IP and per identity.
//!
//! Called only on a verification-cache miss, so a legitimate client (cached
//! after its first request) never spends budget, while a peer cycling
//! credentials runs out of it instead of burning worker threads.

use super::*;

const DEFAULT_AUTH_RATE_PER_IP: f64 = 10.0;

/// 每身份的昂贵校验速率（次/秒）。默认比 per-IP 更紧：同一账号被大量来源
/// 轮换通常是撞库。
const DEFAULT_AUTH_RATE_IDENTITY: f64 = 5.0;

/// 身份桶上限；超出后先按 TTL 清理空闲条目，仍有压力则整体清空。
const AUTH_IDENTITY_CAPACITY: usize = 4_096;

/// 身份桶空闲多久后可以被清理。
const AUTH_IDENTITY_TTL: std::time::Duration = std::time::Duration::from_secs(300);

pub(super) fn auth_rate_from_env() -> f64 {
    std::env::var("RTFLOW_AUTH_RATE_PER_IP")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .unwrap_or(DEFAULT_AUTH_RATE_PER_IP)
}

pub(super) fn auth_identity_rate_from_env() -> f64 {
    std::env::var("RTFLOW_AUTH_RATE_IDENTITY")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .unwrap_or(DEFAULT_AUTH_RATE_IDENTITY)
}

pub(super) struct IdentityBucket {
    tokens: f64,
    updated_at: Instant,
    /// Last use, for TTL eviction of idle identities.
    seen_at: Instant,
}

impl Guard {
    /// 昂贵凭证校验（Argon2）的准入：先按来源 IP，再按身份（用户名或密钥 id）。
    ///
    /// 只应在**缓存未命中、即将做一次昂贵校验**时调用：正常客户端每连接/
    /// 每分钟只付一次（结果被缓存命中），因此不会被限流；不断更换凭证的
    /// 来源会持续消耗额度，从而无法用 CPU 耗尽运行时。按身份计量可以挡住
    /// 「大量来源轮换同一账号/密钥」的情况，按 IP 计量可以挡住「同一来源
    /// 轮换大量身份」的情况。
    pub fn admit_verification(&self, peer: IpAddr, identity: Option<&str>) -> bool {
        self.admit_verification_at(peer, identity, Instant::now())
    }

    pub(super) fn admit_verification_at(
        &self,
        peer: IpAddr,
        identity: Option<&str>,
        now: Instant,
    ) -> bool {
        let config = self.config();
        if config.disabled || (self.auth_rate <= 0.0 && self.auth_identity_rate <= 0.0) {
            return true;
        }
        if self.auth_rate > 0.0 && !self.take_peer_verification(peer, &config, now) {
            return false;
        }
        match identity {
            Some(identity) if self.auth_identity_rate > 0.0 => {
                self.take_identity_verification(identity, now)
            }
            _ => true,
        }
    }

    fn take_peer_verification(&self, peer: IpAddr, config: &GuardConfig, now: Instant) -> bool {
        let rate = self.auth_rate;
        let mut peers = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = peers
            .entry(peer)
            .or_insert_with(|| IpState::new(now, config, rate));
        // 已被媒体准入封禁的来源同样不能消耗校验额度。
        if state.ban_until.is_some_and(|until| until > now) {
            return false;
        }
        let elapsed = now
            .saturating_duration_since(state.verify_bucket.updated_at)
            .as_secs_f64();
        let cap = rate * 2.0;
        state.verify_bucket.tokens = (state.verify_bucket.tokens + elapsed * rate).min(cap);
        state.verify_bucket.updated_at = now;
        if state.verify_bucket.tokens < 1.0 {
            return false;
        }
        state.verify_bucket.tokens -= 1.0;
        true
    }

    fn take_identity_verification(&self, identity: &str, now: Instant) -> bool {
        let rate = self.auth_identity_rate;
        let cap = rate * 2.0;
        let mut buckets = self
            .identity_tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if buckets.len() >= AUTH_IDENTITY_CAPACITY {
            buckets.retain(|_, bucket| {
                now.saturating_duration_since(bucket.seen_at) < AUTH_IDENTITY_TTL
            });
            if buckets.len() >= AUTH_IDENTITY_CAPACITY {
                buckets.clear();
            }
        }
        let Some(bucket) = buckets.get_mut(identity) else {
            // First sighting: spend one token from a full burst.
            buckets.insert(
                identity.into(),
                IdentityBucket {
                    tokens: cap - 1.0,
                    updated_at: now,
                    seen_at: now,
                },
            );
            return true;
        };
        bucket.seen_at = now;
        let elapsed = now
            .saturating_duration_since(bucket.updated_at)
            .as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * rate).min(cap);
        bucket.updated_at = now;
        if bucket.tokens < 1.0 {
            return false;
        }
        bucket.tokens -= 1.0;
        true
    }
}
