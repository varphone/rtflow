# 共享内存推流（memfd + eventfd）

## 适用场景

设备上的编码器（硬件 VENC、GStreamer 管线、自研 C/C++ 程序）已经产出
编码帧，但程序不想链接 rtflow、也不想内嵌一整套 RTSP/RTMP 客户端。此时
只需部署现成的 `rtflow-server`，生产者进程把帧写进一块共享内存环，
server 把它当作普通本地挂载对外分发（RTSP 拉流、HLS、HTTP-FLV 等照常）。

## 拓扑与时序

```text
生产者进程 (C/C++/Rust)          rtflow-server
  │  connect unix socket            │  bind state_dir/shm/<mount>.sock
  │  ── handshake(mount path) ──▶   │  校验魔数/版本/路径
  │  ◀── reply + SCM_RIGHTS ──────  │  memfd + data_ev + space_ev
  │  mmap ring (MAP_SHARED)         │  mmap 同一 memfd（消费者侧）
  │  write slot payload+header      │
  │  ── eventfd(data_ready) ──────▶ │  读已提交槽 → AccessUnit → 本地挂载
  │  ◀── eventfd(space_ready) ───── │  每消费一帧 +1（可选等待）
```

- 环由 server 创建并终身持有；生产者断开后挂载保留（描述仍可查、无新帧），
  新生产者可随时重连，序号在环头中延续。同一时刻只允许一个生产者会话，
  第二个连接得到 BUSY 状态码后被拒绝。
- 每槽固定大小（配置 `slot_size`，默认 512KiB），一帧必须装进一槽；
  超限帧与环满帧丢弃并计入环头 `dropped_frames`，消费者侧校验失败计入
  `consumer_dropped`。生产者从不覆盖未读槽。
- 提交语义：生产者先写载荷与槽头，最后 release 写 `seq`；消费者 acquire
  读到期望 seq 才认定帧完整。生产者写一半崩溃，该槽 seq 未提交，自然跳过。

## server 配置

```toml
[shm]
enabled = true
socket_dir = ""            # 空 = state_dir/shm

[[shm.mounts]]
path = "/live/cam1"
enabled = true
dynamic = false            # false=静态(配置为准)；true=握手描述为准，tracks 可省略
slots = 32                 # 环槽数 2..=1024
slot_size = 524288         # 每槽字节（含 48B 槽头，须为 8 的倍数），总映射上限 256MiB

[[shm.mounts.tracks]]
codec = "h264"             # 名称与 codec 字符串往返一致（见下）
clock_rate = 90000
width = 1920
height = 1080
frame_rate = "30/1"        # 可选，30 或 30/1

[[shm.mounts.tracks]]
codec = "aac"
clock_rate = 48000
channels = 2
```

轨道 id 按声明顺序从 0 分配，payload type 从 96 起；`extradata` 留空，
mount 会在首个带参数集的关键帧时自动学习（与无参数集的 RTSP 发布一致）。
启动期校验 path 唯一、codec 可解析、clock_rate 非零、宽高非零、
轨道数不超过 8、槽大小对齐与总映射不超限，
任一失败整机启动报错（与其他配置段一致）。

支持的 codec 名：`h264`、`h265`/`hevc`、`aac`、`pcma`/`alaw`、
`pcmu`/`ulaw`、`opus`、`vp8`、`vp9`、`mp3`、`g726-16/24/32/40`、`g722`、
`av1`、`jpeg`/`mjpeg`、`h263`、`mpeg4`/`mp4v`。帧长上限由 slot_size 决定，
4K 关键帧请按实际码率把槽调大（如 2–4MiB）。

## 生产者接入

### C（不依赖 rtflow 任何库）

把 `crates/rtflow-shm/include/rtflow_shm.h` 一个头文件拷走即可：

```c
#include "rtflow_shm.h"

rtfs_producer prod;
int rc = rtfs_connect("/run/rtflow/shm/live_cam1.sock", "/live/cam1", &prod);
if (rc != RTFS_OK) { /* 按状态码处理：BUSY 等对应进程重启重试 */ }

rtfs_frame fr = { 0 };
fr.track_id = 0;
fr.codec = 1;              /* wire id: 1=h264，完整表见头文件 */
fr.keyframe = is_idr;
fr.pts_ns = pts_ns;
fr.data = annexb_au; fr.len = au_len;
int r = rtfs_push(&prod, &fr);   /* RTFS_PUSH_ACCEPTED/FULL/TOO_LARGE */
```

