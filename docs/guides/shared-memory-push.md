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
slots = 32                 # 环槽数 2..=1024
slot_size = 524288         # 每槽字节（含 48B 槽头），总映射上限 256MiB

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
启动期校验 path 唯一、codec 可解析、clock_rate 非零、总映射不超限，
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

依赖 `rtflow-shm` 后用 `ShmProducer::connect` + `PushFrame::new(...)`，
示例见 `crates/rtflow-shm/examples/shm_producer.rs`，语义与 C 版一致。

## 帧与时间戳语义

- `pts_ns`/`dts_ns`：单调媒体时间线纳秒（`dts_ns` 可选，has_dts 标志位决定）。
- `rtp_ts = 0` 时 server 按 `pts_ns × clock_rate / 1e9` 推导（回绕 u32）。
- 视频载荷用 Annex-B 访问单元即可；不需要在帧间插参数集——与普通 RTSP
  发布相同，mount 会从关键帧学习 SPS/PPS 并维护启动缓存。
- 校验不通过的槽（track 不存在、codec 与声明不一致、长度越界）丢弃并计入
  `consumer_dropped`，不影响后续帧。

## 安全模型

- socket 目录权限 0700、socket 文件 0600：默认只有与 server 同 uid 的进程
  能连接；跨用户部署时用 `socket_dir` 指到受控目录并收紧目录权限。
- 环内字段全部按不可信输入校验（magic/version/len/seq 单调性，映射长度
  恒定、只按槽内偏移读），生产者数据错误最多造成丢帧。
- 本机制不走 server 鉴权体系（与本机文件源同属本地信任域）；不要把 socket
  目录暴露给不可信进程。

## 限制（当前版本）

- 仅 Linux（memfd/eventfd/SCM_RIGHTS）；其他平台 `rtflow-shm` 为存根，
  `[shm]` 段会被忽略并打 warn 日志。
- 一个挂载单生产者；多路输入请配置多个挂载。
- 轨道集由配置声明，生产者不能动态增删轨道（演进方向：握手协商描述）。
- 首版载荷在环槽与 AccessUnit 间拷贝一次（延迟可忽略量级）；二期可用
  mmap 引用做零拷贝 `Bytes`。

## 排查

- 生产者连不上：先看 socket 文件是否存在（`state_dir/shm/`），再看 server
  启动日志 `shm mount registered` 是否出现；配置段错误会在启动期直接退出。
- 一直 BUSY：旧生产者进程未退出（或其 socket 未释放），杀掉后即可重连。
- 拉流能播但花屏/帧长异常：多为槽太小导致关键帧被丢（看 `dropped_frames`）
  或 Annex-B 切分把一个 AU 拆碎——示例的 AUD/首宏块切分逻辑可参考。
