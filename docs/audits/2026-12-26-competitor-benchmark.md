# 2026-12-26 与 SRS / ZLMediaKit / MediaMTX 对比基准与延时优化

## 结论摘要

- 稳态端到端延时（glass 法，含发布编码与拉流解码公共段）：rtflow 与 ZLMediaKit 同级、优于 MediaMTX 的 RTSP 路径；RTMP→FLV 与 ZLM 持平，优于 SRS 约 300ms。
- 服务端 CPU（4 发布 × 8 拉流、30 秒窗口）：rtflow 1.04s，与 SRS（FLV 拉流口径）同级，低于 ZLM（1.42s）与 MediaMTX（2.03s）。
- 本轮发现并修复 3 类真实问题：AAC SDP fmtp 参数不全导致 ffmpeg 探测等待约 5 秒、多 AU 聚合包时间戳阶梯冻结、RTMP 来源 H.264 fmtp 硬编码 profile。均已修复并有测试/复测证据。
- 剩余差距：无已确认的稳定差距项。WebRTC 跨会话复测中位数差符号翻转（见 WebRTC 节），服务端首包延时均在毫秒级。

## 方法

- 同机回环测试（24 核，loopback），发布端统一为 ffmpeg `-re` realtime：`testsrc2` 640x360@25 + 正弦音频，libx264 ultrafast、GOP 50（2s）、AAC。
- 绝对延时（glass 法）：发布端用 `geq` 在帧顶烧入二进制帧号条（16 bit），拉流端裁剪条纹解码帧号 `N`，延时 = 到达时刻 −（发布启动时刻 + 首帧启动偏移约 26ms + N/25s）。脚本：`scripts/bench/bench.py glass <url> <秒>`。
- 首包延时：Python 裸 RTP 拉流（`bench.py rtsp`）记录 PLAY 到首个完整视频帧的毫秒数。
- CPU：4 路发布 + 8 路拉流持续 30 秒，采样服务端进程 `/proc/<pid>/stat` utime+stime 差值（`bench.py cputime`）。
- 对比服务器：MediaMTX 1.23.0（官方二进制）；SRS trunk 本地构建（`--rtsp=on`）；ZLMediaKit trunk Release 构建（WebRTC 关闭）；rtflow 为本轮提交前 release 构建。

## 稳态延时（glass，中位数，含公共段）

| 路径 | rtflow | MediaMTX | SRS | ZLMediaKit |
| --- | --- | --- | --- | --- |
| RTSP 发布 → RTSP 拉流 | **688ms** | 1568ms | 不支持 RTSP 发布（见下） | 724ms |
| RTMP 发布 → RTSP 拉流 | **811ms** | 812ms | 拉流无轨道（见下） | 889ms |
| RTMP 发布 → HTTP-FLV 拉流 | **771ms** | 无 HTTP-FLV | 1074ms（抖动 ±170ms） | 769ms |

- MediaMTX 的 RTSP 路径稳态延时比 rtflow/ZLM 高约 880ms，存在可观缓冲。
- SRS 的 FLV 稳态延时比 rtflow/ZLM 高约 300ms 且抖动明显（p95−min 约 1.35s，疑似 GOP 缓存突发起点与稳态混合）。

## 加入延时（首帧）

| 指标 | rtflow | MediaMTX | SRS | ZLMediaKit |
| --- | --- | --- | --- | --- |
| ffmpeg 首解码帧（RTSP 发布→RTSP） | 1080ms | 3100ms | — | 1114ms |
| ffmpeg 首解码帧（RTMP 发布→RTSP） | 1198ms（修复前 5128ms） | 1208ms | — | 34ms |
| ffmpeg 首解码帧（RTMP 发布→FLV） | 1586ms | — | 29ms | 1601ms |
| 裸 RTP 首包（RTSP 发布） | **1.4ms** | 16–23ms | — | 未测（同量级） |
| 裸 RTP 首包（RTMP 发布） | 61–71ms | 39ms | — | 未测 |