可直接用仓库示例验证互通（读 Annex-B 文件循环推流）：

```bash
cc -O2 -o shm_producer crates/rtflow-shm/examples/shm_producer.c
./shm_producer "$SOCK" /live/cam1 video.h264 25 h264
ffprobe rtsp://127.0.0.1:8554/live/cam1
```

### Rust

在 `rtflow` 依赖上启用 `shm` feature 即可使用 `rtflow::shm::{ShmProducer, PushFrame}`（或直接依赖 `rtflow-shm`），用 `ShmProducer::connect` + `PushFrame::new(...)`；
示例见 `crates/rtflow-shm/examples/shm_producer.rs`，语义与 C 版一致。

易用性与可观测性接口：

- `push_wait(frame, timeout)`：环满时等消费者释放空槽再重试（示例里
  手写的「满则睡一会重试」循环可直接换成它）；`push` 仍是非阻塞语义。
- `stats()` / 消费者 `stats()` 返回 `RingStats` 快照（producer/consumer
  序号、`dropped_frames`、`consumer_dropped`、`heartbeat_ns`），排查丢帧
  与生产者存活直接看它，不必翻日志。
- `slot_capacity()` 查单槽可用载荷字节；`connect_with_options` 可调
  握手超时（默认 10s）；`ServePublisherParams::new(...)` 带默认环尺寸
  与链式 `with_slots/with_dynamic/with_cancel`，免去逐字段字面量。

## 帧与时间戳语义

- `pts_ns`/`dts_ns`：单调媒体时间线纳秒（`dts_ns` 可选，has_dts 标志位决定）；
  负的 `dts_ns` 没有 `Duration` 表示，会被当作无 dts（pts 照常传递）。
- `rtp_ts = 0` 时 server 按 `pts_ns × clock_rate / 1e9` 推导（回绕 u32）。
- 视频载荷用 Annex-B 访问单元即可；不需要在帧间插参数集——与普通 RTSP
  发布相同，mount 会从关键帧学习 SPS/PPS 并维护启动缓存。
- 校验不通过的槽（track 不存在、codec 与声明不一致、长度越界）丢弃并计入
  `consumer_dropped`，不影响后续帧。

## 格式变化与重连协商

配置轨道集只是默认值，生产者也可在握手时声明自己的格式
（C：`rtfs_connect_ex` 传 `rtfs_track_desc[]`；Rust：
`ShmProducer::connect_with_description`）。声明内容含每轨
codec / clock / 宽高 / 帧率 / 声道数，与轨道描述（SDP）一一对应。

- 静态模式（`dynamic = false`，默认）：配置为准。生产者不声明、
  或声明与配置一致时正常推流；声明的轨道数、id、codec 或 clock
  与配置不一致时 server 在握手期回 `RTFS_MISMATCH` / `STATUS_MISMATCH`
  拒绝连接（宽高、声道数一方未指明时放行）。适合格式恒定、
  希望 server 强校验的设备。
- 动态模式（`dynamic = true`）：握手声明为准，配置 `tracks` 可省略。
  每次会话接受时 server 用声明调用 `update_description` 更新挂载描述：
  已在播的会话 SDP 不变，新建会话拿到新描述（与 RTSP 发布替换描述的
  语义一致）。

格式变化的具体处理（以 h264→h265、分辨率/帧率变化、音频轨消失为例）：

1. 换 codec 或增删轨道（包括去掉音频轨）：生产者断开并以新描述重连——
   C：`rtfs_close()` 后 `rtfs_connect_ex(..., 新描述, ...)`；
   Rust：drop 旧 `ShmProducer` 后 `connect_with_description(新描述)`。
   动态模式下新会话即按新 codec/轨道集分发；静态模式须先改配置重启，
   或把挂载改成 `dynamic = true`。
2. 仅改分辨率/帧率（同 codec、同轨道数）：不断线也能继续推流，帧本身
   高动态变化；但 SDP 里的宽高/帧率元数据要到下次重连（带新描述）才刷新。
   在意元数据正确性时，同样走“断开—以新描述重连”。
3. 示例程序已带参数演示声明：`shm_producer <socket> <mount> <file> [fps]
   [h264|h265] [width height]`，给定宽高时走带描述连接。

本期不支持会话中途 in-band 换描述（需新会话语义），也不支持多生产者。

## 安全模型

