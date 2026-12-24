# WebRTC（WHIP/WHEP）能力与兼容矩阵

本文是 WebRTC 子系统的实现口径清单：端点/状态码、编解码、媒体面与已知边界。
基线版本：0.12.0（`crates/rtflow-webrtc`）。

## 1. 端点与状态码

| 请求 | 成功 | 主要错误 | 说明 |
|---|---|---|---|
| `POST /whep/{path}` | 201 + SDP + `Location`/`ETag`/`Link` | 400/404/415/503 | 挂载点不存在 → 404；无可协商编码 → 415 |
| `PATCH /whep/{path}/{id}` | 204（trickle）/ 200 + SDP（重协商、ICE restart） | 400/404/412/415/500 | `Content-Type` 区分 `application/trickle-ice-sdpfrag` 与 `application/sdp` |
| `DELETE /whep/{path}/{id}` | 200 | 404 | 会话不存在 → 404 |
| `OPTIONS /whep/{path}` | 204 | — | CORS 预检 + `Link` |
| `POST /whip/{path}` | 201 + SDP + `Location`/`ETag`/`Link` | 400/415/503（目标不存在时直接断开，见审计 backlog） | 目标必须是 Publisher mount |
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
| AV1 | 不可协商 | 发送端过滤与 WHIP mime 表均排除；挂载为 AV1 时 WHEP 回 415（2026-12 审计修正旧口径） |
| Opus | 收/发 | 默认注册，`minptime=10;useinbandfec=1` |
| PCMA / PCMU | 收/发 | 默认注册（IP 摄像机音频） |
| AAC-LC | 收/发 | 额外注册 `audio/mp4a.40.2` |
| 其它（G.726/MP3/JPEG…） | — | 不可协商，WHEP 返回 415 |

## 3. 媒体面

- ICE（full agent，host + STUN/TURN）、DTLS-SRTP、BUNDLE、`rtcp-mux`。
- WHEP 发送：SR（每秒）、NACK 重传（256 包窗口）、PLI/FIR 转发给发布端。
- 起播：默认不回放缓存的旧帧（`HI_IPC_WHEP_STARTUP_MS` 可调），先请求 IDR。
- WHIP 接收：RTP → 共享 depacketizer → mount；帧大小受 `max_frame_bytes` 限制。
- 语音对讲：answer 回 recvonly 音频 m-line，`on_track` → PCM 出口（`talkback::set_sink`）。
 - DataChannel（SCTP/DCEP）：offer 带 `m=application ... UDP/DTLS/SCTP` 时 answer 接受；
   支持浏览器创建的通道和配置的服务端通道（`server_channels`，同样要求 offer 已含
   SCTP 段）。每会话通道数、消息大小、发送缓冲与事件队列均有上限；
   `SessionRegistry::subscribe_data_channels()` / `send_data_channel_text()` /
   `send_data_channel_binary()` / `data_channel_labels()` 提供应用接口。

## 4. 客户端（WHEP）

`rtflow::client::whep::{WhepClient, WhepClientOptions, WhepClientSession}`（feature `webrtc`）：

- `WhepClient::connect(url, options)`：client-role PeerConnection，recvonly 视频+音频 transceiver，
  offer 内联 host/STUN 候选后 POST；201 后按 `Location` 记录会话 URL，等待 ICE+DTLS 连接。
- `WhepClientSession::next()` / `next_timeout()`：每个远端轨由共享 `Depacketizer` 还原为
  `AccessUnit`（H264/H265/VP8/VP9/AV1/Opus/PCMA/PCMU/AAC）。
- `close()`：DELETE 会话 URL 并关闭 peer connection。
- 选项：`request_timeout`、`connect_timeout`、`ice_servers`/`ice_username`/`ice_credential`、
  `ice_transport_policy`（`all`/`relay`）、`max_queued_units`、`data_channels`（`Vec<WhepDataChannelSpec>`）、
  `max_queued_data_channel_events`。
- 限制：不做 trickle PATCH（offer 内联候选）；无 jitter buffer 与 NACK 重传（依赖 DTLS/SRTP 层的
  完整性，直播丢包由上层容忍）。
- Data channel：`WhepClientOptions::data_channels`（`WhepDataChannelSpec`）创建本地通道，
  `WhepClientSession::next_data_channel_event[_timeout]()` 收事件，`send_data_channel_text/binary()`
  发送，`wait_data_channel_open()` / `data_channel_labels()` 查询；服务端创建的通道自动接收。

## 5. 已知边界

| 项 | 现状 |
|---|---|
| BWE（TWCC/REMB） | 不实现，也不声明 `goog-remb`；无 pacer |
| simulcast / rid | 不支持 |
| ICE-TCP / `ice-lite` | 不支持 |
| 服务端 trickle | 不支持（answer 内联候选） |
| WHIP 自动建 mount | 不支持，目标 mount 必须已配置为 Publisher |
| DataChannel | WHIP/WHEP 服务端与 WHEP Rust 客户端均支持 SCTP/DCEP；服务端默认启用，客户端需在 `WhepClientOptions::data_channels` 配置本地通道 |
| 浏览器实机 | CI 用 `webrtc` crate 客户端 + GStreamer 替代；浏览器手测见下 |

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
- `whep_client`：WHEP 客户端媒体与 data channel 双向消息（含服务端创建通道）。

浏览器手测清单：Chrome/Firefox 打开 WHEP 页面播放 H.264 挂载点；断网重连（ICE restart）；
TURN-only 环境（`ice_transport_policy=relay`）。
