# 第三方工具测试矩阵（兼容性与性能对比）

## 原则

- 默认 `cargo test` 只包含仓库内夹具可运行的 hermetic 测试：依赖外部工具、竞品二进制、浏览器或真实设备的兼容性与性能对比测试不进入默认 `cargo test`。
- Rust 侧的第三方场景套件以 `third-party` feature 门控（默认不编译）并保留既有 `#[ignore]`（双重门控），显式启用后运行；shell harness 与 bench 脚本是主要入口。
- 例外：分配预算断言（`tests/alloc`）是仓库内部回归门禁、不依赖第三方工具，保留在默认 `cargo test`；Criterion 热路径基准走 `cargo bench`，同样不经 `cargo test`。
- 本文档是入口索引：各协议 × 编解码的覆盖主张以 [协议矩阵](protocol-codec-matrix.md) 为准，本矩阵记录「用哪个第三方工具、跑哪个命令、最近一次结果在哪」。
- 测试与工具脚本统一以 Python 为实现语言（跨平台，规范入口为 `run.py` 等 `.py` 文件，原 `.sh` 仅为 POSIX 兼容垫片）；`scripts/chrome-smoke/cdp.mjs` 因依赖 Node 内置 WebSocket 例外保留。发布/运维类脚本（`publish-crates.sh`、`release-check.sh`、`regenerate-fixtures.sh`、`demo.sh`、`dash-smoke.sh`）暂保留 bash，不在统一范围。

## 工具矩阵

| 工具 | 覆盖场景 | 入口 | 默认 cargo test |
| --- | --- | --- | --- |
| FFmpeg | RTSP/RTMP/RTMPS/HLS/DASH/HTTP-FLV/WHIP/SRT 发布-拉流-解码矩阵（编解码、帧数、耗时） | `python3 scripts/cross-check/run.py` | 否 |
| FFmpeg | live555 harness 的发布端（H.264/H.265/VP9/AV1 发布到 rtflow） | `python3 scripts/rtsp-live555-check/run.py` | 否 |
| FFmpeg | Rust 侧场景：`interop` 套件、server 的 dash/srt_pull/srt_push/srt_encryption/streaming | `cargo test --features third-party ...`（见下） | 否（feature 门控） |
| GStreamer | RTSP 拉流解码、SRT 发布、gst 转码管线 | `python3 scripts/cross-check/run.py`（gst 段）；`cargo test -p rtflow-gst --features third-party --test transcoder -- --ignored` | 否 |
| MediaMTX | rtflow 代理拉 MTX 发布、MTX 拉 rtflow HLS | `python3 scripts/cross-check/run.py`（mediamtx 段，需 `MEDIAMTX_BIN` 或 `/tmp/mtx/mediamtx`） | 否 |
| SRS | 延时与 CPU 对比（无协议互通矩阵） | `python3 scripts/bench/bench.py ...` + 对比报告 | 否 |
| ZLMediaKit | 延时与 CPU 对比（无协议互通矩阵） | `python3 scripts/bench/bench.py ...` + 对比报告 | 否 |
| live555 | RTSP 对话探针、双向拉推流（容器/编码/TCP/UDP）、Digest 鉴权 | `python3 scripts/rtsp-live555-check/run.py` | 否 |
| Chrome（无头） | WHEP 与 HLS 浏览器播放冒烟、WebRTC 延时（含 rVFC 帧号） | `python3 scripts/chrome-smoke/run.py`、`scripts/bench/bench.py` 的 webrtc 模式 | 否 |
| Python 标准库 | RTMPS 发布客户端（TLS 握手、Enhanced RTMP 发送） | `python3 scripts/cross-check/run.py`（rtmps 段，`scripts/cross-check/rtmps_publish.py`） | 否 |

## 性能对比

- `scripts/bench/bench.py` 是竞品性能对比入口（glass 绝对延时、裸 RTP 首包、HLS 加入、CPU 采样、WebRTC 延时），竞品二进制（SRS/ZLMediaKit/MediaMTX）从环境变量/约定路径取得，见 `scripts/third-party/README.md` 前置条件；历史结果见 [竞品基准报告](../audits/2026-12-26-competitor-benchmark.md)。
- `scripts/perf-baseline.sh` 跑 Criterion 热路径基准（RTP 发送、挂载扇出、FLV 编码、解包）并保存基线，走 `cargo bench`，不进 `cargo test`。

## 已知预期失败（XFAIL）

- GStreamer `srtclientsink` 丢 SPS/IDR（libsrt 发送端问题，MediaMTX 与 gst 回环对照确认）。
- MediaMTX 转发 rtflow AV1 时丢关键帧（直拉与 HLS 中介路径正常）。
- live555 的 VP9 描述符 B/E 位布局与标准差一位，且无 AV1 解包器（其自洽但与 ffmpeg/WebRTC 不互通）。
- MP2T 节目流（payload 33）暂无 TS-over-RTP 摄入（功能缺口，非对照错误）。
- Chrome AV1（WHEP 与 HLS 浏览器播放）当前失败：ffmpeg 9.1 发布 AV1 后 WHEP 返回「mount not found」、HLS 清单加载失败（HLS VP9 与 cross-check 的 ffmpeg 解码路径正常）；原 bash 版同构复现，属发布端变更后的既有问题，非脚本移植回归，AV1 协商（profile/fmtp）待跟进。
细节见 [live555 互通报告](../audits/2026-12-26-live555-rtsp-conformance.md) 与 `scripts/cross-check/run.py` 输出。

## 运行方式

- 全部兼容性套件一键调度：`python3 scripts/third-party/run_all.py`（cross-check + live555；`RUN_RUST_THIRD_PARTY=1` 追加 Rust 门控套件）。
- Rust 门控套件单独运行：`cargo test -p rtflow --features third-party --test interop -- --ignored`；`cargo test -p rtflow-server --features third-party --test dash --test srt_pull --test srt_push --test srt_encryption --test streaming`；`cargo test -p rtflow-gst --features third-party --test transcoder -- --ignored`。server 的 ffmpeg 系列测试内部自带「无 ffmpeg 则跳过」，但默认仍不编译。
- 维护规则：新增第三方场景先进本矩阵与 `scripts/`，禁止给默认 `cargo test` 引入外部二进制依赖；仓库内夹具可覆盖场景应优先沉淀为 hermetic 测试。
