# RTSP 客户端能力矩阵（RFC 2326）

本文是 RTSP 客户端（`crates/rtflow-rtsp-client`，门面 `rtflow::client`）在 1.0 的
能力口径清单：方法、传输回退、保活、弱网反馈、发布与边界。服务端见
[rtsp-server-matrix.md](rtsp-server-matrix.md)。

入口：`RtspClient::connect`（OPTIONS → DESCRIBE → SETUP → PLAY）、
`connect_with_description`（跳过 DESCRIBE）、`connect_reconnecting`（断线重连）、
`publish`（ANNOUNCE → SETUP(mode=record) → RECORD）。

## 1. 方法与请求

| 方法 | 状态 | 说明 |
|---|---|---|
| OPTIONS | ✅ | `RtspClient::options` → `ServerCapabilities`（`Public`/`Supported`/`Server`） |
| DESCRIBE | ✅ | SDP 解析 + `Content-Base` 解析；发送 `Accept: application/sdp` |
| SETUP | ✅ | UDP 双端口 / `rtcp-mux` / interleaved / multicast / SRTP |
| PLAY | ✅ | `play()` / `play_with(PlayRequest)`；`Range: npt=`、`Scale`、`Speed` |
| PAUSE | ✅ | `pause()` / `pause_with(Option<NptRange>)` |
| TEARDOWN | ✅ | `teardown()` 等待响应；`Drop` 中止后台任务 |
| GET_PARAMETER | ✅ | `get_parameter`；无 body 时作为保活 |
| SET_PARAMETER | ✅ | `set_parameter`（`text/parameters`） |
| ANNOUNCE / RECORD | ✅ | `RtspClient::publish` → `PublisherSession::push`；`mode=record`、多轨、UDP/interleaved、SRTP、周期 SR |
| REDIRECT | ✅ | 跟随 3xx；默认只允许同 scheme/host/port，`allow_cross_origin_redirect` 可放开（避免把凭据带给其他源） |
| `Require` / `Proxy-Require` | ✅ | `ClientOptions::require` / `proxy_require`；551 + `Unsupported` → `Error::RtspUnsupported` |

服务端主动下发的 `REDIRECT`：客户端回 200 OK 并把 `Error::Redirect(location)` 曝露给调用方；连接建立（`connect`）与重连（`connect_reconnecting`）在 `follow_redirects` 开启时按同源策略自动跟随（跨源需 `allow_cross_origin_redirect`）；已建立的播放会话中收到的 `REDIRECT` 会通过媒体错误上报。

## 2. 传输与协商

| 传输 | 状态 | 说明 |
|---|---|---|
| UDP 双端口 | ✅ | `RTP/AVP;unicast;client_port=a-b`；RTCP 发往 `server_port` |
| `rtcp-mux` | ✅ | SDP 广告 `a=rtcp-mux` 时自动请求；`ClientOptions::rtcp_mux` 可强制开/关 |
| TCP interleaved | ✅ | `RTP/AVP/TCP;interleaved=a-b`；单 channel 时按 `rtcp-mux` 处理 |
| multicast | ✅（`multicast` feature） | 加入 SDP `c=` 指定的组播组 |
| SRTP | ✅（`srtp` feature） | `RTP/SAVP` + `a=crypto`（AES_128_CM_HMAC_SHA1_80）；SRTCP |
| TLS | ✅（`tls` feature） | `rtsps://`（rustls） |
| IPv6 | ✅ | 主机名与字面量；`peer_addr` 可固定解析结果（DNS pinning） |

回退与重定向：

- **461 / 网络失败**：自动回退 TCP interleaved；SETUP 被拒时复用同一条控制连接重试，
  不重做 OPTIONS/DESCRIBE；`connect_with_description` 配合 Auto 同样回退到 TCP interleaved SETUP（测试 `connect_with_description_auto_falls_back_to_tcp_setup`）。
- **连接复用**：`connect_once` 内部按 `UpstreamTransport` 选择，`Auto` 先 UDP 后 TCP。

## 3. 会话、保活与重连

- `Session` 超时按响应头 `timeout=` 解析，保活间隔取 `timeout/2`；`keep_alive_interval`
  可覆盖。
