# 示例程序与联调指南

示例源码按域分组在 `crates/rtflow/examples/{server,client,protocols,gateway,embedded}/`，
`whep_probe.rs` 位于 `crates/rtflow/examples/` 根目录，静态资源在 `crates/rtflow/examples/assets/`；
命令统一用 `--example <name>`，并按示例的 `required-features` 或下文命令提供 feature。所有示例都是
可运行 CLI，先 `cargo run --example <name> -- --help` 看参数；日志用 `RUST_LOG` 控制。
RtspServer 默认监听 `0.0.0.0:8554`，`--listen 127.0.0.1:0` 可用系统分配端口。

## 示例总览

| 示例 | 域 | 用途 |
|---|---|---|
| `camera_live` | server | 本机 V4L2 摄像头/ALSA 麦克风直推 RTSP（MJPEG） |
| `camera_h264_aac` | server | GStreamer 采集编码 H.264 + AAC 直播 |
| `camera_h264_opus` | server | GStreamer 采集编码 H.264 + Opus 直播 |
| `local_source` | server | 模拟硬件编码器回调，推 H.264/G.711 等合成帧到 mount（需 `test-source`） |
| `file_server` | server | MP4/MKV/TS 文件转 RTSP，支持循环/限速/空闲暂停 |
| `pipeline_server` | server | `IdentityElement → PublisherSink` DAG 演示 |
| `publisher_server` | server | 接收外部 RTSP ANNOUNCE/RECORD 发布 |
| `authenticated_server` | server | Basic/Digest 鉴权与按路径角色 |
| `recording_vod_server` | server | 录制 + VOD 回放（`file-storage`） |
| `hls_server` | server | HLS 直播输出 |
| `dash_server` | protocols | DASH 直播输出 |
| `http_flv_server` | server | HTTP-FLV / WS-FLV 输出 |
| `rtmp_server` | protocols | RTMP 进流 |
| `srt_server` | protocols | SRT 进流 |
| `webrtc_server` | protocols | WHIP 发布 + WHEP 播放 |
| `proxy_server` | server | 按需拉流代理（上游 RTSP → 本地 mount） |
| `live_vod_gateway` | gateway | RTMP 推流 + HLS 直播/点播 + 管理台 |
| `multi_protocol_gateway` | gateway | RTSP/RTMP/SRT/HLS 同进程编排 |
| `play_client` | client | RTSP 播放客户端（传输选择/重连/认证/落盘） |
| `ipc_camera` | embedded | HiMPP 双码流 + 网页播放（WS-FLV/HTTP-FLV/HLS） |
| `live_stream_demo` | server | Publisher + FFmpeg + GStreamer 一键联调 |
| `ffmpeg_live_publish` | embedded | FFmpeg testsrc2/sine 动态推流 |
| `gstreamer_live_play` | protocols | GStreamer 拉流/解码/播放（含 headless） |
| `whep_probe` | — | WHEP 客户端探测（延迟/首帧；需 `--features webrtc`） |
| `mem_probe` | client | 进程内存采样（配合嵌入式预算） |

## 本地编码源

```bash
cargo run --example local_source --features "test-source,rtsp-server" -- --mount /camera --codecs h264,pcma --fps 25
cargo run --example play_client -- rtsp://127.0.0.1:8554/camera --transport tcp --max-frames 100
```

`local_source` 模拟硬件编码器回调，把已编码的 `Bytes` 直接交给 `LocalPublisher`；
载荷用于协议联调，不代替实际编码器。`--codecs` 支持 H.264/H.265/AAC/G.711/Opus 等，
具体见 `cargo run --example local_source --features "test-source,rtsp-server" -- --help` 与 [test-source.md](test-source.md)。

## 本机摄像头与麦克风

```bash
cargo run -p rtflow --example camera_live --features "capture,rtsp-server,logging"
cargo run -p rtflow --example camera_h264_aac --features "gstreamer,rtsp-server,logging" -- --mic-device plughw:3,0
cargo run -p rtflow --example camera_h264_opus --features "gstreamer,rtsp-server,logging" -- --mic-device plughw:3,0
```

