# WebRTC（WHIP/WHEP）

WebRTC 是当前延迟最低的输出/输入协议，适合局域网预览和嵌入式网关。
`rtflow` 的 `server-bundle` feature 组合默认不包含 `webrtc`；官方 `rtflow-server` 通过 `full` + `media-protocols` 默认包含，裁剪构建时需显式启用。

## 端点

```text
POST   /whip/{mount}         # WHIP 发布，body 为 SDP offer
PATCH  /whip/{session_id}    # trickle ICE 候选（application/trickle-ice-sdpfrag）
DELETE /whip/{session_id}
OPTIONS /whip/{mount}

POST   /whep/{mount}         # WHEP 播放，body 为 SDP offer
PATCH  /whep/{session_id}    # trickle ICE 候选
DELETE /whep/{session_id}
OPTIONS /whep/{mount}
```

WHEP 返回 `201`、`Location`、`ETag`、`Link: <stun/turn>; rel="ice-server"`、
`Access-Control-Expose-Headers`；
PATCH 使用 `If-Match`（可选）匹配 ETag。浏览器预检走 OPTIONS。

## Codec

默认只协商浏览器 offer 中出现的 codec：

| 类型 | 默认 | 说明 |
|---|---|---|
| H.264 | 是 | packetization-mode=1；fmtp 优先取源 SPS/fmtp |
| H.265 | 是 | `rtc` 默认注册；浏览器需支持 HEVC（视平台/浏览器） |
| VP8/VP9 | 是 | 源和浏览器都支持时启用 |
| AV1 | 是 | 播放/发布（`profile-id=0`，与媒体引擎默认注册一致） |
| Opus | 是 | 48 kHz，`minptime=10;useinbandfec=1` |
| G.711 PCMA/PCMU | 是 | 8 kHz mono，直通 |
| G.722 | 是 | 8 kHz 静态 PT 9，直通 |
| AAC-LC | 仅 WHIP 接收 | 媒体引擎额外注册；WHEP 发出时跳过 AAC 轨（浏览器兼容性） |

不做转码；源 codec 不在浏览器 offer 中时 WHEP 返回 415（不支持的媒体类型），而不是添加一个
浏览器无法接收的 track。

## ICE / NAT

```toml
[webrtc]
enabled = true
ice_servers = ["stun:stun.example.org:3478", "turn:turn.example.org:3478?transport=udp"]
ice_username = "${TURN_USER}"
ice_credential = "${TURN_PASS}"
ice_transport_policy = "all"   # all | relay
```

- 空 `ice_servers` 只收集 host candidate，适合同机/局域网；
- 公网/跨 NAT 至少配置 STUN，对称 NAT 需要 TURN；
- `relay` 强制走 TURN（调试/合规场景）；
- `turns:` 需要 TURN TLS 服务；
- 可选内置 UDP TURN 中继：设置 `turn_listen`（配合 `turn_username`/`turn_password`，可选
  `turn_public_addr`、`turn_realm`）后服务端自动通告 `turn:` 地址；`ice_username`/`ice_credential`
  需与这组凭据一致（`turn` feature，facade `webrtc` 默认开启）。

当前 WHIP/WHEP 的 answer 会带 gathered candidate；PATCH 支持后续 trickle。
PATCH 也支持携带完整 SDP offer 进行 ICE restart/renegotiation；响应为
`200 application/sdp`。

## Data Channel（SCTP/DCEP）

WHIP/WHEP 会话支持 WebRTC data channel（SDP 中的 `m=application ... UDP/DTLS/SCTP webrtc-datachannel`
段）。浏览器创建 data channel 后，offer 自动携带该段；服务端在 answer 中接受，并在通道打开后
通过 `SessionRegistry` 暴露事件。原有仅媒体 offer 的行为不受影响。

配置项（`WebRtcConfig::data_channels`，类型 `DataChannelConfig`）：

