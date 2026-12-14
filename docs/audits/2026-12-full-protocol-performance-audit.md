# 全面审核报告：协议完整性与运行性能（2026-12，rtflow 0.7 / HEAD 0579667）

- 审核日期：2026-12-14
- 对象：master 0.7.0（0579667），33 个 crate
- 方法：四路只读静态审计（核心+RTP/RTCP/SRTP、RTSP 系、RTMP/SRT、HTTP 输出+WebRTC+集成面）逐条对照代码与四份既有矩阵（rtsp-server/rtsp-client/rtcp/webrtc），主线复核每条 P0/P1；动态侧复跑 alloc 预算、criterion 基线、rtsp/client/protocols 三套集成测试与 ffmpeg 互操作。
- 结论：既有矩阵总体可信（RTSP 方法面/生命周期、RTCP 报文面、性能审计的零拷贝结论在当前代码上均复核成立）。真正的缺口集中在：个别未设防的解析入口可被远程触发崩溃或无界内存（本轮修复 5 项）、RTMP/SRT 无能力矩阵且若干编解码方向缺失、HLS/DASH 存在两套实现路径的热重配不一致、若干旧编解码（MP3/G.726/JPEG/MPEG4 分片路径）只有单片测试。

## 1. 本轮已修复（各带回归测试）

| 编号 | 级别 | 问题 | 证据 | 修复 |
|---|---|---|---|---|
| F1 | P0 | SRT TS 解复用 PAT/PMT 指针字段与 section_length 未做边界检查，畸形 TS 触发切片 panic（panic=abort 的 release 构建下整进程退出） | crates/rtflow-srt/src/ts_demux.rs parse_pat/parse_pmt | 统一 section_data() 做 checked 跳转，section_length 用 checked_sub(4)；新增越界指针/短 section 用例 |
| F2 | P0 | RTMP AMF0 解码递归无深度上限，未认证对端用嵌套 ECMA 数组即可栈溢出 | crates/rtflow-rtmp/src/amf.rs decode_value/decode_properties | 新增 AmfError::TooDeep 与深度上限 32（decode_value_at/decode_properties_at）；200 层嵌套用例 |
| F3 | P1（安全，已按 P0 处理） | AV1 depacketizer 组装无上限（16 MiB 通上限被绕过），对端不发 marker 即可无界增长 | crates/rtflow-rtp/src/payload/av1.rs Av1State | fragment 与 frame 双点检查 MAX_ASSEMBLY_BYTES，超限清状态并报错；300 包无 marker 用例 |
| F4 | P1（安全） | RTSP 连接级鉴权 latch：任一请求认证通过后整连接免认证，读凭据可同连接发 ANNOUNCE 转为发布 | session/gate.rs、session/helpers/authz.rs | 授权改为按 (AccessRole, 路径) 发放，跨角色/跨路径重新认证；OPTIONS 不发放；新增同连接跨角色 401 用例 |
| F5 | P1 | Gateway::start_http 只 bind 不 spawn 运行循环，全部 HTTP 路由（HLS/DASH/FLV/WebRTC 示例）静默挂在内核 backlog | crates/rtflow-gateway/src/lib.rs、crates/rtflow-http/src/lib.rs | 新增 HttpServerHandle（共享 router），start_http 立即 spawn run()；新增真实响应测试 |

注：F4/F5 涉及公开面小变更（Gateway::http() 返回 HttpServerHandle、AccessRole 新增 Hash 派生、AmfError 新增变体），均为加法/0.x 可接受面；无既有行为语义变更（F4 只收紧跨角色放行）。

## 2. 完整性矩阵（按协议）

状态口径：完整 = 代码与测试齐备；部分 = 有实现但有明确缺口；缺失 = 未实现；文档漂移 = 矩阵与代码不一致；未测 = 无对应自动测试（手动/外部互操作不计）。

### 2.1 媒体核心（rtflow-media）

