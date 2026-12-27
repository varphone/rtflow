//! 出口码率准入与媒体连接准入（防 flood / 防大并发冲垮），与 C 版 `guard.c` 行为对齐。
//!
//! 三条规则：
//!   1. **出口码率阈值**（默认 80 Mbps）：RTSP/WHEP/FLV/HLS 的出口字节合计达到阈值后，
//!      不再接受新的**媒体**连接；控制面（网页/API）始终可用，避免把自己锁在门外；
//!   2. **单 IP 媒体并发**（默认 8）：一台机器开几十路把设备吃满是最常见的打挂方式；
//!   3. **建连速率**（令牌桶）与**封禁**：媒体连接超速累计 5 次封 30 秒，且**只封媒体**。
//!
//! 计数口径：任何写给观看端的流媒体字节（RTP/SRTP/FLV/HLS 响应体）都调 `note_egress`。
//! 参数可用环境变量调整（`RTFLOW_EGRESS_LIMIT_MBPS`、`RTFLOW_MEDIA_PER_IP` 等），
//! 应用层也可以直接构造 `GuardConfig` 调 `init_global` 覆盖。

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

mod verify;
use verify::{IdentityBucket, auth_identity_rate_from_env, auth_rate_from_env};

/// 媒体入口类型。控制面（网页/API）不属于媒体，不参与出口码率准入与封禁。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum MediaKind {
    Rtsp,
    Whep,
    Flv,
    Hls,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rtsp => "rtsp",
            Self::Whep => "whep",
            Self::Flv => "flv",
            Self::Hls => "hls",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Rtsp => 0,
            Self::Whep => 1,
            Self::Flv => 2,
            Self::Hls => 3,
        }
    }
}

const KINDS: usize = 4;

/// 准入参数。默认值与 C 版一致。
#[derive(Clone, Copy, Debug)]
pub struct GuardConfig {
    /// 出口码率阈值（字节/秒）；0 = 关闭码率准入。
    pub egress_limit_bps: u64,
    /// 单 IP 媒体并发上限。
    pub per_ip_media: u32,
    /// 全局媒体建连速率（每秒）与突发（2 倍）。
    pub accept_rate: f64,
    /// 单 IP 媒体建连速率（每秒）与突发（2 倍）。
    pub accept_rate_per_ip: f64,
    /// 单 IP WHEP 建连速率（每秒）。WHEP 是「一次 POST 建一个会话」，浏览器刷新/
    /// 多标签页会瞬间连开几条，与 RTSP 长连接共用 10/s 必然误伤（实测两块浏览器就触发封禁）。
    pub whep_rate_per_ip: f64,
    /// 单 IP WHEP 并发会话上限。
    pub whep_per_ip_max: u32,
    /// 只有「窗口内累计超限多少次」才封禁（单次超限只拒这一条）。
    pub ban_window: Duration,
    /// 连续超速多少次触发封禁。
    pub ban_strikes: u32,
    /// 封禁时长。
    pub ban: Duration,
    /// 是否整体关闭（调试用）。
    pub disabled: bool,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            // 80 Mbps；链路 100 Mbps 留 20% 余量。
            egress_limit_bps: 80 * 1000 * 1000 / 8,
            per_ip_media: 8,
            accept_rate: 60.0,
            accept_rate_per_ip: 10.0,
            whep_rate_per_ip: 20.0,
            whep_per_ip_max: 16,
            ban_strikes: 20,
            ban_window: Duration::from_secs(10),
            ban: Duration::from_secs(30),
            disabled: false,
        }
    }
}

/// `/api/status` 用的快照。
#[derive(Clone, Copy, Debug, Default)]
pub struct GuardSnapshot {
    pub egress_bps: u64,
    pub limit_bps: u64,
    pub limited: bool,
    pub media_conns: [u32; KINDS],
    pub rejected_egress: u64,
    pub rejected_rate: u64,
    pub rejected_per_ip: u64,
    pub banned_hits: u64,
    pub egress_total: u64,
}

