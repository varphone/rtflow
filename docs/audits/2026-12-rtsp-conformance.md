# RTSP 服务端/客户端一致性审核（RFC 2326 + 事实标准）

> 顶部 §1 总评表与 §3.x 的部分条目是修复前快照，已被正文「修复状态」与
> architecture/rtsp-server-matrix.md、rtsp-client-matrix.md 取代；以矩阵为准。

- 日期：2026-12
- 范围：`rtflow-rtsp`（消息/SDP/Transport/Range/鉴权）、`rtflow-rtsp-server`（会话层）、`rtflow-rtsp-client`（播放/发布）、`rtflow-rtcp`/`rtflow-rtp` 的相关面
- 方法：逐条对照 RFC 2326 方法/头/状态码/Transport/Range/Session/RTP-Info 与 RFC 4566/4568/3605/3550/6184/7798/3640/3551/7587；再用事实标准（VLC/ffmpeg/GStreamer/ONVIF Profile S 的请求形态）核对；只读代码 + 既有测试 + 本仓库互操作用例
- 结论：核心协议面完整，问题集中在**客户端兼容性**与少量 RFC 细节；没有发现会导致主流客户端无法工作的缺陷

## 1. 总评

| 维度 | 状态 |
|---|---|
| 方法/状态码 | 完整（OPTIONS/DESCRIBE/ANNOUNCE/SETUP/PLAY/PAUSE/RECORD/TEARDOWN/GET_PARAMETER/SET_PARAMETER；未知方法 501） |
| 传输 | 完整（UDP 双端口、`rtcp-mux`、TCP interleaved、multicast、`RTP/SAVP`、RTSPS、IPv6） |
| 会话 | 完整（`Session;timeout`、超时回收、454/455 状态机、TEARDOWN 关连接） |
| Range | `npt` 与 `clock`（本轮补齐），缺 `smpte` 族 |
| 鉴权 | Basic + Digest MD5/SHA-256、qop=auth、nonce TTL 与重放计数；缺 `stale`/`opaque` |
| SDP | 核心属性完整（`control`/`fmtp`/`rtpmap`/`crypto`/`rtcp`/`framerate`/`b=AS`/direction、`c=` IPv6+TTL）；缺 `rtcp-mux` 解析、`source-filter`、`ssrc`、`setup` |
| RTP/RTCP | SR/RR/SDES/BYE/XR/NACK/PLI/FIR/REMB、RTX、SRTP；服务端 NACK 重传；**客户端不发 NACK** |
| 事实标准 | ffmpeg/GStreamer 互操作用例全绿；VLC 可连接；ONVIF 媒体路径可用（PTZ 的 SET_PARAMETER 不实现，非媒体面） |

## 2. 发现（按严重性）

### 中

1. **客户端不解析 URL 里的 userinfo**：`rtsp://user:pass@host/path` 不会转成 `Credentials`，必须另行传入，否则 401（实测：直接用该 URL 连接相机失败，显式传凭据成功）。事实标准里 ffmpeg/VLC 都接受带凭据的 URL。修复：`RtspClient::connect` 从 URL 取 `username()/password()` 作为默认凭据并剥离 userinfo（小）。
2. **客户端不发送 RTCP NACK**：接收侧只有 RR/PLI 反馈，丢包后不请求重传，只能等下一个关键帧。`rtflow-rtcp` 已有 NACK 编解码与服务端重传缓存，缺的是客户端发送侧（中）。
3. **服务端 `Transport` 强制要求显式 `unicast`/`multicast`**：缺失时直接 461（`rtflow-rtsp/src/transport/mod.rs:206`）。部分事实标准客户端会省略 `unicast`；建议缺省按 unicast 处理（小）。
4. **Digest 挑战缺 `stale=true` 与 `opaque`**（`rtflow-rtsp-server/src/session/helpers/authz.rs:96` 只发 realm/nonce/algorithm/qop）：长会话 nonce 过期后返回的 401 与「密码错误」无法区分，部分客户端会放弃而不是重试（小）。
5. **不支持 `505 RTSP Version Not Supported`**：解析器只接受 `RTSP/1.0`（`rtflow-rtsp/src/message.rs:148,160`），RTSP/2.0 请求会得到 400 或连接关闭；RFC 2326 §12.36 要求 505（小）。