| 项 | 状态 | 说明 |
|---|---|---|
| Codec 枚举 17 种 | 完整 | lib.rs:29-56，与 SDP 映射、打包分发一致 |
| TrackDescription 构造器 | 部分 | 有 h264/h265/aac/opus/pcma/pcmu/mp3/g726/av1/jpeg/h263/mpeg4；无 vp8_video/vp9_video 构造器（需手拼） |
| SPS/PPS/VPS 提取、profile-level-id、AAC ASC | 完整（小缺口） | bitstream.rs；7350 Hz 不在 AAC 采样率表会使 aac_audio 的 fmtp 为 None，_bytes 变体对未知采样率静默默认 44.1k |
| SDP 解析 rtpmap | 完整 | 17 种名称齐备；a=rtcp-fb 全程未解析（RTXapt 之外反馈协商不可见） |
| SDP 生成 | 完整，文档漂移 | H263 输出为 'H263'，矩阵称 'H263-1998/90000'（解析侧两者都认） |
| a=crypto | 部分 | 解析不校验 suite/key 长度、无视 session 级与会话参数、重复行后者胜；与 rtflow-srtp 的 from_sdp_crypto 对 ';params' 后缀处理不一致 |

### 2.2 RTP / RTCP / SRTP（rtflow-rtp、rtflow-rtcp、rtflow-srtp）

| 项 | 状态 | 说明 |
|---|---|---|
| H.264 打包/解包 | 部分 | 打包完整（单 NAL+FU-A）；解包仅 STAP-A/单 NAL/FU-A，STAP-B/MTAP/FU-B 落到单 NAL 路径静默损坏（P2） |
| H.265 | 部分 | 同构问题：PACI(50) 未处理落单 NAL |
| VP8 | 部分 | 解包按 1 字节描述符假设，X 扩展（picid/tid/keyidx）未解析，WebRTC 风格负载损坏（P2） |
| VP9 | 部分 | 仅 I 位；L/P/T/K 与 flexible 模式未解析（P2） |
| AV1 | 部分 | 打包聚合完整但 N 位 latch 永不复位、temporal delimiter 未丢（注释与代码不符）；解包关键帧判定粗糙（P3）；F3 已补大小上限 |
| AAC | 部分 | RFC3640 多 AU 解包可用、AU-header 索引位忽略、尾字节不校验；打包超 MTU 直接报错不分片 |
| Opus/PCMA/PCMU | 部分 | 打包零拷贝透传但不查 MTU；Opus 无单测（解包有） |
| MP3 | 部分 | 解包逐包切片不重组，分片帧会碎成多个残 AU；无单测（P2） |
| G.726 四档 | 部分 | 收发齐备但无单测 |
| JPEG | 部分 | 打包硬编码 Q80/type1、默认维度 0、扫描数据剥除 DQT/DHT；解包还原为无头扫描数据；rtp 层无单测（依赖 server 层互操作结论） |
| H.263 | 部分（有内部 bug） | 解包续片偏移为 2 与打包 4 字节头不一致，分片帧内部往返损坏，仅单片测过（P2，矩阵的互操作通过结论不能覆盖内部往返） |
| MPEG-4 Part2 | 部分 | 打包为裸 ES 分片无 RFC3016 头，解包为不透明拼接；无单测 |
| 关键帧判定 | 混合 | H264/H265/VP8/VP9 可靠；AV1 粗糙；音频恒真（合理）；JPEG/H263 恒真；MPEG4 扫 VOP |
| RTP 头 | 部分 | 解析支持 CSRC/扩展/填充；编码恒定 12 字节无 CSRC/扩展/填充（故 TWCC/abs-send-time 不可能） |
| JitterBuffer | 完整-ish | 环形定长、回绕、过期释放齐备；超容时静默覆盖最旧包；无本模块单测（由 payload/tests 覆盖） |
| RTCP 报文 | 完整 | SR/RR/SDES/BYE/APP/RTPFB/PSFB 含 NACK/PLI/FIR/REMB、XR 通用块；复合包 SR/RR 开头由构造器强制但 pub 字段可绕过（P3） |
| TWCC | 缺失 | 仅通用 FMT 解析；无 RTP 扩展故无处安放（矩阵口径准确） |
| Reduced-size RTCP | 部分 | 编码侧 new_reduced 可用；CompoundPacket::parse 拒绝纯 reduced 数据报（Packet::parse 可） |
| 接收统计 | 部分 | 重复包未去重即计数，丢包/抖动在重复+乱序下失真（P2）；RTT 以 middle32 为键存在回绕碰撞面 |
| SRTP | 部分 | 仅 AES_128_CM_HMAC_SHA1_80；SrtpProfile 参数被忽略恒定该套件（P2，扩展时的静默错配）；扩展头数据未加密（与 RFC3711 预期不符，注释与代码矛盾，P2）；接收侧 SSRC 表在验签前插入且永不淘汰，伪造 SSRC 可慢速耗尽内存（P2）；SRTCP 超 2^31 包与线缆掩码不一致（P3）；SessionKeys 的 Debug 派生会打印密钥（P3） |
| RTX | 部分 | SDP 侧完整（rtx_configs + apt），rtflow-rtp 无 OSN 打包/解包，靠 server 任务层 build_rtx_packet |

