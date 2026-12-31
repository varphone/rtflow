# RTSP 服务端能力与兼容矩阵

本文是 RTSP 服务端（`crates/rtflow-rtsp-server`，经 `rtflow::server` 暴露）在 1.0 的
能力口径清单：方法/状态码、传输、SDP、码流、feature 组合与资源上限。客户端见
[rtsp-client-matrix.md](rtsp-client-matrix.md)。

## 1. 方法与状态码

| 方法 | 成功 | 主要错误 | 说明 |
|---|---|---|---|
| OPTIONS | 200 | 400/401 | 任意 URI（含 `*`）；返回 `Public` |
| DESCRIBE | 200 + SDP | 404/406/503 | 绝对 `Content-Base`；IPv4/IPv6 `c=` 与 multicast；`Accept` 不含 SDP 时 406 |
| ANNOUNCE | 200 | 400/405/409/415/453/455 | 校验 SDP 与 mount 描述一致；`dynamic_publishers` 开启时可为未知路径创建 Publisher mount；支持 `a=crypto` |
| SETUP | 200 + Session/Transport | 404/453/454/455/459/461 | UDP、TCP interleaved、`rtcp-mux`、multicast、`RTP/SAVP`；`mode=play/record` 与 mount 类型不匹配 → 461；响应回显连续的 `server_port=RTP-RTCP`（RTCP=RTP+1）、播放方向的 `ssrc=<8 位十六进制>` 与带引号的 `mode="play"`（与 C 版/海康一致） |
| PLAY | 200 + RTP-Info | 454/455/457/551 | `Range: npt=`；`Range: clock=`（ISO 8601，需 `ServerUptime`/`Unix`/`Absolute` 时间轴，`Relative` 直播 457）；Scale/Speed 仅 1.0，其他 551 |
| PAUSE | 200 | 454/455 | 保留 NPT 游标 |
| RECORD | 200 | 409/454/455 | 必须先 ANNOUNCE；发布者认领与接收任务 |
| TEARDOWN | 200 | 454 | 释放全部会话资源并关闭连接 |
| GET_PARAMETER | 200 | 454 | 保活；允许无 Session 的能力查询 |
| SET_PARAMETER | 200 | 400 | 接受并忽略参数（未知方法仍 501） |
| 未知方法 | 501 | — | `Method::Unsupported` |
| `Require`/`Proxy-Require` | — | 551 + `Unsupported` | RFC 2326 §12.32 |

通用错误：非法 CSeq/消息 400（畸形请求行同样回 400 后关闭连接，不再静默断连）、鉴权失败 401/403、会话不匹配 454、状态不允许 455、
不支持的传输 461、非法 Range 457、聚合操作 459、带宽/轨道上限 453。

版本与响应头：

- 请求行不是 `RTSP/1.0` 时返回 **505 RTSP Version Not Supported**（RFC 2326 §12.36）。
- 所有响应统一带 `Date`（RFC 1123，**UTC**：板上系统时钟是本地时间，见 `ServerConfig::utc_offset_secs`）与 `Server: rtflow/<version>`（RFC 2326 §12.18）；
  调用方已设置时不覆盖。
- `Session` 响应头带 `timeout=`；`RTP-Info` 含 `url`/`seq`/`rtptime`。

## 2. 传输与安全

| Transport | 状态 | 备注 |
|---|---|---|
| `RTP/AVP;unicast;client_port=a-b` | 支持 | UDP 独立 RTP/RTCP；发布方向服务端回 RR |
| `RTP/AVP;unicast;client_port=a;rtcp-mux` | 支持 | 单端口，RTP/RTCP 按 PT 192..=223 分流；发布方向同样回 RR |
| `RTP/AVP/TCP;interleaved=a-b` | 支持 | TCP interleaved |
| `RTP/AVP/TCP;interleaved=a;rtcp-mux` | 支持 | 单 channel |
| `RTP/AVP;multicast` | 支持（IPv4） | SDP `c=` + `m=` 端口；mount 级共享 sender |
| `RTP/SAVP;unicast` + `a=crypto` | 支持 | AES_128_CM_HMAC_SHA1_80；SRTP + SRTCP；发布端 SRTCP RR/SR |
| `RTP/SAVP/TCP` | 支持 | TCP interleaved 上的 SRTP/SRTCP |
| 组播 + `RTP/SAVP` | 支持 | 组播 SRTP，客户端解密 |
| RTSPS | 支持 | TLS（`tls` feature） |

省略 `unicast`/`multicast` 的 Transport 按 unicast 处理（兼容部分客户端）；
单端口但不带 `rtcp-mux` → 461；interleaved 通道冲突 → 461。