### 低

6. 响应缺 `Date`/`Server` 头（RFC 2326 §12.18 `Date` SHOULD）。
7. SDP 只编码不解析 `a=rtcp-mux`；不支持 `a=source-filter`（RFC 4570，SSM 组播）、`a=ssrc`（RFC 5576）、`a=setup`（RFC 4145）。
8. `Transport` 未解析 `layers`/`append`/`ssrc` 参数（RFC 2326 §12.39；`append` 只影响 RECORD 追加）。
9. `Range` 不支持 `smpte`/`smpte-30-drop`/`smpte-25`（§12.24，编辑场景）。
10. `SET_PARAMETER` 一律 200（RFC 对未知参数要求 451）；保留现状对 keep-alive 更宽容，建议在矩阵文档里明确为有意行为。
11. 服务端不发 `REDIRECT`（客户端能跟随 3xx）；`SETUP` 缺 `Transport` 返回 461 而非 400。
12. 客户端不支持 `Range: clock=`（服务端已支持）；不发送 RTCP BYE（只发 RR）。
13. `Public` 头固定列出 ANNOUNCE/RECORD，即使发布路径被禁用（仅信息性）。

## 3. 已符合项（抽查依据）

- **方法/状态码**：未知方法 501；`Require`/`Proxy-Require` 551 + `Unsupported`；`OPTIONS` 返回 `Public`；`DESCRIBE` 支持 `Accept` 协商（非 SDP → 406）与绝对 `Content-Base`。
- **CSeq**：缺失/非法 → 400；响应回显；非 OPTIONS 请求统一鉴权。
- **会话**：`Session: id;timeout=N` 回显、超时回收、454/455 状态机、TEARDOWN 释放并关连接。
- **Transport**：unicast 双端口/单端口 `rtcp-mux`、interleaved 通道校验（冲突 461）、multicast（`destination`/`source`/`ttl`/`port`）、`mode=play|record` 与 mount 类型匹配、`RTP/SAVP`。
- **Range**：`npt=`（含 `now-`、反向区间 457、直播 457、VOD seek）；`clock=`（ISO 8601，绝对时间轴映射，本轮补齐）。
- **RTP-Info**：`url=…;seq=…;rtptime=…`，多轨。
- **鉴权**：Digest MD5/SHA-256、qop=auth（nc/cnonce）、nonce TTL 与重放计数、Basic 常量时间比较、per-path 角色。
- **SDP**：`v/o/s/t/m`、`c=`（IPv4/IPv6/组播 TTL）、`a=control`（含会话级解析与相对 URL）、`a=rtpmap`/`a=fmtp`（含 RTX `apt`）、`a=crypto`（RFC 4568）、`a=rtcp`（RFC 3605）、`a=framerate`、`b=AS`、方向属性。
- **RTP/RTCP**：SR/RR/SDES(CNAME)/BYE/XR、NACK/PLI/FIR/REMB 编解码，服务端 NACK 重传缓存、RTX 拆包、SR 驱动的 A/V 同步。
- **客户端**：OPTIONS→DESCRIBE→SETUP→PLAY、Digest 重试、461→TCP 回退、REDIRECT 跟随（同源策略）、keep-alive（GET_PARAMETER→OPTIONS 降级、按 `timeout/2` 自适应、失败退避）、jitter buffer、VOD Range/Scale/Speed、发布（ANNOUNCE/RECORD，含 `mode=record` 与 SRTP）。

## 3.1 修复状态（2026-12，按本报告优先级）