`camera_live` 走 V4L2/ALSA，需要 `capture`（Linux 设备后端）；`camera_h264_aac` /
`camera_h264_opus` 走 GStreamer 采集编码，需要 `gstreamer` 与系统插件。参数与排查见
[camera.md](camera.md)。

## 播放客户端（play_client）

`play_client` 演示 `rtflow::client::RtspClient`：连接、拉流、可选落盘。

```bash
# 传输：udp / tcp / auto（auto 在 SETUP 461 时回退 TCP interleaved）
cargo run --example play_client -- rtsp://127.0.0.1:8554/camera --transport tcp

# 断线重连（connect_reconnecting，指数退避；401 等永久错误立即终止）
cargo run --example play_client -- rtsp://127.0.0.1:8554/camera --reconnect --duration 60

# 认证 + 限时拉取 + 落盘
cargo run --example play_client -- rtsp://127.0.0.1:8554/secure \
  --username viewer --password viewer-secret --duration 10 --output-dir /tmp/out
```

非重连模式每 5 秒打印 RTCP 质量快照；`RUST_LOG=rtflow=debug` 可看会话 ID、传输协商与
keep-alive 细节。

## 文件转 RTSP

```bash
cargo run --example file_server -- tests/fixtures/h264-aac.mp4 \
  --mount /movie --plays 0 --rate 1.0 --pause-when-idle true
cargo run --example play_client -- rtsp://127.0.0.1:8554/movie --duration 5 --output-dir /tmp/out
```

输出目录按轨道保存裸编码数据：H.264/H.265 为 Annex-B，AAC 为不带 ADTS 头的访问单元，
G.711 为裸 A-law/μ-law。

## 按需拉流代理

```bash
cargo run --example proxy_server -- rtsp://192.0.2.10/live/main \
  --mount /proxy --upstream-transport tcp --username camera --password secret
```

代理在首个下游 PLAY 时连接上游，最后一个订阅者离开并超过 idle grace 后停止；
日志周期输出 `ProxyState`、订阅者与 RTP 统计。详见 [proxy.md](proxy.md)。

## 接收外部发布

```bash
cargo run --example publisher_server -- --mount /ingest --codecs h264,aac
ffmpeg -re -i input.mp4 -c copy -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/ingest
```

Rust 侧发布：

```rust,ignore
let publisher = RtspClient::publish(
    "rtsp://127.0.0.1:8554/ingest",
    media,
    ClientOptions::builder().transport(UpstreamTransport::Udp).build()?,
)
.await?;
publisher.push(frame).await?;
```

`live_vod_gateway` 开启 `ServerConfig::dynamic_publishers` 后无需预注册，可直接推：

```bash
ffmpeg -re -i input.mp4 -c copy -rtsp_transport udp -f rtsp rtsp://127.0.0.1:8554/live/cam
```

HLS 可在 `/hls/live/cam/index.m3u8` 拉取。

## RTMP 推流 + HLS 直播/点播 + 控制台

```bash
cargo run --example live_vod_gateway \
  --features "protocol-gateway,rtsp-server,rtmp,hls,http-flv,file-storage,mp4,mkv,admin" \
  --vod-file demo=tests/fixtures/h264-aac.mp4 --vod-cache /tmp/vod-cache
```

- OBS：服务器 `rtmp://127.0.0.1:1935/live`，串流密钥 `cam`；凭据模式 `cam?token=<HMAC>`。
- 管理台：`http://127.0.0.1:3000/admin`（示例账号 `admin` / `rtflow-admin`，生产必须覆盖）。
- HLS 直播 `/hls/live/cam/index.m3u8`；VOD `/vod/demo/index.m3u8`。

## IPC 摄像头 + 网页播放

```bash
cargo run --example ipc_camera -- --audio aac
# 浏览器打开 http://127.0.0.1:3000/ —— 自动列出 /cam/main、/cam/sub
# RTSP: vlc rtsp://127.0.0.1:8554/cam/main
```

