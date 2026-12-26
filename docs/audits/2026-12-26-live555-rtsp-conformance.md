# 2026-12-26 以 live555 为参考的 RTSP 协议互通测试

## 结论摘要

- 以 live555 官方最新版（2026.12.26）为参考实现，对 rtflow 的 RTSP 客户端与服务端各做了双向互通、原始对话探针与鉴权测试：最终结果 14 项通过、0 失败、4 项已知预期失败（参考端怪癖或已记录的能力缺口，均有证据链）。
- 对话探针共 86 项断言（两组 live555 文件源 + 一组 rtflow 直播）全部通过；核心方法（OPTIONS、DESCRIBE、SETUP、PLAY、PAUSE、TEARDOWN、GET_PARAMETER、SET_PARAMETER）与错误处理（400、404、454、461）在两家之间一致。
- 本轮发现并修复 4 类真实互通缺陷：会话级 `a=control:*` 被拼进媒体控制路径导致 SETUP 全部 404、TCP 交错客户端不能处理「媒体先于 PLAY 响应」、直播 PLAY 有界 Range 回 457、MP3 解包只认 marker 位导致 live555 MP3 拉流只剩首帧。每项均有回归测试。
- 剩余已知缺口：MP2T 节目流（payload 33）暂无 TS-over-RTP 摄入；直播挂载不支持 seek（`npt=5-`/`clock=` 回 457，VOD 挂载支持）。live555 的 VP9 描述符位布局与标准差一位、且无 AV1 解包器，两项属参考端限制，不在 rtflow 侧做兼容 shim。

## 测试环境与方法

- 参考实现：live555 官网最新源码包 `live.2026.12.26.tar.gz`，构建其 `testProgs` 与 `mediaServer`，使用 `live555MediaServer`（文件源服务端）与 `openRTSP`（客户端）两个官方工具。
- 被测对象：rtflow 服务端与 RTSP 客户端（含代理拉流）；发布端统一使用工作区自备 ffmpeg `n9.1-63-g97bfcd7fe3-20261226`（9.1 稳定分支静态构建，含 libx264/libx265/libsvtav1/libvpx/libmp3lame/libopus 与 whip muxer），拉流解码以同版 ffmpeg/ffprobe 帧数为准。初版结论在 2026-11-12 master 快照（`N-128837-g986bab2b47-20261112`）下测得，升级 9.1 稳定版后全量重跑结果不变（live555 harness 14 通过/0 失败/4 预期失败，交叉验证矩阵 13 通过/0 失败/2 预期失败）。
- 测试固化为 `scripts/rtsp-live555-check/run.sh`，五个阶段：A 为 live555 自检（openRTSP 拉本机文件源）；B 为 rtflow 代理拉流 live555 的文件矩阵；C 为 openRTSP 拉 rtflow 的 ffmpeg 发布流；D 为原始 RTSP 对话探针三方对比（`dialog.py` + `assert_dialog.py`）；E 为 rtflow Digest 鉴权对话（`auth_probe.py`）。
- 媒体矩阵（ffmpeg 生成）：H.264 基本流 `.264`、H.265 基本流 `.265`、H.264+AAC 的 `.mkv` 与 `.ts`、AAC ADTS 音频、MP3、Opus（ogg）、VP8/VP9（webm）。注意：新版 `live555MediaServer` 已不再提供 `.mp4` 文件服务（DESCRIBE 返回 404），矩阵不包含 mp4 文件源。

## 互通结果

### rtflow 拉 live555（阶段 B，代理挂载拉流后解码计数）

| 情形 | 上游 | 结果 | 证据 |
| --- | --- | --- | --- |
| H.264/TCP | `.264` 文件，TCP 交错 | 通过 | 解码 83 帧（4 秒窗口） |
| H.264/UDP | `.264` 文件，UDP | 通过 | 解码 101 帧 |
| H.265/TCP | `.265` 文件，TCP 交错 | 通过 | 解码 81 帧 |
| H.264+AAC | `.mkv` 文件，TCP 交错 | 通过 | 解码 100 帧 |
| AAC | ADTS 文件，TCP 交错 | 通过 | 解码时长 4 秒 |
| MP3 | `.mp3` 文件，TCP 交错 | 通过（修复后） | 解码时长 4 秒；修复前仅 0.28 秒 |
| Opus | `.ogg` 文件，TCP 交错 | 通过 | 解码时长 4 秒 |
| VP8 | VP8 webm，TCP 交错 | 通过 | 解码 50 帧 |
| VP9 | VP9 webm，TCP 交错 | 预期失败 | 编解码协商成功但 0 帧；根源见「已知差距与参考端怪癖」 |
| MP2T | `.ts` 节目流，TCP 交错 | 预期失败 | 单路 MP2T 子会话（payload 33），rtflow 暂无 TS-over-RTP 摄入 |