| 项 | 状态 |
|---|---|
| 客户端 URL userinfo | 已修：`RtspClient::connect/connect_with_description/connect_reconnecting/options` 从 URL 提取凭据并剥离 userinfo（显式凭据优先） |
| 服务端缺省 unicast | 已修：`Transport` 未写 unicast/multicast 时按 unicast 处理 |
| Digest `stale=true` | 已修：`NonceStatus`（Valid/Expired/Invalid）+ `verify_digest_managed_status`，挑战按需附 `stale=true` |
| **Digest nonce 校验缺失**（审核新增发现） | 已修：服务端 Digest 改用 `verify_digest_managed_status`，nonce TTL/签名/重放计数现在生效 |
| 505 版本响应 | 已修：`message::peek_version` + 会话层对非 `RTSP/1.0` 首行回 505 |
| 客户端 NACK | 已修：`NackTracker` 定时驱动（缺口后 15ms 首发、30ms 重试、3 次上限、流重启不误报）+ `encode_nack`，接入 UDP（mux/非 mux）与 interleaved；端到端丢包用例验证 NACK 序列号与重传恢复 |
| `Date`/`Server` 响应头 | 已修：`encode_response` 统一补 RFC 1123 `Date` 与 `Server: rtflow/<version>`（调用方已设置时不覆盖） |
| SDP `rtcp-mux`/`source-filter`/`ssrc`/`setup` | 已修：`sdp::parse_with_extras` 解析这四类属性（`SdpExtras`，含 `rtcp_mux_for`/`ssrc_for` 辅助），畸形条目跳过而不拒绝整条流；客户端改用解析结果判断 `rtcp-mux`（不再文本嗅探），并用 `a=ssrc` 预锚定发送端 SSRC（首个包前即可拒绝杂包；SDP 与实际不符时 2 秒宽限后自适应并告警）。`Range: smpte` 仍未做（编辑场景） |
## 3.2 实测记录：关键帧请求（2026-12）

- 链路验证：WHEP 观众加入 → `mount.request_keyframe` → 代理转发 → 客户端发出 RTCP PLI（日志确认，`ssrc` 为相机实际媒体 SSRC）。
- 本轮把客户端改为**同时发 PLI 与 FIR**（RFC 4585 / RFC 5104，FIR 序号递增）。
- 被测设备（192.168.5.136，1080p H.264，GOP=1s）**不响应 PLI/FIR**：首关键帧仍为 1.2–1.5 s，约等于「建连 0.5 s + 一个 GOP 1 s」，与未加转发时一致。
- 结论：转发逻辑正确且对支持按需 IDR 的编码器有效（本地 `rtflow-source` 已消费该请求），但本设备无法体现收益；要进一步降低首帧只能缩短相机 GOP 或换支持 FIR 的设备。
## 4. 建议优先级

| 项 | 收益 | 工作量 |
|---|---|---|
| 客户端 URL userinfo | 高（直接决定能否用一行 URL 拉流） | 小 |
| 服务端缺省 unicast | 中（兼容省略该参数的客户端） | 小 |
| Digest `stale=true` | 中（长会话认证续期） | 小 |
| 505 版本响应 | 中（RTSP/2.0 客户端得到正确错误） | 小 |
| 客户端 NACK | 中（弱网丢包恢复） | 中 |
| `Date`/`Server` 头、SDP `rtcp-mux`/`source-filter`/`ssrc`、Transport `append`/`layers`/`ssrc`、`smpte` Range | 低 | 小 |

## 5. 验证入口

```bash
cargo test --workspace --all-targets
cargo test -p rtflow --test rtsp          # 协议/会话/传输/鉴权用例（含 conformance.rs）
cargo test -p rtflow --test interop -- --ignored   # ffmpeg/GStreamer 互操作
cargo test -p rtflow --test client        # 客户端回退/重连/鉴权用例
```

已有的 `docs/architecture/rtsp-server-matrix.md` 是能力口径清单；本报告只记录与 RFC/事实标准的**偏差**，不重复矩阵。