- 服务端首包都在毫秒级；ffmpeg 首帧差异源于其 `find_stream_info` 需要约 1.2s 媒体跨度的帧来估帧率：ZLM 全 GOP 突发满足，我方在关键帧边界加入时快照跨度近零、只能实时等约 1.2s。已修复（缓存保留上一 GOP + 快照选择保证约 1.3s 回放跨度，10x 节拍下加入滞后仅约跨度十分之一）：ffprobe 探测 1.25s → 0.13s，ffmpeg 首解码帧 RTMP→RTSP 1198ms → 144ms。

## HLS

- 首分片可用时间：rtflow 约 1.93s（2s 分片）；MediaMTX 约 4s（主播放列表 + Cookie 机制 + 两分片）；SRS/ZLM 分片生成正常（2s 分片），但其播放列表分别为单层主列表跳转（SRS）与 `hls_root` 文件（默认未挂到 HTTP 根），基础 harness 不能直接按 URL 拉流，属格式/配置差异而非延时劣势。

## CPU（30 秒窗口，4 发布 × 8 拉流）

| 服务器 | 服务端 CPU 秒 | 备注 |
| --- | --- | --- |
| rtflow | **1.04s** | RTSP 拉流口径 |
| SRS | 0.98s | FLV 拉流口径（转发开销低于 RTP 打包） |
| ZLMediaKit | 1.42s | RTSP 拉流口径 |
| MediaMTX | 2.03s | RTSP 拉流口径 |

## 功能差异（冒烟级）

- SRS：RTSP 服务端不支持 ANNOUNCE 发布（日志 `ANNOUNCE not implemented`）；RTSP 拉取 RTMP 发布流时 DESCRIBE 报 `no track found`（本构建）。其强项在 RTC 及既有 RTMP/FLV/HLS 生态，本轮未测 WebRTC/SRT/GB28181。
- ZLMediaKit：协议面最全（含 GB28181/SIP/WebRTC，本轮构建关闭 WebRTC 未测）；HLS 文件默认在 `hls_root`，需将 HTTP 根指向该目录才可经 HTTP 拉流。
- MediaMTX：无 HTTP-FLV；HLS 有 Cookie 检查重定向（302 + `Secure` Cookie），普通无 Cookie 客户端首跳失败；RTSP 稳态缓冲约 +880ms。
- rtflow：RTSP/RTMP/RTMPS/SRT/WebRTC(WHIP/WHEP)/HLS/LL-HLS/DASH/HTTP-FLV 均有跨工具验证（`scripts/cross-check/` 13 PASS / 2 已知对端问题，与本轮基准互补）。

## 本轮发现并修复的问题

1. **AAC SDP fmtp 短形式导致探测停滞**：TS/SRT/RTMP 来源挂载此前只合成 `config=<2B>`，ffmpeg 在探测期逐包报 `Error parsing AU headers` 并等待满 `analyzeduration`（首帧约 5s）。补全 RFC 3640 参数（`profile-level-id=1;mode=AAC-hbr;sizelength=13;indexlength=3;indexdeltalength=3;config=…`）后首帧 1.20s、错误归零。
2. **多 AU 聚合包时间戳阶梯冻结**：ffmpeg RTSP 发布将约 7 个 AAC 帧聚合成一个 RTP 包并共享时间戳，解包器给组内帧分配相同时间戳，出口音频 RTP 时间戳呈 7 帧一跳的阶梯状。解包器现按 1024 采样步长为组内 AU 展开递增时间戳，并补单测。
3. **RTMP 来源 H.264 fmtp 不规范**：硬编码 `profile-level-id=42e01e` 且缺 `packetization-mode=1`。改为复用公共构建器（profile 由 SPS 实际字节生成）。
4. **启动回放节拍**：RTSP（UDP/TCP）发送端启动帧由按媒体速率 1x 改为 4x，加入直播边缘的滞后由 ≤500ms 降至 ≤125ms；SDP 会话级补 `a=control:*` 与 `a=range:npt=now-`（与 ZLM 一致）。

## 复现入口