### openRTSP 拉 rtflow（阶段 C，ffmpeg 发布到 rtflow 后由 openRTSP 拉流）

| 情形 | 结果 | 证据 |
| --- | --- | --- |
| H.264/AAC，TCP 交错 | 通过 | openRTSP 正常退出，转储 104 帧 |
| H.264/AAC，UDP | 通过 | 转储 104 帧 |
| H.265，TCP 交错 | 通过 | 转储 102 帧 |
| VP9，TCP 交错 | 预期失败 | 转储 0 字节；rtflow→ffmpeg 同路径可解 101 帧，根源在 live555 描述符位布局 |
| AV1，TCP 交错 | 预期失败 | openRTSP 在创建接收器时报「RTP payload format unknown or not supported」 |

## 对话探针对比（阶段 D）

原始探针（`dialog.py`，裸 TCP 发送手写 RTSP 请求）对三个目标跑同一套用例：live555 的 MKV 多轨文件源、live555 的 H.264 广播基本流、rtflow 的 H.264+AAC 直播发布。86 项断言全部通过，其中共同期望覆盖：OPTIONS（`*` 与聚合 URL）、DESCRIBE 聚合与单轨、缺失流 404、无 CSeq 时 400、无 SETUP 时 PLAY 回 454、缺 Transport 时 SETUP 回 461、未知轨道 SETUP 回 404、会话内 GET_PARAMETER/SET_PARAMETER/PAUSE/PLAY/TEARDOWN、TCP 交错 SETUP/PLAY/TEARDOWN。

两家行为一致的细节包括：DESCRIBE 均返回 `Content-Base`（带尾斜杠）、会话级 `a=control:*`、直播/广播为 `a=range:npt=now-`、有限文件为 `a=range:npt=0-<时长>`、SETUP 响应带 `Session` 与 `timeout` 参数（live555 为 65 秒、rtflow 为 60 秒）。

记录在案的严格性差异（断言脚本按目标分别锁定，不视为失败）：

| 探针 | live555 | rtflow | 判定 |
| --- | --- | --- | --- |
| 请求版本 `RTSP/2.0`（OPTIONS/DESCRIBE） | 200（不校验版本） | 505 | rtflow 按 RFC 2326 返回版本不支持；live555 直接按 1.0 服务 |
| DESCRIBE 带 `Accept: application/foo` | 200（忽略 Accept） | 406 | live555 宽松；rtflow 无可接受表示时回 406 |
| 未知方法（`FROBNICATE`） | 405 | 501 | 均可辩护；rtflow 对未知方法回 501 Not Implemented |
| SETUP 的 `client_port=abc-def` | 200（atoi 宽松解析为 0） | 461 | rtflow 更严格且正确 |
| 无 Session 头的 GET_PARAMETER（会话已建） | 454 | 200 | rtflow 允许会话无关的存活探测（兼容只发保活的客户端）；live555 要求会话头 |
| PLAY `npt=5-` / `clock=<过去时刻>-`（直播） | 200（文件源可 seek 与绝对时钟映射） | 457 | 能力差异：rtflow 直播挂载没有可 seek 时间线；VOD 挂载支持 Range 与 clock（conformance 测试覆盖） |
| 多轨 SETUP 的 Session id | 每轨返回不同 id | 同一会话 id | RFC 2326 的聚合会话要求同一 id；PLAY 时 live555 实际以最后一个 id 为准 |
| PLAY 响应与媒体顺序（TCP） | 先发交错媒体帧、后写 PLAY 响应 | 先写 PLAY 响应、后发媒体 | live555 的顺序是其固定怪癖（源码先 `startStream` 后组装响应）；rtflow 客户端现已兼容它 |

