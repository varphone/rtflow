//! protocols integration tests.

// 测试进程启动时放宽**进程级**接入防护：默认策略按现场 DoS 场景配置（单 IP 8 路并发、
// 每 IP 每秒 10 次建连），而这里的用例在同一个进程里并行开几十个连接（都来自 127.0.0.1），
// 会被判成攻击并收到 503「单 IP 并发连接已达上限」—— 表现为「单跑通过、整套失败」。
#[ctor::ctor]
fn relax_admission_guard_for_tests() {
    rtflow_testkit::relax_guard_for_tests();
}
mod dash_playback;
mod hls;
mod http_flv;
mod rtmp_publish_play;
mod rtmp_tls;
mod srt_caller;
mod srt_ingest;
mod srt_send;
mod webrtc_av1_e2e;
mod webrtc_browser;
mod webrtc_conformance;
mod webrtc_data_channel;
mod webrtc_e2e;
mod webrtc_signaling;
mod whep_client;
mod whep_client_data_channel;
mod whep_client_data_channel_bootstrap;
mod whep_client_renegotiation;
#[cfg(feature = "third-party")]
mod whep_latency;
mod ws_flv;