网页页面由 `rtflow_http_flv::web::create_web_player_handler` 生成，三种协议一键切换
（断流自动重连）：

| 模式 | URL | 延迟 | 播放器 |
|---|---|---|---|
| WS-FLV | `ws://host:8088/cam/main.flv` | 最低 | mpegts.js |
| HTTP-FLV | `http://host:3000/cam/main.flv` | 低 | mpegts.js |
| HLS | `http://host:3000/cam/main.m3u8` | 1–3 s | hls.js / Safari |

默认端口：RTSP `8554`、页面/HTTP-FLV/HLS `3000`、WS-FLV `8088`；`--no-web` 只保留 RTSP。
mpegts.js/hls.js 从 CDN（jsdelivr，回退 unpkg）加载；离线内网请自托管
`crates/rtflow-http-flv/src/player.html` 里的两个 `<script>`。

## 动态实时串流（FFmpeg / GStreamer）

```bash
cargo run --example live_stream_demo                      # 一键：Publisher + FFmpeg + GStreamer
cargo run --example live_stream_demo -- --play-audio      # 同时播放音频
cargo run --example live_stream_demo -- --headless --duration 10   # CI/无显示

cargo run --example ffmpeg_live_publish -- rtsp://127.0.0.1:8554/ingest \
  --transport tcp --size 1280x720 --fps 25 --audio true
cargo run --example gstreamer_live_play -- rtsp://127.0.0.1:8554/ingest \
  --transport tcp --latency-ms 100 --audio true
```

FFmpeg 用 `testsrc2`/`sine` 动态生成，不读临时媒体文件；GStreamer 默认解码播放视频，
`--headless` 用 `fakesink` 验证解包/解码。三个示例都支持 `--duration` 并回收子进程。
依赖：`ffmpeg`（含 libx264 与原生 AAC）、`gstreamer1.0-tools` 及
plugins-base/good/bad/ugly、`gstreamer1.0-libav`。

## 鉴权与角色

```bash
cargo run --example authenticated_server -- --mode digest
cargo run --example play_client -- rtsp://127.0.0.1:8554/secure \
  --username viewer --password viewer-secret
ffmpeg -re -i input.mp4 -c copy -f rtsp \
  rtsp://publisher:publish-secret@127.0.0.1:8554/secure-ingest
```

示例为读取和发布配置不同凭据；Publisher mount 的 SETUP/ANNOUNCE/RECORD 按
`AccessRole::Publish` 鉴权。

## 其他

- `pipeline_server`：展示 `IdentityElement → PublisherSink` DAG、有界 ingress 与自定义 Element。
- `webrtc_server`：WHIP 发布 + WHEP 播放，运行命令为
  `cargo run --example webrtc_server --features "webrtc,http-server,rtsp-server"`；`whep_probe` 是 WHEP 客户端探测工具
  （`cargo run --example whep_probe --features webrtc -- --help`）。
- `mem_probe`：进程内存采样，配合 [embedded.md](embedded.md) 的预算表使用。
- `live_stream_demo --timeline uptime|unix|absolute`：NPT 模式，见
  [absolute-timeline.md](absolute-timeline.md)。

## 测试与夹具

默认测试不依赖系统媒体工具：

```bash
cargo test --workspace --all-targets
cargo build --examples
```

`tests/fixtures` 覆盖 MP4/MOV/fMP4、MKV、TS/M2TS、WAV 与裸流；重新生成：

```bash
cargo xtask fixtures
(cd tests/fixtures && sha256sum -c SHA256SUMS)
```

真实互操作测试标记为 ignored（CI 的 `media-interop` 任务安装工具后强制执行）：

```bash
cargo test -p rtflow --test interop -- --ignored --nocapture gstreamer_interop
cargo test -p rtflow --test interop -- --ignored --nocapture ffmpeg_publish_interop
cargo test -p rtflow --test storage -- --ignored --nocapture file_stream
```