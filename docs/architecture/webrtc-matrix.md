# WebRTC（WHIP/WHEP）能力与兼容矩阵

本文是 WebRTC 子系统的实现口径清单：端点/状态码、编解码、媒体面与已知边界。
基线版本：1.0.0（`crates/rtflow-webrtc`）。

## 1. 端点与状态码

| 请求 | 成功 | 主要错误 | 说明 |
|---|---|---|---|
| `POST /whep/{path}` | 201 + SDP + `Location`/`ETag`/`Link` | 400/404/415/503 | 挂载点不存在 → 404；无可协商编码 → 415 |
| `PATCH /whep/{path}/{id}` | 204（trickle）/ 200 + SDP（重协商、ICE restart） | 400/404/412/415/500 | `Content-Type` 区分 `application/trickle-ice-sdpfrag` 与 `application/sdp` |
| `DELETE /whep/{path}/{id}` | 200 | 404 | 会话不存在 → 404 |
| `OPTIONS /whep/{path}` | 204 | — | CORS 预检 + `Link` |
| `POST /whip/{path}` | 201 + SDP + `Location`/`ETag`/`Link` | 400/409/415/503（门禁/冲突时返回 302 或 409） | 目标不存在时按 offer 动态创建 Publisher mount；已有目标必须是 Publisher mount |
| `PATCH /whip/{path}/{id}` | 204（trickle）/ 200 + SDP（重协商） | 400/404/412/415 | 新 m-line 的轨道由 `on_track` 自动接入 |
| `DELETE /whip/{path}/{id}` | 200 | 404 | 会话不存在 → 404 |

- `ETag` 是带引号的会话 ID；`If-Match` 不匹配 → 412。
- `Link: <turn-url>; rel="ice-server"; username=…; credential=…; credential-type="password"`
  仅在配置了 `ice_username`/`ice_credential` 时携带凭据。
- 服务端不做 trickle：answer 内联全部已收集候选（3 s 上限），客户端 PATCH 候选只用于上行。

## 2. 编解码

| 编码 | 方向 | 备注 |
|---|---|---|
| H.264 | 收/发 | `profile-level-id` 按实际 SPS 重写（含 PATCH 重协商） |
| H.265 | 收/发 | `rtc` 0.21 默认注册 |
| VP8 / VP9 | 收/发 | 默认注册 |
| AV1 | 收/发 | 媒体引擎默认注册（`profile-id=0`）；需浏览器 offer 支持 |
| Opus | 收/发 | 默认注册，`minptime=10;useinbandfec=1` |
| PCMA / PCMU | 收/发 | 默认注册（IP 摄像机音频） |
| AAC-LC | 收（WHIP，WHEP 发出跳过） | 额外注册 `audio/mp4a.40.2`；WHEP 为避免浏览器不兼容跳过 AAC 发送轨 |
| 其它（G.726/MP3/JPEG…） | — | 不可协商，WHEP 返回 415 |

## 3. 媒体面

- ICE（full agent，host + STUN/TURN）、DTLS-SRTP、BUNDLE、`rtcp-mux`。
- WHEP 发送：SR（每秒）、NACK 重传（256 包窗口）、PLI/FIR 转发给发布端。
- 起播：默认不回放缓存的旧帧（`HI_IPC_WHEP_STARTUP_MS` 可调），先请求 IDR。
- WHIP 接收：RTP → 共享 depacketizer → mount；帧大小受 `max_frame_bytes` 限制。
- 语音对讲：answer 回 recvonly 音频 m-line，`on_track` → PCM 出口（`talkback::set_sink`）。
- DataChannel（SCTP/DCEP）：offer 带 `m=application ... UDP/DTLS/SCTP` 时 answer 接受；
  支持浏览器创建的通道、配置的服务端通道（`server_channels`）以及已协商 SCTP 后的动态创建
  （`create_data_channel`）。每会话通道数、消息大小、发送缓冲与事件队列均有上限；
  `SessionRegistry::subscribe_data_channels()` / `send_data_channel_text()` /
  `send_data_channel_binary()` / `send_data_channel_text_by_id()` / `send_data_channel_binary_by_id()` /
  `try_send_data_channel_text/binary[_by_id]()` / `close_data_channel()` /
  `data_channels()`（`DataChannelInfo` 元数据）/ `data_channel_labels()` /
  `set_data_channel_buffered_amount_low/high_threshold()` / `data_channel_outstanding_bytes()`。
  事件包含 `Open`/`Message`/`Closing`/`Closed`/`Error(DataChannelError)`/`BufferedAmountLow/High`；
  支持 `with_negotiated` out-of-band 通道，配置在创建会话前校验。

## 4. 客户端（WHEP）

`rtflow::client::whep::{WhepClient, WhepClientOptions, WhepClientSession}`（feature `webrtc`）：

- `WhepClient::connect(url, options)`：client-role PeerConnection，recvonly 视频+音频 transceiver，
  offer 内联 host/STUN 候选后 POST；201 后按 `Location` 记录会话 URL，等待 ICE+DTLS 连接。
- `WhepClientSession::next()` / `next_timeout()`：每个远端轨由共享 `Depacketizer` 还原为
  `AccessUnit`（H264/H265/VP8/VP9/AV1/Opus/PCMA/PCMU/AAC）。
- `close()`：DELETE 会话 URL 并关闭 peer connection。
- 选项：`request_timeout`、`connect_timeout`、`ice_servers`/`ice_username`/`ice_credential`、
  `ice_transport_policy`（`all`/`relay`）、`max_queued_units`、`data_channels`（`Vec<WhepDataChannelSpec>`，
  含 `negotiated`）、`max_queued_data_channel_events`、`max_data_channels`、
  `max_data_channel_message_bytes`、`data_channel_send_buffer_limit`、`accept_remote_data_channels`、
  `pre_negotiate_data_channels`；`WhepClientOptions::validate()` 在连接前校验配置。
