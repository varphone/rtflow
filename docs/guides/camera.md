# 本机摄像头与麦克风（V4L2 / ALSA）

`rtflow-capture`（feature `capture`）把本机摄像头和麦克风变成普通 rtflow 发布端：采集到的
帧进入 mount 后，RTSP、录制、代理等所有已有输出都能分发。本文说明支持范围、配置项、
用法与排查。

适用版本：0.7.x，Linux（V4L2 + ALSA）。其他平台上同名 API 存在，但打开设备返回
`Error::Unsupported`。

## 1. 能力边界

| 采集格式 | 处理方式 | 可用输出 |
|---|---|---|
| MJPEG（默认） | 每帧是完整 JPEG，直接作为 `Codec::Jpeg` 推入 mount，**不转码**，每帧都是关键帧 | RTSP（RTP/JPEG） |
| NV12 / YUYV | 采集为原始帧，交给应用提供的 `VideoEncoder` | 由编码器决定（H.264 后可走 HLS/FLV/WebRTC） |
| 麦克风（S16LE） | 编码为 G.711 A-law/μ-law（8 kHz 单声道） | RTSP、RTMP/FLV、HLS、MPEG-TS |

rtflow 的定位是零转码数据面，因此**不内置编码器**：NV12/YUYV 需要自己提供编码器
（硬件 M2M、GStreamer、外部进程均可）。摄像头本身输出 MJPEG 时无需任何编码器。

## 2. 快速开始

```bash
# 默认：/dev/video0、640x480、30 fps、MJPEG，挂载到 /cam
cargo run -p rtflow --example camera_live --features "capture,server,logging"

# 查看设备支持的格式与协商结果
cargo run -p rtflow --example camera_live --features "capture,server,logging" -- --list-formats

# 同时采集麦克风（摄像头的 USB 音频通常是 plughw:3,0，见 arecord -l）
cargo run -p rtflow --example camera_live --features "capture,server,logging" -- \
    --mic --mic-device plughw:3,0
```

播放：

```bash
vlc rtsp://127.0.0.1:8554/cam
ffplay -rtsp_transport tcp rtsp://127.0.0.1:8554/cam
ffprobe -rtsp_transport tcp -show_streams rtsp://127.0.0.1:8554/cam
```

`--list-formats` 输出示例（UVC 摄像头）：

```text
negotiated: 640x480@30 mjpeg (Motion-JPEG)
formats:
  YUYV  yuyv  YUYV 4:2:2
  MJPG  mjpeg  Motion-JPEG
  NV12  nv12  Y/UV 4:2:0
```

## 3. 配置项

`CameraConfig`（默认值即 640x480@30 MJPEG）：

| 字段 | 默认 | 说明 |
|---|---|---|
| `device` | `/dev/video0` | V4L2 设备节点 |
| `width` / `height` | 640 / 480 | 请求分辨率；驱动可能协商为最接近的可用值 |
| `fps` | 30 | 请求帧率；UVC 常忽略 SET_PARM，实际速率由设备决定 |
| `format` | `Mjpeg` | `Mjpeg` / `Nv12` / `Yuyv` |
| `buffers` | 4 | 驱动队列缓冲数（2..=32） |
| `poll_timeout` | 2 s | 单帧等待上限，超时后重试 |

`MicrophoneConfig`：

| 字段 | 默认 | 说明 |
|---|---|---|
| `device` | `default` | ALSA 设备名（`default`、`plughw:3,0`…） |
| `sample_rate` | 8000 | G.711 固定 8 kHz；ALSA plug 插件负责重采样 |
| `channels` | 1 | 1 或 2（2 声道会混成单声道） |
| `codec` | `Alaw` | `Alaw`（PCMA）或 `Ulaw`（PCMU） |
| `packet_ms` | 20 | 每个 RTP 包的音频时长（5..=100） |
| `track_id` | 0 | 与视频同挂载点时设为 1 |

## 4. 库内使用

```rust,ignore
use rtflow::capture::{CameraConfig, CameraSource, MicrophoneConfig, MicrophoneSource};
use rtflow::{MediaDescription, MountConfig, TrackDescription};

let info = CameraSource::probe(&CameraConfig::default())?;
let mic = MicrophoneConfig { track_id: 1, ..Default::default() };
let description = MediaDescription::new(
    "camera",
    vec![
        TrackDescription::jpeg_video(0, info.width, info.height),
        mic.track(),
    ],
);
let mount = server
    .register_mount("/cam".into(), MountConfig::Local { description })
    .await?;
let camera = CameraSource::spawn(mount.publisher()?, CameraConfig::default())?;
let microphone = MicrophoneSource::spawn(mount.publisher()?, mic)?;

// 结束时显式停止，释放设备；Drop 只发取消信号，不阻塞等待。
camera.shutdown();
microphone.shutdown();
```

- `CameraSource::spawn` 在返回前完成设备打开与格式协商，失败直接返回错误（不会静默后台失败）。
- `CameraSource::probe` 只协商不开流，适合健康检查与 `--list-formats`。
- 原始格式用 `CameraSource::spawn_encoded(publisher, config, encoder)`，`VideoEncoder`
  自行实现 `codec()` / `description()` / `encode()`。
- `CameraTask::stats()` 提供 `frames` / `bytes` / `dropped` / `errors`。

## 5. 常见问题

| 现象 | 原因与处理 |
|---|---|
| `cannot open camera /dev/video0` | 设备不存在、被占用，或用户不在 `video` 组 |
| `does not accept 640x480 mjpeg (available: YUYV, NV12)` | 该分辨率不支持所选格式；换 `--format` 或分辨率 |
| `is not a video capture device` | 例如 UVC 的 `/dev/video1` 是 metadata 节点 |
| 播放端黑屏但连接成功 | MJPEG 只能走 RTSP/JPEG；HLS/FLV/WebRTC 需要 H.264（用编码器或让摄像头出 H.264） |
| 无订阅者时 CPU 仍然占用 | 采集线程持续读设备；如不需要可按 `SubscriberCount` 自行暂停 |
| 音频断断续续 | ALSA 设备选错或采样率不支持；先用 `arecord -D <dev> -f S16_LE -r 8000 -c 1 -d 3 /tmp/t.wav` 验证 |

帧率不是由软件强制：`fps` 只是请求值，实际节奏由摄像头决定；`pts` 用采集时钟，
RTP 时间戳按 90 kHz 换算。

## 6. 验证

```bash
cargo test -p rtflow-capture --features camera,microphone            # 单元测试
cargo test -p rtflow-capture --features camera --test device -- --ignored   # 真实设备
cargo run -p rtflow --example camera_live --features "capture,server,logging" -- --list-formats
```

设备用例在无 `/dev/video0` 的机器上会跳过（打印提示后返回），不会让 CI 变红；
实际 CI 不含摄像头，靠单元测试与 Windows 交叉编译防止回归。
