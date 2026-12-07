# 内置测试源（`test-source`）

`rtflow::source::SyntheticSource`（feature `test-source`）向本地 mount 注入**真实可解码**
的编码流，用于 RTSP 演示、播放器冒烟和 CI，无需外部编码器。

```rust,ignore
let mount = server
    .register_mount("/camera".into(), MountConfig::Local { description })
    .await?;
SyntheticSource::spawn(
    mount.publisher()?,
    description,
    SyntheticSourceConfig { fps: 25, keyframe_interval: 25 },
)?;
```

## 发送内容

| 轨道 | 载荷 |
|---|---|
| H.264 / H.265 | 176×144 测试图案，1 秒 GOP（10 帧） |
| VP8 / VP9 / AV1 | 10 帧 GOP，IVF 帧边界 |
| MPEG-4 Part 2 / H.263 | 10 帧 GOP，对应码流的 elementary stream |
| JPEG | 10 个完整 MJPEG 帧（打包时按 RFC 2435 去头） |
| AAC / Opus / MP3 / G.726（16/24/32/40） | 1 秒 440 Hz 音调，真实编码包 |
| PCMA / PCMU | 运行时生成的 20 ms G.711 音调包 |

视频时间戳按 `clock_rate / fps` 推进；音频按各编码真实包时长推进（G.711/G.726 20 ms、
AAC 1024 样本、Opus 960 样本、MP3 1152 样本）。关键帧间隔控制 GOP 循环，各轨独立。
共 17 种 codec（15 个内嵌样本 + 运行时生成的 G.711 两种）。

## 样本与再生

- 样本以 `RTS1` 格式内嵌在 `crates/rtflow-source/src/assets/*.bin`（`include_bytes!`），
  离线可用，运行时不依赖 FFmpeg/GStreamer。
- 仅在 `test-source` feature 下编译，不在 `full` 中。
- 重新生成：`python3 scripts/gen-test-source-samples.py`（需要宿主机 FFmpeg）。

## 测试

```bash
cargo test -p rtflow --features test-source --test rtsp
```

第二个用例让 FFmpeg 解码每个 codec；宿主机没有 FFmpeg 时按约定跳过而不是失败
（见 [testing.md](testing.md)）。