RTSP over HTTP 隧道不支持：该映射没有 RFC 标准，常见实现是 QuickTime 风格双连接
（GET 响应流 + POST 请求流，带 `x-sessioncookie` / `application/x-rtsp-tunnelled`）
或等价的长连接流式 HTTP 适配，需要额外的流式请求体端点与客户端隧道传输，且不同
客户端/NVR 行为不统一。需要穿防火墙时建议用 RTSPS（TLS）或 TCP interleaved 经
L4 反向代理透传；浏览器/公网分发用 WHEP、HLS/LL-HLS 或 HTTP-FLV。

## 3. SDP

服务端生成的 SDP 覆盖：`v/o/s/t/m`、`c=`（IPv4/IPv6/组播 TTL）、`a=control`
（会话级与媒体级）、`a=rtpmap`、`a=fmtp`（含 RTX `apt`）、`a=crypto`（RFC 4568）、
`a=rtcp`（RFC 3605）、`a=framerate`、`a=x-dimensions`（`<w>,<h>`：海康 NVR 与 C 版读它；
JPEG/H.263 另带 `a=framesize`）、`b=AS`、方向属性（`a=recvonly` 等）。

解析侧（客户端/代理入口）额外接受 `a=rtcp-mux`（RFC 5761）、`a=x-dimensions`、`a=source-filter`
（RFC 4570）、`a=ssrc`（RFC 5576）、`a=setup`（RFC 4145），见
`rtflow_rtsp::sdp::parse_with_extras`。

## 4. 码流矩阵

| Codec | RTP 打包 | SDP 名称 | 容器/输出 |
|---|---|---|---|
| H.264 | RFC 6184（FU-A/STAP-A） | `H264/90000` | RTSP/FLV/HLS/MP4/TS |
| H.265 | RFC 7798（FU/AP） | `H265/90000` | RTSP/FLV/HLS/MP4/TS |
| VP8 | RFC 7741 | `VP8/90000` | RTSP |
| VP9 | draft-ietf-payload-vp9 | `VP9/90000` | RTSP |
| AAC | RFC 3640（AU-header） | `MPEG4-GENERIC` | RTSP/FLV/HLS/MP4/TS |
| G.711 A/μ | RFC 3551 | `PCMA`/`PCMU` | RTSP/FLV/TS（HLS fMP4 不支持，见 protocol-codec-matrix） |
| Opus | RFC 7587 透传 | `opus/48000/2` | RTSP/HLS |
| MP3 | RFC 2250/5219（MPA） | `MPA/90000`、PT 14 | RTSP |
| G.726 16/24/32/40 | RFC 3551 | `G726-xx/8000` | RTSP |
| AV1 | draft-ietf-payload-av1 | `AV1/90000` | RTSP |
| JPEG | RFC 2435 | `JPEG/90000` | RTSP |
| H.263 | RFC 2190 mode A（出口）/ RFC 4629（入口） | `H263/90000`、PT 34 | RTSP |
| MPEG-4 Part 2 | RFC 3016 | `MP4V-ES/90000` | RTSP |

明确不支持：MPEG-2 Audio（MP3 除外）、RTSP 2.0（RFC 7826）。
JPEG 解包仅返回熵编码扫描数据（不重建 DQT/DHT/SOF/SOS）；
AV1/JPEG/H.263/MPEG-4 Part 2 提供基础打包/解包与 SDP 映射，未做 profile/level
级 fmtp 校验与浏览器/ffmpeg 互操作矩阵。

## 5. Feature 组合

| Feature | 内容 | 是否在 `full` |
|---|---|---|
| `full` | TLS、MP4/MKV、client/server、file-storage、metrics、HTTP/HTTP-FLV/HLS/WS-FLV、logging、media-protocols（dash/rtmp/srt/webrtc）、onvif-discovery | 是（默认） |
| `srtp` | RTSP `RTP/SAVP` + a=crypto | 否，显式启用 |
| `multicast` | RTSP 组播发布/接收 | 否，显式启用 |
| `test-source` | `rtflow::source::SyntheticSource` | 否，显式启用 |
| `admin` | 独立管理控制台（登录/直播/点播/状态，`rtflow::admin`） | 否，显式启用 |
| `dash` / `rtmp` / `srt` / `webrtc` | 对应协议；`media-protocols` 一次启用四者 | 是（经 `media-protocols`） |
| `server-bundle` | protocol-gateway + rtsp-client/server + TLS + metrics + HTTP-FLV/HLS/WS-FLV + RTMP + SRT（嵌入式组合） | 否（feature 组合） |

## 6. 资源上限与实测

默认 `ServerConfig`：header 16 KiB、body 256 KiB、256 会话、16 track/会话、
interleaved 64 KiB、消费者队列 256 帧、启动缓存 4 MiB/track（mount 总计 16 MiB）、
UDP 接收缓冲 4 MiB/socket（rtcp-mux 与普通路径一致）、启动回放开启
（`startup_replay = true`，窗口 `startup_window = 500ms`）。
`ServerConfigBuilder::low_latency()` / `[rtsp] startup_replay = false` 关闭
启动回放以换取最低起播延时（见 docs/audits/2026-12-rtsp-latency.md）。

