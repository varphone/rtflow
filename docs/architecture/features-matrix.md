# Features 矩阵（规范化）

本文件是 rtflow 产品裁剪的单一口径：每个 Cargo feature 的分组、包含的
crate 与能力、默认是否开启，以及常用产品形态的裁剪配方。

## 设计原则

1. 核心层恒定在场：rtflow-core、rtflow-media、rtflow-rtsp、rtflow-rtcp、
   rtflow-rtp、rtflow-mount、rtflow-pipeline 以及 rtflow-server 的
   watchdog 基础设施不设开关（没有它们上层协议无法工作）。
2. 协议与格式按需开关：每个网络协议、每种容器格式一个 feature，
   命名为小写 kebab-case 的能力名（rtmp、srt、webrtc、dash、mp4、mkv）。
3. 预设只组合、不发明：full 与 server-bundle 是常用组合的别名，
   不包含任何预设所独有的代码路径。
4. crate 级细粒度 feature 与 facade feature 一一对应（如
   rtflow-webrtc/turn、rtflow-file/mp4），裁剪可以下探到单 crate。
5. 专家级开关保持独立：srtp、multicast、gstreamer、capture-*、
   third-party 不进任何预设。

## Feature 分组

| 分组 | Feature | 启用内容 | 在 full 中 |
|---|---|---|---|
| 客户端 | rtsp-client | rtflow-rtsp-client | 是 |
| 服务器 | rtsp-server | rtflow-rtsp-server | 是 |
| 协议 | rtmp | dep rtflow-rtmp（含其 tls） | 是（经 media-protocols） |
| 协议 | srt | dep rtflow-srt | 是（经 media-protocols） |
| 协议 | webrtc | http-server + dep rtflow-webrtc（含 turn） | 是（经 media-protocols） |
| 协议 | dash | hls + dep rtflow-dash | 是（经 media-protocols） |
| 播放 | http-server | dep rtflow-http | 是 |
| 播放 | http-flv | http-server + dep rtflow-http-flv | 是 |
| 播放 | ws-flv | http-flv + rtflow-http-flv/ws | 是 |
| 播放 | hls | http-server + mp4 + dep rtflow-hls | 是 |
| 格式 | mp4 | rtflow-file/mp4 | 是 |
| 格式 | mkv | rtflow-file/mkv | 是 |
| 存储 | file-storage | dep rtflow-file + dep rtflow-storage | 是 |
| 安全 | tls | 五个 crate 的 tls 子 feature | 是 |
| 安全 | srtp | dep rtflow-srtp + rtsp/rtsp-client/rtsp-server 的 srtp | 否 |
| 运维 | metrics | dep rtflow-metrics + 九个 crate 的 metrics 子 feature | 是 |
| 运维 | ha | dep rtflow-ha（主备看门狗/心跳） | 否（服务端二进制开启） |
| 运维 | logging | dep tracing-subscriber 初始化助手 | 是 |
| 设备 | capture-camera | dep rtflow-capture/camera（Linux V4L2） | 否 |
| 设备 | capture-microphone | dep rtflow-capture/microphone（Linux ALSA） | 否 |
| 设备 | capture | capture-camera + capture-microphone（聚合别名） | 否 |
| 设备 | onvif-discovery | dep rtflow-onvif-discovery（WS-Discovery + SOAP） | 是 |
| 网络 | multicast | rtsp/rtsp-client/rtsp-server 的 multicast | 否 |
| 适配 | gstreamer | dep rtflow-gst（系统 GStreamer 库） | 否 |
| 组合 | protocol-gateway | dep rtflow-protocol-gateway（多协议编排） | 否 |
| 工具 | rtsp-framing | dep rtflow-rtsp-framing（低层帧器，fuzz/工具用） | 否 |
| 工具 | test-source | dep rtflow-test-source（合成测试源） | 否 |
| 工具 | third-party | 空标记（第三方互通测试专用，默认不编译） | 否 |
| 工具 | shm | dep rtflow-shm（memfd 共享内存摄入） | 否 |
| 管理 | admin | http-server + rtsp-server + hls + dep rtflow-admin | 否（服务端二进制开启） |

预设别名：

- full（facade 默认 = full）：核心服务器全量——tls、mp4、mkv、rtsp-client、rtsp-server、file-storage、metrics、http-server、http-flv、hls、ws-flv、logging、media-protocols（dash/rtmp/srt/webrtc）、onvif-discovery。
- server-bundle：单机部署全集（protocol-gateway + rtsp-client + rtsp-server + tls + metrics + http-server + http-flv + hls + ws-flv + rtmp + srt），面向嵌入式多协议网关的最小可跑集合。
- media-protocols：dash + rtmp + srt + webrtc 四个网络协议的聚合。
- capture：capture-camera + capture-microphone 的聚合别名。

## 裁剪配方

- 纯 RTSP 客户端（嵌入式最小）：--no-default-features --features rtsp-client
- 仅播放端点（HLS/FLV）：--no-default-features --features hls,http-flv
- 多协议网关：--features server-bundle
- 完整服务器：--features full，或直接使用 rtflow-server 二进制
  （其 Cargo 已固定开启 full + admin + media-protocols + srtp +
  multicast + logging + ha + shm）
- WebRTC 但不要内置 TURN：rtflow-webrtc --no-default-features
  （turn 为该 crate 的默认 feature，关掉即不编译 TURN 中继与
  hmac/md-5/sha1 依赖；facade 的 webrtc feature 显式开启 turn，
  需要无 TURN 时直接依赖 rtflow-webrtc 并关默认 feature）
- 摄像头采集：--features capture-camera（或 capture-microphone 按需叠加）

## crate 级 feature 约定

- metrics：各 crate 的计数埋点开关，facade 的 metrics 聚合开启全部；
  关闭后计数代码不编译、注册表读数恒零。
- tls：各 crate 的 TLS 能力（rustls），facade 的 tls 聚合。
- turn（仅 rtflow-webrtc）：TURN 中继模块与 hmac/md-5/sha1 依赖。
- mp4/mkv（仅 rtflow-file）：容器解析实现。
- camera/microphone（仅 rtflow-capture）：Linux 设备后端。
- shm（仅 rtflow-shm）：memfd 共享内存摄入（Linux）；facade 的 shm 聚合。

服务端二进制（rtflow-server）的产品形态不在 facade feature 裁剪范围：
它按 Cargo.toml 中钉死的 feature 列表发布，HA/转码/管理面等能力以
配置段开关（[ha]、[[transcode]]、[http] admin 等），无对应配置即零成本待机。