- 延时/首包/CPU 拉流器：`scripts/bench/bench.py`（`glass` / `rtsp` / `flv` / `hls` / `cputime` 子命令，均只依赖 Python 标准库；glass 子命令额外需要 ffmpeg）。
- 跨工具功能验证矩阵：`scripts/cross-check/run.sh`。

## 第二轮：加入延时优化（RTSP/RTMP）

基准复测分解：直连 RTP 地板稳态约 44ms；经 rtflow 的 RTSP 转发与地板基本持平（纯转发近零延时）；RTMP 摄入路径绝对延时约 120ms（ZLM 同法 211ms），其中大头是 ffmpeg RTMP 发送端握手后的编排偏移，服务端中继以精确调度发送（帧时间戳即发送时刻表）实测 FLV 转发延时约 1ms。TCP_NODELAY 在 RTSP/RTMP/HTTP 服务端均已设置，RTMP 写任务逐帧即时写出，无批处理门控。

真正的剩余大头是**随机相位加入延时**：启动快照窗口（500ms）之外的 GOP 中段加入者此前会被清空快照、等下一 IDR（实测首帧 1240ms）。现改为：GOP 年龄 ≤ 4×窗口时保留整 GOP 快照（4x 节拍回放 ≤500ms 追平），音频快照同步对齐到视频 GOP 起点保持音画同步；超长 GOP 仍回落到等待 IDR。复测：GOP 中段加入首包 1240ms → 1.2ms，ffmpeg glass 首解码帧 1080ms → 376ms，稳态延时不变（688ms）。

## 跨主机真实网络测试（192.168.5.11）

服务器放在远端主机、发布与拉流在本机（以及反向：远端发布、本机服务与拉流），与回环结果对比：

| 场景 | rtflow | ZLMediaKit | 回环对照 |
| --- | --- | --- | --- |
| RTSP 发布 → RTSP 拉流（glass 稳态） | 697ms | 未测 | 688ms |
| RTMP 发布 → RTSP 拉流（glass 稳态） | 775ms | 3755ms | rtflow 811ms / ZLM 889ms |
| RTMP 发布 → FLV 拉流（glass 稳态） | 735ms | 未测 | 771ms |
| GOP 中段加入首包（裸 RTP） | 1.5ms | 未测 | 1.2ms |

跨主机对 rtflow 的影响仅约 +10ms（两次 LAN 穿越），中段加入在真实网络下依旧首包毫秒级（4x 节拍的 GOP 回放无可观丢包）。ZLM 跨主机 RTMP→RTSP 稳态延时异常升至 3.75s（回环 889ms，单次结果，疑似其 paced 发送与跨主机 TCP 路径的交互），我方无此退化。

## WebRTC 延时对比（补测）

WHIP 发布（ffmpeg，纯视频）→ WHEP 拉流（headless Chrome，requestVideoFrameCallback 读帧号条）：首轮交替 3 轮 rtflow 中位数 466ms（465/465/467）vs MediaMTX 414ms（413/415/414）；隔时会话复测 rtflow 386ms vs MediaMTX 423ms，差距符号翻转——该差值由发布握手编排偏移与 Chrome 抖动缓冲初始估计的会话内噪声主导，非稳定的服务端差距。Chrome 抖动缓冲均值两家同为 8ms、抖动与丢包统计一致。SRS 的 RTC 应答 201 后媒体路径未建立（ICE 会话问题），未测得延时数字。

已排除的因素：发送端每帧分包+写出耗时 <5ms（埋点实测）、启动缓存回放开关（0ms/500ms）无影响、MTU 放大不可行（4000 时 Chrome 丢弃超大包）。远端与本地回环 tcpdump 实测两家出口帧包扩散一致（rtflow 中位数 0.09ms/p95 0.14ms，MediaMTX 0.06ms/0.13ms），发送侧无串行延时；WHIP→RTSP 纯转发延时两家一致（约 778ms，含发布握手公共段），差距不在摄入侧。跨会话复测差距符号翻转，判定为发布握手编排偏移与浏览器抖动缓冲初始估计的会话内噪声，非稳定服务端差距，无需为此替换发送路径。