- 保活顺序：`GET_PARAMETER`（空 body）→ 失败后降级 `OPTIONS`；错误按指数退避，
  不无限重试。
- 重连：`connect_reconnecting` + `ClientReconnectPolicy { initial_delay, max_delay,
  max_attempts }`（默认 1s/10s/不限次）；普通 `connect` 保持一次性连接、直接报错。

## 4. 认证

| 方式 | 状态 | 说明 |
|---|---|---|
| Basic | ✅ | `Credentials` |
| Digest | ✅ | MD5 与 SHA-256、`qop=auth`（nc/cnonce）；401 按挑战重试一次 |
| Bearer token | ✅ | 应用层注入 `Authorization` |
| URL userinfo | ✅ | `rtsp://user:password@host/...` 自动转凭据并从请求 URI 剥离 |

## 5. RTP/RTCP 接收

- **jitter buffer**：`ClientOptions::jitter`（`max_delay`/`max_packets`/`max_reorder_window`），
  默认 40 ms；事件驱动释放，满队列丢弃而不是阻塞收包。
- **RTCP NACK（RFC 4585）**：检测序列缺口后 15 ms 首发、30 ms 重试、每序列最多 3 次；
  跳变 ≥128 视为流重启；UDP（mux/非 mux）与 interleaved 三条路径都发送，SRTP 走 SRTCP。
- **关键帧请求**：`PlaySession::request_keyframe(track_id)` / `keyframe_handle()`；
  同时发送 PLI（RFC 4585）与 FIR（RFC 5104，序号递增）。
- **SSRC 预锚定**：SDP `a=ssrc` 在首个媒体包前生效；与实际不符时 2 秒宽限后自适应并告警。
- **RTX**：`a=rtpmap: rtx/90000` + `a=fmtp: apt=` 解包（RFC 4588）。
- **乱序/重复/序号回绕**：按 16 位序号与时间戳处理；视频丢包后等待关键帧。
- **A/V 同步**：消费 SR 的 NTP/RTP 映射；接收端周期 RR + SDES CNAME。
- **统计**：`quality_snapshot()`（收包/丢包/抖动/NACK 等）。

## 6. 事件与错误

- `ClientOptions::event_sink` 接收 `rtflow::observe::ClientEvent`（连接、回退、重连、关闭）。
- `Error::RtspStatus { method, status }`、`Error::Redirect`、`Error::RtspUnsupported`、
  `Error::Limit` 等按域分类，可用 `code()` / `retry_class()` 决定重试策略。

## 7. WHEP 客户端（非 RTSP，同一 crate）

`rtflow::client::whep::WhepClient`（feature `webrtc`）：HTTP POST 建立 WHEP 会话，
真实 ICE/DTLS/SRTP 收流并按 `AccessUnit` 出帧；`next()` / `next_timeout()` 取帧，
`close()` DELETE 会话 URL。选项：`WhepClientOptions`（ICE servers、TURN 策略、
连接/请求超时、`max_queued_units`）。

## 8. 明确不做

| 项 | 说明 |
|---|---|
| RTSP 2.0（RFC 7826） | 不支持 |
| RTSP over HTTP | 不支持（无 RFC 标准映射；常见 QuickTime 风格双连接隧道与流式 POST 需要独立 HTTP 适配层。穿防火墙优先用 RTSPS/TCP interleaved 经 L4 代理，浏览器/公网场景用 WHEP、HLS 或 HTTP-FLV） |
| `Range: clock=` / `smpte` | 客户端只发 `npt`（服务端支持 clock） |
| 播放中收到的 REDIRECT | 回 200 并以 `Error::Redirect` 上报；连接建立/重连阶段按策略自动跟随 |
| 组播 SRTCP 报告 | 仅 RR |

## 9. 验证入口

```bash
cargo test -p rtflow --test client            # 客户端行为（回退/重连/鉴权/边缘）
cargo test -p rtflow --test client nack_loss  # NACK 端到端（脚本化上游丢包）
cargo test -p rtflow --test client ssrc_anchor
cargo test -p rtflow-rtsp-client --lib        # 解析/选项/编码单测
```