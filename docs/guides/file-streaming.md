# 文件流设计与支持矩阵

## 数据流

```text
File / custom reader
        │ blocking Demuxer::next_sample
        ▼
bounded prefetch (default 8 samples)
        │ DTS/PTS wall-clock pacing
        ├── LocalPublisher → RTSP/RTP fan-out
        └── PipelineIngress → Element DAG
```

`Demuxer` 只输出编码后的 `DemuxedSample`，不解码、不转码。`FileSource` 把同步磁盘读取放入 `spawn_blocking` worker，异步任务负责实时节流、空闲暂停和投递。取消时先关闭预取接收端，再等待 worker，确保阻塞在 `blocking_send` 的线程能够退出。

## 格式矩阵

| 文件/容器 | 编码 | 处理 |
|---|---|---|
| MP4、MOV、M4A（含 fragmented MP4 sample table） | H.264、H.265、AAC；`alaw`/`ulaw` sample entry | 读取 DTS/PTS/CTTS/sample table；AVCC/HVCC 转 Annex-B；关键帧注入 VPS/SPS/PPS；AAC 去容器封装 |
| Matroska/MKV | H.264、H.265、AAC、A_MS/ACM G.711 | 支持 lacing、CodecPrivate、CodecDelay、TimestampScale、Cue/线性 seek |
| MPEG-TS、M2TS | H.264、H.265、ADTS AAC、约定 G.711 | PAT/PMT、连续计数、PES、PTS/DTS 33-bit 回绕；AAC PES 拆为独立 AU；支持 188/192 字节包 |
| WAV | PCMA、PCMU | RIFF chunk 扫描，格式 tag 6/7，按采样率切帧 |
| 裸流 | Annex-B H.264/H.265、ADTS AAC、PCMA、PCMU | 视频访问单元聚合；ADTS 去头；帧率/采样参数由 options 提供 |

Matroska/WebM 与 MP4 的 VP8/VP9/AV1/Opus/MP3 条目均已映射到对应 RTP 编码；MPEG-TS 支持 H.264/H.265、ADTS AAC、MP3（Layer I/II/III 分帧）、G.711，AC3 与字幕/数据轨不输出。MP4 多样本条目轨道会被跳过并告警。

## 公开接口

- `FileSource::open` / `open_async`：按扩展名自动选择后端，也可用 `ContainerFormat` 强制指定；异步服务启动路径优先使用后者，避免索引解析占用 runtime worker。
- `FileSource::description` / `duration`：注册 mount 前取得 SDP 所需轨道信息。
- `FileSource::play`：按时间戳推送给 `LocalPublisher`。
- `FileSource::play_into_pipeline`：按时间戳注入已有 Element DAG。
- `FileSource::into_demuxer`：交给自定义调度器或厂商媒体管线。
- `FilePlayback::{cancel, stop, wait}`：显式取消和可等待完成；Drop 也会取消。
- `FileSourceOptions`：格式、0.01–100 倍播放速率、起播位置、循环、空闲策略、预取和样本上限，以及裸流参数。

`LoopMode::Repeat(n)` 表示首次播放后再重复 n 次。`start_position` 会在每次循环开始时应用。MP4 视频 seek 会退到目标前的同步样本以保留解码前滚。

## 资源与零拷贝边界

- 预取队列和单样本大小均有硬上限；默认分别是 8 个样本和 8 MiB。
- MP4 sample table 和 Matroska 索引属于文件元数据，内存规模随 sample/cue 数量增长；payload 不会整文件缓存。
- 容器读取必须把文件字节放入一个拥有所有权的缓冲区。单 NAL AVCC/HVCC 转换用 `Bytes::slice` 复用存储；多 NAL 或参数集注入分配一次连续 Annex-B 缓冲区。
- 进入 `AccessUnit` 后，RTSP fan-out、RTP packetizer 和 pipeline 继续共享 `Bytes`；只有分片重组和系统调用边界发生必要拷贝。

## 共享文件 mount 与 VOD

当前 `MountConfig::Local + FileSource` 是共享播放时间线：所有客户端看到同一位置，适合循环宣传片、设备回放频道、告警片段广播和文件转直播。默认无订阅者时暂停，第一位订阅者到来后继续。

分段录制目录可通过 `RecordingVodSource + MountConfig::Vod` 进入每会话 VOD：每个客户端拥有独立 demux、`Range: npt=` 和 PLAY/PAUSE 游标，并复用 UDP/TCP RTP sender。运行示例：

```text
cargo run --example recording_vod_server -- recordings --mount /archive
```

普通 MP4/MKV/TS 的每会话 VOD 可实现同一 `VodSource` 接口；共享 `FileSource` 不会被隐式改成 N 份 reader。

### HLS 点播

录制目录或普通文件可作为 HLS VOD 源：`HlsVodEntry` 接受任意
`Arc<dyn VodSource>`（录制用 `RecordingVodSource`，文件用
`FileVodSource`），`HlsVodManager` 首次请求时用现有 fMP4 Segmenter
生成段并原子写入 `cache_dir/vod/{id}`，之后直接服务 playlist/segment。
生成失败不会暴露半成品；VOD playlist 使用 `EXT-X-ENDLIST`。
支持 `/vod/{id}/index.m3u8`、`init.m4s`、`{seq}.m4s`，播放器按段 seek。

### 服务端目录点播（rtflow-server `[vod]`）

服务端可把一个或多个文件目录挂载为点播源，客户端按相对路径直达，不需要为每个文件预配置发布路径：

```toml
[vod]
enabled = true

[[vod.directories]]
mount = "media"          # URL 前缀段（单个安全段，默认 media）
root = "./media"         # 本地目录
recursive = true         # 是否递归子目录（默认 true，深度上限 8）
```

- 扫描识别的扩展名：`.mp4/.mov/.m4v/.m4a/.mkv/.ts/.m2ts/.wav`；打不开的文件（损坏或编码不支持，如 WebM/VP9 第一期不支持）跳过并告警一次；
- 播放地址：HLS `/vod/{mount}/{相对路径去扩展名}/index.m3u8`、DASH `/dash-vod/{mount}/{相对路径去扩展名}/manifest.mpd`、RTSP `/{mount}/{相对路径}`（如 `rtsp://host:8554/media/sub/movie.mp4`，支持 `Range: npt=` seek）；条目清单（含 RTSP 路径）可通过 `GET /api/v1/vods` 查询；
- 扫描根会 canonicalize，符号链接逃逸出根的文件不会被暴露；子目录相对路径保持不变（空格/中文名建议按标准 URL 百分号编码访问，服务端会解码）；
- 后台每 2 秒刷新：新文件自动上架、删除自动下架，文件内容变化（mtime+大小指纹）会重建 HLS/DASH 缓存并替换 RTSP 挂载；播放鉴权遵循 `[paths]` 规则（无规则时默认放行，与现有行为一致）；
- 并发模型：HLS/DASH 分片由管理器按条目生成一次并缓存、所有客户端共享同一份分片文件；RTSP 每会话的同步解复用集中在固定数量（≤8）的 IO 线程池中批量读取（会话本身只是异步节拍任务，不再每会话占一个阻塞线程），线程池按源缓存已打开的 demuxer（每 worker 上限 32），顺序批次通常无需 seek；裸流等顺序格式的随机 seek 语义较弱（从头重新解析到目标位置）。
