# 第三方工具测试入口索引

本目录是操作入口；覆盖主张与最近结果见 [第三方工具测试矩阵](../../docs/architecture/third-party-test-matrix.md)。原则：这些测试不进入默认 `cargo test`。

## 调度

- `python3 scripts/third-party/run_all.py`：依次跑 cross-check 与 live555 两套 shell harness；`RUN_RUST_THIRD_PARTY=1` 时追加 Rust 门控套件（interop、server ffmpeg 系列、gst transcoder）。
- 单跑：`python3 scripts/cross-check/run.py`；`python3 scripts/rtsp-live555-check/run.py`。

## 前置条件

| 工具 | 获取方式 | 相关环境变量 |
| --- | --- | --- |
| FFmpeg | 工作区自备静态构建 `~/.local/opt/ffmpeg/` 或系统 ffmpeg | `FFMPEG_BIN` / `FFPROBE_BIN` |
| live555 | 官网源码包构建 testProgs（`live555MediaServer`、`openRTSP`） | `LIVE555_DIR`（缺失时 harness 自动从官网 tarball 下载构建） |
| MediaMTX | 二进制放 `/tmp/mtx/mediamtx` 或 PATH | `MEDIAMTX_BIN` |
| GStreamer | 系统 gst-launch-1.0 与基础插件 | `GST_LAUNCH` |
| Chrome 无头壳 | `scripts/chrome-smoke/` 所需（见其 run.sh） | 见脚本头注释 |
| SRS / ZLMediaKit | 竞品性能对比需各自构建的服务端二进制（bench.py 约定路径） | 见 `scripts/bench/bench.py` 头注释 |

## 性能对比

`RUN_BENCH=1` 只打印 bench 入口与前置说明（竞品二进制、服务器进程编排不在调度器内自动拉起）：性能对比用 `python3 scripts/bench/bench.py ...`，热路径基线用 `bash scripts/perf-baseline.sh <label>`。
