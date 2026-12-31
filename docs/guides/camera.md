# 本机摄像头与麦克风（V4L2 / ALSA）

`rtflow-capture`（feature `capture`）把本机摄像头和麦克风变成普通 rtflow 发布端：采集到的
帧进入 mount 后，RTSP、录制、代理等所有已有输出都能分发。本文说明支持范围、配置项、
用法与排查。

适用版本：1.0.x，Linux（V4L2 + ALSA）。其他平台上同名 API 存在，但打开设备返回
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
cargo run -p rtflow --example camera_live --features "capture,rtsp-server,logging"

# 查看设备支持的格式与协商结果
cargo run -p rtflow --example camera_live --features "capture,rtsp-server,logging" -- --list-formats

# 同时采集麦克风（摄像头的 USB 音频通常是 plughw:3,0，见 arecord -l）
cargo run -p rtflow --example camera_live --features "capture,rtsp-server,logging" -- \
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

## 6. H.264 + AAC 直播（GStreamer）

MJPEG 直通只能走 RTSP/JPEG；要让 HLS、HTTP-FLV、WebRTC 也能播，需要 H.264 视频和
AAC 音频。`gstreamer` feature 提供这条链路（本机摄像头与麦克风实测可用）：

```bash
cargo run -p rtflow --example camera_h264_aac --features "gstreamer,rtsp-server,logging" -- \
    --mic-device plughw:3,0
# rtsp://127.0.0.1:8544/cam  ->  H.264 640x480@30 + AAC 48 kHz mono
ffprobe -rtsp_transport tcp -show_streams rtsp://127.0.0.1:8544/cam
```

管线（`rtflow::gst::GstPipelineBuilder`）：

```text
v4l2src ! image/jpeg,width=640,height=480,framerate=30/1 ! jpegdec
        ! videoconvert ! x264enc tune=zerolatency key-int-max=60
        ! h264parse config-interval=-1 ! appsink
alsasrc device=plughw:3,0 ! audio/x-raw,rate=48000,channels=1
        ! audioconvert ! avenc_aac ! appsink
```

要点（这些细节决定能否正常播放）：

| 项 | 原因 |
|---|---|
| `h264parse` + `stream-format=byte-stream` | 没有它 x264enc 输出 AVCC（长度前缀），rtflow 的 RTP 打包按 Annex-B 切分 |
| `config-interval=-1` | 每个 IDR 前重发 SPS/PPS，SDP 没有 `sprop-parameter-sets` 也能起播 |
| `key-int-max` | 默认自动间隔可能数秒，新观众要等很久才有可解码帧 |
| 优先 MJPEG 采集 | YUYV 640x480@30 需要 ~18 MB/s USB 带宽，UVC 相机常因此掉到 2/3 帧率 |
| 编码器前强制系统内存 | 否则 VA-API 可能拿到无法导入的 DMABUF，首帧即整条管线失败 |
| 剥离 ADTS 头 | `avenc_aac` 输出 ADTS，而 RTP MPEG4-GENERIC 自带 AU header |
| 采集 PTS 时间戳 | 用帧计数（每帧 +1/30s）会与真实时间漂移：相机实际只给 ~27.9 fps 时，流时钟慢 9%，播放器会周期性重同步、显示位置来回跳。应按采集 PTS 来，每轨归零并强制单调 |

音频采样率/声道可配置：`--mic-rate 44100 --mic-channels 2`（默认 48000/1），
采集端保持 ALSA 设备原生格式，`audioconvert + audioresample` 转换到配置值，SDP 与
RTP 时钟率随之改变（实测单声道麦克风可发布 44.1 kHz 立体声 AAC）。

硬件编码：`--hardware true` 会优先 `vpuenc_h264`/`v4l2h264enc`/`nvh264enc`/`vaapih264enc`，
都不可用时回落 `x264enc`；VA-API 在本机导入 DMABUF 失败的问题已通过强制系统内存规避。
没有硬件编码器时 1080p30 的 x264 约需 1–2 个核，嵌入式场景应优先用 SoC 硬编。

### H.264 + Opus（WebRTC 友好的音频）

Opus 是 WebRTC 的默认音频编码：如果同一个挂载点还要给 `/whep`、`/whip` 用，
用这条链就不用为 WebRTC 再转码一次音频。

```bash
cargo run -p rtflow --example camera_h264_opus --features "gstreamer,rtsp-server,logging" -- \
    --mic-device plughw:3,0 --audio-bitrate 48
# rtsp://127.0.0.1:8545/cam -> h264 640x480@30 + opus 48 kHz mono (PT 97)
ffprobe -rtsp_transport tcp -show_streams rtsp://127.0.0.1:8545/cam   # h264 + opus
```