struct Bucket {
    tokens: f64,
    updated_at: Instant,
}

struct IpState {
    conns: u32,
    per_kind: [u32; KINDS],
    bucket: Bucket,
    /// WHEP 独立令牌桶（额度更宽）。
    whep_bucket: Bucket,
    /// 昂贵凭证校验（Argon2，单次约 30 ms）的令牌桶。
    verify_bucket: Bucket,
    ban_until: Option<Instant>,
    strikes: u32,
    /// strikes 统计窗口起点。
    strikes_at: Option<Instant>,
}

impl IpState {
    fn new(now: Instant, config: &GuardConfig, auth_rate: f64) -> Self {
        Self {
            conns: 0,
            per_kind: [0; KINDS],
            bucket: Bucket {
                tokens: config.accept_rate_per_ip * 2.0,
                updated_at: now,
            },
            whep_bucket: Bucket {
                tokens: config.whep_rate_per_ip * 2.0,
                updated_at: now,
            },
            verify_bucket: Bucket {
                tokens: auth_rate * 2.0,
                updated_at: now,
            },
            ban_until: None,
            strikes: 0,
            strikes_at: None,
        }
    }
}

struct Window {
    started_at: Instant,
    bytes: u64,
    bps: u64,
}

/// Cache-line aligned counter: the egress total is updated from every media
/// writer on the box, so it must not share a line with the rest of `Guard`.
#[repr(align(64))]
struct PaddedAtomicU64(AtomicU64);

/// 出口码率 + 媒体准入控制器。线程安全；整个进程共用一个（见 [`global`]）。
pub struct Guard {
    // **可在运行期替换**：测试进程里几十个连接并发时，默认「单 IP 8 并发 / 10 次每秒」
    // 会把正常连接当成攻击（503）。应用热更新策略时也用得上，不必重启。
    config: std::sync::RwLock<GuardConfig>,
    /// Fast-path mirror of `config.disabled`: the hot path must not take the
    /// config lock once per media write.
    disabled: AtomicBool,
    egress_total: PaddedAtomicU64,
    media_conns: Mutex<[u32; KINDS]>,
    window: Mutex<Window>,
    ttl_tokens: Mutex<Bucket>,
    peers: Mutex<HashMap<IpAddr, IpState>>,
    rejected_egress: AtomicU64,
    rejected_rate: AtomicU64,
    rejected_per_ip: AtomicU64,
    banned_hits: AtomicU64,
    /// 每 IP 每秒允许的昂贵凭证校验次数（0 = 不限）。
    auth_rate: f64,
    /// 每身份（用户名 / 密钥 id）每秒允许的昂贵凭证校验次数（0 = 不限）。
    auth_identity_rate: f64,
    /// 按身份的校验令牌桶；空闲条目按 TTL 清理，容量有上限。
    identity_tokens: Mutex<HashMap<Box<str>, IdentityBucket>>,
}

impl Guard {
    pub fn new(config: GuardConfig) -> Self {
        let now = Instant::now();
        Self {
            config: std::sync::RwLock::new(config),
            disabled: AtomicBool::new(config.disabled),
            egress_total: PaddedAtomicU64(AtomicU64::new(0)),
            media_conns: Mutex::new([0; KINDS]),
            window: Mutex::new(Window {
                started_at: now,
                bytes: 0,
                bps: 0,
            }),
            ttl_tokens: Mutex::new(Bucket {
                tokens: config.accept_rate * 2.0,
                updated_at: now,
            }),
            peers: Mutex::new(HashMap::new()),
            rejected_egress: AtomicU64::new(0),
            rejected_rate: AtomicU64::new(0),
            rejected_per_ip: AtomicU64::new(0),
            banned_hits: AtomicU64::new(0),
            auth_rate: auth_rate_from_env(),
            auth_identity_rate: auth_identity_rate_from_env(),
            identity_tokens: Mutex::new(HashMap::new()),
        }
    }