- 新建 socket 目录权限 0700（预置目录不改动其权限）、socket 文件 0600：默认只有与 server 同 uid 的进程
  能连接；跨用户部署时用 `socket_dir` 指到受控目录并收紧目录权限。
- 环头按不可信输入校验（magic/version/几何在映射时一次性校验并缓存，
  热路径只用缓存几何计算偏移，从不回读共享头；len 越界的槽按坏帧跳过），
  生产者数据错误最多造成丢帧。C/Rust 客户端对回复的 fd 数、几何与
  映射长度同样在 mmap 前校验，错误路径不泄漏 fd。
- 本机制不走 server 鉴权体系（与本机文件源同属本地信任域）；不要把 socket
  目录暴露给不可信进程。
- panic-free：生产路径无 `unwrap`/`expect`/`panic`，序号递增、时间截止、
  切片与除法均做有界处理；共享头序号腐败到 `u64::MAX` 时按 epoch 重置
  （序号回到 1、消费端 MAX 视为新 epoch 的 0）恢复，而不是崩溃或死锁
  （Rust 与 C 端行为一致）。唯一不可恢复情况是内存分配失败时运行时
  abort——单帧拷贝上限受 `slot_size` 约束，部署时按槽大小预留内存即可。

## 限制（当前版本）

- 仅 Linux（memfd/eventfd/SCM_RIGHTS）；其他平台 `rtflow-shm` 为存根，
  `[shm]` 段会被忽略并打 warn 日志。
- 一个挂载单生产者；多路输入请配置多个挂载。
- 轨道集默认由配置声明；`dynamic = true` 时以握手描述为准，格式变化
  通过断开重连生效（见「格式变化与重连协商」），会话中途不换描述。
- 首版载荷在环槽与 AccessUnit 间拷贝一次（延迟可忽略量级）；二期可用
  mmap 引用做零拷贝 `Bytes`。

## 性能与压力验证

端到端 bench 示例（真实 socket + memfd + eventfd + mount 分发链路，
生产者线程全速推、订阅端全速收）：

```bash
cargo run -p rtflow-shm --example shm_bench -- 50000 65536
# 参数: [frames] [payload_bytes] [slot_size]，输出 fps / MB·s⁻¹ /
# accepted / received / dropped attempts（push_wait 重试计次，无丢帧时
# accepted == received == frames）
```

本机 debug 构建参考值（仅作量级参考，机器相关）：256B 帧约 37.9 万 fps、
8KiB 约 16.8 万 fps（1.37 GB/s）、64KiB 约 4.05 万 fps（2.66 GB/s）、
256KiB 约 1.21 万 fps（3.17 GB/s）。媒体码率（视频 ≤240fps、音频 ≤1000/s）
相对该吞吐有百倍以上余量，瓶颈在载荷拷贝而非信令。

刻意不做「攒批才写 eventfd」的优化：省下的是每次推送一次约微秒级的
写系统调用，但要引入「消费者已就绪」共享标志位与生产者之间的一对
同步操作，存在丢唤醒竞态，收益与风险不匹配（见协议模块文档）。

仓内自动化压力覆盖（`cargo test -p rtflow-shm`）：双线程环并发
30000 帧无丢失、坏 len 槽跳过重同步、半途崩溃的未提交槽在重连后被
正确覆写、坏魔数/错版本/截断握手不杀摄入任务、10 次断开重连风暴帧连续。

## 排查

- 生产者连不上：先看 socket 文件是否存在（`state_dir/shm/`），再看 server
  启动日志 `shm mount registered` 是否出现；配置段错误会在启动期直接退出。
- 一直 BUSY：旧生产者进程未退出（或其 socket 未释放），杀掉后即可重连。
- `socket already in use`：已有 server 实例在用同一 socket 路径，
  新实例不会再覆盖它；先停旧实例。残留 socket 文件（旧进程已死）会被
  自动清理后重新绑定。
- 丢帧定位：生产者 `stats().dropped_frames` 是环满/超槽丢弃，
  `consumer_dropped` 是服务端拒收（track/codec 不符、len 越界、mount
  拒推）；`heartbeat_ns` 长时间不变说明生产者已停写（进程卡死时
  socket 可能仍连接着；它在每次 push 尝试时刷新，含被丢弃的尝试）。
- 拉流能播但花屏/帧长异常：多为槽太小导致关键帧被丢（看 `dropped_frames`）
  或 Annex-B 切分把一个 AU 拆碎——示例的 AUD/首宏块切分逻辑可参考。
