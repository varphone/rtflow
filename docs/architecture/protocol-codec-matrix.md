# 协议 × 编解码支持矩阵（当前实现口径）

本文是协议与编解码支持的单一事实口径：每一格状态都以当前代码路径为准（协商映射、打包/解包、封装生成、门控）。状态：✅ 支持（有测试证据）、🟡 部分（单向或门控）、❌ 不支持（明确行为：415/跳过并告警/不注册轨道）。

## 1. 协议面

| 协议 | 服务端 | 客户端/拉流 | 备注 |
|---|---|---|---|
| RTSP 1.0 | ✅ 发布接入+播放 | ✅ 拉流/发布 | UDP/TCP/组播；2.0 明确 505；与 live555 2026.12.26 双向互通验证（`cargo xtask test live555`，见[审计报告](../audits/2026-12-26-live555-rtsp-conformance.md)） |
| RTP/RTCP/SRTP | ✅ | ✅ | SRTP 原地加解密 |
| RTMP | ✅ 发布接入+播放（RTMPS 经 `[rtmp.tls]` 启用） | ✅ 拉流（`[rtmp] pull`）/发布（`[rtmp] push`） | Enhanced RTMP（HEVC/VP9/AV1/Opus/AC3） |
| SRT | ✅ 监听接入 | ✅ Caller 推送 + 服务器拉流代理 | 加密可选；TS 内识别 H264/H265/AAC/AC3/EAC3/SCTE-35，CEA-608/708 内嵌提取、teletext 字幕提取 |
| WebRTC WHIP | ✅ 发布接入 | ❌ Rust 发布客户端未提供 | 浏览器/OBS 发布 |
| WebRTC WHEP | ✅ 播放 | ✅ Rust 客户端播放 | 含 DataChannel（含字幕 cue 通道）、重协商、ICE restart、内置 UDP TURN 中继 |
| HLS | ✅ live/VOD/LL | —（输出） | fMP4；MSE 可播集门控见 §2 |
| DASH | ✅ live/VOD/LL | —（输出） | 经典与 LL 门控见 §2 |
| HTTP-FLV / WS-FLV | ✅ 播放 | — | 经典 FLV 映射见 §2 |
| ONVIF | ✅ 发现 | ✅ 凭据解析 | WS-Discovery + SOAP |

## 2. 编解码 × 协议（方向：入=发布进站，出=播放出站）

| 编解码 | RTSP | RTMP | SRT(TS) | WebRTC | HLS/DASH | HTTP-FLV | 文件 |
|---|---|---|---|---|---|---|---|
| H.264 | ✅ 入/出 | ✅ 入/出 | ✅ | ✅ 入/出 | ✅ | ✅ | ✅ MP4/MKV |
| H.265 | ✅ 入/出 | ✅ 入/出（Enhanced） | ✅ | ✅ 入/出 | ✅ | ✅ | ✅ MP4/MKV |
| VP8 | ✅ 入/出 | ❌ 忽略 | ❌ TS 无 | ✅ 入/出 | ✅ 经典 HLS/DASH；LL-DASH ❌（transmux 无 VP8 配置） | ❌ FLV 无映射 | ✅ MKV(`V_VP8`)/MP4(`vp08`) |
| VP9 | ✅ 入/出 | ✅ 入/出（Enhanced） | ❌ | ✅ 入/出 | ✅ 经典 HLS/DASH；LL-DASH ❌（transmux 无 VP9 配置） | ❌ | ✅ MP4(`vp09`)/MKV(`V_VP9`) |
| AV1 | ✅ 入/出 | ✅ 入/出（Enhanced） | ❌ | ✅ 入/出 | ✅ 经典 HLS/DASH；LL-DASH ❌（transmux 无 AV1 配置） | ❌ | ✅ MP4(`av01`)/MKV(`V_AV1`) |
| JPEG | ✅ 入/出 | ❌ | ❌ | ❌ | ❌ | ❌ | 🟡 仅原始 AnnexB/文件源 |
| H.263 / MPEG-4 | ✅ 入/出（遗留） | ❌ | ❌ | ❌ | ❌ | ❌ | 🟡 原始源 |
| AAC | ✅ 入/出 | ✅ 入/出 | ✅ | ✅ 入/出（额外注册） | ✅ | ✅ | ✅ MP4/MKV |
| AC3/E-AC-3 | ✅ 入/出 | ✅ 入/出（Enhanced） | ✅ | ❌ | HLS/VOD ✅；DASH live ❌ | ✅（Enhanced） | ✅ MP4/MKV/TS |
| Opus | ✅ 入/出 | ✅ 入/出（Enhanced Audio） | ❌ TS 私有流未识别 | ✅ 入/出 | ✅ 经典 HLS/DASH；LL-DASH ❌ | ❌ 经典 FLV 无 | ✅ MP4(`Opus`)/MKV(`A_OPUS`) |
| PCMA/PCMU | ✅ 入/出 | ✅ 入/出 | ❌ | ✅ 入/出 | ❌ MSE 不支持（真机证据，维持排除） | ✅ | ✅ WAV/MP4(alaw/ulaw)/MKV(ACM) |
| MP3 | ✅ 入/出 | ✅ 入/出 | ❌ PMT 未识别 | ❌ | ❌ | ✅ | ✅ MP4(`.mp3`)/MKV(`A_MPEG/LAYER`) |
| G.726 | ✅ 入/出 | ❌ | ❌ | ❌ | ❌ | ❌ | 🟡 仅 RTP 直通 |
| G.722 | ✅ 入/出（静态 PT 9，RTP 时钟 8000） | ❌ | ❌ | ✅ 入/出 | ❌ | ❌ | ❌ |
| Text（字幕） | ✅ 入/出（T140） | ❌ | ✅ 入（CEA-608/708、teletext 提取） | ❌ | ✅ VOD/live/LL-HLS WebVTT rendition | ❌ | ✅ MP4 tx3g/MKV/TS(608/708/teletext) |
| Scte35（元数据） | ❌（SDP 不协商） | ❌ | ✅ 入（TS 0x86） | ❌ | ✅ fMP4 emsg（HLS/DASH） | ❌ | ✅ TS |

## 3. 明确不支持（有意为之，非缺陷）

- RTSP/2.0（505）、MoQ/WebTransport、RTP-over-QUIC：未形成主流生产部署。
- H.266/VVC、FLAC、AC-3/DTS、MPEG-2 视频：编码器与浏览器支持未成熟。
- WebRTC SVC（可伸缩视频编码的层内子层）转发：仍只按整层转发，多 SSRC simulcast 已全量支持（见 webrtc-matrix）。
- DRM、转码梯子：不在支持范围（转码仅 GST JPEG→H.264 单路径）。

## 4. 证据与测试索引

- SDP 映射与静态类型：`crates/rtflow-rtsp/src/sdp/mod.rs`
- WebRTC 门控：`crates/rtflow-webrtc/src/whep/handler.rs`、`whip.rs` negotiated_codec
- RTMP Enhanced：`crates/rtflow-rtmp/src/flv.rs`（FourCC hvc1/vp09/av01/Opus）
- HLS 门控与条目：`crates/rtflow-hls/src/segmenter/{mod,entries}.rs`；DASH：`crates/rtflow-dash/src/{lib,ll,mpd}.rs`
- 文件解复用：`crates/rtflow-file/src/{mp4,matroska}.rs`
- 互操作用例（需 ffmpeg/GStreamer，ignored）：`crates/rtflow/tests/interop/`