### 2.3 RTSP 服务端（rtflow-rtsp-server）

方法/状态码、传输（UDP/双端口/rtcp-mux 含 a-a 写法/TCP interleaved/multicast/RTP-SAVP/RTSPS）、Range npt/clock、会话生命周期三路收尾、startup cache（4MiB/轨、500ms 窗口按关键帧裁剪、可配）经逐条核对与矩阵一致，本轮又修了 F4 鉴权 latch。缺口：

- ANNOUNCE 的 415（不支持的媒体类型）矩阵未列（P3 文档）；
- clock 仅接受基本格式 YYYYMMDDTHHMMSSZ，扩展 ISO 被拒（文档未明示）；
- PAUSE 陷阱（P2）：pause.rs 释放 publisher claim 与接收表后，Paused 状态又拒绝 SETUP/RECORD(455)，暂停过的发布者无法在同一连接恢复；
- 播放侧 Scale/Speed 非 1.0 回 551（矩阵有，客户端侧见下）；
- 非相邻端口对（如 client_port=5000-5002）被拒，文档未写（P3）；
- 505 版本探测只看第一块读入，分片的首行可绕过（P3）；
- guard 503 响应缺 Date/Server/CSeq（P3，与矩阵「所有响应统一带头」不符）。

### 2.4 RTSP 客户端与代理（rtflow-rtsp-client / proxy_runtime）

- 方法面、461 回退到 TCP 并复用控制连接、keep-alive（GET_PARAMETER→OPTIONS 降级、按 timeout 自适应、指数退避）、publish（ANNOUNCE/RECORD+SR）、WHEP 客户端均完整并有测试。
- P2 文档漂移：connect_with_description + Auto 实际直接报错（无回退），矩阵称与 connect 同等回退不成立；无测试。
- P2：describe()/publish() 未走 credentials_from_url（URL userinfo 会原样保留在请求 URI 且不取凭据），与路线图 M6 声称已修复不符；connect 等入口有。
- P2：Digest 自动回复固定 nc=00000001 与确定性 cnonce，与服务端托管 nonce 的重放校验冲突，第二次同 nonce 请求被拒（连接 latch 掩盖了大部分场景）。
- P2：客户端 request_keyframe 在首包/媒体 SSRC 未知前被丢弃且不看 SDP 的 a=ssrc；PLI/FIR 与代理转发零集成测试。
- reconnect 的 max_attempts 只数连接建立失败，连接后反复 flap 不计入上限（行为需在文档明示）。
- WHEP 客户端：P3 队列满时阻塞而非丢弃（文档称丢弃）、Drop 不发 DELETE、仅 IPv4。

### 2.5 RTMP（rtflow-rtmp，服务端仅）

- 发布与播放会话完整（token/同步/异步鉴权齐备）；简单握手（无 digest、无 RTMPS）；
- chunk fmt0-3/扩展时间戳/SetChunkSize 完整；Abort/Aggregate/UserControl 被忽略（P2）；
- 命令集：connect/createStream/publish/play/deleteStream 齐备，pause/seek/receiveVideo-Audio 被忽略，无 Connected 状态守卫（未建连也能 publish 到 //stream，P2）；
- 编解码：发布 H.264/H.265(legacy+enhanced)/VP9/AV1/AAC 可收（VP9/AV1 仅解析单测），G.711/MP3/Opus/VP8 发布被静默丢弃；播放 H.264/AAC/G.711 可发，H.265 仅 legacy 12 型，VP9/AV1 播放构造为空直接丢帧（P2）；
- 播放元数据硬编码声称 AVC（H.265/VP9/AV1 时错误）；
- 限流齐备（连接数、握手 10s、空闲 30s、chunk 上限、drop streak 90），唯 AMF 深度已由 F2 补；
- 无 RTMP 客户端（pull/push），仅测试用 client_handshake。