| 字段 | 默认 | 说明 |
|---|---|---|
| `enabled` | `true` | 为 `false` 时拒绝远程 data channel（立即关闭），也不创建服务端通道 |
| `max_channels_per_session` | `8` | 每会话最多接受的通道数（0 = 不限）；超限会关闭新通道并发出 Error 事件 |
| `max_message_bytes` | `65536` | 单条消息上限：入站超限丢弃并发出 `Error(DataChannelError)`（`kind=MessageTooLarge`），出站超限返回 `Error::Limit` |
| `send_buffer_limit` | `1048576` | 每个通道的 SCTP 发送缓冲上限（0 = 上游无上限）；超限时 `send_*` 等待、`try_send_*` 返回 `Error::Limit` |
| `event_queue_capacity` | `128` | 事件广播队列容量（慢消费者出现 Lagged 时跳过旧事件） |
| `server_channels` | 空 | 服务端创建的通道列表；仅当 offer 已包含 SCTP `m=application` 段时在 answer 前创建；支持 `negotiated` 固定 stream id |

```rust,ignore
use rtflow::webrtc::{
    WebRtcConfig, create_webrtc_router,
    data_channel::{DataChannelConfig, DataChannelEventKind},
};

let config = WebRtcConfig {
    data_channels: DataChannelConfig::default(),
    ..Default::default()
};
let handlers = create_webrtc_router(config, mounts);
let mut events = handlers.sessions.subscribe_data_channels();
tokio::spawn(async move {
    while let Ok(event) = events.recv().await {
        match event.kind {
            DataChannelEventKind::Open { .. } => {
                let _ = handlers.sessions
                    .send_data_channel_text(&event.session_id, &event.label, "ready")
                    .await;
            }
            DataChannelEventKind::Message(message) => {
                if let Some(text) = message.text() {
                    tracing::info!(%text, "data channel message");
                }
                let _ = handlers.sessions
                    .send_data_channel_binary(&event.session_id, &event.label, &[1, 2, 3])
                    .await;
            }
            DataChannelEventKind::Closed | DataChannelEventKind::Error(_) => {}
            _ => {}
        }
    }
});
```

- **发送前提**：目标通道必须处于 Open（等待 `Open` 事件后再发送；发送 API 对未打开/已关闭的通道
  返回错误）。
- **事件**：`DataChannelEventKind::{Open, Message, Closing, Closed, Error, BufferedAmountLow, BufferedAmountHigh}`，
  其中 `Error` 携带结构化 `DataChannelError { kind, message }`（`MessageTooLarge`/`ChannelLimit`/`ChannelCreate`/`Transport`/`Other`）。
  低/高水位事件由上游 `OnBufferedAmountLow/High` 触发，并携带当前 `outstanding_bytes`。
- **元数据与寻址**：`SessionRegistry::data_channels(session_id)` / `WebrtcSession::data_channels()`
  返回 `Vec<DataChannelInfo>`（`channel_id`、`label`、`protocol`、`ordered`、可靠性参数、`negotiated`、`state`）。
  标签在 WebRTC 中允许重复，`*_by_id` 系列用 `channel_id` 唯一寻址；`send_data_channel_text/binary` 保留按 label 便捷调用。
- **控制与背压**：`try_send_data_channel_text/binary[_by_id]` 非阻塞发送（缓冲满返回 `Error::Limit`）；
  `close_data_channel(session_id, channel_id)` 单通道关闭；`set_data_channel_buffered_amount_low/high_threshold`
  设置阈值；`data_channel_outstanding_bytes` 查询在途字节。
- **动态通道与协商**：`create_data_channel(session_id, DataChannelSpec)` 在已协商 SCTP 的会话上动态创建；
  `DataChannelSpec::with_negotiated(stream_id)` 创建 out-of-band 通道（对端也必须以相同 stream id 创建）。
  服务端配置的 `server_channels` 每会话只创建一次；初始 offer 没有 SCTP 段时无法在 answer 新增 application m-line，
  浏览器可发完整 SDP PATCH offer 重协商；Rust WHEP 客户端默认通过内部 bootstrap 流在初始 offer 预协商 SCTP，
  因此无需重协商即可动态创建通道。
- **校验**：`DataChannelSpec::validate()` 拒绝超过 65535 字节的 label/protocol 以及同时设置
  `max_retransmits` 与 `max_packet_life_time`；`DataChannelConfig::validate()` 检查 `server_channels` 重复 negotiated id
  与数量上限；`SessionRegistry::create_session` 在创建会话前校验配置并返回明确错误。
- **服务端创建通道**：`DataChannelSpec::new("control").with_protocol("...").unordered()` 等；
  浏览器必须先在 offer 中提供 SCTP `m=application` 段（即浏览器侧至少创建一个 data channel），
  否则 SDP answer 无法凭空新增 application m-line，服务端通道不会创建。
