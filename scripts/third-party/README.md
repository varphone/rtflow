# 第三方工具测试入口索引

本目录是操作入口；覆盖主张与最近结果见 [第三方工具测试矩阵](../../docs/architecture/third-party-test-matrix.md)。原则：这些测试不进入默认 `cargo test`。

## 调度

- `cargo xtask test third-party`：依次跑 cross 与 live555 两套 xtask harness；`RUN_RUST_THIRD_PARTY=1` 时追加 Rust 门控套件（interop、server ffmpeg 系列、gst transcoder）。
- 单跑：`cargo xtask test cross`；`cargo xtask test live555`；`cargo xtask test chrome`。

## 前置条件

| 工具 | 获取方式 | 相关环境变量 |
| --- | --- | --- |
| FFmpeg | 工作区自备静态构建 `~/.local/opt/ffmpeg/` 或系统 ffmpeg | `FFMPEG_BIN` / `FFPROBE_BIN` |
| live555 | 官网源码包构建 testProgs（`live555MediaServer`、`openRTSP`） | `LIVE555_DIR`（缺失时 harness 自动从官网 tarball 下载构建） |
| MediaMTX | 二进制放 `/tmp/mtx/mediamtx` 或 PATH | `MEDIAMTX_BIN` |
| GStreamer | 系统 gst-launch-1.0 与基础插件 | `GST_LAUNCH` |
| Chrome 无头壳 | Chrome for Testing 无头壳二进制 | `CHROME_BIN` |
| SRS / ZLMediaKit | 竞品性能对比需各自构建的服务端二进制（约定路径） | 见 `cargo xtask bench --help` |

## 性能对比

`RUN_BENCH=1` 只打印 bench 入口与前置说明（竞品二进制、服务器进程编排不在调度器内自动拉起）：性能对比用 `cargo xtask bench <rtsp|flv|glass|hls> <url> <秒>`，热路径基线用 `cargo xtask perf <label>`。