### 2.6 SRT（rtflow-srt，MPEG-TS 载荷）

- listener（HSv4 induction+HSv5 conclusion、cookie TTL）、caller（HSv5 拉流）、sender（推流+重传）三角色齐备；明确不支持 rendezvous（文档如实）；
- TSBPD、ACK/NAK、DROPREQ、流控窗口、TLPKTDROP 齐备但有细节缺口：listener NAK 不去重（P2）、尾丢包不可见（P2）、DROPREQ 按序号区间循环可长时间占住单监听循环（P1，见 backlog）；
- 加密 HaiCrypt AES-CTR 128/192/256 + PBKDF2、KMREQ/KMRSP、密钥刷新齐备；密钥刷新在对端 ACK 前切换（P2）；
- 同址重连覆盖旧连接时不注销旧 mount 导致槽位泄漏（P1，见 backlog）；
- 载荷仅 MPEG-TS（PMT: H264/H265/AAC，ADTS AAC 拆帧），无 RTP/Opus/G.711/VP9/AV1；
- 握手结论与控制包的 socket-id 校验薄弱（P2）；
- 无内建重连（由 server 层监督退避包裹）。

### 2.7 HLS（rtflow-hls）

- 经典 live（fMP4、1s 分片、3 段窗口）：完整，含轨道可播性过滤（G.711 不进 fMP4）、热重配换 init 段并清窗口、空列表等待——近期三连修复在案；但无专门回归测试（P2 测试缺口）；
- LL-HLS：parts+阻塞重载（Notify 无轮询）、热重配齐备；
- 注册表 live（HlsLiveManager，/hls/*）：走 TS 优先+fMP4 回退，与经典路径不同源，且无热重配（描述冻结），参数集变化后用旧 init（P2）；
- HlsConfig.live=false 的 VOD 承诺未实现（诚实回 501）；
- VOD（manager）：指纹 2s TTL+spawn_blocking 齐备，但 fMP4 回退路径未过滤不可播轨道（P3）；
- Segmenter 切分只在关键帧、音频硬切、长间隔每轨重置，行为与文档一致。

### 2.8 DASH（rtflow-dash）

- live（每轨独立 segmenter/ring、动态 MPD）与 LL-DASH（CMAF chunk）可用；VOD 静态 MPD 完整；
- 无可播轨道过滤：G.711 会被写进 fMP4 适配集（较可能被播放器拒绝，未实测，P3）；
- 无热重配：描述快照冻结，换分辨率/fmtp 后不换 init（P2，与 HLS 经典路径不一致）。

### 2.9 HTTP-FLV / WS-FLV（rtflow-http-flv）

- 仅播放，H.264/H.265/AAC/G.711 直通，其它 codec 静默跳过（无日志计数）；
- 共享 AVCC 负载缓存（mount 级，按 Arc 身份）、关键帧时_seq 头、Lagged 时重置序列；WS 写全帧语义有回归测试；
- 慢客户端依赖 mount 的 lagged→关键帧门控，无单独慢客户端队列（与其它协议一致的取舍）。

### 2.10 WebRTC WHIP/WHEP（rtflow-webrtc）

- 信令端点/状态码/ETag/If-Match/trickle sdpfrag/重协商/ICE-restart 与矩阵一致；SR 周期、PLI/FIR 转发、起播请求 IDR 齐备；talkback 条件完整但无测试。
- 文档漂移（P2）：矩阵称 AV1 收发俱备，实际 WHEP 发送过滤与 WHIP mime 表都排除 AV1（AV1 挂载点得 415 或轨道被跳过）；矩阵称 NACK 窗口 32，实际 256；
- WHIP 挂载点不存在/非 Publisher 时返回 Err 把连接直接丢弃而非 404（矩阵称 404，P2）；
- WHIP PATCH 按正文是否含 m= 分流而非 Content-Type（矩阵称按 CT，P2）；
- WHEP 客户端不带鉴权头，与 rtflow-server 的读/发布鉴权不兼容（P2）；
- 明确不支持（代码与文档一致）：BWE/TWCC/REMB、simulcast/rid、ICE-TCP/ice-lite、服务端 trickle、WHIP 自动建 mount。

### 2.11 服务端集成面（rtflow-server / gateway / storage / file / onvif / pipeline / gst / capture）

- server：静态与动态 mount、proxy 配置与 SIGHUP、录制/VOD、路径规则、多类鉴权（Basic/Digest/Bearer/rk_ 密钥、Argon2 短 TTL 缓存 + per-IP/per-identity 校验配额）齐备；DASH handler 缓存只按 mount Arc 变化重建（热重配不可见，P2）；
- storage：crash-safe 录制与恢复索引齐备；RecordingVodSource::fingerprint 仍逐文件 stat（调用方 TTL+spawn_blocking 缓解中）；
- file：MP4（H264/H265/AAC/G711）、MKV、MPEG-TS（H264/H265/AAC/G711/Opus/VP8/VP9）、裸 AnnexB、WAV(G711)、ADTS AAC 解复用齐备，解复用在 spawn_blocking；
- onvif：WS-Discovery + GetProfiles/GetStreamUri 的最小完整实现；
- pipeline：有界队列与丢弃策略齐备，Transcoder(JPEG→H.264) 非阻塞、队列满丢新帧；
- gst：视频仅 H.264 是设计内边界；音频 AAC/Opus/PCMA/PCMU 齐备。时间戳路径复核结论：buffer PTS 归一化 + 严格单调 + 大回退重锚是正确主线，但 None-PTS 回退走到达时刻与真实 PTS 混入同一基准有跨域跳变风险（P2，Opus 示例曾报的时间回跳与此同类，此前对该实例的抓包显示轨道内时间戳本身干净，根因在播放器侧时钟，见 backlog B-GST1）；
- capture：MJPEG 直通 + 裸格式外接编码器 + ALSA G.711 齐备（Linux）；音视频各用独立起点，启动偏斜计入 A/V 偏移（与 gst 同类，P2）。

### 2.12 横切面

- 鉴权：除 F4 外各协议角色判定一致；WHEP 客户端缺鉴权头为唯一断点（P2）；
- 资源上限：RTSP 默认值与 embedded 配置与矩阵一致；SRT pending-cookie 无上限（P2）；
- 日志对称性：PLAY/TEARDOWN/断开三路 INFO 已齐备（上一轮）；
- 错误类型化：Error.code/retry_class/rtsp_status 映射完整；guard 503 头部不齐（P3）。

## 3. 性能

### 3.1 分配预算（本机复测，与 2026-12 性能审计数字一致）

cargo test -p rtflow --test alloc --features srtp：

| 场景 | 实测 | 2026-12 记录 |
|---|---|---|
| packetize（小包） | 0.29 次/包 | 0.29 |
| packetize 关键帧 150KB | 5.00 次/帧 | 5.00 |
| WireFrame 整帧 | 2.00 次/帧 | 2.00 |
| HTTP-FLV（1/2 订阅者） | 0.00 / 0.00 次/帧 | 0.00 |
| SRTP protect/unprotect | 2.00 / 1.00 次/包 | 2.00 / 1.00 |
| depacketize 60KB AU | 3.00 次/AU | 3.00 |
| RTSP 请求解析 | 12.00 次/请求 | — |

### 3.2 criterion 基线（本机 Ryzen AI 9 HX 370，24 线程，bench profile opt-level=3，标签 audit-2026-12-full）

| bench | 本轮 | 2026-12 记录 | 备注 |
|---|---|---|---|
| rtp_packetize_1200 | 838 ns | 1.13 us | |
| rtp_packetize_15000 | 9.49 us | 13.3 us | |
| rtp_packetize_150000 | 94.7 us | 133 us | 约 127 分片，线性于帧长 |
| depacketize FU 150K | 5.27 us | 5.90 us | 单拷贝组装 |
| flv cached 60K | 731 ns | 699 ns | 共享 AVCC 负载 |
| flv uncached 60K | 82.8 us | 102.6 us | 每订阅者转换（旧路径对照） |
| mount_fanout 1/8/32 | 101 / 208 / 581 ns | 112 / 222 / 621 ns | 约 16 ns/订阅者/帧 |
| srtp_protect（200B） | 362 ns | 377 ns | |
| srtp roundtrip | 711 ns | 741 ns | |
| rtp_parse / rtsp_parse / sdp_parse | 19.6 ns / 143 ns / 453 ns | — | |

结论：无回归信号；数值差异主要来自机型与代码生成（热 crate opt-level=3 已在案）。端到端量级沿用既有实测口径（矩阵 §6/§7：4 会话增量 RSS 3.5–4.1 MiB、拉流代理+WHEP 4 路观众约单核 4.65%、长跑 RSS 漂移在 soak 中观察），本轮未重跑 8 小时 soak 与 ARM 实测，报告中标注为沿用数据。

### 3.3 热路径静态结论（按协议）

- 做对的：mount 零拷贝扇出与 DerivedPayloadCache 按 Arc 共享转换；UDP 发送整帧 arena + sendmmsg 就绪等待；depacketizer 单遍组装并回填 nal_offsets；SRTP 原地加解密；RTMP 解块零拷贝与 AVCC 缓存；LL-HLS 与 _HLS_msn 的 Notify 化；VOD 指纹 TTL+spawn_blocking；Argon2 缓存与校验配额；TimedWriter 定时器复用与 egress 批量记账。
- 仍存在的每帧/每包浪费（按收益排）：RTSP interleaved 发送端每帧新建 BytesMut 并整帧拷贝（与 UDP 路径的 arena 复用不对称，P2 性能）；RTMP 播放侧 tag 构造与 chunk 输出两次整帧拷贝/播放者；HLS segmenter 每视频样本一次 AnnexB→长度前缀分配（单次/mount，可接受但可与 FLV 缓存统一）；AV1 打包每 OBU 三遍拷贝与切换-每片分配（无预算断言，P2）；SRT sender 每包至多三份拷贝（至 ACK 前保留）与listener 每 10ms 的 losses 克隆扫描；gst Transcoder 每帧 Bytes 克隆 JPEG；publisher 收包逐包 copy_from_slice + 每包 SystemTime::now；客户端收包逐包 quality Mutex 与 sleep_until 定时器重建；WHEP 重传线性查找（窗口 256）。
- 定时器/轮询残留：WHIP 接收发现 20ms sleep 轮询、Transcoder worker 10ms recv_timeout 空转、file pause_when_idle 20ms 轮询、HLS-live 首分片 50ms×60 轮询（与其它路径的 Notify 不一致）。

### 3.4 互操作复跑

本轮复跑：rtsp（65+ 新增鉴权用例）、client、protocols 三套集成测试全绿；ffmpeg publish 互操作与 system 套件全绿（见执行记录）。既有 ignored 互操作矩阵（ffmpeg/GStreamer 六组、storage file_stream）与 CI media-interop 同源，本轮抽跑 ffmpeg_publish_interop 一项；VLC 行为结论沿用此前多轮实测（UDP/TCP、a-a mux、时间戳）。

## 4. Backlog（按收益/风险排序）

P1（建议下一轮先做，均有明确改法）：
- B1 SRT DROPREQ 按序号区间循环可长时间堵住单监听循环：改为按已缓冲键迭代并设 MAX_GAP_SKIP 上限（tsbpd.rs、session/mod.rs）。
- B2 SRT 同址重连覆盖连接后旧 mount/槽位永不释放：覆盖时先注销旧连接或把新流 attach 到既有 mount（session/handshake.rs、server session/mod.rs）。
- B3 RTSP interleaved 发送复用批缓冲（对齐 UDP 的 arena 用法），消除每帧分配+整帧拷贝（tasks/interleaved.rs）。

P2（功能/正确性）：
- B4 RTSP：Digest nc 递增化 + 随机 cnonce；connect_with_description 支持 Auto；describe()/publish() 补 URL 凭据；Paused 发布者恢复路径；客户端 PLI/FIR 提前锚定（用 SDP a=ssrc）与端到端补测。
- B5 RTP：未知 NAL 类型显式拒绝、VP8 X/VP9 L 描述符解析或拒绝、H.263 续片偏移与打包头对齐、MP3 分片重组、音频打包 MTU 检查、JPEG 头重建或契约明示、ReceptionStats 重复去重、SRTP 扩展头加密与 SSRC 表后置插入/上限、SrtpProfile 未知套件拒绝。
- B6 RTMP：VP9/AV1 播放与 H.265 enhanced 播放、G.711/Opus 发布、pause/seek 命令、Connected 状态守卫、播放元数据按实际 codec 生成、Abort/Aggregate 处理。
- B7 SRT：listener NAK 去重与尾丢包检测、结论报文 socket-id 与控制包源校验、sender 位置字段纠正（first/last）、KMREQ 刷新等 ACK 后切换、pending cookie 上限、caller TSBPD 对端 ISN 初始化、ts_demux AAC 时间戳逐帧推进。
- B8 HTTP 输出：HLS 注册表 live 与 DASH/LL-DASH 移植热重配（与经典路径对齐）、DASH/VOD-fMP4 轨道可播性过滤、FLV 不支持 codec 跳过时计数日志。
- B9 WebRTC：WHIP 404 语义与 PATCH 按 Content-Type、AV1 要么补齐协商要么改矩阵、WhepClient 鉴权选项、NACK 重传环形索引（并改矩阵的 32→256）。
- B10 GST/采集时钟：统一挂载点时钟域——每轨基准用共享 origin 而非各自首帧 PTS，None-PTS 回退不得与真实 PTS 混排（B-GST1，与 Opus 示例时间回跳同类问题一并处理）；capture 侧共用同一 Instant 起点。

P3（优化与一致性）：CompoundPacket 编码校验与 reduced 解析入口、Packet::encode 静默空的收口、SessionKeys Debug 脱敏、SRTCP 掩码一致、from_sdp_crypto 与 media 解码函数统一、stale=true 托管认证器、505 探测改走 framer、guard 503 头部补齐、WHEP 队列满丢弃语义与 Drop DELETE、proxy 描述磁盘缓存文件名碰撞（/a/b 与 /a_b）与同步 IO、UDP-mux 客户端双绑、重复 551 检查删减、媒体级 source-filter 与 a=setup 的消费或明确不支持、RTMP 统计双计数、SRT sender/caller 统计字段硬编码 0、轮询点 Notify 化（WHIP 发现、Transcoder 空转、pause_when_idle、HLS-live 首分片等待）、VP8/VP9 构造器补齐。

## 5. 测试缺口汇总

- 无 crate 本地集成测试：hls/dash/http-flv/http/webrtc/gateway/storage（覆盖在 rtflow/tests/protocols 与 rtflow-server/tests，gateway 仅有本次新增的 HTTP 服务用例）；
- 编解码端到端缺测：MP3、G.726 四档、JPEG（rtp 层）、MPEG4、VP8-X/VP9-L、AV1 超限（本轮已补）；
- 行为缺测：播放器 PLI/FIR 转发、connect_with_description Auto、describe/publish userinfo、stale=true 线路行为、同连接跨角色鉴权（本轮已补）、proxy 描述磁盘缓存、PAUSE 恢复、非相邻端口、HLS/DASH 热重配、gst None-PTS 分支、WHEP 队列满、talkback、RTMP AAC/G711 与各增强 codec 播放、SRT 丢包/重排/TLPktDrop/DROPREQ 拒绝矩阵；
- framing crate 仅 1 个混合帧测试。

## 6. 文档漂移清单（本轮已在矩阵文档修正的回写项）

- webrtc-matrix：AV1 收发、WHIP 404、WHIP PATCH 按 Content-Type、NACK 窗口 32；
- rtsp-server-matrix：H263-1998 命名、ANNOUNCE 415、guard 503 头；
- rtsp-client-matrix：connect_with_description 回退、REDIRECT 只跟随不回复、WHEP 队列满语义；
- rtcp-matrix：复合包强制口径、XR 已有 RTTR/DLRR 构造器；
- crates.md：HLS live MPEG-TS 与 fMP4 回退的表述；
- 2026-12-rtsp-conformance 顶部摘要表与正文修复节矛盾（标 superseded，以矩阵为准）。

## 7. 未测与方法限制

- 8 小时 soak、ARM 板端、真实浏览器自动化、跨机广域网/TURN 中继、libsrt/ffmpeg 的 SRT 高级模式互操作：未测，补测条件见 backlog；
- perf 因 paranoid 级别不可用时以 criterion+alloc 替代（本机可跑 perf 的前面轮次无热点遗留）；
- VLC 无头测试以 dummy 输出为主，GUI 时钟行为沿用此前轮次实测结论。