    pub fn config(&self) -> GuardConfig {
        *self
            .config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 运行期替换策略（测试放宽、应用热更新）。已累计的封禁/令牌桶状态保留。
    pub fn set_config(&self, config: GuardConfig) {
        *self
            .config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = config;
        self.disabled.store(config.disabled, Ordering::Release);
    }

    /// 累计出口字节（单调递增）。
    pub fn note_egress(&self, bytes: u64) {
        // Hot path: one relaxed load plus one atomic add, no lock. Callers
        // batch bytes per connection so this is not even per write.
        if bytes == 0 || self.disabled.load(Ordering::Relaxed) {
            return;
        }
        self.egress_total.0.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn egress_total(&self) -> u64 {
        self.egress_total.0.load(Ordering::Relaxed)
    }

    /// 当前出口码率（字节/秒）；窗口 1 秒，取最近若干次测量与当前值的最大值。
    pub fn egress_bps(&self) -> u64 {
        self.egress_bps_at(Instant::now())
    }

    fn egress_bps_at(&self, now: Instant) -> u64 {
        let mut window = self
            .window
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let elapsed = now.saturating_duration_since(window.started_at);
        if elapsed >= Duration::from_secs(1) {
            let total = self.egress_total.0.load(Ordering::Relaxed);
            let delta = total.saturating_sub(window.bytes);
            window.bps = (delta as f64 / elapsed.as_secs_f64()) as u64;
            window.bytes = total;
            window.started_at = now;
        }
        window.bps
    }

    /// 出口是否已达阈值（此时应拒绝新的媒体连接）。
    pub fn egress_limited(&self) -> bool {
        !self.config().disabled
            && self.config().egress_limit_bps != 0
            && self.egress_bps() >= self.config().egress_limit_bps
    }

    /// 只要出口准入（HLS 分片这类不占长连接的请求用）。
    pub fn check_egress(&self) -> Result<(), &'static str> {
        if self.config().disabled {
            return Ok(());
        }
        if self.config().egress_limit_bps != 0
            && self.egress_bps() >= self.config().egress_limit_bps
        {
            self.rejected_egress.fetch_add(1, Ordering::Relaxed);
            return Err("出口码率已满");
        }
        Ok(())
    }

    /// 媒体连接准入：出口码率 / 单 IP 并发 / 建连速率 / 封禁。
    pub fn admit_media(&self, peer: IpAddr, kind: MediaKind) -> Result<(), &'static str> {
        self.admit_media_at(peer, kind, Instant::now())
    }

    fn admit_media_at(
        &self,
        peer: IpAddr,
        kind: MediaKind,
        now: Instant,
    ) -> Result<(), &'static str> {
        if self.config().disabled {
            return Ok(());
        }
        self.check_egress()?;

        // 全局速率
        {
            let mut bucket = self
                .ttl_tokens
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let elapsed = now
                .saturating_duration_since(bucket.updated_at)
                .as_secs_f64();
            let cap = self.config().accept_rate * 2.0;
            bucket.tokens = (bucket.tokens + elapsed * self.config().accept_rate).min(cap);
            bucket.updated_at = now;
            if bucket.tokens < 1.0 {
                self.rejected_rate.fetch_add(1, Ordering::Relaxed);
                return Err("建连速率超限");
            }
            bucket.tokens -= 1.0;
        }

        let mut peers = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let auth_rate = self.auth_rate;
        let state = peers
            .entry(peer)
            .or_insert_with(|| IpState::new(now, &self.config(), auth_rate));