## Digest 鉴权（阶段 E）

- rtflow 配置 `mode = digest` 后，未鉴权的 DESCRIBE 返回 401 与 `WWW-Authenticate: Digest realm=..., nonce=..., algorithm=MD5, qop=auth`；按挑战计算正确应答后通过鉴权（挂载不存在时回 404，可证明鉴权已过）；错误口令回 401。
- `live555MediaServer` 主程序没有鉴权模式（其库支持 authenticator，但官方 mediaServer 未启用），故鉴权只验 rtflow 一侧。

## 发现并修复的缺陷

- SDP 会话级控制拼接错误（`crates/rtflow-rtsp/src/sdp/mod.rs`）：服务端返回会话级 `a=control:*` 时，媒体控制被拼成 `*/track1`，SETUP 请求必然 404，表现为 rtflow 拉任何 live555 流全灭。修复为守卫增加会话控制不是 `*` 的条件，并新增回归测试 `session_wildcard_control_does_not_prefix_media_control`。
- TCP 交错帧先于 PLAY 响应（`crates/rtflow-rtsp-client/src/wire.rs`）：live555 在 PLAY 处理中先启动发流、再写响应，交错帧先于响应上 wire；rtflow 客户端的响应读取把二进制帧卷入文本解析而报「header is not UTF-8」。修复为等待响应时解复用先到的 `$` 帧并暂存到响应返回后按 wire 顺序前置回读缓冲，新增回归测试 `response_read_demuxes_early_interleaved_frames`。
- 直播 PLAY 有界 Range 回 457（`crates/rtflow-rtsp-server/src/session/play.rs`）：`Range: npt=0.000-3.000`（openRTSP 的 `-d` 用法）此前被判非法范围。现直播挂载接受从零开始的有界范围（end 仅为建议，由客户端自行控时），非零起点仍回 457；新增回归测试 `bounded_live_range_from_zero_is_accepted`。
- MP3 解包只认 marker（`crates/rtflow-rtp/src/payload/depacketizer/audio.rs`）：live555 的 MPEG 音频 sink 不置 marker 位，片段重组永远等不到完成信号，每帧被下一帧清掉，代理拉流只剩首帧（解码时长 0.28 秒）。修复为 offset=0 的新帧到达时先冲刷上一帧，新增回归测试 `mp3_frames_without_marker_flush_on_next_frame_start`。

## 已知差距与参考端怪癖

- MP2T 节目流：live555 对 `.ts` 文件生成单路 MP2T 子会话（静态 payload 33，RFC 2250）。rtflow 的编解码模型没有 TS-over-RTP 摄入路径（无 Mpeg2Ts 类型），同一内容可经 `.mkv`、`.264` 基本流路径互通。列为后续功能项，不在本次修复范围。
- live555 VP9 描述符位布局与标准不一致：其源码对 VP9 载荷描述符按「I、L、F、B、E、V、U」解析，B 位在 `0x10`、E 位在 `0x08`；而 draft-ietf-payload-vp9（WebRTC、ffmpeg、rtflow）为 B=`0x08`、E=`0x04`（含 P 位）。其发送端与接收端自洽，但与 ffmpeg 直接互拉同样失败（ffmpeg 报 B/M marker 组合错误）。rtflow 保持标准布局，不做兼容 shim。
- live555 无 AV1 RTP 解包器：openRTSP 明确拒绝 AV1 子会话。rtflow 的 AV1 over RTSP 由 ffmpeg 交叉验证与浏览器冒烟覆盖，不受影响。
- `live555MediaServer` 只绑定 8554（先试 554 再回落 8554），且在与上一个监听者交替时偶发只绑 IPv6；测试脚本的启动函数已做可达性探测与重试（`start_live555`）。

## 复现

- 一键运行（约数分钟）：`LIVE555_DIR=/tmp/live555-src/live bash scripts/rtsp-live555-check/run.sh`；未预置 live555 时脚本从官网 tarball 自动下载并构建。
- 期望输出尾行：`SUMMARY pass=14 fail=0 xfail=4`，退出码 0；失败时日志保留在 `/tmp/rtsp-live555-check-*` 工作目录。
