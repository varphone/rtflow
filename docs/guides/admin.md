# 管理控制台

控制台路径由 `[http] admin_base_path` 决定（默认 `/admin`；HTTP 默认端口 `3000`），使用 `[http] admin_username` 与
`admin_password`/`RTFLOW_ADMIN_PASSWORD` 登录。

只读模式（适合只读巡检/值班观察场景）：

```toml
[http]
readonly = true
```

启用后前端隐藏全部写操作入口；控制面写请求与“测试体验”的启动/停止请求（无论会话
Cookie、Basic、Bearer 或静态 API token）返回 403「只读模式」，错误码 `readonly`。
登录/退出、列表查询与播放不受影响。`readonly` 在启动时生效，热重载时归入
`restart_required`（http listen/readonly），改后需重启进程。

登录密码支持显示/隐藏切换；提交时按钮进入“登录中…”加载态并禁止重复提交。登录页为分栏品牌视图：左侧展示协议/可观测/安全能力，右侧为账号表单；移动端收为单卡并保留品牌。

## 页面

- **运行**：概览（KPI 与异常聚合）、直播流、点播。
- **配置**：路径、推流密钥、RTSP 拉流、SRT 拉/推、录制任务。
- **系统**：测试体验、系统（脱敏 TOML、数据库 schema/大小、构建特性、配置结构）、审计日志、高可用。

管理 API 请求 20 秒超时，网络错误显示可重试的错误条；业务配置写入 SQLite；服务配置只读，修改 `rtflow.toml` 后 SIGHUP 或重启。

### API 与鉴权

- 控制台与管理 API 位于 `[http] admin_base_path`（默认 `/admin`）：SPA、`{base}/api/v1/*`（会话/视图）与 `{base}/api/v1/*`（控制面 CRUD：paths、keys、proxies、srt、recordings、vods、config*、storage、ha、onvif、kick）随该前缀一起迁移；公共发现接口 `/api/v1/*` 仍在根路径。
- 除登录/退出与 `session` 探测外，管理 API 使用同一套认证：会话 Cookie（写操作另需 CSRF）、`Authorization: Basic`、`Authorization: Bearer <token>` 或 `?token=` 静态 token（`[http] api_tokens`）；显式凭据不需要 CSRF。
- 官方 `rtflow-server` 由 `api::register_api_routes` 一处统一挂载全部管理端点（控制面 CRUD 与控制台会话/视图/SPA）；`rtflow-admin` 提供处理器与有序路由表 `Admin::routes()`。独立宿主可用 `Admin::register()` 自挂控制台子集，控制面 CRUD 需宿主自行提供。
- 只读模式（`[http] readonly`）：控制面写请求与“测试体验”启动/停止返回 403，`code=readonly`；登录/退出、查询与播放不受影响。
- 错误响应统一为 `{"error": "<消息>", "code": "<稳定代码>"}`，例如 `unauthorized`、`csrf`、`readonly`、`bad_request`、`not_found`、`conflict`、`control_disabled`、`invalid_credentials`、`internal_error`。

系统页展示 HLS 前缀与 RTSP/RTMP 公共基地址，单行显示且可用图标一键复制，并支持复制/下载只读 TOML，并可复制数据库备份命令。


## 测试体验

“系统 → 测试体验”用于在不离开浏览器的情况下验证整套链路，默认关闭。

启用：

```toml
[testing]
enabled = true
ffmpeg = "ffmpeg"
max_jobs = 2
default_duration = "60s"
max_duration = "8760h"   # 最长 1 年，按场景收紧
mount_prefix = "/live/test"
```

页面可启动 RTMP、RTSP TCP、RTSP UDP、SRT 测试推流（testsrc2 + 1 kHz 音频），并列出任务状态、PID、stderr、RTSP/HLS/DASH/WHEP 地址；支持打开直播、复制 RTSP、停止。停止或到期会杀掉 ffmpeg 子进程；时长上限由 `max_duration` 决定，默认 1 年。

安全约束：

- 仅管理员；会话 Cookie 写操作需 CSRF，Basic/Bearer 等显式凭据免 CSRF；只读模式拒绝；
- 只允许固定 ffmpeg 参数和本机目标；不能传任意命令/URL；
- `max_jobs`、分辨率、帧率、码率、时长均有上限；
- 测试流使用 `/live/test-*` mount；
- 认证模式非 `none` 时不会绕过推流鉴权，测试功能需自行配置凭据；
- 只在可信管理网络启用，测试流会占用 CPU/带宽。

RTSP 地址可直接用 VLC/ffplay 拉流；HLS/DASH/WebRTC 地址在任务行和“直播流”页使用。