        if state.ban_until.is_some_and(|until| until > now) {
            self.banned_hits.fetch_add(1, Ordering::Relaxed);
            return Err("来源被临时封禁");
        }
        // 封禁刚到期：令牌加满、strikes 清零。否则封禁期间攒下的重试会在解封瞬间
        // 把额度打空、立刻再判「建连过快」——「关掉浏览器等几分钟再开还是 503」就是它。
        if state.ban_until.take().is_some() {
            state.strikes = 0;
            state.strikes_at = None;
            state.bucket.tokens = self.config().accept_rate_per_ip * 2.0;
            state.bucket.updated_at = now;
            state.whep_bucket.tokens = self.config().whep_rate_per_ip * 2.0;
            state.whep_bucket.updated_at = now;
        }

        let cap_ip = if kind == MediaKind::Whep {
            self.config().whep_per_ip_max
        } else {
            self.config().per_ip_media
        };
        // 按**本类**连接数比上限，而不是该 IP 的连接总数：播放器同时开 RTSP+FLV+WHEP、
        // 或者浏览器已开着十几条 HTTP 连接时，拿总数比小上限会把不同协议互相顶掉。
        if state.per_kind.get(kind.index()).copied().unwrap_or(0) >= cap_ip {
            self.rejected_per_ip.fetch_add(1, Ordering::Relaxed);
            return Err("单 IP 并发连接已达上限");
        }

        let rate = if kind == MediaKind::Whep {
            self.config().whep_rate_per_ip
        } else {
            self.config().accept_rate_per_ip
        };
        let bucket = if kind == MediaKind::Whep {
            &mut state.whep_bucket
        } else {
            &mut state.bucket
        };
        let elapsed = now
            .saturating_duration_since(bucket.updated_at)
            .as_secs_f64();
        let cap = rate * 2.0;
        bucket.tokens = (bucket.tokens + elapsed * rate).min(cap);
        bucket.updated_at = now;
        if bucket.tokens < 1.0 {
            // 窗口化计数：只有「同一来源在 ban_window 内反复超限」才封禁。
            let window_start = state.strikes_at.get_or_insert(now);
            if now.saturating_duration_since(*window_start) > self.config().ban_window {
                state.strikes = 0;
                state.strikes_at = Some(now);
            }
            state.strikes = state.strikes.saturating_add(1);
            if self.config().ban_strikes != 0 && state.strikes >= self.config().ban_strikes {
                state.strikes = 0;
                state.strikes_at = None;
                if self.config().ban != Duration::ZERO {
                    state.ban_until = Some(now.checked_add(self.config().ban).unwrap_or(now));
                }
            }
            self.rejected_rate.fetch_add(1, Ordering::Relaxed);
            return Err("单 IP 建连速率超限");
        }
        bucket.tokens -= 1.0;
        state.strikes = 0;
        state.strikes_at = None;
        state.conns = state.conns.saturating_add(1);
        if let Some(count) = state.per_kind.get_mut(kind.index()) {
            *count = count.saturating_add(1);
        }
        if let Ok(mut conns) = self.media_conns.lock()
            && let Some(count) = conns.get_mut(kind.index())
        {
            *count = count.saturating_add(1);
        }
        Ok(())
    }

    /// 释放一个媒体名额（与 `admit_media` 配对）。
    pub fn release_media(&self, peer: IpAddr, kind: MediaKind) {
        if self.config().disabled {
            return;
        }
        // 折叠成 let-chain（clippy::collapsible_if；edition 2024 支持）
        if let Ok(mut peers) = self.peers.lock()
            && let Some(state) = peers.get_mut(&peer)
        {
            state.conns = state.conns.saturating_sub(1);
            if let Some(count) = state.per_kind.get_mut(kind.index()) {
                *count = count.saturating_sub(1);
            }
        }
        if let Ok(mut conns) = self.media_conns.lock()
            && let Some(count) = conns.get_mut(kind.index())
        {
            *count = count.saturating_sub(1);
        }
    }

    pub fn snapshot(&self) -> GuardSnapshot {
        let bps = self.egress_bps();
        let conns = self.media_conns.lock().map(|v| *v).unwrap_or([0; KINDS]);
        GuardSnapshot {
            egress_bps: bps,
            limit_bps: if self.config().disabled {
                0
            } else {
                self.config().egress_limit_bps
            },
            limited: !self.config().disabled
                && self.config().egress_limit_bps != 0
                && bps >= self.config().egress_limit_bps,
            media_conns: conns,
            rejected_egress: self.rejected_egress.load(Ordering::Relaxed),
            rejected_rate: self.rejected_rate.load(Ordering::Relaxed),
            rejected_per_ip: self.rejected_per_ip.load(Ordering::Relaxed),
            banned_hits: self.banned_hits.load(Ordering::Relaxed),
            egress_total: self.egress_total(),
        }
    }
}