- **浏览器兼容**：Chrome/Firefox/Safari 在页面调用 `pc.createDataChannel` 后会在 offer 中带上
  `m=application`。PATCH 完整 SDP 重协商同样支持新增 data channel。
- **边界**：消息按上限拒绝而非分片；不提供跨会话广播。

### Rust WHEP 客户端

`rtflow::client::whep::{WhepClient, WhepClientOptions}` 同样支持 data channel。
本地通道必须在 WHEP offer 生成前通过选项配置：

```rust,ignore
use rtflow::client::whep::{
    WhepClient, WhepClientOptions, WhepDataChannelEventKind, WhepDataChannelSpec,
};

let mut options = WhepClientOptions::default();
options.data_channels = vec![WhepDataChannelSpec::new("control")
    .with_protocol("rtflow.control")
    .unordered()];
options.max_data_channel_message_bytes = 64 * 1024;
options.max_data_channels = 8;
let mut session = WhepClient::connect("http://127.0.0.1:8090/whep/live/cam", options).await?;

while let Some(event) = session.next_data_channel_event_timeout(Duration::from_secs(5)).await {
    match event.kind {
        WhepDataChannelEventKind::Open { .. } => {
            session.send_data_channel_text(&event.label, "hello").await?;
        }
        WhepDataChannelEventKind::Message(msg) => {
            tracing::info!(label = %event.label, text = ?msg.text(), "data channel message");
        }
        WhepDataChannelEventKind::Closing | WhepDataChannelEventKind::Closed => {}
        WhepDataChannelEventKind::Error(error) => {
            tracing::warn!(kind = ?error.kind, message = %error.message, "data channel error");
        }
        _ => {}
    }
}
session.close().await?;
```

- **选项**：`data_channels`（`Vec<WhepDataChannelSpec>`，字段 `label`/`protocol`/`ordered`/
  `max_retransmits`/`max_packet_life_time`/`negotiated`）在连接前建本地通道；
  `max_data_channel_message_bytes`（默认 65536）限制收发消息大小；`max_data_channels`（默认 8，0 = 不限）
  限制本地+远端通道总数；`data_channel_send_buffer_limit`（默认 1 MiB，0 = 上游无上限）
  启用发送背压；`accept_remote_data_channels`（默认 `true`）控制是否接收服务端创建的通道；
  `max_queued_data_channel_events`（默认 64）限制非生命周期事件队列长度；
  `pre_negotiate_data_channels`（默认 `true`）：`data_channels` 为空时在初始 offer 中加入内部 out-of-band
  bootstrap 流以预先协商 SCTP（不出现在事件/标签中）；关闭后初始 offer 不含 application m-line，
  之后 `create_data_channel()` 返回 `Unsupported`，需在连接前配置 `data_channels`。
- **校验**：`WhepClientOptions::validate()` 在 `connect` 前检查 spec（label/protocol 长度、可靠性参数冲突、
  重复 negotiated stream id）与本地通道数量上限；非法配置返回 `Error::InvalidConfig`。
- **事件队列与关闭**：`Open`/`Closing`/`Closed` 生命周期事件始终入队；消息/错误/缓冲事件超过容量时
  丢弃最旧的缓冲事件，并在下一次读取前产生 `WhepDataChannelEventKind::Lagged { skipped }`。
  队列空闲时 `next_data_channel_event()` 等待；显式关闭、PC Failed/Closed，或传输断开且所有通道关闭后，
  先排空剩余事件再返回 `None`。短暂 ICE 断连（重连/ICE restart 期间）不会销毁已注册通道。
  `next_data_channel_event_timeout()` 的 `None` 同时表示超时或结束，可用 `data_channel_stream_closed()` 区分。
- **会话方法**：`next_data_channel_event[_timeout]()`、`data_channel_stream_closed()`、
  `wait_data_channel_open(label, timeout)`、`data_channel_labels()`、`data_channels()`（元数据）、
  `send_data_channel_text/binary()` 与 `*_by_id`、`try_send_data_channel_text/binary[_by_id]`、
  `close_data_channel(channel_id)`、`set_data_channel_buffered_amount_low/high_threshold()`、
  `data_channel_outstanding_bytes()`、`create_data_channel(spec)`（默认由内部 bootstrap 预协商 SCTP；
  未预协商时返回 `Unsupported`）；连接后重协商用 `renegotiate()`，ICE restart 用 `restart_ice()`
  （均通过 WHEP PATCH 发送新 offer、等待候选并应用 answer，复用 Authorization/If-Match）。