## 操作

- 可横向滚动表格使用可聚焦 region，键盘可滚动；数据表提供 sr-only caption，可排序表头同步 `aria-sort`，toast 使用 `role=status`；列表工具栏展示“总数 + 关键状态”（直播中 / 已缓存 / 启用 / 有效 /
  streaming / 已连接 / 录制中）；支持搜索/状态筛选；行操作按实体显示编辑、断开、重启、探测、删除。
- 空状态提供下一步入口（路径/密钥/拉流/SRT 新建，点播/录制跳转关联页）；新建/编辑使用右侧抽屉；密钥 secret 只显示一次；对话框限制 Tab 焦点、默认聚焦取消并支持 Esc。
- RTSP 拉流页新建/编辑时可配置直播协议（HLS/HTTP-FLV/DASH/WebRTC）、录制、最大观看数与按周定时窗口；保存后自动创建受管路径策略，列表显示输出/“定时”标签与录制状态，窗口外显示 `scheduled`；详情可跳转直播和点播，删除时同步清理受管策略。
- ONVIF 随标准构建提供（`rtflow` 的 `onvif-discovery` feature 默认包含在 `full` 中），RTSP 拉流页出现“发现设备”：WS-Discovery 扫描局域网设备，输入账号密码读取 profile 的 RTSP 地址，并预填新建拉流抽屉。
- 控制台 API 与控制面写操作使用同一认证规则：会话 Cookie + CSRF、Basic/Bearer 与静态 API token；显式凭据免 CSRF（见上方“API 与鉴权”）。
- `#/config/paths` 等 hash 可直接刷新/分享；浏览器标题随页面更新。
- 表格/抽屉使用细滚动条并跟随主题；全站控件统一 focus-visible 焦点环，并尊重 prefers-reduced-motion；顶栏菜单按钮在桌面收起侧栏为图标模式（持久化），在移动端打开完整抽屉；侧栏显示在线流/代理/SRT 数量；概览提供快捷操作与无流时的推流示例。
- 概览趋势图可在“接收帧速率 / 订阅连接”之间切换，并选择 2m/5m/15m 时间窗口；
- 概览与直播页显示最近一次数据刷新时间；概览默认每 8 秒原地刷新 KPI、活跃流、异常与最近变更，可随时关闭；异常数 >0 时
  KPI 卡片以警示色高亮；顶部展示
  近 2 分钟接收帧速率曲线与峰值，带“2 分钟前 / 现在”时间轴；空状态按资源类型使用
  对应图示。
- 移动端侧栏带遮罩，点击遮罩或 Esc 关闭，并锁定背景滚动；
- 移动端使用双列 KPI、收缩顶栏与表格首列/操作列；直播表额外保留状态列，
  行操作收敛为 HLS/断开，详情通过点击流名打开。
- 用户菜单提供快捷键说明、保存/管理视图入口，并支持键盘聚焦菜单项，Esc 关闭并返回按钮；顶栏用户菜单集中提供外观、表格密度、时间显示与退出登录；选择保存在 localStorage。
- 顶栏可切换表格“舒适/紧凑”密度；命令面板可切换绝对/相对时间；
`Ctrl+K`（macOS `Cmd+K`）打开命令面板，可跳转页面、刷新、切换主题、复制当前链接。
- 表单抽屉检测未保存修改，关闭前确认。
- 直播、路径、代理、SRT、点播、密钥、录制筛选/排序写入 hash（q/status/state/sort/dir/tab），
  便于分享/刷新保持；
- 直播流表格支持流名/状态/订阅/帧数列排序；本地即时搜索/状态筛选；点击流名称打开详情抽屉（打开期间每 3 秒刷新指标），查看轨道、RTP 指标、
  播放地址并复制/预览/断开。
- 直播流支持多选与批量断开，选择状态在筛选时保留；页面默认每 5 秒原地刷新指标，
  可关闭，且保留搜索/筛选/选择。
- 路径断开/删除提交时禁用并显示 spinner；路径详情可复制为新建（名称 -copy，POST 创建）；路径编辑可启用/停用，列表也可一键切换；路径与推流密钥支持本地即时搜索、列排序，密钥可一键复制 Key ID；
  密钥状态区分有效/即将过期（24h 内）/已过期/已吊销。
- 点击路径名打开详情：策略、协议、时间、HLS/RTSP/RTMP 地址、复制与关联的直播/点播/录制跳转。
- RTSP 拉流与 SRT 页支持本地搜索/状态筛选；SRT 推拉流切换不再重新加载页面；
  点击 SRT 名称打开详情（打开期间每 2 秒刷新连接/流量/错误），查看远端/连接/延迟/加密/流量与错误，并编辑/启停/删除；
  可复制远端地址或跳转到对应 Mount。