static GLOBAL: OnceLock<Guard> = OnceLock::new();

/// 进程级实例；第一次调用时按环境变量初始化。
pub fn global() -> &'static Guard {
    GLOBAL.get_or_init(|| Guard::new(GuardConfig::from_env()))
}

/// 用显式配置初始化（应用层读配置文件后调用；已初始化则忽略）。
pub fn init_global(config: GuardConfig) {
    let _ = GLOBAL.set(Guard::new(config));
}

impl GuardConfig {
    /// 从环境变量读取（缺省用默认值）。
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if std::env::var_os("RTFLOW_GUARD_OFF").is_some() {
            cfg.disabled = true;
        }
        if let Some(value) = env_u64("RTFLOW_EGRESS_LIMIT_MBPS") {
            cfg.egress_limit_bps = value.saturating_mul(1000 * 1000) / 8;
        }
        if let Some(value) = env_u64("RTFLOW_MEDIA_PER_IP") {
            cfg.per_ip_media = value as u32;
        }
        if let Some(value) = env_u64("RTFLOW_ACCEPT_RATE") {
            cfg.accept_rate = value as f64;
        }
        if let Some(value) = env_u64("RTFLOW_ACCEPT_RATE_PER_IP") {
            cfg.accept_rate_per_ip = value as f64;
        }
        if let Some(value) = env_u64("RTFLOW_WHEP_RATE_PER_IP") {
            cfg.whep_rate_per_ip = value as f64;
        }
        if let Some(value) = env_u64("RTFLOW_WHEP_PER_IP_MAX") {
            cfg.whep_per_ip_max = value as u32;
        }
        if let Some(value) = env_u64("RTFLOW_BAN_WINDOW_MS") {
            cfg.ban_window = Duration::from_millis(value);
        }
        if let Some(value) = env_u64("RTFLOW_BAN_STRIKES") {
            cfg.ban_strikes = value as u32;
        }
        if let Some(value) = env_u64("RTFLOW_BAN_MS") {
            cfg.ban = Duration::from_millis(value);
        }
        cfg
    }
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> IpAddr {
        "10.0.0.1".parse().unwrap()
    }

    #[test]
    fn default_limit_is_80_mbps() {
        let guard = Guard::new(GuardConfig::default());
        assert_eq!(guard.config().egress_limit_bps, 80 * 1000 * 1000 / 8);
    }

    #[test]
    fn egress_gate_rejects_at_threshold_and_recovers() {
        let guard = Guard::new(GuardConfig::default());
        let start = Instant::now();
        guard.egress_total.0.store(0, Ordering::Relaxed);
        assert!(guard.check_egress().is_ok());

        // 灌 80 Mbps：让窗口跨过 1 秒但时间戳可控——直接设窗口起点。
        guard.note_egress(10 * 1000 * 1000); // 10 MB
        {
            let mut window = guard.window.lock().unwrap();
            window.started_at = start;
        }
        let bps = guard.egress_bps_at(start + Duration::from_secs(1));
        assert!(bps >= 80 * 1000 * 1000 / 8, "bps={bps}");
        assert!(guard.check_egress().is_err());
        assert!(
            guard
                .admit_media_at(peer(), MediaKind::Rtsp, start + Duration::from_secs(1))
                .is_err()
        );
        // 控制面不受码率限制（调用方只会对媒体调 admit_media）。
        assert!(guard.snapshot().limited);
    }

    #[test]
    fn per_ip_concurrency_is_enforced_and_released() {
        let config = GuardConfig {
            accept_rate: 1000.0,
            accept_rate_per_ip: 1000.0,
            per_ip_media: 2,
            ..Default::default()
        };
        let guard = Guard::new(config);
        let now = Instant::now();
        // 上限是**按类**算的：RTSP 自己有 2 个名额，WHEP 不占它的额度。
        assert!(guard.admit_media_at(peer(), MediaKind::Rtsp, now).is_ok());
        assert!(guard.admit_media_at(peer(), MediaKind::Whep, now).is_ok());
        assert!(guard.admit_media_at(peer(), MediaKind::Rtsp, now).is_ok());
        let third = guard.admit_media_at(peer(), MediaKind::Rtsp, now);
        assert!(third.is_err(), "RTSP 本类已达 2 个，第 3 个该拒绝");
        // 另一类不受影响（WHEP 额度 16）
        assert!(guard.admit_media_at(peer(), MediaKind::Whep, now).is_ok());
        guard.release_media(peer(), MediaKind::Rtsp);
        assert!(guard.admit_media_at(peer(), MediaKind::Rtsp, now).is_ok());
        guard.release_media(peer(), MediaKind::Whep);
        guard.release_media(peer(), MediaKind::Whep);
        let snapshot = guard.snapshot();
        // RTSP：进 2 + 退 1 + 再进 1 = 2；WHEP：进 2 + 退 2 = 0
        assert_eq!(snapshot.media_conns[MediaKind::Rtsp.index()], 2);
        assert_eq!(snapshot.media_conns[MediaKind::Whep.index()], 0);
    }

    #[test]
    fn rate_limit_bans_only_media() {
        let config = GuardConfig {
            per_ip_media: 64,
            accept_rate: 1000.0,
            accept_rate_per_ip: 2.0,
            ban_strikes: 1,
            ban: Duration::from_secs(30),
            ..Default::default()
        };
        let guard = Guard::new(config);
        let now = Instant::now();
        // 突发额度 4：前四次通过。
        for _ in 0..4 {
            assert!(guard.admit_media_at(peer(), MediaKind::Rtsp, now).is_ok());
        }
        assert!(guard.admit_media_at(peer(), MediaKind::Rtsp, now).is_err());
        // 常见失败一次即封禁（ban_strikes = 1）。
        assert!(guard.admit_media_at(peer(), MediaKind::Rtsp, now).is_err());
        let err = guard
            .admit_media_at(peer(), MediaKind::Rtsp, now)
            .unwrap_err();
        assert!(err.contains("封禁"), "err={err}");
        assert!(guard.snapshot().banned_hits > 0);
    }

    #[test]
    fn disabled_guard_admits_everything() {
        let guard = Guard::new(GuardConfig {
            disabled: true,
            ..Default::default()
        });
        guard.egress_total.0.store(u64::MAX / 2, Ordering::Relaxed);
        assert!(guard.check_egress().is_ok());
        assert!(guard.admit_media(peer(), MediaKind::Rtsp).is_ok());
        assert_eq!(guard.snapshot().limit_bps, 0);
    }

    #[test]
    fn verification_budget_is_per_identity_too() {
        if std::env::var("RTFLOW_AUTH_RATE_IDENTITY").is_ok()
            || std::env::var("RTFLOW_AUTH_RATE_PER_IP").is_ok()
        {
            return;
        }
        let guard = Guard::new(GuardConfig::default());
        let now = Instant::now();
        let mut admitted = 0;
        // Many distinct peers, one identity: the identity bucket is the bound.
        for index in 0..1_000u32 {
            let peer: IpAddr = format!("10.1.0.{}", (index % 200) + 1).parse().unwrap();
            if guard.admit_verification_at(peer, Some("alice"), now) {
                admitted += 1;
            }
        }
        assert_eq!(admitted, 10, "identity burst is 2x the identity rate");
        // A different identity is unaffected by alice exhausting her budget.
        let peer: IpAddr = "10.2.0.1".parse().unwrap();
        assert!(guard.admit_verification_at(peer, Some("bob"), now));
    }
    #[test]
    fn verification_budget_limits_expensive_checks_per_ip() {
        if std::env::var("RTFLOW_AUTH_RATE_PER_IP").is_ok() {
            // The environment may retune the budget; skip the exact assertion.
            return;
        }
        let guard = Guard::new(GuardConfig::default());
        let peer: IpAddr = "10.0.0.9".parse().unwrap();
        let other: IpAddr = "10.0.0.10".parse().unwrap();
        let now = Instant::now();
        let mut admitted = 0;
        for _ in 0..1_000 {
            if guard.admit_verification_at(peer, None, now) {
                admitted += 1;
            }
        }
        assert_eq!(admitted, 20, "default burst is 2x the per-IP rate");
        assert!(
            !guard.admit_verification_at(peer, None, now),
            "budget exhausted"
        );
        assert!(
            guard.admit_verification_at(other, None, now),
            "the budget is per IP, so another peer is unaffected"
        );
        assert!(
            guard.admit_verification_at(peer, None, now + Duration::from_secs(5)),
            "the bucket refills over time"
        );
    }

    /// WHEP 有自己更宽的额度：RTSP 压到 2/s 时 WHEP 仍能开 10 个（两三个浏览器标签页）。
    /// 这是现场「两块浏览器同时看就被封禁」的回归护栏。
    #[test]
    fn whep_gets_wider_budget_than_rtsp() {
        let cfg = GuardConfig {
            accept_rate_per_ip: 2.0,
            whep_rate_per_ip: 20.0,
            egress_limit_bps: 0,
            ..GuardConfig::default()
        };
        let g = Guard::new(cfg);
        let ip: IpAddr = "10.6.6.6".parse().expect("ip");
        let mut whep_ok = 0;
        for _ in 0..10 {
            if g.admit_media(ip, MediaKind::Whep).is_ok() {
                whep_ok += 1;
            }
        }
        assert_eq!(whep_ok, 10, "WHEP 不该被 RTSP 的额度卡住");
        let mut rtsp_denied = 0;
        for _ in 0..10 {
            if g.admit_media(ip, MediaKind::Rtsp).is_err() {
                rtsp_denied += 1;
            }
        }
        assert!(rtsp_denied > 0, "RTSP 的额度仍应生效");
    }

    /// 持续滥用仍会封禁；封禁到期后第一次重试要能成功（令牌补满）。
    /// 现场「关掉浏览器等几分钟再开还是 503」就是解封瞬间额度仍是 0 导致的。
    #[test]
    fn ban_expiry_refills_budget() {
        let cfg = GuardConfig {
            whep_rate_per_ip: 1.0,
            ban_strikes: 10,
            ban_window: Duration::from_secs(10),
            ban: Duration::from_millis(120),
            egress_limit_bps: 0,
            ..GuardConfig::default()
        };
        let g = Guard::new(cfg);
        let ip: IpAddr = "10.5.5.5".parse().expect("ip");
        let mut banned = false;
        for _ in 0..80 {
            if g.admit_media(ip, MediaKind::Whep)
                .is_err_and(|e| e.contains("封禁"))
            {
                banned = true;
                break;
            }
        }
        assert!(banned, "持续滥用应触发封禁");
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            g.admit_media(ip, MediaKind::Whep).is_ok(),
            "封禁到期后第一次重试必须放行（令牌要补满）"
        );
    }
}