- **事件类型**：`WhepDataChannelEvent` / `WhepDataChannelEventKind::{Open, Message, Closing, Closed, Error,
  BufferedAmountLow, BufferedAmountHigh, Lagged}`；`Error` 携带结构化 `WhepDataChannelError { kind, message }`
  （`MessageTooLarge`/`ChannelLimit`/`Transport`/`Other`）；消息类型 `WhepDataChannelMessage { is_string, data }`
  （`text()` 解码字符串）。
- **服务端创建的通道**在 `on_data_channel` 中自动注册并进入同一事件流（除非关闭 remote 接收或超限）；
  `Drop`/`close()` 会取消通道轮询并异步 DELETE 会话。
- **边界**：连接后的 SDP 重协商和 ICE restart 通过 `renegotiate()` / `restart_ice()` 提供；但 SCTP 必须在
  初始 offer 协商（默认由内部 bootstrap 完成），不支持在初始协商之后新增 SCTP/data channel。
  `pre_negotiate_data_channels=false` 且未配置 `data_channels` 时 `create_data_channel()` 返回 `Unsupported`；
  浏览器侧仍可通过完整 SDP PATCH offer 重协商新增 data channel。

## 延迟

端到端延迟由 VENC、服务端转发、网络、浏览器 jitter buffer 和解码/显示组成。
本机 x86 基准（**release 构建**，640×360/720p/1080p@30，H.264，视频-only，
Live 源含软件 x264 编码；120 帧分位）：

| 分辨率 | p50 | p95 |
|---|---:|---:|
| 640×360 | 43–44 ms | 78–110 ms |
| 1280×720 | 36–49 ms | 85–98 ms |
| 1920×1080（4 线程 x264） | 44–53 ms | 86–125 ms |

- 之前 debug 构建的 1080p p95 183–238 ms 是未优化二进制开销，不代表服务端能力；
- 媒体/延迟测试必须用 `cargo build --release`（或生产二进制）；
- 服务端 ingest→packetize→SRTP 通常 **<10 ms**；
- localhost 结果不含 HI3516 硬件 VENC 和真实网络；板上仍需 HIL；
- 1080p release 本机 p95 已进入 <150 ms，但板端 100 ms 仍需硬件 VENC。

目标：

- LAN、Chrome、720p30：**p95 < 150 ms**，争取 100 ms；
- 需要 `zerolatency`、无 B 帧、GOP 0.5–1 s、host ICE、客户端低 jitter buffer；
- WHEP 默认不回放缓存旧帧，先请求 IDR；`HI_IPC_WHEP_STARTUP_MS` 可按需启用关键帧对齐的回放窗口，不会回放整段缓存；
- 视频-only 比带音频更容易压低延迟；A/V 同步会增加视频侧等待。

## 已验证项

- Chromium 143 通过 WHEP 播放 H.264（含音轨时也正常）；控制台“预览 WebRTC”可播放；
- 2026-12-24 通过 Playwright 无头 Chromium 与 Firefox 对本地 WHEP 服务完成 data channel 端到端验证：
  浏览器创建通道文本往返与二进制回显、服务端创建通道文本往返均通过；
- 2026-12-24 通过 Playwright 无头 Chromium 与 Firefox 完成 VP8 媒体播放（320×240）与浏览器侧 WHEP PATCH
  ICE restart 验证：新 ICE ufrag 生效，PATCH 后视频帧继续到达；
- 带 `stun:stun.l.google.com:19302` 时 answer 同时包含 host 和 `typ srflx` candidate；
- PATCH 完整 SDP offer 可完成 ICE restart/renegotiation；
- WHEP 侧监听浏览器 PLI/FIR，并转发为源端 IDR 请求（丢包恢复）；
- WHEP 声明并处理 NACK/PLI/FIR，最近 256 个 RTP 包缓存用于重传；
- WHEP 每秒发送 RTCP Sender Report（NTP/RTP 映射、packet/octet 计数），用于 A/V 同步与浏览器统计；
- 本机基准方法：Python 实时生成 640×360 原始帧，帧顶栏编码毫秒值，x264
  `zerolatency` 编码后 RTMP 推流；Chromium WHEP 播放，canvas 解码每帧毫秒值并与
  本地时钟相减，取 120 帧分位。该结果包含源生成/x264/RTMP/服务端/WebRTC/浏览器，
  不含 HI3516 硬件 VENC 与真实网络。

