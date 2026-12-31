# RTMP / SRT / HTTP 输出能力矩阵（1.0）

本文是 rtflow-rtmp、rtflow-srt 与 HTTP 系输出（HLS/DASH/HTTP-FLV/WS-FLV）能力口径清单（1.0.0 基线）；来源为 2026-12 全面审核（docs/audits/2026-12-full-protocol-performance-audit.md）。RTSP 见 rtsp-server-matrix.md / rtsp-client-matrix.md，WebRTC 见 webrtc-matrix.md。

## 1. RTMP（rtflow-rtmp）

- 方向：服务端 publish/play，客户端 `rtflow-rtmp::client` 提供 `rtmp://` pull/push（不支持 `rtmps://`）。
- 握手：简单握手（无 digest）；服务端 `tls` feature 与 `[rtmp.tls]` 提供 RTMPS，客户端仅明文。
- Chunk：fmt0-3、扩展时间戳、SetChunkSize 完整；Abort 丢弃对应流未完成消息，Aggregate 展开为有序子消息；UserControl 忽略。
- 命令：connect/createStream/publish/play/deleteStream/releaseStream/getStreamLength（恒为 null）；pause 真实暂停/恢复（恢复后等关键帧），直播 seek 返回 NetStream.Seek.Failed；publish/play 需先 connect（Connection 状态守卫）；receiveVideo/receiveAudio 仍忽略。
- 编解码（发布入）：H.264、H.265（legacy+enhanced）、VP9/AV1（enhanced）、AAC、MP3、G.711（A-law/μ-law）、Opus、AC-3/E-AC-3（Enhanced Audio FourCC）；VP8 仍被忽略。
- 编解码（播放出）：H.264（legacy）、H.265/VP9/AV1（Enhanced RTMP hvc1/vp09/av01）、AAC、MP3、G.711、Opus、AC-3/E-AC-3（Enhanced Audio）；播放元数据按实际 codec/分辨率/帧率/音频参数生成。
- 鉴权：token（同步/异步）publish/play 齐备。
- 限流：连接数、握手 10s、空闲 30s、chunk 上限、reassembly 预算、drop streak 90；AMF 解码深度上限 32（2026-12 F2）。

## 2. SRT（rtflow-srt，MPEG-TS 载荷）

- 角色：listener（接入）、caller（拉流，返回原始 TS）、sender（推流）；无 rendezvous（设计内不支持，文档如实）。
- 握手：HSv5（含 cookie TTL 30s）；控制包校验来源与目标 socket id，pending cookie 上限 1024；序列号算术按 31 位回绕。
- 传输控制：TSBPD（默认时延 120ms，协商取大）、ACK/NAK（未变化的损失集指数退避、交付后补 ACK）、DROPREQ（有界）、TLPKTDROP、流控窗口；sender 在 ACK 停滞时重传尾包、NAK 解析按有界缓冲迭代。
- 加密：HaiCrypt AES-CTR 128/192/256，PBKDF2-SHA256 2048 轮，KMREQ/KMRSP 与密钥刷新（收到 KMRSP 后切换发送密钥）；enforced_encryption 可强制。
- 鉴权：allowed_stream_ids 白名单（空为开放）+ PublishAuthenticator 回调。
- 载荷：仅 MPEG-TS；PMT 识别 H.264/H.265/AAC，ADTS AAC 在 TS 内拆帧；无 RTP/Opus/G.711/VP9/AV1。
- 统计：listener 有连接级统计句柄；caller 正确填充接收计数，sender 填充重传计数（caller/sender 的 srt_version 仍为 0）。
- 重连：库内无；rtflow-server 监督层以 1-30s 退避包裹 pull/push。同址重连会注销旧 mount/连接并替换为新连接。

## 3. HLS（rtflow-hls）

- 经典 live：fMP4 输出，1s 分片、窗口 3 段；轨道过滤为可封装集（H.264/H.265/VP8/VP9/AV1、AAC/Opus/AC-3/E-AC-3；G.711 被跳过并打日志）；热重配（分辨率/fmtp 变化）时换 init 段、清窗口、EXT-X-MAP 带代数查询串；空播放列表等待 2s。
- LL-HLS：parts + preload，阻塞重载走 Notify（无轮询）；同样有热重配换 init。
- 注册表 live（HlsLiveManager，rtflow-server 的 /hls/*）：TS 优先、fMP4 回退，与经典路径不同源；支持热重配（关键帧处重建 segmenter、清空窗口并更新序列）。
- VOD（manager）：按录制指纹缓存版本，TS 优先，fMP4 回退路径过滤不可播轨道；live=false 的经典 VOD 承诺未实现（诚实回 501）。

## 4. DASH（rtflow-dash）

- live：每轨独立 segmenter 与 segment ring，动态 MPD；LL-DASH 为 CMAF chunk + chunked 传输。
- VOD：静态 MPD + 按指纹的 spawn_blocking 生成。
- 边界：live fMP4 过滤不可播轨道（H.264/H.265/VP8/VP9/AV1、AAC/Opus；VOD 另接受 AC-3/E-AC-3）；LL-DASH 限 H.264/H.265/AAC。DASH live 与 LL-DASH 支持热重配（关键帧重建切片器/LL segmenter、清窗口、MPD URL 加 `?g=N` 缓存 token；LL 段号重置为 1），轨道/init 描述以 `RwLock` 共享更新。

## 5. HTTP-FLV / WS-FLV（rtflow-http-flv）

- 仅播放；H.264/H.265/AAC/G.711 直通，其余 codec 跳过并计数/限频告警。
- FLV 序列头在关键帧时注入；AVCC 转换经 mount 级 DerivedPayloadCache 按帧共享（每帧只转换一次）。
- 慢客户端：依赖 mount lagged 后回退关键帧重同步；WS 写保证整帧写完（有短写回归测试）。

## 6. 验证入口

    cargo test -p rtflow --test protocols
    cargo test -p rtflow-server --test srt_push --test srt_pull --test srt_encryption
    cargo test -p rtflow --test interop -- --ignored