- 限制：不做 trickle PATCH（offer 内联候选）；无 jitter buffer 与 NACK 重传（依赖 DTLS/SRTP 层的
  完整性，直播丢包由上层容忍）。
- Data channel：`WhepClientOptions::data_channels`（`WhepDataChannelSpec`）创建本地通道；
  `WhepClientSession::next_data_channel_event[_timeout]()` 收事件（`Open`/`Message`/`Closing`/`Closed`/
  `Error(WhepDataChannelError)`/`BufferedAmountLow/High`/`Lagged`），连接关闭后排空并返回 `None`；
  `data_channel_stream_closed()` 区分超时与结束；`send_data_channel_text/binary[_by_id]()`、
  `try_send_data_channel_text/binary[_by_id]()`、`close_data_channel()`、`wait_data_channel_open()`、
  `data_channel_labels()`、`data_channels()`（`WhepDataChannelInfo` 元数据）、
  `set_data_channel_buffered_amount_low/high_threshold()`、`data_channel_outstanding_bytes()`；
  服务端创建的通道按 `accept_remote_data_channels` 与上限自动接收/拒绝；默认 `pre_negotiate_data_channels=true`
  在 `data_channels` 为空时以内部 out-of-band bootstrap 流预协商 SCTP，之后可用 `create_data_channel()` 动态创建；
  关闭该选项且未配置 `data_channels` 时动态创建返回 `Unsupported`。连接后可通过 `renegotiate()` 发送完整 SDP
  offer，或通过 `restart_ice()` 发起 ICE restart（WHEP PATCH、候选刷新、Authorization/If-Match）；短暂断连不会
  销毁 data channel。

## 5. 已知边界

| 项 | 现状 |
|---|---|
| BWE（TWCC/REMB） | 接收侧：register_default_interceptors 生成 TWCC 反馈（引擎拦截器）；发送侧：transport-cc 扩展盖章 + 基于 RTCP RR 丢失率的 AIMD 限速器（media.rs Pacer）。不声明 goog-remb；延迟型 GCC 估计已实现（TransportLayerCc 到达间隔 vs 发送间隔的趋势驱动 delay_factor，与 RR-AIMD 相乘） |
| simulcast / rid | 支持：WHIP 多 SSRC 层全量摄入（每层独立 depacketizer，以独立内部轨道发布、共享 `simulcast_id` 分组）；WHEP 按层生成多编码（SSRC+RID）单 m 段并逐层附带 rid 扩展头，浏览器自适应选层 |
| ICE-TCP / `ice-lite` | 不支持（服务端）；内置 UDP TURN 中继已实现（`[webrtc] turn_listen`，RFC 8656，长期凭据） |
| 服务端 trickle | 不支持（answer 内联候选，收集到 srflx/relay 候选后提前应答） |
| WHIP 自动建 mount | 支持；目标不存在时按 offer 的轨道描述动态创建 Publisher mount（无可用轨道返回 400） |
| DataChannel | WHIP/WHEP 服务端与 WHEP Rust 客户端均支持 SCTP/DCEP；支持元数据/按 id 寻址、单通道关闭、try_send 与缓冲水位、结构化错误、协商/动态创建、远端接受策略与资源上限；WHEP 服务端在有字幕轨时创建 subtitles 通道推送 cue JSON（播放器先建同名通道触发 m=application 协商） |
| DataChannel 初始协商 | Rust 客户端默认通过内部 bootstrap 流在初始 offer 预协商 SCTP，动态创建无需重协商；关闭 `pre_negotiate_data_channels` 且未配置 `data_channels` 时需预先配置通道；连接后 SDP 重协商/ICE restart 由 `renegotiate()` / `restart_ice()` 提供（不支持协商后再新增 SCTP）；浏览器可发完整 SDP PATCH offer 重协商 |
| 浏览器实机 | Playwright 无头 Chromium/Firefox 已验证 data channel（浏览器/服务端创建通道、文本/二进制）与 VP8 媒体播放 + WHEP PATCH ICE restart（视频帧续流）；H.264 浏览器互操作按下方手测清单 |

## 6. 验证入口

```bash
cargo test -p rtflow --features webrtc --test protocols webrtc_signaling
cargo test -p rtflow --features webrtc --test protocols webrtc_conformance
cargo test -p rtflow --features webrtc --test protocols webrtc_e2e
```

- `webrtc_signaling`：SDP 交换、404/415、H.264 profile-level-id。
- `webrtc_conformance`：Location/ETag/If-Match、trickle sdpfrag、重协商、ICE restart、TURN Link。
- `webrtc_e2e`：真实 ICE/DTLS/SRTP 的 H.264 播放、H.264 发布、PCMA 音频。
- `webrtc_data_channel`：真实 ICE/DTLS/SCTP 的 WHIP/WHEP data channel（双向文本/二进制、
  服务端创建通道、消息上限拒绝）。
- `whep_client` / `whep_client_data_channel` / `whep_client_data_channel_bootstrap` / `whep_client_renegotiation`：
  WHEP 客户端媒体与 data channel 双向消息、消息/通道上限、远端接受策略、按 id 控制、动态创建、预协商 bootstrap、
  协商流、事件流结束语义、SDP 重协商与 ICE restart 后通道续用。

浏览器手测清单：Chrome/Firefox 打开 WHEP 页面播放 H.264 挂载点；断网重连（ICE restart）；
TURN-only 环境（`ice_transport_policy=relay`）。