当前不默认引入“先等短视频窗口看是否有响应 PLI/FIR 的新 IDR，再回退缓存回放”的混合
启动策略：源是否响应关键帧请求没有挂载点能力标记，固定等待窗口会让不响应源的默认
6.9 ms 缓存启动变慢；立即回放并抢占则会给 RTP 时间线/音视频同步/去重带来额外状态。
需要“缓存快启且尽量贴近 live”时，可显式配置 `startup_replay = false`（配合会响应
关键帧请求的源），或后续以 opt-in 配置实现等待回退策略。

`ServerConfig::embedded`：UDP 256 KiB、32 会话、8 track/会话、64 帧队列、
启动缓存 512 KiB/mount。

实测（Linux x86_64，release，UDP，4 会话 × 2 track，30fps 16 KiB 视频）：

| 配置 | 基线 VmRSS | 稳态 VmRSS | Δ（4 会话） |
|---|---|---|---|
| `embedded`（queue 64） | 4.3 MiB | 7.9–8.2 MiB | 3.5–3.8 MiB |
| 默认（queue 128） | 4.3 MiB | 8.2–8.4 MiB | 3.9–4.1 MiB |

均低于 24 MiB 目标（不含内核 socket 缓冲）。包化路径实测 **0.29 次分配/RTP 包**
（20 KB H.264 分片：整帧单缓冲切片 + 复用 `encode_into` 缓冲），预算 ≤1。

2026-12 实测追加（1080p30 H.264 相机，LAN，release 服务端）：拉流代理 + WHEP
分发时，4 路观众 4.65% 单核、30.5 MB RSS，服务端零丢包；单路约 1.65% / 24.2 MB。

## 7. 真实工具互操作（2026-11 实测）

| codec | ffmpeg 推流 → rtflow → ffmpeg 拉流 | GStreamer 拉流 | 备注 |
|---|---|---|---|
| MPEG-4 Part 2 | **通过** | 通过（rtpmp4vdepay/avdec_mpeg4） | 首帧关键帧识别已修正 |
| JPEG | **通过**（RTP/JPEG Q=80、块尺寸与分片偏移修正后） | 通过（rtpjpegdepay/jpegdec） | ffmpeg/GStreamer 均通过 |
| H.263 | **通过**（H263-2000 推流，H263/PT34 拉流） | **通过**（rtph263depay/avdec_h263） | 出口 RFC 2190 mode A（4 字节头），入口同时兼容 RFC 4629；分片往返回归已补 |
| AV1 | **通过**（FFmpeg master/8.x，`-strict -2`） | 不可测：GStreamer 1.24 无 `rtpav1pay/depay` | AV1 RTP v1.0 聚合/OBU 重组已实现 |
| H.264/AAC | 既有测试通过 | 既有测试通过 | — |

VLC 3.0（snap）可以连接并订阅 rtflow 的 RTSP mount，但在 `-I dummy` 无显示环境下
H.264 解码出现 `buffer deadlock prevented`，未作为自动化断言。AV1 互操作使用
FFmpeg master（2026-11）验证：`FFMPEG=~/.local/opt/ffmpeg/ffmpeg cargo test --test
interop ffmpeg_round_trips_av1`；系统 FFmpeg 6.1 无该能力时自动跳过。

## 8. 已知边界（2026-12）

| 项 | 现状 |
|---|---|
| RTSP 2.0（RFC 7826） | 不支持；非 1.0 请求行回 505 |
| `Range: smpte`/`smpte-30-drop`/`smpte-25` | 不支持（编辑场景；只支持 npt/clock） |
| `SET_PARAMETER` 未知参数 | 返回 200 并忽略（RFC 建议 451；为 keep-alive 兼容保留） |
| AV1/JPEG/H.263/MPEG-4 的 fmtp/profile 校验 | fmtp 透传，未做 profile/level 校验 |
| 服务端发起 REDIRECT | 不发；客户端可跟随 3xx |
| 组播 SRTP 的 SRTCP 报告 | 客户端发送 SRTCP RR（组 RTCP 端口） |

## 9. 验证入口

```bash
cargo test --workspace --all-targets          # 全量（含 conformance 套件）
cargo test -p rtflow --test rtsp               # 协议/会话/传输/鉴权用例
cargo test -p rtflow --features test-source --test rtsp
cargo test -p rtflow --test alloc              # 分配预算
cargo test -p rtflow --test system soak -- --ignored   # RTSP_SOAK_SECONDS=120
cargo +nightly fuzz run rtsp_message -- -max_total_time=10
```