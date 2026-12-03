//! proxy integration tests.

// 测试进程启动时放宽**进程级**接入防护：默认策略按现场 DoS 场景配置（单 IP 8 路并发、
// 每 IP 每秒 10 次建连），而这里的用例在同一个进程里并行开几十个连接（都来自 127.0.0.1），
// 会被判成攻击并收到 503「单 IP 并发连接已达上限」—— 表现为「单跑通过、整套失败」。
#[ctor::ctor]
fn relax_admission_guard_for_tests() {
    rtflow_testkit::relax_guard_for_tests();
}
mod digest_proxy_auth;
mod proxy_461;
mod proxy_av_sync;
mod proxy_failover;
mod proxy_gstreamer;
mod proxy_multicast;
mod proxy_play;
mod proxy_reconnect;
mod proxy_redirect;
mod proxy_srtp;
mod proxy_startup_cache;
mod proxy_transport_matrix;
