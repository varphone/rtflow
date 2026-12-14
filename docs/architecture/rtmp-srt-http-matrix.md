# RTMP / SRT / HTTP 输出能力矩阵（0.7）

本文是 rtflow-rtmp、rtflow-srt 与 HTTP 系输出（HLS/DASH/HTTP-FLV/WS-FLV）在 0.7 的能力口径清单，来源为 2026-12 全面审核（docs/audits/2026-12-full-protocol-performance-audit.md）。RTSP 见 rtsp-server-matrix.md / rtsp-client-matrix.md，WebRTC 见 webrtc-matrix.md。

## 1. RTMP（rtflow-rtmp，仅服务端）

- 方向：publish 与 play 均完整；无 RTMP client（仅测试用握手）。
- 握手：简单握手；无 digest、无 RTMPS/TLS。
- Chunk：fmt0-3、扩展时间戳、SetChunkSize 完整；Abort/Aggregate/UserControl 被忽略。
- 命令：connect/createStream/publish/play/deleteStream/releaseStream/getStreamLength（恒为 null）；pause/seek/receiveVideo/receiveAudio 被忽略；无 Connected 状态守卫。
- 编解码（发布入）：H.264、H.265（legacy+enhanced）、VP9/AV1（enhanced，解析有单测无端到端）、AAC。G.711/MP3/Opus/VP8 发布被静默丢弃。
- 编解码（播放出）：H.264、AAC、G.711；H.265 仅 legacy；VP9/AV1 播放构造为空（丢帧）。播放元数据硬编码声称 AVC。
- 鉴权：token（同步/异步）publish/play 齐备。
- 限流：连接数、握手 10s、空闲 30s、chunk 上限、reassembly 预算、drop streak 90；AMF 解码深度上限 32（2026-12 F2）。

## 2. SRT（rtflow-srt，MPEG-TS 载荷）

- 角色：listener（接入）、caller（拉流，返回原始 TS）、sender（推流）；无 rendezvous（设计内不支持，文档如实）。
- 握手：HSv5（含 cookie TTL 30s）；leaf 结论的 socket-id 校验薄弱（backlog）。
- 传输控制：TSBPD（默认时延 120ms，协商取大）、ACK/NAK、DROPREQ、TLPKTDROP、流控窗口；listener 侧 NAK 不去重、尾丢包不可见（backlog）。
- 加密：HaiCrypt AES-CTR 128/192/256，PBKDF2-SHA256 2048 轮，KMREQ/KMRSP 与密钥刷新；enforced_encryption 可强制。
- 鉴权：allowed_stream_ids 白名单（空为开放）+ PublishAuthenticator 回调。
- 载荷：仅 MPEG-TS；PMT 识别 H.264/H.265/AAC，ADTS AAC 在 TS 内拆帧；无 RTP/Opus/G.711/VP9/AV1。
- 统计：listener 有连接级统计句柄；caller 统计中重传计数硬编码 0。
- 重连：库内无；rtflow-server 监督层以 1-30s 退避包裹 pull/push。同址重连覆盖泄漏为已知 backlog。

## 3. HLS（rtflow-hls）

- 经典 live：fMP4 输出，1s 分片、窗口 3 段；轨道过滤为 MSE 可播集（H.264/H.265/AAC，G.711 被跳过并打日志）；热重配（分辨率/fmtp 变化）时换 init 段、清窗口、EXT-X-MAP 带代数查询串；空播放列表等待 2s。
- LL-HLS：parts + preload，阻塞重载走 Notify（无轮询）；同样有热重配换 init。
- 注册表 live（HlsLiveManager，rtflow-server 的 /hls/*）：TS 优先、fMP4 回退，与经典路径不同源；无热重配（backlog B8）。
- VOD（manager）：按录制指纹缓存版本，TS 优先；live=false 的经典 VOD 承诺未实现（诚实回 501）。

## 4. DASH（rtflow-dash）

- live：每轨独立 segmenter 与 segment ring，动态 MPD；LL-DASH 为 CMAF chunk + chunked 传输。
- VOD：静态 MPD + 按指纹的 spawn_blocking 生成。
- 边界：无可播轨道过滤（G.711 可能被封入 fMP4，待实测）；无热重配（backlog B8）。

## 5. HTTP-FLV / WS-FLV（rtflow-http-flv）

- 仅播放；H.264/H.265/AAC/G.711 直通，其余 codec 静默跳过。
- FLV 序列头在关键帧时注入；AVCC 转换经 mount 级 DerivedPayloadCache 按帧共享（每帧只转换一次）。
- 慢客户端：依赖 mount lagged 后回退关键帧重同步；WS 写保证整帧写完（有短写回归测试）。

## 6. 验证入口

    cargo test -p rtflow --test protocols
    cargo test -p rtflow-server --test srt_push --test srt_pull --test srt_encryption
    cargo test -p rtflow --test interop -- --ignored