## 指标

`/metrics` 暴露：

- `rtflow_webrtc_sessions_total`
- `rtflow_webrtc_sessions_active`
- `rtflow_webrtc_data_channels_active`
- `rtflow_webrtc_data_channel_messages_sent_total` / `rtflow_webrtc_data_channel_bytes_sent_total`
- `rtflow_webrtc_data_channel_messages_received_total` / `rtflow_webrtc_data_channel_bytes_received_total`
- `rtflow_webrtc_data_channel_messages_dropped_total` / `rtflow_webrtc_data_channel_errors_total`

会话创建/回收时更新；data channel 指标在通道注册/移除、消息收发、超限丢弃与错误事件时更新。

## 低内存/嵌入式

- 延迟/吞吐测试务必用 release 构建；debug 二进制的媒体路径开销会显著抬高 p95；
- 默认 `server-bundle` 不包含 WebRTC（`cargo check --no-default-features
  --features server-bundle` 通过）；启用后新增 `webrtc`/DTLS/SRTP 依赖；
- 每个会话有独立 PeerConnection/ICE socket，建议按内存设置 `max_sessions`；
- 可用上限：`max_sessions`、`max_sessions_per_mount`、`max_tracks`、`max_frame_bytes`、
  `max_ice_candidates`、`session_timeout`、`session_max_lifetime`；
- 本机实测（RTMP/HLS 基线约 46 MB）：第 1 路 640×360 WHEP +约 3 MB，
  4 路累计约 +3.5 MB（分配器复用，约 1 MB/路增量）；45 MB 高水位主要是
  RTMP/HLS 缓冲，不应全部算成 WebRTC 会话开销；
- 4 路 WHEP 服务端增量可控制在约 4 MB 内，满足 ≤3 MB/会话的初始目标；
  嵌入式预算仍应按目标板实测；
- 媒体引擎默认注册上述视频/音频 codec，不提供按 codec 关闭的配置开关；低内存按会话数预算；
- 具体 RSS 以目标板实测为准；本机不提供嵌入式内存承诺。

## Rust WHEP 客户端

除浏览器外，`rtflow::client::whep::WhepClient`（`rtflow-rtsp-client` 的 `webrtc`
feature，随 `rtflow/webrtc` 开启）可以直接收流：

```rust,ignore
let mut session = WhepClient::connect(
    "http://127.0.0.1:8090/whep/live/cam",
    WhepClientOptions::default(),
)
.await?;
while let Some(unit) = session.next().await? {
    // unit: AccessUnit（H.264/H.265/VP8/VP9/AV1，或 Opus/G.711/AAC）
}
session.close().await?; // DELETE 会话 URL
```

`next_timeout()` 提供带超时的取帧；`WhepClientOptions` 可配置 ICE servers、TURN
transport policy、连接/请求超时与 `max_queued_units`。实测（1080p30，LAN）首帧
0.5 s 左右、首关键帧受编码器 GOP 限制；总线路径见
[2026-12-performance.md](../audits/2026-12-performance.md)。

## 浏览器要求

- `getUserMedia`（WHIP 发布）要求 HTTPS 或 `localhost`；
- 浏览器必须支持源 codec；Chrome 对 H.264/Opus 最稳；
- 播放端可设置 `RTCRtpReceiver.playoutDelayHint` / `jitterBufferTarget`（控制台播放器已设置 0）降低缓冲，但浏览器可能忽略；
- 当前 WebRTC 仍标记为实验性，生产前按目标浏览器做互操作验证。

## 限制

- 不做 SFU/多人会议或转码；simulcast 支持见 [webrtc-matrix.md](../architecture/webrtc-matrix.md)（WHIP 多 SSRC 摄入与 WHEP 按层发送）；
- 不自带 STUN 服务；内置 UDP TURN 中继为可选功能（`turn` feature / `[webrtc] turn_listen`）；
- 拥塞控制（TWCC/REMB 决策）、TURN relay 实测仍在完善中。