```text
v4l2src ! image/jpeg,... ! jpegdec ! videoconvert ! x264enc ! h264parse ! appsink
alsasrc device=plughw:3,0 ! audioconvert ! audioresample
        ! audio/x-raw,rate=<8000|12000|16000|24000|48000>,channels=<1|2>
        ! opusenc bitrate=48000 ! appsink
```

| 项 | 说明 |
|---|---|
| RTP 时钟 | Opus 固定 48 kHz（RFC 7587 §7.1），与采集率无关；`--mic-rate` 只影响编码器输入 |
| 帧长 | 20 ms（960 样本），每帧一个访问单元 |
| payload type | 97（视频 H.264 用 96；`TrackDescription::opus_audio` 默认 96，示例里已改成分配的 PT 以免冲突） |
| 码率 | `--audio-bitrate`（kbit/s，默认 48） |
| 采样率 | 只接受 8000/12000/16000/24000/48000，其它值直接报配置错误 |

## 7. 降低延时

端到端延时由三段组成，各自有独立的开关：

| 来源 | 典型值 | 怎么调 |
|---|---|---|
| 编码管线（采集→解码→编码→推流） | 20–25 ms | 无需调整（`tune=zerolatency`，appsink `sync=false`） |
| 播放器启动必须从 IDR 开始 | 0 ～ 一个 GOP | `--gop 15`（0.5 s，默认）；服务端在 PLAY 时会主动请求关键帧 |
| 启动补帧（回放缓存） | 0 ～ 500 ms | `--startup-window-ms`（默认 0，不回放） |
| 播放器自身缓冲 | VLC 默认约 1 s | `vlc --network-caching=200`，或 工具 → 首选项 → 输入/编解码器 |

```bash
# 最低延时：0.5 s GOP + 不回放缓存 + 服务端强制关键帧
cargo run -p rtflow --example camera_h264_aac --features "gstreamer,rtsp-server,logging" -- \
    --mic-device plughw:3,0 --gop 15 --startup-window-ms 0
# VLC 侧
vlc --network-caching=200 rtsp://127.0.0.1:8544/cam
```

服务端在每次 PLAY 时通过 `keyframe_requests` 请求一个 IDR，GStreamer 采集源把它转成
上游 `GstForceKeyUnit` 事件，因此新观众不必等下一个定时关键帧。若换成不响应关键帧
请求的编码器，把 `--gop` 调小（例如 10）或把 `--startup-window-ms` 设为 300–500。

用 `rtflow-server` 或库 API 部署时，同样的开关是 `[rtsp] startup_replay = false`
（或 `ServerConfig::builder(addr).low_latency()`，可配 `startup_window`），
客户端库用 `ClientOptions::low_latency()`。实测（loopback，2 s GOP 的合成源）：
源响应关键帧请求时 PLAY→首帧约 32 ms（不回放）/ 7 ms（命中缓存回放），源不响应时
需等下一个 IDR（约一个 GOP）。两端与改动数据见
[docs/audits/2026-12-rtsp-latency.md](../audits/2026-12-rtsp-latency.md)。

## 8. 把编码作为 pipeline 元素（Transcoder）

如果不想用 `GstPipelineBuilder` 的"采集+编码"一体链路，可以用
`rtflow_gst::encode::Transcoder` 只做编码，把它插进 `rtflow_pipeline`：

```rust,ignore
use rtflow::gst::encode::{Transcoder, TranscoderConfig};

let transcoder = Transcoder::new(TranscoderConfig {
    width: 640, height: 480, fps: 30, bitrate_kbps: 2000,
    ..TranscoderConfig::default()          // input: Jpeg, output: H264
})?;
// 元素接口：非阻塞，编码器内部缓冲的帧在下一次 process() 返回
let _ = pipeline_builder.link("encode", transcoder);
```

- 输入 `AccessUnit { codec: Jpeg, .. }`（例如 `CameraSource` 的 MJPEG 帧），
  输出 Annex-B H.264，可直接进 mount、HLS、FLV、WebRTC 或录制。
- `process()` 不阻塞：帧交给编码线程，已完成的输出当次返回；编码队列满时丢新帧
  （实时优先）。
- 测试：`cargo test -p rtflow-gst --test transcoder -- --ignored`（需要
  `videotestsrc`/`jpegenc`/`x264enc`）。

## 9. 验证

```bash
cargo test -p rtflow-capture --features camera,microphone            # 单元测试
cargo test -p rtflow-capture --features camera --test device -- --ignored   # 真实设备
cargo run -p rtflow --example camera_live --features "capture,rtsp-server,logging" -- --list-formats
```

设备用例在无 `/dev/video0` 的机器上会跳过（打印提示后返回），不会让 CI 变红；
实际 CI 不含摄像头，靠单元测试与 Windows 交叉编译防止回归。