- 点击代理路径打开详情：运行状态、模式、订阅/轨道/重试/流量、上游列表，并可直接编辑、
  重启/探测按钮提交时显示 spinner，重启、探测或删除；详情打开期间每 2 秒刷新状态/重试/流量/错误，可复制上游列表、
  跳转到对应 Mount 的直播筛选。录制行新增“点播”入口，按路径跳转点播筛选。
- 审计/录制表格在悬停或聚焦时暂停自动刷新，避免打断操作；自动刷新在后台标签页暂停，返回时刷新侧栏计数；录制页支持搜索、状态筛选与按路径/分段/大小排序，自动刷新只更新现有单元格；
  点击路径打开录制详情，开始/停止提交时禁用按钮并显示 spinner，查看/复制目录、开始时间、分段、写入量并可停止或跳转点播；
  详情打开期间每 2 秒刷新写入量与分段。
- 播放器按 URL 自动选择 hls.js 或 dash.js，关闭时销毁实例并停止缓冲；DASH 播放资源随控制台内置（`dash.all.min.js`）；点播以封面卡片展示时长/录制时间，搜索本地即时过滤，播放/复制/刷新缓存保持原位。
- 点播页每 10 秒原地刷新生成缓存状态，播放后徽标自动变为“已缓存”。
- 点播卡片与详情展示生成缓存状态/占用大小；点击标题打开详情，查看时长/
  录制时间/格式/资源 ID 与绝对 HLS、DASH 地址。
- 审计动作前带类别色点（认证/路径/密钥/代理/SRT/录制）；行可打开事件详情（时间/动作/结果/用户/协议/路径/Key ID/来源/原始 JSON），
  并可直接跳到关联路径/直播/代理/录制/SRT 的筛选视图。
- “系统 → 审计日志”读取 append-only JSONL 审计记录，支持搜索与“变更/认证”分类，
  支持“全部类型/路径/密钥/代理/SRT/录制/认证”类型筛选，可按当前筛选导出 CSV；
  筛选条件写入 hash，便于分享/刷新保持。（含 BOM，Excel 可直接打开）；非第一页收到新事件时显示
  “N 条新事件”提示，点击应用并回到最新页；
  25 条/页分页，并在页面可见时每 5 秒自动刷新（可关闭）。

## 开发

前端采用 Vite + TypeScript + React（含 react-router-dom、lucide-react）工程，源码位于
`crates/rtflow-admin/ui/`：

```text
src/App.tsx              HashRouter 与 12 条页面路由
src/store/AppContext.tsx 会话、主题/密度/时间偏好、Toast、层栈与刷新闸门
src/lib/                 API 客户端、TypeScript 类型契约与格式化工具
src/components/          通用原语、层栈弹层、命令面板、播放器、收藏视图
src/forms/               密钥/路径/代理/SRT 表单抽屉
src/pages/               12 个页面
src/styles/app.css       设计系统样式（对比度令牌由 scripts/check-admin-contrast.py 校验）
```

构建产物输出到 `crates/rtflow-admin/src/assets/dist/`，由 Rust `include_bytes!`
嵌入单二进制，因此 CI 与 Dockerfile 仍为纯 Rust 构建、无需 Node 阶段。
修改前端源码后执行（需 Node 20+）：

```bash
npm --prefix crates/rtflow-admin/ui ci   # 首次安装依赖
npm --prefix crates/rtflow-admin/ui run verify  # typecheck + Vitest + 构建
cargo build -p rtflow-server                    # E2E 使用 debug 服务器
npm --prefix crates/rtflow-admin/ui run e2e     # 真实浏览器 E2E（需 Chromium）
```

`npm run e2e` 会自行启动一份使用临时状态目录的 debug 服务器（随机端口），在桌面 1440×900
与手机 390×844 两个视口下验证登录、12 个页面（含 axe 无障碍扫描）、抽屉取消/放弃、
命令面板、零 console 错误与移动端侧栏导航。`CHROME_BIN` 可指定 Chromium；否则使用
Playwright 安装的浏览器或系统 Chrome（`npx playwright-core install chromium`）。
新增静态文件需放入 `ui/public/` 并同步 `crates/rtflow-admin/src/api/assets.rs` 的
`ASSETS` 清单；`crates/rtflow-admin/ui/scripts/fix-base.mjs` 会把构建后的资源路径替换为 `__BASE__` 占位符。
