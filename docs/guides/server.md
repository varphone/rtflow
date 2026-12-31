# rtflow-server 配置与运维

`rtflow-server` 使用单个 TOML 文件启动；运营期数据（路径、密钥、代理、SRT 端点）
保存在 SQLite。常用字段（含注释）见 [deploy/rtflow.toml](../../crates/rtflow-server/deploy/rtflow.toml)；完整字段与默认值可通过 `--init-config` 生成或查看控制台“配置结构”。

## 配置分层

| 类型 | 位置 | 修改方式 |
|---|---|---|
| 服务配置 | `rtflow.toml` | 编辑后 SIGHUP 或重启 |
| 业务数据 | `state/rtflow.db` | 管理 API/控制台 |
| 录制文件/VOD | `recording.root` 等 | 文件系统/录制 API |

服务配置包括监听地址、TLS、日志、鉴权、限额、HLS/DASH（见 [dash.md](dash.md)）、
全局录制策略、`[storage]` 和 `[paths]` glob 策略。路径记录、推流密钥、RTSP 代理、SRT pull/push
属于业务数据，见 [storage.md](storage.md)。

## 最小示例

```toml
[server]
name = "rtflow"
state_dir = "./state"

[rtsp]
listen = "0.0.0.0:8554"
# 新观众是否先回放启动关键帧缓存；false = 从下一个实时 IDR 开始（低延时）
startup_replay = true
# startup_replay = true 时的回放窗口（humantime 写法）
startup_window = "500ms"

[rtmp]
listen = "0.0.0.0:1935"

[http]
listen = "0.0.0.0:3000"
admin_password = "${RTFLOW_ADMIN_PASSWORD}"

[storage]
database = "./state/rtflow.db"

[paths."live/*"]
publish = true
read = true
hls = true
```

RTSP 低延时：`[rtsp] startup_replay = false`（或库里的
`ServerConfig::builder(addr).low_latency()`）让新观众跳过启动缓存回放，直接等
下一个实时关键帧；服务端每次 PLAY 都会向源请求 IDR，GStreamer 采集源会立即响应，
起播约 1 帧 + 网络 RTT。源不响应关键帧请求时起播最坏等一个 GOP，此时缩短编码
GOP 比回放旧帧更有效。客户端库用 `ClientOptions::low_latency()` 收紧 jitter、
NACK 节奏和输出队列；细节与实测见
[docs/audits/2026-12-rtsp-latency.md](../audits/2026-12-rtsp-latency.md)。

## 启动与自检

```bash
rtflow-server --config rtflow.toml --check-config
rtflow-server --config rtflow.toml --print-config   # 脱敏
rtflow-server --config rtflow.toml --db-info
rtflow-server --config rtflow.toml --db-backup /backup/rtflow.db
rtflow-server --config rtflow.toml
```

- `--check-config`/`--print-config` 不创建数据库。
- 首次启动自动建库（schema v1 基线）；1.0 不迁移/导入 0.x 数据库与旧 `paths.json`/`keys.json`/`proxies.toml` 文件（旧库会被拒绝，旧文件被忽略）。
- `SIGHUP` 重新读取服务配置；业务 TOML 段只作为首次 seed，之后修改会打印 ignored。

## 管理入口

控制台路径由 `[http] admin_base_path` 配置（默认 `/admin`，须以 `/` 开头、无尾随 `/`）：

```text
http://<host>:3000/admin
```

控制台提供概览/直播/点播/路径/密钥/代理/SRT/录制/测试体验/系统/审计/高可用页面；控制台页面、
会话/视图 API 与控制面 CRUD API（路径/密钥/代理/SRT/录制/点播/配置/存储/HA/ONVIF/kick）都位于
`{admin_base_path}/api/v1/*`（改前缀时一起迁移；公共发现接口 `/api/v1/*` 仍在根路径）。
除登录/退出与 `session` 探测外，管理 API 使用同一套认证：会话 Cookie（写操作另需 CSRF）、
Basic、Bearer 或静态 API token（`[http] api_tokens`）。`[http] readonly = true` 时，控制面写请求与
“测试体验”启动/停止返回 403（`code=readonly`），登录/退出、查询与播放不受影响。
错误体为 `{"error": "<消息>", "code": "<稳定代码>"}`。
启用控制台时，所有管理端点（含控制台会话/视图与 SPA）由 `rtflow-server` 的 `api::register_api_routes` 统一挂载。

## 发现接口 `/api/v1/*`

- `GET /api/v1/time`（DASH 的 UTCTiming 时间源）与 `GET /api/v1/version`、`GET /.well-known/rtflow`
  无需鉴权（仅名称/版本/时间）。
- `GET /api/v1/{discovery,vods,srt,proxies,paths,paths/{name}}`：管理鉴权（会话/Basic/Bearer/静态
  token）；当 `[discovery] public = true` 且未配置 `token` 时开放匿名读取；配置 `token` 后必须带
  `Authorization: Bearer <token>` 或 `?token=`。
- `[discovery] compat_mediamtx = true` 时额外提供 MediaMTX 兼容的 `/v3/paths/list` 与
  `/v3/paths/get/{name}`（遵循同一 `public`/`token` 规则）。

## 相关文档

- [storage.md](storage.md)：SQLite、主密钥、初始化、备份。
- [proxy.md](proxy.md)：RTSP 拉流代理。
- [logging.md](logging.md)、[embedded.md](embedded.md)。
