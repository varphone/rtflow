# Changelog

本文件遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，
版本号遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)。

## [Unreleased]

## [1.0.0]

### Changed

- 文档全面审核与校正：补齐文档索引（ops、features-matrix、third-party-test-matrix 与 3 篇新审计），修正根 README 与示例指南的 crate/示例数量（25 个示例）、示例命令缺失 feature 与失效参数（camera_live、local_source、webrtc_server、live_vod_gateway、ipc_camera/WHEP）；同步协议矩阵与代码差异（RTMP 客户端/RTMPS/MP3/AC3、HLS/DASH 编解码与热重配、WebRTC AV1/H.265/AAC/WHIP 动态建 mount/TURN）；修正只读与认证语义、运维文档的告警数量/仪表盘/备灾包内容、Helm HA 路径、页面命名、发布指南内部 crate 数量与回滚版本；补齐 protocol-codec-matrix 表格分隔行，并以配置 schema 校验文档中的全部 TOML 示例。
- 管理路由单一 owner：官方 `rtflow-server` 的 `api::register_api_routes` 统一挂载控制面 CRUD 与控制台会话/视图/SPA 全部管理端点，`server.rs` 不再单独调用 `Admin::register`；`rtflow-admin` 新增公开 `AdminRoute` 与 `Admin::routes()`，返回按注册顺序排列的完整控制台路由表（SPA fallback 保持在最后），`Admin::register()` 保留给独立宿主并复用同一路由表。新增路由表覆盖/顺序单测；修正 admin 指南中控制台接口认证与路由归属的过时描述。
- 技术债清理（第二批）：剩余 10 个超 800 行文件全部拆分至限内——`rtflow-dash/lib`（codec 提取函数与测试移入 `codecs.rs`/`tests.rs`）、`rtflow-ha/lib`（按职责拆为 `heartbeat`/`persist`/`watchdog` 模块，探测解析移入 `watchdog/parse`，测试移入 `tests.rs`/`probe_http_tests.rs`）、`rtflow-hls/ll`（分段/emsg/box helper 移入 `ll/parts.rs`、测试移入 `ll/tests.rs`）、`rtflow-rtmp/flv`（标签构造移入 `flv/tags.rs`）、`rtflow-rtmp/session/mod`（视频/音频消息处理移入 `session/media.rs`）、`rtflow-server/api/mod`（配置管理与状态结构移入 `config_admin.rs`/`state.rs`）、`rtflow-server/config/mod`（各 section 类型与默认值移入 `config/sections.rs`）、`rtflow-server/server`（媒体/WebRTC/HA/观测路由注册移入 `server/wiring.rs`）、`rtflow-storage/recording/mp4`（box helper 移入 `mp4/boxes.rs`）、`rtflow-webrtc/whip`（SDP 描述解析移入 `whip/sdp.rs`、测试移入 `whip/tests.rs`）；公开 API 路径保持不变，`scripts/tree-baseline.json` 的超限文件由 10 降到 0。
- 技术债清理：拆分 10 个超 800 行文件至限内（`rtflow-srt/crypto`、`rtflow-srt/ts_demux`、`rtflow-media/caption708`、`rtflow-media/lib`、`rtflow-mount/registry`、`rtflow-dash/ll`、`rtflow-webrtc/whep/media`、`rtflow-webrtc/turn`、`rtflow-rtmp/client`、`rtflow-rtsp/sdp/mod`）：内联 `#[cfg(test)] mod` 测试迁入子模块文件，`sdp/attrs` 属性解析辅助与 `turn/codec` STUN 编解码 helper 抽出为子模块；行为不变，`scripts/tree-baseline.json` 的超限文件由 20 降到 10。
- `deploy/rtflow.toml` 补齐全部顶层配置段（`ha`/`vod`/`audit`/`proxy`/`shm` 与顶层 `transcode`），并新增测试断言该示例覆盖 `Config::default()` 序列化出的全部顶层 section/key。
- 管理界面浏览器 E2E 入库：新增 `crates/rtflow-admin/ui/e2e/admin-smoke.mjs` 与 `npm run e2e`（开发依赖 playwright-core + axe-core）。脚本用临时状态目录和随机端口启动 debug 服务器，在桌面 1440×900 与手机 390×844 双视口验证登录、12 页渲染与 axe 零违规、抽屉脏修改保护、命令面板、零 pageerror/console error、移动端无横向溢出与侧栏导航；CI `quality` job 在 Frontend verify 后安装 Chromium、构建服务器并执行同一命令，testing.md/admin.md 补用法。
- 管理 API 一致性：`[http] admin_base_path`（默认 `/admin`）成为控制台、会话/视图 API 与控制面 CRUD 的统一前缀，SPA、登录、资产与控制面端点一起迁移（公共 `/api/v1/*` 保持在根路径）；`rtflow-admin` 端点不再只认会话 Cookie，与 `rtflow-server` 控制面端点使用同一认证规则（会话 Cookie（写需 CSRF）/ Basic / Bearer / 静态 API token，显式凭据免 CSRF，只读模式拒绝写）。所有管理接口错误统一为 `{"error": "<消息>", "code": "<稳定代码>"}`（`unauthorized`/`csrf`/`readonly`/`bad_request`/`not_found`/`conflict`/`control_disabled` 等）。新增自定义 admin 前缀、Basic/Bearer 访问控制台端点与只读写拒绝的集成测试；`deploy/rtflow.toml` 增加 `admin_base_path`。
- 发布质量门禁补强：`cargo xtask check docs` 新增语义校验（文档中的 `--features` 与 crate 名必须真实存在、`crates.md` 层表必须覆盖全部 35 个 crate 且层号与校验器一致、`crates.md`/`features-matrix.md` 必须覆盖全部 facade feature）；新增 `cargo xtask check versions`（校验 Cargo workspace、UI package(-lock)、Helm appVersion/tag、README、docs/README 与 CHANGELOG 的版本一致），接入 `check all`、CI layout job 与 release-check。1.x schema 升级机制落地：`store/schema.rs` 增加 `UPGRADES` 步骤表，`migrate_with` 按版本顺序升级（新库先建 v1 基线）、缺步直接报错且不半升级，并补升级路径单测；configuration/storage 指南写入策略。补回归测试：`/api/v1/version` 免鉴权、ONVIF 默认启用、统一管理错误体、`ControlPlane::features` 透出、`--init-config` 模板与 `deploy/rtflow.toml` 可解析校验。README/overview 架构图改为与层表一致的层级栈；`rtflow` 通过 `[lints.cargo]` 抑制有意广播依赖固定的 unused_dependencies 警告。
- 架构一致性修复：`cargo xtask check layering` 的依赖解析补全（`.workspace = true` 点分键、内联表、表声明与 target 依赖；此前只识别旧写法，153 条内部依赖边只校验了 29 条）；层表重排为 rtflow-file(7)、rtflow-storage(8)、rtflow-rtsp-server(9)、rtflow-gst(10)，并移除 rtflow-media 对 rtflow-multicast 的无效依赖及 media/hls/mount 的空 `multicast` feature，全量依赖图真实 0 违规、0 环。
- ONVIF 命名统一为 `onvif-discovery`（feature）、`rtflow::onvif_discovery`（模块）、`rtflow-onvif-discovery`（crate）；`rtflow-server` 移除本地 `onvif-discovery` feature 门控，标准构建直接注册 ONVIF 端点（与 `rtflow` 的 `full` 包含 ONVIF 一致）。
- `rtflow` 门面新增 `shm` feature 与 `rtflow::shm` 导出，`rtflow-server` 改为经门面使用共享内存；协议适配器统一只在 crate 根导出（移除 `rtflow::protocols` 二级路径）。`rtflow-admin` 的构建特性列表改由 `ControlPlane::features()` 提供，系统页不再固定显示三个能力。
- 1.0 基线清理：移除 HA 的 `node-id`/`ha-epoch`/`ha-term` 旧文件导入、`[proxy].persist_runtime` 空操作字段；管理错误响应统一为 `{"error": "<消息>"}`；`/api/v1/version` 与 `/.well-known/rtflow` 一致为免鉴权，`/api/v1/*` 的 `public`/`token`/`compat_mediamtx` 规则写入 server 指南。
- CI `feature-matrix` 的旧 feature 命令（`embedded-gateway`/`experimental-protocols`/`server`）改为 `server-bundle`/`media-protocols`/`rtsp-server`；文档与示例的旧 feature 名、crate 计数（35 个 crate / 33 个发布）、旧 crate 名、旧脚本名、已移除迁移流程与 0.13 版本引用一并清理；CONTRIBUTING 按多 crate 现状重写，`docs/architecture/crates.md`、`features-matrix.md`、`overview.md`、`configuration.md`、storage/server/proxy/admin 指南与 ADR 状态同步。

### Fixed

- WebRTC TURN 的 HMAC-SHA1 用 expect 断言初始化必成功，触发 CI panic-free 门禁（unwrap/expect/panic 零容忍）：改为不可达错误路径返回零 MAC 的 fail-closed 处理（HMAC 任意密钥长度均可初始化，签名与验签两条路径都安全失败）。
- 管理界面无障碍审计（axe-core 双视口 12 页全量扫描）修复：系统表单视图 112 个字段缺失 label 关联（critical）改为 id/htmlFor 配对、Field 组件自动为单控件注入 id 并关联 label；配置结构可滚动区域补 tabIndex/role/region；7 个列表页空表头补 sr-only「操作」文本；点播卡片与空状态标题 h3 改 h2 修正标题层级；Shell 品牌/搜索触发器/健康状态三处可见文本未包含在无障碍名称中（Label in Name）补齐；顶栏用户名 --muted 对比度不达 4.5:1 改用 --text。修复后双视口 12 页 axe 零违规。
- 拉流代理编辑保存失败（400）：前端提交 `request_timeout_ms`/`media_idle_timeout_ms` 两键，而服务端 ProxyUpstream 只接受 humantime 字符串 `request_timeout`/`media_idle_timeout`（deny_unknown_fields 直接拒绝），导致任何经表单编辑既有拉流源的操作都失败且抽屉不关闭。前端改为按毫秒整数提交 humantime 字符串（types 接口同步补写字段），并保留读取视图 *_ms 数字的预填兼容。
- 停止录制后任务行消失且无入口再启动：`RecordingSupervisor::stop` 原先直接移除会话，控制台既看不到最终分段/字节统计，也没有「开始」复活入口（基础筛选中的「已停止」永远为空）。现 stop 将已完成会话（recorder 已交还、统计落盘）保留在状态表中，status 对无 recorder 会话回退到落盘统计；start 对已停止条目替换重建，tick/shutdown 只 finalize 仍在录制的会话（避免重复 RecordDone 钩子），手动停止仍经 suppressed 阻止自动拉起。
- 系统表单视图保存恒失败且脱敏清单不完整：前端将空字符串密钥字段一律转 null 提交，对 String 型字段（如 `webrtc.turn_password`）触发 400「invalid type: null, expected a string」，整个表单视图不可保存；同时服务端 redacted() 漏脱敏 `webrtc.turn_password` 与 `[srt]`/SRT 端点 passphrase，脱敏 TOML/config-json 会明文泄漏这两项凭据。前端取消空串转 null（空白掩码密钥保持 null 由服务端还原），服务端补齐脱敏并扩展 printed_config_redacts_secrets 回归断言。
- 只读模式配置不可达且服务端写入无拦截：`[http] readonly` 现可正确解析并经 AdminConfig 接通前端只读语义；服务端 `api_write` 对一切非 GET/HEAD 写请求统一返回 403「只读模式」（含 Bearer/Basic/静态 token 调用方），且 `readonly` 热重载归入 restart_required（http listen/readonly）。此前 readonly 只能在库层设置，rtflow-server 无配置入口、写接口仅靠前端隐藏按钮。
- 按需拉流代理挂载在直播页无法播放：StreamView 新增 `proxy`/`playable` 字段，播放按钮改为以 playable 为准（发布中或代理挂载含待拉流），待拉流状态显示「待拉流」徽章，使按需代理可从界面直接触发拉流并播放（真实浏览器验证代理状态由空闲转推流中且播放器正常出流）。
- 管理界面第二轮真实浏览器 E2E 审查（390×844 手机 + 1440×900 桌面，带测试数据与真实推流）：修复抽屉 Escape 回调只重绑未调用导致所有抽屉无法以 ESC 关闭、导航后弹层残留遮挡页面（改由路由切换统一关闭弹层）、会话过期时弹层残留在登录页、用户菜单设置项点击不收起遮挡页面；4 个表单 opener 非法 Hook 调用（React #321）重构为受控表单组件并修复路径名输入不可编辑；Live/Audit 空状态与空表头重复渲染、RTSP 拉流分段竖排、系统表单复选框居中、测试体验示例 TOML 字面 `\n`、点播无选中时批量按钮占位、副标题孤立分隔符、手机触控目标不足；Live/Vod/Recordings 导出改为循环拉取全量筛选集（原仅当前页 24 条）、系统配置保存重载报告超时与 JSON 字段错误反馈；未编译 ONVIF 与未启用 HA 时状态端点返回 200 禁用态消除 console 404。Vitest 增至 13 项，Playwright 双视口 12 页布局 + 14 项真实交互全绿、零 console 错误（代理探测 502 为预期错误提示）。
- 桌面版侧栏选中状态不更新、界面按钮样式不统一：HashRouter 下 `location.hash` 恒为空，侧栏 activeRoute 误读 location.hash 永远落在「概览」，改为读取 Router 的 `location.pathname`；激活项增加左侧 accent 指示条、字重提升并同步 `aria-current`。按钮体系收敛：Button/ButtonLink 组件成为唯一入口（variant × small/medium/large/icon 尺寸 + dangerStrong/ghostDanger 高危档，`btnClasses()` 供链接复用），清理全站约 30 处原始 `<button class="btn…">` 与链接 btn 类名混用，补齐 `a.btn`、大尺寸与纯图标尺寸样式。新增侧栏激活态回归测试（Vitest 13 项），桌面与手机真实浏览器均验证导航后选中态正确移动且零 console 错误。
- 管理界面真实浏览器（390×844 手机与 1440×900 桌面）逐页交互/渲染 E2E 审查修复：层栈弹层的 onEscape 只返回 close 而未调用导致命令面板/抽屉/确认框均无法关闭；4 个表单 opener 在普通函数中调用 useState 触发 React #321，重构为受控表单组件并修复路径名输入不可编辑；用户菜单设置项点击后不自动关闭遮挡页面操作；Live/Audit 空状态与空表头重复且在手机横向表格内被裁切；RTSP 拉流分段文字竖排、系统表单复选框居中、测试体验示例 TOML 字面 \n、点播无选择时批量按钮占位、手机顶栏触控目标偏小与副标题孤立分隔符；未编译 ONVIF 特性与未启用 HA 时端点改为返回 200 禁用状态以消除 console 404。Vitest 增至 12 项（含 Escape 与抽屉回归），Playwright 14 项真实交互 + 12 页双视口布局全部通过、零 console 错误。
- 管理界面手机端侧栏点不动：移动端遮罩 z-index(45) 高于侧栏(40)，点击菜单项实际落在遮罩上导致立即关闭；现将侧栏提到 z-index 50、遮罩降到 45，导航项触控高度 ≥44px 并同步 body.nav-open 滚动锁。同时修正 HashRouter 下 `<Link to="#/...">` 产生的双重 `#` 路由（改为 `to="/..."`）。补移动端侧栏开关与导航断言回归测试。

### Added

- 管理界面重构为 Vite + TypeScript + React 现代前端架构（全量 12 页 + 外壳/弹层/播放器/表单）：HashRouter 路由与 useSearchParams 状态同步（离散筛选 pushState 支持后退、搜索防抖 replaceState）、AppProvider 集中管理会话/主题/密度/时间偏好/Toast/层栈与刷新闸门、单一 lucide-react SVG 图标源、TypeScript API 与视图类型契约、层栈弹层/三级高危确认/命令面板/收藏视图/播放器/4 个表单抽屉全部 React 组件化；构建产物输出到 crates/rtflow-admin/src/assets/dist/ 由 include_bytes! 嵌入单二进制，CI/Dockerfile 仍为纯 Rust 构建；新增 Vitest 9 项单测、release 静态资源冒烟与 Chrome 真浏览器渲染验证，并同步更新 admin_ui 集成测试、chrome smoke 资源路径、对比度校验脚本与开发文档。
- 管理界面视觉美学与交互逻辑深度优化（A–D）：5 阶字号/3 档字重令牌、单一 SVG 图标库（合并两套 SVG 与命令面板 Unicode 图标）、概览卡片主次分级与异常新增 pulse、按压反馈与分段激活过渡；外壳统一 setRefresh/autoRefresh 与弹层闸门（自动刷新不再替换打开弹层下的底层 DOM）、快捷键让位于弹层、命令面板实时上下文与资源变更失效；跨页批量选择「含其他页」提示与清空、confirmDialog 三级后果确认（删除/吊销/HA 降级需输入目标标识）与实心高危按钮、批量进度/失败明细/重试失败项、离散筛选 pushState 支持后退；VOD 占位与审计分类色收敛、时间偏好切换走页内数据刷新而非整页重载。
- 管理界面设计系统全面优化（P0–P2）：对比度令牌调校至深浅两主题 18 组配对全达 WCAG AA >=4.5:1（新增 scripts/check-admin-contrast.py 自动校验）；修复浅色主题 loading spinner 不可见；表格固定列宽断点提到 1180px 并重分配操作列、窄屏统一横向滚动、panel-head 全局换行；分段筛选 aria-pressed 全页同步、排序激活列强调；统一状态字典（代理状态中文化与语义色）、空状态/错误横幅组件与 role=alert、可截断单元格 title 提示；只读模式概览快捷卡与空状态改为只读入口；命令面板按层级分组并对资源做 10s 缓存；toast/焦点环/caption 语义收敛；补 spacing/type/分类色令牌、弹层滚动条补偿、移动端健康圆点、全局 tabular-nums 与 CSS 去重分层。
- 管理界面全面审查修复：确认对话框的确认按钮此前先关闭再结算（onClose 先以 false 结算），导致确认恒为假——踢流/删除/吊销/HA 切换/系统配置保存/抽屉放弃确认全部失效，现改为先结算真值再关闭；只读模式下 keys/paths/proxies/srt/live 页因写按钮被省略却仍直接绑定 onclick（mount 抛错整页错误横幅）改为可选绑定与守卫，?new=1 在只读时不再自动开创建抽屉，live 详情断开按钮只读时真正禁用；forms/key.js 补缺失的 esc 导入（续签自定义协议密钥时 ReferenceError）；退出登录/会话过期时清理页面定时器并强制关闭全部弹层（原残留在登录页上）、navigate 失败分支补序列号守卫、收藏视图对话框重开先关旧层、shell 文档监听只装一次、登录失败保留用户名；system 页 /config 与 /storage 改 allSettled 降级、只读禁用表单视图输入、重载报告超时明确提示；testing 页只读禁用启动卡片；proxies 页只读隐藏 ONVIF 发现、详情删除补 If-Match；ha 页显示部署模式且 sharded 时禁用降级；CSV 导出公式注入守卫覆盖前导空白绕过；#app 移除与页内 announcer 重复的 aria-live；后端 SessionView 补 version（侧栏版本号原恒为空）。
- proxy 与客户端重连循环收敛：两套手写循环统一为 rtflow-rtsp-client 的 `run_reconnect_loop` 驱动 + `ReconnectConnector` trait（async-trait），driver 持有尝试计数、失败分发、终止判定与可取消退避等待；单 URL 客户端为 `SingleUrlConnector`（重定向跟随、队列转发、固定 doubling 策略、max_attempts 与永久错误语义不变），服务端代理为 `ProxyConnector`（多端点选路与熔断健康、按需生命周期门、缓存 SDP 快路径与兼容性门、跨重连 TimelineNormalizer、关键帧转发、媒体空闲看门狗全部保留，ProxyEvent/ProxyState 流转不变）。退避公式统一到 `rtflow-core::backoff::exponential_backoff`，mount 的 next_retry 与 client 的抖动共同委托，删除 mount 自带 jitter 采样副本。纯内部重构，对外 API（connect_reconnecting 签名等）不变。
- HA 共识机制正式化（ADR-0007）：发布前评审定案，不引入 Raft/etcd，多数派投票（候选任期取本地/见证/票据最大值加一、一任期一票、严格过半、失败采纳高任期）+ 租约（失去多数派一个 failover_timeout 自动降级）+ (term, epoch, node_id) 全序即 rtflow 的共识机制，票据持久化于 ha-state.toml；ADR 记录机制要素、边界（双节点关 quorum 可短暂双主、票据丢失不产生双主但浪费一轮任期、规模上限、控制面同步非共识）与重新评估触发条件，decisions 索引补登记 0006/0007，ops 手册新增共识小节。附带修复：备灾包（--backup-dir）此前不含 ha-state.toml，恢复节点会忘记任期与已投票，现存在时一并打包并登入 MANIFEST（0600），恢复步骤同步更新。
- 直播与录制服务端窗口分页：streams 端点新增 path 精确匹配、q（名称/路径/编码）、status、sort（name/status/subscribers/frames + dir）与 limit/offset 窗口并下发 live_total 供计数；recordings v1 同理支持 path/q/status/sort(path/segments/bytes) 窗口（无 limit 时保持原数组形状）。前端直播页与录制页改走服务端窗口（初始页/防抖搜索/状态/排序/翻页/导出循环拉全集/详情按 path 精确取数），轮询只刷当前页。附带投票采纳测试改轮询截止等待，消除全量负载下的假红。
- VOD 服务端窗口分页：VodCatalog 新增 list_with_cache_window，文本/缓存过滤与 recent/duration/cached 排序在服务端完成，cache_size 目录遍历只对返回窗口计算（cached 排序或缓存过滤时除外），list() 抽 status_of 助手共用；admin v1 GET /vods 支持 limit/offset/sort/cache/q 并回 {items,total}（无参数保留原数组形状）。前端点播页改走服务端窗口：初始页/搜索（防抖）/排序/缓存筛选/翻页/导出（循环拉全集）与 10 秒轮询只刷当前页，删除客户端全量 filter 路径。
- v1 写端点 CSRF 强制校验（发布前冒烟发现）：server 的 api_write 此前只验登录态、不验 X-CSRF-Token，携带会话 Cookie 的写请求（包括 config-json PUT）带任意伪造 token 也能写盘，仅靠 SameSite=Strict 兜底；现携带 admin 会话的非 GET 请求必须呈现与会话绑定的 CSRF token（常量时间比较，失败 403），Bearer/Basic/API token 调用方不受影响。release 冒烟复现并验证修复（错 token 由 200 写盘变为 403，登录/healthz/readyz/config-json/audit/优雅关机正常）。
- 审计服务端过滤与分页：AuditLog 新增 query(limit, offset, filter)，自新向旧流式扫描轮转文件且只物化请求窗口（此前每次请求全量读取并解析整个审计历史再截断到 1000）；管理 API 改为 audit_query 支持 q/kind/type/limit/offset 并回匹配总数。前端审计页改为服务端分页：翻页只取当前窗口、搜索防抖走服务端过滤、kind/type 互斥自动解冲突、导出循环分页拉全筛选集，自动刷新在第 1 页原地换窗、翻页时只累计新事件数不打扰阅读，消除此前 300 条硬截断导致的不可搜漏检。补 query 过滤/分页单元测试。
- 结构化配置编辑（表单视图）：新增 GET/PUT /admin/api/v1/config-json——GET 返回脱敏的结构化配置（secret 字段空白化为 null），PUT 在服务端把空白 secret 按磁盘配置逐路径恢复后经 to_toml 写出并触发同一重载流程（补 blank/restore 单元测试）；系统页新增表单/TOML 双视图，表单按 schema 段渲染字段控件（bool/number/string/密码/JSON 文本域），秘密字段留空保持不变，保存后回拉服务端规范化结果重建表单，TOML 源码视图保持不变。
- API 收敛到单一 v1 命名空间（发布前清理，无兼容保留）：删除 admin crate 的旧版重复端点（/admin/api/paths|keys|proxies|recordings|vods 及流 DELETE kick）与 proxies 模块，ControlPlane trait 瘦身为仅 audit/testing、本机 ControlBridge 同步删除对应字段与方法；前端全部改走 /admin/api/v1/*（vod 列表补 cached/cache_bytes 并新增单条 POST /vods/{id}/refresh、recordings start/stop 改查询参数、kick 改 POST /kick）；admin 剩余端点（login/logout/session/overview/streams/system/testing/audit）改注册到 v1 前缀。带 feature 的 admin 集成测试与 control_plane 测试路径同步迁移。
- 部署审查修复：Helm 补 pod fsGroup 10001 与 runAsNonRoot（此前 PVC 根目录 root 属主会让非 root 容器写不进状态目录）、Dockerfile 固定 rtflow uid/gid 为 10001、补 ws 18088 容器端口；/proxies/config 对 URL 内嵌密码做服务端脱敏；HA 启用未配 heartbeat_token 时启动警告。
- SRT 端点唯一性与 WebRTC 预览跨 NAT：存储层拒绝同方向重名/重复 mount 的 SRT 端点（空名不判重、跨方向放行），补回归测试；内置 TURN 配置可路由地址时经 AdminConfig 下发 stun+turn ICE 条目到 streams 视图，管理台 WebRTC 预览不再固定空 iceServers（此前仅局域网直连可用）。
- 大列表分页与配置结构浏览器：直播流（50/页）、点播（24/页）、录制（50/页）改为客户端分页，只渲染当前页切片（此前全量 innerHTML 重建，条目多时搜索/轮询卡顿），页码进 URL、筛选与排序回第一页、选择跨页保留并剪掉已消失项、导出仍是全部筛选结果；系统页新增配置结构浏览器，列出 /config/schema 的各段字段、类型与默认值并支持搜索（只读参考，TOML 仍是唯一编辑面）。
- 管理界面共享组件与配置安全链重构：弹窗改为分层 modal 栈（抽屉内确认不再销毁抽屉、confirmDialog 在 ESC/背景/X 关闭时兑现不再挂起、关层还原焦点、命令面板补 listbox aria 与 Tab 陷阱、toast 补图标与可达关闭、secretDialog 复制失败保留对话框不丢密钥）；paths/proxies/srt 编辑与删除全面带 If-Match 乐观并发（412 冲突不再静默覆盖）；Proxy 表单补 enabled 开关/description_refresh/outputs.read/每上游超时且后端按 URL 保留 jitter 与默认超时、空串密码表示显式清除（URL 变更未填密码时表单告警并节流找回逻辑）；Path 来源徽章与写操作门禁（配置只读/动态/拉流托管不可编删）、tenant 支持显式清空、表单补 labels/metadata/ttl、断开操作补确认；SRT 校验（IP 字面量、push mount 必填、passphrase 字节长度、克隆不带孤儿 pbkeylen、详情以 encrypted 为准、排序绑定改委托修复 paint 后失效）；密钥协议改枚举勾选并保留自定义值、角色空选拦截、续签确认旧密钥仍有效；只读模式 api 层拦截全部写请求且各页隐藏写入口；系统页保存加确认/脱敏行预检/防重、接入此前零调用的 /config/schema 与 /config/reloads 呈现真实热重载结果、复制下载取当前编辑文本、诊断信息按点击时值生成。
- 管理界面轮询与可访问性修复：overview/live/vod/recordings/audit 统一单飞防重入与失败降级提示（recordings 失败只提醒一次），overview 修复运行面板选择器永不命中的老 bug 并改部分失败保留旧数据、截断计数改为总数；页面 repaint 不再夺焦、计数与表格同步、已消失的批量选择自动剪枝；播放器脚本失败不再永久缓存死 promise 并加超时，WHEP/HLS/DASH 加 generation 守卫与会话回收、播放状态等真实 playing 事件；HA 页成员补 term/最后心跳（后端 /ha/status 同步下发）且提升/降级确认带本机与在位对端、错误带状态码、弹窗打开时跳过自动整页刷新；审计页上限提至后端允许的 1000 并达上限时明示截断、新事件计数改前缀匹配、kind/type 互斥自动解冲突、空导出给反馈、补 config/ha/testing 标签；CSS 对比度实测达 AA、开关补焦点轮廓、移动端不再隐藏数据列改横滚、打印与 reduced-motion 收尾。测试体验页表单回车不再整页提交、停止加确认。
- ha-state.toml 并发写入串行化修复：epoch/node_id/term/vote 四个写入方各自读-改-写无同步，投票 RPC 与看门狗并发落盘时后写者会用陈旧快照覆盖先写者的 term 高水位更新（重启后 term 回退）；改为进程级锁串行化所有读-改-写，读路径保持无锁（tmp+rename 原子替换）。新增多线程并发写入回归测试。附带 cross harness 显式指定 MediaMTX 的 WebRTC UDP 端口（webrtcLocalUDPAddress :8191）：其默认 :8189 在开发机上被无关本地服务（实测 hi-ipc）占用时 MediaMTX 启动即退出、全部 MTX 相关检查红（与被测代码无关）。
- 投票任期采纳：probe_vote 回传对端当前 term，候选轮未过半时若收票见证的最高 term 高于本轮候选任期，本地投票记录跟进该 term 并清空低任期自投票后落盘，下一轮直接越过对端已投票的任期（只动投票记录、不动集群 term，避免未当选节点以虚高 term 压过在位主）。新增任期采纳看门狗用例与探针 term 解析断言。
- Docker 构建修复与验证：Dockerfile 去掉 --locked（仓库不提交 Cargo.lock，新鲜检出中该标志必然构建失败；解析安全由工作区已有的 broadcast 版本 pin 保证）。用 git archive 干净副本实测 builder 阶段等价命令冷构建通过；本机无容器运行时（userns 被拒、无免密 sudo），运行时阶段的真实 docker build 仍待有 docker 环境时于发版前验一次。代理同步 chaos 扩展覆盖 enabled 挂载同步后的运行时流式注册。
- 代理挂载加密跨节点同步：控制面同步扩至 proxy_mounts——拉取方发送临时 X25519 公钥，源端以转录绑定派生密钥 AES-256-GCM 封存快照回传，凭据永不以明文上网线、落盘按本机主密钥 reseal；端点强制 heartbeat_token（未配置则拒绝服务且拉取方跳过），弱公钥（零共享秘密）直接拒绝。表结构 v4 新增 deleted 墓碑列：删除软删递增 revision、墓碑不携凭据、重建 upsert 复活递增，种子导入改判快照空避免墓碑库重启复活配置挂载；应用端镜像管理 API 的运行时注册/注销与调度延迟注册。新增密码学往返/篡改拒绝、存储层墓碑与 LWW、双节点 chaos（密封线形态、无 token 拒绝、同步与墓碑传播）测试。补记格式矩阵含 /ha/proxies 与 /ha/vote。
- 多数派投票提升：quorum 开启时提升由多数派可达升级为真正的投票——候选任期取本地 term、确认轮见证 term 与自身投票记录 term 的最大值加一，自投并落盘（ha-state.toml 新增 voted_term/voted_for，一任期一票）后经 POST /ha/vote 向各对端收票（按 voter 去重、过滤自身防双计），得票严格过半才提升，未过半留守；未开 quorum 保持确认探针直接提升。新增 grant_vote 与持久化往返、真实 socket 收票解析、无多数票阻断提升等测试。
- 中继链式拉流（源站保护）：心跳新增 origins（本地已连接 Publisher 与 Local/Vod 挂载为源，Proxy 永不为源）与 pulling（path@depth 中继深度广告）；集群中继选上游改为优先浅层已拉节点链式拉取（深度上限 3、严格递增防环）、否则自负载最低源站直拉（depth=1），全集群无该路径活源站时不注册、纯中继环随源站死亡自动解散，热门路径对源站的扇入压力由浅层节点分摊。
- 配置体系收敛：HA 本地状态由 node-id/ha-epoch/ha-term 三个散文件收敛为单个托管 ha-state.toml（旧文件首次读取自动导入、写入后清理）；proxy 挂载消除 proxies.toml overlay 双写（业务数据库为唯一真源，旧 overlay 仅在空库时一次性导入并归档，persist_runtime 保留兼容标注弃用）；新增 architecture/configuration.md 作为格式矩阵与优先级、state_dir 文件地图、新状态落位规则的单一口径（运维只写 TOML、状态归 SQLite、JSON 只作线协议/审计/可删缓存、YAML 只限生态强制场景）。
- publish steering 统一到注册表并覆盖 WHIP：steering 钩子从 RtspServer 私有状态下沉为 MountRegistry 的 PublishSteering（与 fence 同居），RTSP ANNOUNCE 与 WHIP 注册冲突共用同一目标计算（sharded owner 优先，其次高序在播、再 select_active）；WHIP 在门禁/围栏时回 302 + Location 并清理会话，补齐三协议里最后一个无引导的发布入口（RTMP/SRT 仍靠 LB 门禁+重试）。新增 WHIP 门禁重定向集成测试。
- 心跳挂载列表增量同步：心跳响应恒带 mounts_digest，探针回带 X-Ha-Mount-Digest，digest 一致时只回摘要（mount_list 置空 + mounts_unchanged），探针侧用本地缓存回填后继续喂成员表/中继，任意挂载增删使 digest 变化即自动回全量。附带修复 active 字段被朴素子串匹配误判的 bug：增量响应里的 mounts_unchanged=true 曾让所有对端被误判 active（chaos 演练抓出：主节点启动误降级、幸存者永不提升），现改为按 active 键精确匹配布尔值。
- 部署 artifacts 真机校验与修复（下载真 helm/haproxy/keepalived/libfaketime 校验）：Helm peers 渲染的 until 需 int 转换已修（此前手动渲染掩盖），两种 sharedRecordings 分支渲染与 lint 通过；HAProxy 2.8 不支持通用 UDP 转发已确认，删除无效 SRT 段改为说明（SRT 走 keepalived VIP 或云 UDP LB）；keepalived 四份配置 -t 解析通过；Dockerfile 过 hadolint（DL3008 豁免理由已注释）。外部进程 chaos 新增 SIGSTOP 分区与 libfaketime 时钟偏移实测场景（RTFLOW_FAKETIME_LIB 覆盖路径），偏移断言为广告 epoch 领先校验。
- 集群任期 (term)：任期经心跳交换高水位并以 state_dir/ha-term 持久化，换主时递增落盘并广播；胜负全序升级为 (term, epoch, node_id)，不再依赖各机器墙钟的相对偏差（时钟回拨/快慢机不再系统性扭曲选主）；fence、steering、手动 promote 安全门与看门狗降级统一使用三元组全序，HA status 暴露 term。旧对端无 term 字段按 0 兼容。
- sharded 多活发布分片模式：[ha] mode = "sharded" 时全部节点门禁常开（role/quorum 校验跳过，看门狗只维护成员表/gossip/任期不翻门禁），每条路径按 rendezvous (HRW) 哈希归属在存活成员中唯一的 owner——非 owner 的 Publisher 注册经 fence 在注册表层拒绝，RTSP ANNOUNCE 直接 302 到 owner；成员变化只重映射新发布、存量发布不受影响。promote/demote 在该模式返回 409，status 暴露 mode。实测三节点全 active 且同路径仅 owner 可发布、其余节点经中继可播。
- HA chaos 回归演练：新增进程内三节点 chaos 测试（cargo xtask test ha，默认忽略）：peer_file 逐台入网、发布中继传播、stream key 同步、主节点关闭后恰一幸存者提升、孤立节点租约过期自降级全程断言。演练抓出并修复心跳广告端口在 :0 监听时为 0、导致中继/steering 跳过对端的问题（改为广告实际绑定端口）。
- Helm 共享录制卷：values.storage.sharedRecordings=true 时录制目录改用 ReadWriteMany 卷（需支持 RWX 的存储类），各节点 VOD 扫描可达彼此录制文件；状态卷仍每 Pod 独立。
- 发布 fencing 前移：MountRegistry 新增 PublishFence 钩子，同一路径已有更高 (epoch,node_id) 的 active 对端在播时，本机 Publisher 注册在注册时刻即被拒（全协议），RTSP ANNOUNCE 同路径直接 302 到在播对端——双主收敛不再依赖事后降级排空的双写窗口。节点身份/任期在启动早期计算一次供心跳、fence 与 steering 共享。
- 控制面同步扩至 API 路径规则：/ha/paths 快照（仅 source=api）每 10 秒随 keys 一并拉取合并（按名 revision last-write-wins，config 来源永不被覆盖）；删除改墓碑传播（disabled+revision 递增记录，陈旧快照无法复活，pull 托管记录豁免墓碑保持硬删语义）。模块 key_sync 泛化为 control_sync；proxy_mounts 因上游凭据按节点主密钥封存不纳入同步。
- 优雅关机与手动切换安全门：SIGTERM/Ctrl-C 退出前先降级并排空 publisher 再走关闭流程；POST /ha/promote 在更高序对端仍 active 时返回 409 提示先降级（两步切换由代码强制，低序 active 仍可被合法高序接管）；status 的 node_id 改报生效的持久化身份。心跳探测改并发（JoinSet 按索引回收保持顺序），单轮耗时不再随成员数线性累加。
- 管理台新增“高可用”页面（系统组）：本机角色/门禁/quorum/版本概览、成员表、提升/降级按钮（确认对话框，409 等错误 toast 展示后端信息）、15 秒自动刷新，数据走既有 HA 管理 API。
- mounts_active 计数配对修复：挂载生命周期事件（Registered/Unregistered）从 RTSP 层三处分散发射收敛到 MountRegistry 的 insert/remove/cancel_all 统一发出，全部协议路径（RTSP/RTMP/SRT/代理/网关）的挂载都恰好计数一次——此前动态发布挂载只减不加（冒烟实测可漂移为负数），且非 RTSP-API 路径注册的挂载从不计数。
- HA 可观测性补洞：新增 rtflow_ha_lease_lost_total 计数器区分租约过期降级与全序降级并配 RtflowHaLeaseLost 告警；心跳 version 与对端版本不一致时在状态翻转时告警一次（混部可见）；/ha/keys 路由与心跳统一使用常量时间 token 比较（rtflow::ha::token_eq 公开复用）。
- 容器镜像发布链：新增多阶段 Dockerfile（rust:1-bookworm 构建 rtflow-server + debian-slim 非 root 运行，/work/state 状态卷）与 release 工作流 docker job，tag 发布时推送 ghcr.io/varphone/rtflow-server 的版本号（去 v 前缀）与 latest 标签，与 deploy/helm/rtflow-ha 默认镜像对齐。
- gossip 成员发现与多数派租约：心跳 payload 新增 members 数组，各节点从对端心跳学习成员基址并纳入探测集合（种子连通即可传递发现全员，上限 64、仅 http(s)、自探针按 node_id 过滤）；quorum 改三态（未配置时成员数达 3 自动启用），提升要求多数派可达之外，active 节点的租约每轮续验、持续失去多数派即自动降级（与全序降级共用 10 秒排空路径），少数派分区既不能提升也不能保住旧主。
- stream keys 跨节点同步与 publish 就绪端点：[ha] 启用时各节点每 10 秒从存活对端拉取 token 门禁保护的 /ha/keys 快照（含 Argon2 哈希无明文），按 kid 以 revision last-write-wins 合并入本机存储——任意节点新建/吊销的 key 一个周期后全员可见，故障提升后新主立即可验签（路径规则仍由配置文件统一管理、录制索引与代理登记仍为本地存储）；新增 GET /readyz/publish（可发布时 200、门禁时 503）供标准 LB/K8s readiness 门禁发布流量，/readyz 保持恒 200 保障 standby 播放面语义不变。
- HA 审计修复（身份与鉴权面）：心跳端点新增可选 [ha] heartbeat_token（请求头校验，未配保持开放兼容）；config digest 改为只哈希共享面（paths 路规则、recording 设置（root 清零）、keys 策略），消除节点本地字段造成的漂移恒假阳性；节点身份与任期持久化（state_dir/node-id 跨重启不变、ha-epoch 高水位保证 epoch 严格递增）；心跳 payload 新增 version（当前 1，缺失按 0 兼容旧对端）；/readyz 返回 ha_role 与 publish_active 实时值，/healthz 不变。
- 集群成员动态化与多数派纪律：[ha] peer_file 支持每轮重读成员名单并与 peer_urls 合并去重（增删节点免重启）；quorum = true 时提升要求确认轮多数派可达（reachable*2 > total），少数派分区永不提升（需 3+ 节点，两节点维持超时故障转移）。原 backhaul 术语更名为 cluster relay（集群中继），模块与日志同步改名。
- HA 管理 API 与 Helm 部署：GET /admin/api/v1/ha/status（成员表快照）、POST /admin/api/v1/ha/demote 与 /promote 两步手动切换（同一管理鉴权与审计，demote 按 10 秒排空 publisher）；新增 deploy/helm/rtflow-ha 部署模板（StatefulSet 三副本，0 号 primary，peer_file 自动生成成员名单，quorum 无头服务发现，各 Pod 独立 PVC）。
- 多节点 mesh 成员探测：[ha] 新增 peer_urls（非空时优先于旧 peer_url 单点配置），看门狗每轮探测全部对端并喂入 ClusterTable；提升要求全部对端均无 active 报告（截止前全量复探），降级改用 (epoch, node_id) 全序破平局（同秒启动由 node_id 字典序定胜负）。三节点活体冒烟验证杀主后收敛为单一 active。自动发现/gossip 与 quorum/lease 未做，对端仍须显式列全配置，分区双主靠愈合后全序收敛。
- RTSP 发布重定向 steering：发布门禁关闭的 standby 节点收到 RTSP 动态发布 ANNOUNCE 时，按成员表选负载最低的 active 节点回 302 Found + Location，跟随重定向的客户端一次落点（故障转移后自动指向新主）。仅覆盖 RTSP ANNOUNCE：RTMP/SRT/WHIP 向 standby 发布仍本地拒绝；发布端须实测是否跟随 RTSP 重定向，不跟随者仍应配置双地址重连。
- 集群成员表与集群中继（HA v3）：心跳新增 node_id（[ha] node_id 或 node-<epoch>）、rtsp_port 与负载计数（sessions_active/mounts_active）；rtflow-ha 新增 ClusterTable（observe/alive/prune 及 select_for_mount/select_active 按挂载归属与负载选节点，该 API 仅内部与单测使用，无对外选路端点）。服务端 cluster_sync 每 2s 把对端广告且本机缺失的挂载注册为按需 RTSP 代理（一次 DESCRIBE、媒体拉流惰性、失败 10s 退避、owner 消失自动注销），播放请求落到无此挂载的节点亦可播。RTSP 发布重定向 steering 与多节点 lease/仲裁未做（epoch 破平局维持成对部署收敛），watchdog 仍单 peer_url 探测。
- 备灾打包 --backup-dir：基于既有 VACUUM INTO 快照打包 state.sqlite、配置文件拷贝（0600）与 MANIFEST.txt（打包时间、版本、HA 启用状态与角色、文件清单与字节数），在线可执行；运维手册新增集群章节（拓扑、回程行为、选路 API 现状、steering 未做）与备灾章节（恢复四步、RPO/RTO、SQLite 不可双开、录制本体不入包须另行备份）及双实例联调调参说明。
- WebRTC AV1 发布/播放补齐：WHIP `negotiated_codec` 与 WHEP 播放门控放行 AV1（fmtp 恒 `profile-id=0`，与上游默认注册一致）；新增 `Codec::G722`（SDP 静态 PT 9 / `rtpmap`、RTP 直通打包/解包、WHIP/WHEP/客户端映射；`Codec` 为 `#[non_exhaustive]` 的加法变更，RTP 时钟 8000 ≠ 采样率 16000）。
- RTMP/HTTP-FLV MP3 双向：FLV 声音格式 2 的解析与生成，发布侧按标签头声明的采样率/声道建轨（不再一律按 AAC 处理）。
- HLS/经典 DASH 放行 VP8/VP9/AV1/Opus：分片关键帧切割由 H.264/H.265 泛化到 VP8/VP9/AV1，MPD 补 `vp08`/`vp09`/`av01` 编码串；LL-DASH 仍限 H.264/H.265/AAC（transmux 无 VP9/AV1 配置类型）。
- 文件解复用新增映射：MP4 增加 `vp08`/`vp09`/`av01`/`Opus`/`.mp3`，Matroska 增加 `V_VP8`/`V_VP9`/`V_AV1`/`A_OPUS`/`A_MPEG/LAYER`。
- RTMPS：`rtflow-rtmp` 新增 `tls` feature 与 `RtmpConfig.tls`（复用既有 rustls 配置形态），`rtflow-server` 新增 `[rtmp.tls]` 配置段；门面 `rtmp` feature 默认启用 TLS。
- WHIP simulcast 保护：轨道协商多 SSRC 时仅摄入首层并告警，其余层在进入 depacketizer 前丢弃，避免多层混流损坏帧。
- 新增单一事实矩阵 `docs/architecture/protocol-codec-matrix.md`（协议 × 编解码 × 方向），并更正既有矩阵中 G.711 与 HLS 的过期声称。
- 新增跨工具交叉验证矩阵 `scripts/cross-check/`：以 ffmpeg、GStreamer、MediaMTX 与纯标准库 Python RTMPS 客户端对 RTSP/RTMP/RTMPS/HLS/DASH/HTTP-FLV/WHIP/SRT 逐项做发布—拉流—解码核验（编解码、帧数、耗时），结果如实记录：其中 gst `srtclientsink` 的 SPS/IDR 丢失经 MediaMTX 与 gst 回环对照确认属发送端 libsrt 问题，脚本中标为已知失败。
- 新增跨服务器基准工具 `scripts/bench/bench.py`（glass 绝对延时 / 裸 RTP 首包 / HLS 加入 / CPU 采样）与对比报告 `docs/audits/2026-12-26-competitor-benchmark.md`：与 SRS、ZLMediaKit、MediaMTX 同机对比，rtflow 稳态延时与 ZLM 同级、CPU 低于 ZLM/MediaMTX。
- RTSP 启动回放节拍由 1x 提升至 4x，加入直播边缘滞后降至启动窗口的四分之一；SDP 会话级补 `a=control:*` 与 `a=range:npt=now-`。
- 录制新增标准 fMP4 格式：`[recording] format = "mp4"`（默认 `native` 自有分段格式不变）输出可直接由 ffprobe/VLC/浏览器播放的 `ftyp`+`moov` 初始化段与按关键帧切割的 `moof`/`mdat` 片段，支持 H.264/H.265/AAC/Opus/MP3/G.711，avcC/hvcC 由首关键帧参数集或 SDP sprop 构建；不支持的编解码自动回落 native 并告警。MP4 分段同样经目录扫描与 seekable VOD 读取。
- 新增 live555 参考互通测试 `scripts/rtsp-live555-check/`：以官网 live555 2026.12.26 的 `live555MediaServer` 与 `openRTSP` 为参考，覆盖 rtflow 双向拉推流（容器/编码/TCP/UDP 矩阵）、原始 RTSP 对话探针 86 项断言与 Digest 鉴权，报告见 `docs/audits/2026-12-26-live555-rtsp-conformance.md`。
- 新增 `rtflow-probe` 探针工具（随 `rtflow-server` crate 构建）：对媒体文件输出解复用计数/PTS 跨度/extradata 长度，对 RTSP URL 输出 OPTIONS+DESCRIBE 协商结果，均为 JSON。
- 整理第三方工具测试矩阵：依赖 FFmpeg/GStreamer 等外部工具的兼容性测试移出默认 `cargo test`（`third-party` feature 门控 + 既有 ignored），统一索引与入口见 `docs/architecture/third-party-test-matrix.md` 与 `scripts/third-party/run-all.sh`。
- 新增输出侧接口 `Muxer`（`rtflow::Muxer`，与 `Demuxer` 对称）及 `Mp4Muxer`/`FlvMuxerAdapter` 适配器；`TrackDescription` 新增 `extradata` 归一化字段，由 SDP/RTMP/文件解复用边界一次性填充标准解码配置记录。
- 管理 API 新增配置自描述与重载反馈：`GET /admin/api/v1/config/schema` 由默认配置生成字段/类型/默认值，`GET /admin/api/v1/config/reloads` 返回最近一次 SIGHUP 重载的应用清单、需重启清单或失败原因。
- 测试与工具机制统一收进 xtask：新增 workspace 级 `xtask` crate（clap 分组子命令 `cargo xtask check|test|bench|perf`），cross-check、live555 harness（含对话探针/Digest 鉴权/RTMPS 发布）、chrome-smoke（含 CDP 驱动）、docs/examples/布局检查、第三方调度器与 perf 基线全部移植为跨平台 Rust 实现并删除对应 sh/py 脚本（仅保留发布运维类个别脚本）；移植中修复端口 TIME_WAIT 误判与 HTTP keep-alive 响应截断，Chrome 三项浏览器播放复测全过。
- 跨平台收尾：剩余 demo/dash-smoke/fixtures/test-source/publish-order 脚本全部移植进 xtask（`cargo xtask demo|fixtures|test dash-smoke`，publish-order 为内部命令），`scripts/` 仅剩发布流程脚本与配置夹具；工具发现统一走 temp_dir、`HOME`/`USERPROFILE` 与 Windows PATHEXT，RTMPS 自签证书改由 rcgen 生成（去掉 openssl 外部依赖），live555 构建支持 macOS 平台参数，bench cputime 明确 Linux-only，CI 新增 macOS job。
- 1.0 API 冻结准备（破坏性变更，集中在 0.x minor 内提前落地）：删除 0.3.0 年代的兼容门面（`rtflow::protocol`、`rtflow::proxy`、`rtflow::media_pipeline`、`protocol_trait` 与 rtsp-server 的 mount 类型再导出，内部引用已迁移到 `rtflow::rtsp::` / `rtflow::mount::` 规范路径）；42 个会增长的公开枚举（错误、事件、格式、结果与状态类）加 `#[non_exhaustive]` 并补齐工作区内穷尽匹配的通配臂（未知值按跳过/拒绝等安全语义处理）；新增 API 稳定性约定到架构总览（枚举增长、trait 扩展、配置结构体 Default 政策）。
- 持续演进防破坏加固：剩余会增长枚举（LoopMode/PipelineState/RtmpCommand/ConfigError/SrtPacket/WebPlayerMode）补齐 `#[non_exhaustive]`；Upstream/Http/Admin/Multicast/Token/TLS 与 JitterBuffer 等配置结构体冻结字面量构造（保留 `Default`/`::new` 构造路径，跨 crate 字面量点改默认后赋值）；`Demuxer::seek` 与 `Muxer::finish` 改为带默认实现，后续给 trait 加方法优先用带默认实现的形式避免破坏实现方。
- 配置结构体冻结面补齐：Upstream/Http/Admin/Multicast/Token/TLS/JitterBuffer/Queue 等配置加 `#[non_exhaustive]`（保留 `Default`/`::new` 构造路径，跨 crate 字面量点改默认后逐字段赋值）；Dash/HLS VOD、GStreamer 源/编码与 RTX 参数补 `::new` 构造器后冻结；framing/onvif/metrics/runtime 四个 crate 开启 `missing_docs` 门禁并补齐公开项文档。
- 共享内存推流（Linux）：新增 `rtflow-shm` crate 与 server `[shm]` 配置——server 预建 memfd 环并经 Unix socket + SCM_RIGHTS 交 fd 给进程外生产者，生产者把 Annex-B/音频帧写环由 eventfd 信令，server 摄入为本地挂载；附单头 C ABI（`include/rtflow_shm.h`）与 C/Rust 示例生产者，cross-check 新增 shm-push 端到端场景，非 Linux 平台为存根。嵌入式设备可不集成框架、仅部署 rtflow-server 即获得低延迟推流入口。
- 共享内存动态格式协商：握手可携带轨道描述 blob（codec/clock/宽高/帧率/声道）；静态挂载下与配置不一致回 `STATUS_MISMATCH` 拒绝，`dynamic = true` 时以声明为准并在会话接受时更新挂载描述。换 codec（264→265）、增删轨道或改尺寸走「断开—以新描述重连」；仅改分辨率/帧率可不断线推流、SDP 元数据随下次重连刷新。C 侧新增 `rtfs_connect_ex`/`rtfs_track_desc`，Rust 侧新增 `ShmProducer::connect_with_description`，两个示例均支持可选宽高参数声明格式。
- 共享内存架构审核加固：环几何（槽数/槽大小/总映射）在协议层统一校验（`validate_ring_geometry`，槽大小须 8 对齐保原子字段自然对齐）并于映射时缓存到消费者/生产者本地，热路径不再回读生产者可写的共享头计算偏移；坏帧跳过由递归改为循环、序列差改 checked 减法防绕回。生产者新增 `push_wait`（满则等空槽重试）、`stats()`/`slot_capacity()` 与 `ConnectOptions` 握手超时，握手参数本地校验（轨道数 1..=8、clock 非零、重复轨道 id 拒绝）；消费者会话错误（如 fd 克隆失败、accept 失败退避、版本不符立即回状态码）不再杀死整个摄入任务，关机时回收会话句柄、socket 被在用实例占用时拒绝覆盖绑定。C 头加固：发送全量循环与 EINTR 重试、回复分段接收、fd 数量边界防溢出、`RTFS_PROTOCOL_ERROR`/`RTFS_BAD_ARG` 区分本地错误、错误路径关 fd 不泄漏、ABI 布局静态断言；server 配置校验与协议常量统一（轨道数上限、宽高非零、槽对齐）。
- 共享内存协议第二轮深挖：协议模块文档补齐提交顺序/序列作用域/满环/heartbeat/保留字节/几何信任语义；heartbeat 改为每次 push 尝试刷新（原仅成功时），槽头保留字节由生产者显式清零，`wait_space` 对 EINTR 按截止时间重试，握手回复短读补齐、memfd 命名截断防超长挂载路径。新增端到端 bench 示例 `shm_bench`（真实 socket+ring+eventfd 链路测吞吐，本机 debug 基线：8KiB 帧约 16.8 万 fps、256KiB 帧约 1.21 万 fps / 3.17 GB/s，媒体码率余量百倍以上）与压力测试组（双线程 3 万帧环并发无丢失、坏 len 跳过重同步、未提交槽崩溃覆写、坏魔数/错版本/截断握手的存活、10 次重连风暴）。Rust/C 示例分别改用 `push_wait`/`rtfs_wait_space` 演示背压接口。
- 共享内存可靠性审查（panic-free）：生产代码清零全部 `unwrap`/`expect`/`panic` 与同类隐患——环序号递增改 checked 并以 epoch 重置（`u64::MAX` 回到 1、消费端 MAX 归一化为 0，Rust 与 C 一致）避免腐败头死锁，槽数除法加零守卫，`Instant` 截止时间改 `checked_add`（超大超时退化为无期限而非溢出 panic），握手回复 fd 解构去 unwrap、短读切片守卫，`get_u32`/`put_u32` 越界安全访问，`send_fds` 切片守卫与饱和计数、`recv_fds` 的 cmsg 长度 checked 减法，描述 blob 编码计数饱和。C 头：连接失败即清零结构体（`rtfs_close` 对失败/空指针安全）、`rtfs_push` 空数据守卫；C 示例补 malloc/realloc/ftell 检查。新增回归测试：腐败序号头恢复、超大超时、越界 u32 访问与 7 万轨道 blob 计数饱和。残余：分配失败仍走运行时 abort（单帧拷贝受 slot_size 上界约束），已在指南声明。
- 全框架可靠性审查（panic-free，第一阶段）：编译器级 lint 盘点后，清零核心库生产代码全部 `unwrap`/`expect`（62 处：常量 `NonZeroUsize`/默认地址改无 panic 构造、HMAC 构造改 Result 传播、AES-GCM 密封失败与随机数失败改为放弃密封而非零 nonce、SRTP 认证器不可用时返回零标签/验证失败、GStreamer jpegdec 构建失败降级、文件解析的定长数组转换改默认值、时间戳候选与 `last()`/`pop()`/`remove()` 改回退与模式匹配、信号注册失败降级 Ctrl-C、WebRTC 注册表抽不可失败构造）与全部 `unreachable!`（9 处改错误返回或降级默认）。算术面查实并修复真实可达项：AV1 LEB128 第 6 字节移位溢出（限 5 字节）、合成源音频时钟为 0 的浮点除法逸出、GStreamer 回调时钟为 0 的除法（FFI 内 panic 会 abort）、空样本索引下溢；其余除法/移位/取模候选经核查均有守卫（`max(1)`、NonZero 类型、长度先行校验）。索引面已有守卫抽查（TS demux/RTMP chunk/RTP 包头）并新增 RTP 与 RTSP 解析器的全截断前缀 + 逐字节变异遍历测试。范围外：`rtflow-testkit` 与 xtask 为测试设施，其失败即测试失败的 panic 保留。残余风险：分配失败 abort、以及依赖守卫不变量的索引/算术点（已有遍历测试覆盖主要解析入口，后续逐文件收敛）。
- 全框架可靠性审查（panic-free，第二阶段）：新增 TS demux（SRT 的 TS 流解复用，含 PAT/PMT/PES）、RTMP dechunker、RTCP 包解析的全截断前缀 + 逐字节变异遍历测试，实证索引守卫在截断/变异输入下不 panic；修复 HLS 分片响应的 `Content-Range` 在空分片时 `end - 1` 下溢。CI 新增 panic-free library gate（`cargo clippy --workspace --exclude rtflow-testkit --lib -- -D clippy::unwrap_used -D clippy::expect_used -D clippy::panic`，测试代码经 `clippy.toml` 的 in-tests 选项保留断言习惯）防止核心库 unwrap/expect/panic 回潮。xtask bench 排序与 probe 工具输出的两处 unwrap 顺带收敛。索引/算术的逐文件 deny lint 启用仍为后续阶段。
- 全框架可靠性审查（panic-free，第三阶段）：9 个 crate（runtime/metrics/onvif/gst/webrtc/core/security/mount/source）逐点收敛 `indexing_slicing` 并在各自 crate 根启用 `#![deny(clippy::indexing_slicing)]`（测试代码经 `clippy.toml` 的 in-tests 选项豁免）：字节/切片读取改 `.get()` 安全访问与 `zip` 迭代、数组计数器改 `get_mut` 守卫、ADTS 同步字与 SDP 边界判断改首元素安全读取。mount 的启动去重在改法中顺带修复一处折叠 if。后续按 rtsp-client/pipeline/media/storage/http/http-flv/shm/rtsp/server 顺序继续扩大 deny 覆盖；算术侧边效应 deny 待计数器语义逐项确认后跟进。
- 全框架可靠性审查（panic-free，第四阶段）：再收敛 7 个 crate 的 `indexing_slicing` 并启用同样的 crate 级 deny——rtsp-client（槽位改 Option 返回、RTP/RTX 头字节改安全读取、读缓冲改 get 切片）、pipeline（builder 索引改 get_mut 并新增端点越界校验、validate_acyclic 拒绝越界链接而非 panic、transmux 切片改 checked_add+get）、media（Annex-B 扫描改 get 守卫、avcC/hevcC 配置构建改 get 读取）、rtsp-server（proxy 端点/健康状态改 get 守卫、RTP 缓存槽位改 get_mut、批量发送改 get 模式、host 后缀边界用 checked_sub）、storage（MP4 录制 tracks 索引改快照+get_mut、时长计算改 get 双窗、moof 数据偏移写改 get_mut 切片）、http（请求头/体切片改 get+ok_or、percent 解码改 get 模式匹配、chunked 长度头栈缓冲改 get_mut、路由参数切片改 checked 结束边界防 affix 重叠下溢）、http-flv（AVCC 链校验与起始码查找改 get 安全读取、ws 读写缓冲切片改 get、mask 索引改 get 守卫）。累计 16 个 crate 启用 indexing deny。剩余：shm/rtsp/server 以及 rtflow-file/rtp/rtmp/srt/srtp/dash/hls/rtcp 等解析密集 crate 仍按守卫实证（遍历测试）覆盖，deny 逐批跟进中。
- 全框架可靠性审查（panic-free，第五阶段）：shm/rtsp/server 三个 crate 收敛 `indexing_slicing` 并启用同样的 crate 级 deny（累计 19 个 crate）。shm 描述 blob 编解码改逐段 extend 与 `get` 字节辅助、描述读取改 `get_mut`、重复轨道检查改 `take(i)`；rtsp 的 digest 校验、MD5/HMAC 填充、消息解析（头/体切片改 checked 总长与 `get`、状态行改 `get`）、日期星期/月份表改 `get` 回退、SDP 字段改 `first`/`get`、interleaved 帧长改 `get` 字节；server 的 JSON 状态赋值改 `as_object_mut` 插入（原 `value["k"]=..` 在非对象时会 panic）、SPS 配置字节改 `get`、master key hex 解码与 hex 编码改 `get`、secret 开封改 `first`/`get` 切片。剩余解析密集 crate（file/rtp/rtmp/srt/srtp/dash/hls/rtcp）仍以遍历测试实证守卫，deny 逐批跟进；算术侧边效应 deny 待跟进。
- 全框架可靠性审查（panic-free，第六阶段）：rtcp/hls/dash/srtp 四个解析 crate 收敛 `indexing_slicing` 并启用同样的 crate 级 deny（累计 23 个 crate）。rtcp：反馈/RTCP 头与报告块字节改 `get` 读取、SR/RR 报告体改 `get` 切片、BYE 原因改 `get`+checked 边界、read_u32/read_u64 改 `get` 字节辅助、pad_word 改 `get`。hls：fMP4 box 尺寸回填（entries/init/media 共 14 处）改 `get_mut` 守卫、segmenter tracks 索引改 `get`/`get_mut` 快照、SPS 位读取改 `get` 字节并修复 `max_sub_layers` 数组边界（值为 7 时原代码会越界写 profile_present）、AVCC 长度链改 `get`、VOD handler 切片改 `get` 且 Content-Range 用 saturating_sub。dash：并行向量（handles/rings/receivers/segmenters）索引改 `get`/`get_mut` 与 zip 迭代、ll plans 改 `get`/`get_mut`、mpd trun 切片改 `get`+ok_or?、avcC/hvcC codec 字符串与尺寸提取改 `get` 索引。srtp：auth 标签改 `get` 切片+长度守卫、cipher/key_derive 计数器与 IV/Salt 异或改迭代器、`packet`/`body` 头字节与扩展长度改 `first_byte`+`get`、载荷切片改 `get`/`get_mut`。剩余解析密集 crate（file/rtp/rtmp/srt）仍以遍历测试实证守卫，deny 逐批跟进中；算术 deny 待跟进。
- 全框架可靠性审查（panic-free，第七阶段）：rtp crate 收敛 `indexing_slicing` 并启用同样的 crate 级 deny。RTP 包头字段改 `get` 字节辅助、抖动缓冲槽位改 `get`/`get_mut` 且截止时间改 `checked_add`（超大 max_delay 不再溢出 panic）、AV1 packetize/depacketize 的 OBU 元素与载荷切片改 `get` 安全获取（LEB 长度切片改 checked_add+get）、H.264/H.265 depacketizer 的 STAP/AP 与 FU 头字节及载荷切片改 `get`、AAC/MP3 音频头改 `get` 读取、VP8/VP9 描述符字节改 `get` 安全读取、packetizer/wire 的 NAL 头与载荷切片改 `first`/`get`、Annex-B 扫描改 `get` 守卫、JPEG scan 段尾改 `get` 边界判断。剩余 file/rtmp/srt 三个解析密集 crate 继续逐批跟进；算术 deny 待跟进。
- 全框架可靠性审查（panic-free，第八阶段）：rtflow-file 收敛 `indexing_slicing` 并启用同样的 crate 级 deny（累计 25 个 crate，含 mp4/mkv feature 代码）。PES/PSI/ADTS 头字段改 `get` 安全读取与 `ok_or` 错误传播、TS reader 同步字与适配域改 `get`/`get_mut` 守卫、Annex-B start-code 扫描与 NAL 切片改 `get`、avcC/hvcC 配置解析改 `get` 字节、MP4 样本索引改 `get`/`get_mut`。剩余 rtmp/srt 两个解析密集 crate 继续逐批跟进；算术 deny 待跟进。
- 全框架可靠性审查（panic-free，第九阶段）：rtmp crate 收敛 `indexing_slicing` 并启用同样的 crate 级 deny（累计 26 个 crate）。chunk 解复用头字节、SetChunkSize 载荷与扩展时间戳改 `get` 字节辅助、fmt0/1/2 头改数组 `try_into`、encode 切片改 `get`；AMF marker/key/字符串改 `first`/`get` 且短读回 `UnexpectedEof`；FLV 首字节变量、composition_time 三字节、avcC 链、SPS/PPS 与 AAC config 改 `get`；handshake 时间与回显改 `get`；description 的 hvcc/avcc 参数改 `get` 匹配；command 的 values 改 `first`；state 聚合标签头改 `get` 正则替换；writer 截止时间改 `checked_add`、vectored slices 改 `get_mut` 守卫与长度相等才拷贝、批量写改 `get` 范围；codec_by_track 改 `get`。剩余 srt 一个解析密集 crate 继续跟进；算术 deny 待跟进。
- 全框架可靠性审查（panic-free，第十阶段）：srt crate 收敛 `indexing_slicing` 并启用同样的 crate 级 deny（累计 27 个 crate，至此全部核心库 crate 均已启用）。packet 数据/控制头字段改 `get` 字节辅助、ACK 与 loss 列表改 `get` 读取、载荷切片改 `get` 回退空；handshake 扩展字段改 `get`+`?`、peer_ip 与 pack word 改 `get_mut` 守卫、扩展内容改 `get` 切片；crypto 的 KM 头字段改 `get`、salt/wrapped 改 `get` 切片加长度守卫、AES wrap/unwrap 与 CTR 计数器改 zip 迭代与 `get`/`get_mut`、pbkdf2 输出改 `get_mut`；ts_demux 同步字节改 `first`、PAT/PMT/PES 头与 ADTS 帧头改 `get`、时间戳字节改 `get`、start-code 扫描改 `get`；caller 的 DropReq 与接收缓冲改 `get`；sender 的加密载荷改 `get_mut`+`is_some_and`、重传缓冲改 `get`；session 的 NAK 首尾改 `first`。剩余：算术侧边效应 deny 待跟进（计数器/时间戳溢出语义逐项确认）。
- 全框架可靠性审查（panic-free，第十一阶段·算术第一批）：core/admin/runtime/pipeline/security/gst/onvif 七个 crate 收敛 `arithmetic_side_effects` 并启用 crate 级 deny（与 indexing deny 合并同一属性）。真风险修复：security 的 CIDR 前缀移位（前缀 >32/128 时移位溢出）改 saturating_sub+wrapping_shl 并钳位；gst 回调路径以轨道 clock_rate 为分母的除法（为 0 时在 FFI 回调内 panic/abort）改 checked_div 回退；onvif percent_decode 的 `%XX` 切片改 `get`（多字节字符边界不再 panic）。其余按语义转换：直方图累计/连接计数/已访问计数改 saturating_add、Instant 加法（会话过期、封禁截止、监督关机、发现截止）改 checked_add 回退当前时刻、ManualClock 前进改 checked_add、transmux 长度链改 checked_add+`?` 与 saturating_sub、Duration 除法改 checked_div。剩余 20 个 crate（约 1095 处，多为计数器/序号/时间戳加法）继续逐批确认语义后启用 arithmetic deny。
- 全框架可靠性审查（panic-free，第十二阶段·算术收尾）：剩余 20 个 crate（capture/mount/media/webrtc/source/server/rtsp-client/srtp/shm/rtsp/http/rtsp-server/rtcp/storage/http-flv/dash/file/rtmp/srt/hls/rtp）收敛 `arithmetic_side_effects` 并启用同样的 crate 级 deny——至此全部 27 个核心库 crate 均同时启用 indexing 与 arithmetic deny。转换按语义分类：计数器/已发送字节/序号类改 saturating_add（序号掩码字段保留原掩码语义）、索引与偏移类改 saturating_add/sub、容量乘法改 checked_mul 回退 0、除法/取模改 checked_div/checked_rem（变量分母逐处确认非零守卫，零分母回退 0）、移位改 wrapping_shl/shr（变长移位量另以 checked_shl 回退 0）、Instant/SystemTime/Duration 加法改 checked_add 回退当前时刻、日期算法（civil_from_days/days_from_civil 等 5 份）改 saturating 链加 checked_div。真风险修复：rtp packetizer 的 div_ceil/chunks 分母在 mtu 下界时 saturating_sub 并 max(1) 防零除/零步长死循环；srtp 的 pad_len 与 len-ext_end 改 saturating_sub（扩展头可声明超长）；mount 上行选择器对 endpoints.len() 取模改 checked_rem；media 时钟换算在 rate 为 0 时 checked_div 回退；dash/hls 多处 base+timestamp、segment 序号类加法饱和。全仓默认与 all-features clippy、测试与 cross 统一验证通过。其后以 Criterion A/B 复测（基线为第二阶段提交）发现逐字节扫描循环中 saturating_add 的循环依赖链使 rtp packetize 基准回退约 30%，该类恒受 len 界的索引位置改 wrapping_add 后恢复至基线内（1200B/15000B/150000B 三个尺寸与基线差 <3%），解包路径 FU/single-NAL 与基线差在 ±3% 噪声内。

- 文件目录点播（server `[vod]`）：配置 `[[vod.directories]]`（mount 前缀 + root + recursive）把目录内媒体文件（mp4/mov/m4v/m4a/mkv/ts/m2ts/wav）按相对路径直接上架，无需逐文件预配置：HLS `/vod/{mount}/{相对路径}/index.m3u8`、DASH `/dash-vod/{mount}/{相对路径}/manifest.mpd`、RTSP `/{mount}/{相对路径}`（同步注册为 Vod 挂载，`Range: npt=` seek），条目清单（含 RTSP 路径）见 `GET /api/v1/vods`；后台每 2 秒刷新增删与指纹变更，符号链接逃逸不暴露。并发模型：HLS/DASH 分片按条目生成一次缓存共享；RTSP 解复用改为固定 ≤8 线程的 IO 线程池批读取（替代每会话 `spawn_blocking` 线程），会话只保留异步节拍任务，worker 按源有界缓存 demuxer。RTSP URI 路径补百分号解码（空格/中文文件名）。
- 点播与配置面补强：管理台配置可编辑保存（`PUT /admin/api/v1/config` 校验后原子写回 rtflow.toml 并自发 SIGHUP 重载，含 <redacted> 守卫与审计；系统页配置区改为可编辑文本框）；MPEG-TS 新增 MP3 支持（PMT 0x03/0x04 映射、帧头 probe 定采样率/声道、Layer I/II/III 分帧缓冲）；目录白名单补裸流扩展名（h264/h265/aac/adts 等）；RTSP VOD 支持 Scale/Speed 变速节拍（VOD 挂载生效，非法值仍回 551）；HLS/DASH 条目新增播放计数（`plays`），文件条目上架后后台预生成分片（并发上限 2）；MP4 多样本条目轨道跳过并告警。


- AC3/E-AC-3 全链路支持：新增 `Codec::Ac3`/`Codec::Eac3`（以及字幕用的 `Codec::Text` 与 `MediaKind::Subtitle`）；RTP 按 RFC 4184/4598 打包解包，SDP 补 `AC3`/`EAC3` 编码名，MPEG-TS PMT `0x81`/`0x87` 解复用与同步帧切分，MP4 `ac-3`/`ec-3`、Matroska `A_AC3`/`A_EAC3` 映射，HLS fMP4 音频条目与 `dac3`/`dec3` 配置盒、DASH `ac-3`/`ec-3` 编码串，录制 native 与 MP4（`ac-3`/`ec-3` 条目）双格式，SHM wire id 19/20/21，增强 RTMP `ac-3`/`ec-3` FourCC 双向；`dac3`/`dec3` 由首帧帧头合成，与 ffmpeg 写出的配置盒逐字节一致（单测覆盖单声道与 5.1）。
- 字幕轨点播：MP4 `tx3g`、Matroska `S_TEXT/UTF8` 与 `S_TEXT/ASS|SSA`（ASS 覆写标签剥离、`\N`/`\h` 转换）解复用为纯文本轨；HLS/DASH VOD 生成 WebVTT rendition（HLS master 播放列表带 `EXT-X-MEDIA TYPE=SUBTITLES`，DASH 带 `text/vtt` AdaptationSet），多字幕轨以 `subtitles{idx}.vtt` 命名。字幕不进入 fMP4、录制与直播分发。

- RTSP 字幕轨道：SDP 新增 `m=text`/`T140`（RFC 4103，1 kHz 时钟）解析与生成，RTP 打包/解包支持 `Codec::Text`（裸 UTF-8 cue 文本按 MTU 分片、marker 收尾；解包兼容严格 RFC 4103 的主块头与 live555 空闲保活空包，live555 以 marker 标记 cue 起始的流改由时间戳变化冲刷）；MP4 `tx3g` 轨道时钟由容器 timescale 规范为 1000。实测与 live555 双向互通（live555MediaServer 托管 MKV 字幕轨可被接收、openRTSP 可接收我方字幕轨），ffmpeg/ffprobe 亦可识别文本轨并提取字幕。

- WebRTC simulcast 转发：WHIP 摄入不再丢弃多 SSRC 层——每层独立 depacketizer、以独立内部轨道发布并以新增的 `TrackDescription.simulcast_id` 分组（动态挂载按 SIM 组展开层轨道）；WHEP 将一组层协商为单个 m 段的多编码（每层独立 SSRC + RID 扩展头），浏览器自行选层。

- CEA-608 字幕提取与直播字幕 rendition：新增 A/53 SEI 提取与 CEA-608 field-1 解码器（rtflow-media），文件 TS 与 SRT TS 解复用器探针发现内嵌 608 后合成字幕轨并输出文本样本；HLS 直播在有字幕轨时输出 master 播放列表（EXT-X-MEDIA TYPE=SUBTITLES）与滚动 WebVTT 播放列表/分片，DASH 直播同步生成 text/vtt AdaptationSet 与 subs-N.vtt 分片。DASH 清单改按请求取最新挂载描述，SRT 迟注册的字幕轨也能入清单。CEA-708 解码与 DVB 位图字幕仍是已知缺口（708 数据在提取层透传跳过，与 FFmpeg ccaption 解码器口径一致）。

- RTMP 客户端（拉流与推流）：rtflow-rtmp 新增 client 模块（简单握手、connect/createStream（按 _result 事务号解析流 id）/play/publish、FLV 标签与 AccessUnit 互转，拉流侧从序列头与首帧学习描述信息）；服务端新增 [rtmp] pull/push 配置与重连任务（pull 在 StreamNotFound/空闲超时后退避重连，push 从描述或首帧合成序列头）。顺带修复服务端会话：ffmpeg 的空 AC3/EAC3 序列头后从首帧合成 dac3/dec3 刷新挂载描述。

- WebRTC 码率自适应（BWE v1）：PeerConnection 注册默认拦截器链（TWCC 接收反馈由引擎生成、NACK 生成、RTCP 报告），WHEP 发送侧逐包盖 transport-cc 扩展（会话级共享序列号，含 RID 扩展共存）并以基于 RTCP Receiver Report 丢失率的 AIMD 限速器平滑发送；不声明 goog-remb，延迟型 GCC 估计留待后续。

- SCTE-35 支持：rtflow-media 新增 SCTE-35 段解析器（splice_insert/time_signal/segmentation 描述符）与 MediaKind::Metadata/Codec::Scte35；文件与 SRT 的 TS 解复用器识别 stream_type 0x86 并输出元数据样本；HLS/DASH 的 fMP4 分片在 moof 内写入 emsg 盒（urn:scte:scte35:2013:xml，含 EventID/Duration/CueOutStart 等字段），DASH VOD 将元数据轨并入首个视频 segmenter 收集事件。TS pipeline 直播与 LL-HLS 暂不携带 emsg。

- CEA-708 字幕解码：rtflow-media 新增 caption708 模块（DTVCC 包重组、服务块分发、窗口/光标/可见性模型，G0/G1/G2/G3/P16 字符），按帧可见文本变化输出 cue；文件与 SRT 的 TS 解复用器探针识别 cc_type 2/3 并合成字幕轨，同一 PID 上有文本时 708 优先于 608 避免重复。

- Teletext 字幕解码（EN 300 472 基础）：rtflow-media 新增 teletext 模块解析 PES 数据单元（data_identifier 0x10-0x1F、46 字节单元、Hamming 8/4 MRAG、位逆序字符），按杂志组装行 20-23 字幕页面出 cue；文件与 SRT 的 TS 解复用器识别 PMT teletext 描述符（tag 0x56）并输出 Text 轨样本。G0 字符按 ASCII 映射，控制码为空格，暂不处理国家子集/增强行。

- LL-HLS 字幕与 emsg：低延迟端有字幕轨时 index.m3u8 改发主列表（媒体移至 media.m3u8），新增 subs.m3u8 滚动播放列表与 subs-N.vtt 分片（X-TIMESTAMP-MAP 与媒体同轴）；SCTE-35 事件按 part/segment 窗口后处理注入 transmux 分片的 moof（emsg 盒 + moof 大小与 trun data_offset 同步调整）。附带修复 SRT 会话只注册一次描述的问题：注册后发现新轨道（teletext、迟到字幕轨等）时调用 update_description 传播到挂载点。

- WebRTC 字幕 cue 通道：WHEP 服务端在挂载有字幕轨且 offer 带 m=application 时创建 "subtitles" 数据通道，独立任务订阅挂载点 Text 单位并按 JSON {start_ms,end_ms,text} 推送（下一条到达时补上条 end，空文本为擦除），try_send 不阻塞媒体；管理端播放页据此用 addTextTrack+VTTCue 渲染字幕（播放器先建同名通道保证 offer 协商数据段）。

- WebRTC 发送侧 BWE 细化（GCC 延迟型）：WHEP 发送任务新增按 transport-cc 序号的发送时刻环（主发与 NACK 重发都记录），解析入站 TransportLayerCc 反馈把接收间隔与发送间隔逐对比较，持续正趋势（队列积压）时按比例压低 delay_factor（下限 0.05），负趋势时以 2%/批恢复到 1，与既有 RR 丢失 AIMD 估计相乘驱动 Pacer。不声明 goog-remb。

- 编码类型定义锚定行业 FourCC：rtflow-media 的 Codec 改为 #[repr(u32)] 枚举，判别值即 canonical FourCC（avc1/hvc1/mp4a/Opus/vp08/vp09/av01/ac-3/ec-3/.mp3/alaw/ulaw/jpeg/h263/mp4v），无行业标准者（G.72x 分率/Text/Scte35）用项目私有标签；新增 fourcc()/from_fourcc() 单一事实来源，storage 录制 MP4、HTTP-FLV 增强头、RTMP Enhanced 的字面量改由 Codec 派生。
- TLS 证书热重载：TlsServerConfig 支持从文件加载并按 mtime 自动重载（5 秒节流，失败保留旧配置），外部 ACME（certbot/acme.sh）续期无需重启；叶证书剩余 <14 天告警，新增 cert_days_remaining 供指标使用。
- 内置 TURN 中继（RFC 8656 UDP）：Binding/Allocate/Refresh/CreatePermission/ChannelBind/ChannelData 与 Send Indication，长期凭据 HMAC-SHA1 鉴权与 nonce 管理；[webrtc] turn_listen 配置开启后自动注入 turn: URL。ICE 收集提前应答：出现 srflx/relay 候选即组装 answer，不再等全部接口收集完。
- Prometheus 运维闭环：/metrics 新增 rtflow_uptime_seconds 与 rtflow_tls_cert_expiry_days；新增 docs/ops（9 条告警规则、6 面板 Grafana 仪表盘、抓取与续期/TURN/HA 说明）。
- 双实例 HA（主备最小形态）：MountRegistry 发布门禁 + [ha] 心跳看门狗（备机超时自动提升、旧主恢复后自动降级防双主），rtflow_ha_active 指标暴露当前角色。
- 转码监督器 v1：[[transcode]] 配置以外部 ffmpeg 把源挂载转码为 /transcoded/<name>/<height>p rendition 挂载（RTSP 环回拉流再发布），worker 退出退避自动拉起；定位声明为独立 rendition，未做 HLS 自适应聚合。

- Codec 枚举消除：Codec 改为 FourCC 新type（pub struct Codec(u32)，内置编码为全大写关联常量 AAC/PCMA/VP8/AV1/TEXT 等），任意 FourCC 都是合法编码标识且往返保留，未知码经 kind() 通配臂归类；from_fourcc 不再失败，name() 提供探针/管理面短名。

- HA 深度补强：心跳 v2 携带挂载清单、config digest 与 boot epoch（提升时告警对端缺失挂载、漂移置位 rtflow_ha_config_drift、双 active 按 epoch 确定性破平局）；提升前复探+抖动防误提升；降级排空（10 秒宽限后取消发布者挂载）；新增 rtflow_ha_promotions_total/demotions_total/last_failover_timestamp_seconds 指标与三条 HA 告警规则；docs/ops 补会话恢复契约。双实例活体验证：杀主后备机自动提升并接受新发布。

- 架构与裁剪：HA 看门狗/心跳抽为独立 crate rtflow-ha（计数器迁入核心 MetricsRegistry）；facade features 规范化——experimental-protocols 更名 media-protocols 并入 full、embedded-gateway 补 gateway/rtmp/srt 且真正门控 rtflow-gateway 依赖、capture 拆为 capture-camera/capture-microphone、rtflow-webrtc 新增 turn feature 门控 TURN 与 crypto 依赖；新增 docs/architecture/features-matrix.md，空集/client/embedded-gateway/无 TURN 等裁剪构建均验证通过。

- 命名审计改名：rtflow-framing→rtflow-rtsp-framing、rtflow-source→rtflow-test-source、rtflow-onvif→rtflow-onvif-discovery（crate 名与实际职责对齐）；facade feature client/server/http/framing/onvif 改名为 rtsp-client/rtsp-server/http-server/rtsp-framing/onvif-discovery（模块别名 client/server/http 保持不变）。同步 workspace 依赖、分层表、示例 required-features、测试 cfg 与架构文档引用。

### Fixed
- mp4 格式录制不进 VOD 目录与重载不跟随 VOD 配置：录制目录识别同时匹配 `.rtspseg`/`.mp4` 段；`[vod]` 目录与录制根改为热更新并在 SIGHUP 重载时同步（重载报告含 `vod` 项，根缺失启动告警）；文件扫描排除录制根子树防重复上架；HLS/DASH VOD id 校验放行子目录斜杠并拒绝空/`.`/`..` 段（此前含斜杠 id 会被整片拒绝）。

- HLS 直播：入口关键帧门控由 H.264/H.265 泛化到 VP8/VP9/AV1，此前 VP9/AV1 直播永远等不到关键帧（播放列表 503）。
- HLS/DASH fMP4：从首关键帧学习画面尺寸（AV1 序列头/VP8 起始码/VP9 帧头），无 SDP framesize 时 tkhd/stsd 不再为 0；ftyp 补 `av01`/`vp09`/`vp08`/`hvc1`/`avc1` 品牌。
- AV1 `av1C` 由序列头 OBU 构建；VP9 `vpcC` 按真实 profile 生成且 level 按尺寸/帧率计算（level 0 会被浏览器 MSE 拒绝）。
- AV1 RTP 解包：关键帧增加 frame_type 判定；续传包（Z=1）携带后续元素时按长度前缀正确切分（agg `0xa0` 类包此前会吞掉后续 OBU 并损坏画面）。
- VP9 RTP 解包关键帧判定修正：`show_existing_frame`+`frame_type` 两位（此前误用 profile_high 位，导致所有帧误判关键帧、HLS 在任意帧切段）。
- 新增 `scripts/chrome-smoke/` 无头 Chrome 活体冒烟（WHEP AV1、HLS AV1/VP9 真实播放回归）。
- HTTP-FLV 无后缀路径 404：`/flv/live/cam` 此前必 404，现与 `/flv/live/cam.flv` 同样解析到挂载 `/live/cam`。
- WHIP 动态建挂载：向未预注册路径发布时按 offer SDP 建挂载（此前 400/EOF），已注册挂载优先、非 Publisher 挂载回 409。
- AAC SDP fmtp 合成：TS/SRT 来源挂载无 fmtp 时按采样率/声道合成 `config=`（AudioSpecificConfig），严格解复用器（ffprobe）不再因解析 AU 头失败。
- RTP PTS 锚定统一：解包器首包时间戳一律相对锚定（此前按 i32::MAX 分界混用绝对/相对锚点，跨轨 PTS 不可比；DASH 分片器共用基准相减时相对锚定轨被钳为常数零、永不切段，清单永远 503）。
- AAC SDP fmtp 补全：合成 fmtp 补齐 RFC 3640 参数（`profile-level-id/mode=AAC-hbr/sizelength/indexlength/indexdeltalength`）；此前仅短 `config=` 时 ffmpeg 在 RTSP 探测期逐包报 AU 头错误、首帧等待约 5 秒。
- 多 AU 聚合包时间戳展开：解包器按 1024 采样步长为同一 RTP 包内聚合的 AAC 帧分配递增时间戳（此前同戳，出口音频 RTP 时间戳阶梯冻结、音画同步偏差）。
- RTMP 来源 H.264 fmtp 规范：补 `packetization-mode=1`，且 `profile-level-id` 由 SPS 实际字节生成（此前硬编码 42e01e）。
- RTSP 加入延时优化：启动窗口外的 GOP 中段加入者不再清空快照等待下一 IDR（此前首帧可达约 1.2s），改为保留整 GOP 快照（年龄 ≤4×窗口时）并与音频起点对齐，首帧降至毫秒级。
- ffmpeg 探测首帧优化：启动缓存保留上一 GOP，快照选择保证约 1.3s 回放跨度（ffprobe 探测 1.25s→0.13s），避免关键帧边界加入时实时等待约 1.2s 媒体估帧率。
- 录制喂料门控泛化：任一视频关键帧即可开始录制（此前限于 H.264/H.265，VP9/AV1 等源永远等不到首帧、录制从不启动）。
- RTSP SDP 会话级控制拼接：会话级 `a=control:*` 不再拼到媒体 control 之前（此前拼成 `*/track1`，拉 live555 等服务器时 SETUP 全部 404）。
- RTSP TCP 交错客户端解复用：等待响应时先到的 `$` 交错帧会被解复用并按序保留（live555 先发流后回 PLAY 响应，此前报「header is not UTF-8」断开）。
- RTSP 直播 PLAY 有界范围：`Range: npt=0-<end>` 不再回 457（此前 openRTSP 的 `-d` 拉流被拒），直播挂载从边缘播放、end 由客户端控时。
- MP3 RTP 解包：无 marker 位的帧在下一帧起始时冲刷出帧（此前 live555 的 MPEG 音频 sink 不置 marker，经 rtflow 拉流只剩首帧）。

- AC-3/E-AC-3 帧头解析按 ETSI TS 102 366 重写：E-AC-3 按 `strmtyp/frmsize/fscod/numblkscod/acmod/lfeon/bsid` 布局解析（独立子流、变长块数），AC-3 的 `lfeon` 按 `cmixlev/surmixlev/dsurmod` 条件位动态定位，`acmod` 声道数表按 Table 4.3 修正；此前 E-AC-3 帧头基本无法解析（dec3 为空盒）、5.1 声道数错误、44.1 kHz AC-3 被误判为 E-AC-3。解析 API 改为显式传入编码一方（`ac3_frame_info(data, eac3)`），因两格式在 16..32 位上叠加不同字段、无法仅凭帧内容可靠区分。
- 增强 RTMP AC-3/E-AC-3 编码帧不再剥离或写入 3 字节 composition offset（音频 CodedFrames 为裸同步帧，与 ffmpeg 一致；此前每帧帧头被截断 3 字节，拉流解码报 Invalid data）；发布侧从首帧帧头学习真实采样率/声道并刷新挂载描述（ffmpeg 序列头仅含 FourCC，此前单声道被标成 stereo）。
- HLS/DASH VOD：缓存目录重命名前先创建父目录，此前含子目录的 id（如 `media/subbed`）生成必 500；DASH handler 路径改按最后一个斜杠切分，嵌套 id 不再 404；文件解复用的轨道 kind 映射改走完整匹配，字幕轨不再被误标为音频轨（此前字幕 rendition 恒为空）。

### Performance

- 实时性与热路径：启动快照去重改为按轨短路（不再终身 HashSet 查找）；`JitterBuffer` 惰性重算最早截止并新增 `push_at`/`push_into` 可复用缓冲 API，`Depacketizer` 新增 `push_into`，客户端三条接收循环复用 scratch 缓冲并把每包时钟读取收敛为一次。
- `Packetizer::packetize_into_wire`：VP8/VP9/H264/H265 与音频编解码直写 `WireFrame` 分段，RTSP UDP/交错发送端消除中间 `Vec<RtpPacket>` 与二次拷贝；AV1 打包/解包改为切片范围单遍拷贝。
- RTMP 写任务改为向量化批写（载荷零拷贝）并复用单个写超时定时器；HTTP `ResponseWriter` 复用写超时定时器、chunked 写改为单次向量化；组播客户端接收改为零拷贝分片。
- SRT 发送端 NAK 重传由逐序列线性查找改为单遍匹配 + 序号索引；录制写入增大缓冲、帧头单次写、目录清理摊销到每 16 段；文件源播放节奏复用单个 `Sleep`；GST 阻塞助手 `encode()` 不再持输出锁跨等待。
- 内存字节预算：HLS/DASH 分片环默认 128MiB、LL-DASH 段存储 128MiB/轨、派生载荷缓存默认 32MiB、SRT 接收缓冲 8MiB、SRT 发送窗口 16MiB、RTMP 写队列 4MiB/连接（信号量门控）；`WhepClientOptions` 新增 `max_queued_data_bytes`（默认 16MiB，0 = 仅计数上限，超限仍丢弃最新帧）。
- `rtflow-server` 新增 `server.worker_threads` 配置与 `--worker-threads` CLI（0 = 可用并行度，校验上限 256）。
- 新增审计文档 `docs/audits/2026-12-25-performance-audit.md`（含基线、已落地项与评估后不做项）。

## [0.13.0] — 2026-12-24（WebRTC DataChannel 控制面、客户端预协商/重协商与 ICE restart）

### Breaking / API

- `DataChannelEventKind::Error` / `WhepDataChannelEventKind::Error` 改为携带结构化错误
  `DataChannelError` / `WhepDataChannelError`（`kind` + `message`）；事件枚举新增 `Closing`、
  `BufferedAmountLow/High`，客户端新增 `Lagged`。按 `Error(_)` 解构仍可用，访问详情请使用新类型。
- `DataChannelSpec` / `WhepDataChannelSpec` 新增公开字段 `negotiated: Option<u16>`；仓库外若按
  结构体字面量构造需补该字段，或使用 `new` 构造后赋值。
- `WhepClientOptions` 新增 `max_data_channels`（默认 8，0 = 不限）、`max_data_channel_message_bytes`
  （默认 64 KiB）、`data_channel_send_buffer_limit`（默认 1 MiB，0 = 上游无上限）、
  `accept_remote_data_channels`（默认 `true`）。`max_queued_data_channel_events` 仅限制非生命周期事件；
  队列满时丢弃最旧的缓冲事件并在下一次读取前产生 `Lagged`。
- `WhepClientOptions` 新增 `pre_negotiate_data_channels`（默认 `true`）：当 `data_channels` 为空时，
  WHEP 客户端在初始 offer 中加入内部 out-of-band bootstrap 流以预协商 SCTP（不出现在事件/标签中）；
  因此 `create_data_channel()` 可在默认连接上动态创建。该默认行为会让初始 offer 携带 `m=application`
  SCTP 段；不支持 data channel 的对端可将该选项设为 `false`，此时且未配置 `data_channels` 时初始 offer
  不包含 SCTP，`create_data_channel()` 返回 `Unsupported`。
- `WhepClientOptions::validate()` 在 `connect` 前校验数据通道配置；`DataChannelConfig::validate()`
  在创建会话前校验，非法配置会使会话创建失败而不是静默跳过通道。

### Added

- WHIP/WHEP 增加 WebRTC DataChannel（SCTP/DCEP）支持：接受浏览器创建的 data channel，
  也可通过 `DataChannelConfig::server_channels` 在 offer 携带 SCTP `m=application` 段时创建
  服务端通道。`WebRtcConfig` 新增 `data_channels` 配置；`rtflow_webrtc` 导出
  `DataChannelConfig`、`DataChannelSpec`、`DataChannelEvent`、`DataChannelEventKind`、
  `DataChannelMessage`。
- `SessionRegistry` / `WebrtcSession` 增加 `subscribe_data_channels()`、
  `send_data_channel_text()`、`send_data_channel_binary()`、`data_channel_labels()` 以及
  `with_data_channels()` 配置入口；按会话隔离事件，消息大小、通道数和发送缓冲均有上限。
- 新增 WHIP/WHEP data channel 端到端集成用例（真实 ICE/DTLS/SCTP，双向文本/二进制、
  服务端创建通道、超大消息拒绝）与单元测试。
- WHEP Rust 客户端支持 data channel：`WhepClientOptions::data_channels`（`WhepDataChannelSpec`）
  建本地通道、`max_queued_data_channel_events` 限队列；`WhepClientSession` 新增
  `next_data_channel_event()` / `next_data_channel_event_timeout()`、
  `wait_data_channel_open()`、`send_data_channel_text()` / `send_data_channel_binary()`、
  `data_channel_labels()`；服务端创建的通道通过 `on_data_channel` 自动接收。
- 服务端/客户端 data channel 控制面补齐：单通道关闭、按 `channel_id` 收发、非阻塞
  `try_send_*`、缓冲低/高水位阈值与在途字节查询、`DataChannelInfo` / `WhepDataChannelInfo`
  元数据、`SessionRegistry::create_data_channel` / `WhepClientSession::create_data_channel`
  动态创建以及 `with_negotiated` out-of-band 通道；Rust WHEP 客户端默认通过内部 bootstrap 流预协商
  SCTP，无需先显式配置 `data_channels`。
- 服务端 data channel 事件补齐 `Closing`、`BufferedAmountLow/High`，会话关闭时在取消轮询前
  补发 `Closed`；创建/校验失败与通道上限进入结构化 `Error` 事件。客户端新增
  `data_channel_stream_closed()`，连接断开/失败/关闭后事件流先排空再以 `None` 结束；
  队列满不再静默丢弃生命周期事件。
- 服务端 data channel 指标接入 `MetricsRegistry` 并导出到 Prometheus/JSON：
  `webrtc_data_channels_active`、`webrtc_data_channel_messages/bytes_{sent,received}`、
  `webrtc_data_channel_messages_dropped`、`webrtc_data_channel_errors_total`。
- 新增回归用例覆盖 data channel 控制/上限/关闭、远端接受策略、动态创建、negotiated 通道、
  服务端通道上限、配置校验、事件队列溢出/关闭排空、指标导出与流结束语义；并新增无初始通道的
  动态创建/bootstrap 用例，以及 Playwright 无头 Chromium/Firefox 的浏览器实机 data channel 验证
  （浏览器创建通道文本/二进制往返、服务端创建通道文本往返）。
- WHEP 客户端新增连接后重协商 API：`WhepClientSession::renegotiate()` 通过 WHEP PATCH 发送完整 SDP
  offer 并应用 answer；`restart_ice()` 重新收集 ICE 候选、发送新 offer 完成 ICE restart，并刷新远端候选。
  两者复用 Authorization/If-Match；短暂 ICE 断连不再销毁已注册 data channel，重连后仍可收发。
- 服务端 WHIP/WHEP 的完整 SDP PATCH 在检测到 ICE 凭据变化时清空旧候选并等待新一轮 gathering 后再应答；
  非 ICE restart 的重协商保留既有候选。新增 `whep_client_renegotiation` 集成用例验证重协商与 ICE restart
  后 data channel 双向消息可用。


### Changed

- `WebRtcConfig` 新增公开字段 `data_channels: DataChannelConfig`（默认启用、64 KiB 消息上限、
  每会话 8 个通道、1 MiB 发送缓冲）；仓库外若按字段字面量构造 `WebRtcConfig` 需补该字段或
  使用 `..Default::default()`。
- WHIP/WHEP 的 answer 会按 offer 的 `m=application ... SCTP` 段协商 data channel；无该段的
  原有端点行为不变。WHEP 客户端本地 data channel 仍可在 `WhepClient::connect` 前通过
  `WhepClientOptions::data_channels` 配置；未配置时默认由内部 bootstrap 流预协商 SCTP，
  以便连接后通过 `create_data_channel()` 动态创建。
- 客户端 data channel 事件队列由 mpsc 改为可控队列：`Open`/`Closing`/`Closed` 必达，消息/错误/
  缓冲事件溢出丢最旧并产生 `Lagged`；选项、spec 与服务端配置统一在创建前校验。
  文档同步补充控制面 API、资源上限、动态创建前置条件与指标清单。
- WHEP 客户端的短暂 ICE/PC Disconnected 不再立即关闭 data channel/事件流：通道保持注册以支持 ICE
  restart 重连；当传输 Failed/Closed，或断开后所有通道关闭时再排空事件并以 `None` 结束。
- 浏览器互操作验证补充：Playwright 无头 Chromium/Firefox 通过 VP8 媒体播放及浏览器侧 WHEP PATCH
  ICE restart 续流验证（新 ICE ufrag 生效，重连后视频帧继续到达）。

## [0.12.0] — 2026-12-17（事件驱动收尾、RTSP/SRT 性能与 RTCP/API 收口）

### Breaking / API

- `rtflow_rtcp::CompoundPacket` 增加私有 `reduced` 字段，外部不能再按字段字面量构造；请使用 `new` / `new_reduced` / `parse` / `parse_reduced`。普通复合包 `try_encode()` 现在强制首包为 SR/RR（防止直接改 `pub packets` 绕过构造器），reduced 包保持 RFC 5506 语义。
- 移除 `rtflow_rtcp::Packet::encode()`（错误时静默返回空 `Bytes`），统一使用 `try_encode()`。
- `Mount` 新增公开字段 `derived_flv_tags`、`publishers_notify`；仓库外若直接按字段字面量构造 `Mount` 需要补字段（通过 `MountRegistry` 创建不受影响）。`publishers_notify` 由 `LocalPublisher` 获取/释放时自动通知。
- WHEP 客户端接收队列满时丢弃最新帧（不再阻塞 depacketizer/收包任务），并在 `Drop` 中尽力异步 DELETE 会话 URL 与关闭 PeerConnection；`max_queued_units` 语义明确为“满时丢最新帧”。

### Added

- `TrackDescription` 新增 `vp8_video()`/`vp9_video()` 构造器；`CompoundPacket::parse_reduced()`（RFC 5506 无前导 SR/RR）；`ConnectionFramer::peek_version()`；`rtflow_rtmp::flv::build_video_tag_shared()`；`rtflow_srt::packet::encode_data_header()`。
- RTMP 播放侧增加每挂载点完整 FLV video tag 缓存（`Mount::derived_flv_tags`），多个播放器复用同一 tag 分配，减少重复的头部+payload 拷贝。
- capture 的摄像头/麦克风 PTS 统一走共享 origin 的 `clock::pts_since()`，并新增 `tests/shared_origin.rs` 设备级用例（ignored，需真实 V4L2/ALSA，通过旧 origin 验证音视频 PTS 偏移）。
- CI 新增 `arm64` job：安装 `gcc-aarch64-linux-gnu` 后执行 `cargo check --workspace --exclude rtflow-gst --target aarch64-unknown-linux-gnu`。
- 新增回归/集成用例：DASH/LL-DASH/HLS live 热重配；WHIP 远端轨等待（`wait_for_tracks()`，含 Notify 提前到达/许可保留）；RTMP AAC/G.711 A-law/μ-law FLV audio tag 播放；RTSP 播放器 PLI/FIR 转发；多播 PLAY 关键帧请求；WHEP 队列满丢弃；publisher 释放通知（`publisher_release_notifies_waiters`）；RTSP/2.0 首行拆包 505；HLS 多 NAL AVCC 探测与参数集剥离；RTSP 客户端按轨质量快照。

### Changed

- GStreamer `Transcoder` 改为事件驱动：worker 在 `Condvar` 上等待输入/停止，output 由 appsink `new_sample` 回调直接写入输出队列，移除 10ms `recv_timeout` 与 `try_pull_sample` 轮询；输出 PTS→90 kHz 映射抽成 `map_output_pts()`（含 None-PTS/迟到 PTS 测试）；JPEG 输入 `Bytes` 移入 Buffer 去掉多余 clone。
- RTMP 活跃 publisher/player 指标改为与 `SessionState` 生命周期一致的 RAII guard（修复计数在命令处理结束后立即被减掉的问题）；proxy runtime 的 BackingOff 状态/事件/取消等待抽成共享 `proxy_backoff()`。
- Proxy 描述磁盘缓存写入改为 `spawn_blocking`，避免 `run_describe` 异步任务中同步文件 I/O 阻塞 runtime（注册时读取缓存仍为同步 API）。
- SRT sender 重传缓冲改用 `Bytes` 共享负载，发送路径复用 `wire` `BytesMut` 直接编码「头部+payload」并原地加密，去掉每包 `data` Vec、`DataPacket` 与编码缓冲分配；caller/sender 统计补齐（控制字节、重传包、不可解密包、对端协商 `srt_version`）；listener 的 `detect_losses()` 全缓冲扫描按 NAK 周期节流（上限 20ms）。
- RTSP UDP 客户端协商 `rtcp-mux` 时改用 `UdpPair::bind_mux` 单 socket，不再绑定相邻 RTP/RTCP 端口对；UDP 客户端/服务端接收改用 `recv_buf_from` + `BytesMut::split_to().freeze()` slab，去掉每包 `Bytes::copy_from_slice`。
- RTSP UDP publisher 与 TCP interleaved 发布会话的活跃时间戳按 100ms 节流，避免每个收包/媒体帧调用 `SystemTime::now()`；`Mount::publishers_notify` 使动态挂载点清理等待通知而非 50 次 10ms 轮询（保留 500ms 上限）。
- RTSP 505 版本探测改走 `ConnectionFramer::peek_version()`（基于 framer 缓冲），首行跨多次 socket 读取时也能正确识别非 1.0 版本；RTSP PLAY 对 multicast 视频轨同样请求关键帧（`mount.request_keyframe`）。
- RTSP 客户端质量统计从全局 `Mutex<HashMap<u8, RtcpSession>>` 改为按 track id 索引的 `QualityTracker`（每轨独立 Mutex），去掉每包全局锁与 HashMap 查找；控制通道与发布控制通道各去掉一处重复的 551 Option Not Supported 判断。
- HTTP 接入防护的 429/503 拒绝响应补充 `Retry-After: 1`、`Cache-Control: no-store` 与 `Connection: close`；RTSP 接入防护 503 补充 `Retry-After: 1` 与 `Connection: close`。
- RTCP 新增 `CompoundPacket::parse_reduced()`；SRTCP 发送索引统一先掩码到 31 位后再用于字段与加密 IV，修复索引越过 2^31 后收发端加解密不一致；`SdpExtras` 文档明确媒体级 `a=source-filter` 暂不支持；`rtflow_srtp::from_sdp_crypto()` 改用 `SdpCrypto::decode_key_material()` 统一 SDP crypto 解析。
- AV1 RTP 打包不再克隆每个 OBU/分组，直接拼装到最终 payload；`split_obus()` 直接构造元素 `Bytes`，去掉 header/payload 中间对象与一次整 OBU 拷贝。
- HLS live 首分片等待改用 `SegmentRing::notified()`（带 2 秒超时），不再每 50ms 轮询；HLS/DASH fMP4 segmenter 的 AVCC 快速路径改为校验完整 4 字节长度前缀链，支持多 NAL AVCC，并避免首长度前缀含 `00 00 01` 时被误当 Annex-B。
- 拆分全部 7 个基线超大文件（admin API testing、DASH MPD 测试、HLS 协议测试、HLS LL handler、server/config、server/api、server/server、ServerHandle）；`tree-baseline` 超大文件清零。
- 文档明确 RTSP 启动策略继续保留 `startup_replay` 两档、不默认引入混合策略；RTSP over HTTP 继续不支持并列出 RTSPS/L4 代理与 WHEP/HLS/HTTP-FLV 替代方案。

### Fixed

- 修复 GStreamer `Transcoder::encode()` 辅助入口未唤醒事件驱动 worker 导致的输入队列满；补 `Transcoder` 输出 PTS 在 None/迟到场景的单调性测试。
- 修复 SRT 服务端 `srt_skipped_packets` 指标按累计值重复累加导致过计数的问题，改为只累加本次新增的跳过数。
- 修复 HLS/DASH fMP4 多 NAL AVCC 首长度前缀含 `00 00 01` 时被误判 Annex-B 的问题。
- 修复 RTCP 复合包通过直接修改 `pub packets` 绕过首包 SR/RR 校验的问题；修复 SRTCP 发送索引越过 2^31 后加密/解密不一致的问题。
- 修复 RTSP 2.0 拆包首行漏判 505 的问题；托管 Digest 认证器在凭据正确但 nonce 过期时返回 `stale=true` 的 401 challenge（此前恒为 false）。

### Known issues

- HLS/DASH segmenter 的 Annex-B→长度前缀转换按“每 segmenter 每帧一次”保留，未与 FLV 缓存合并；HLS/DASH fMP4 会从样本中剥离参数集。
- RTSP 混合启动策略未实现（保留 `startup_replay` 两档，审计文档留待评估）；RTSP over HTTP 仍不支持。
- ARM 交叉编译已由 CI 覆盖，但 ARM 运行时、真实浏览器、跨机 WAN/TURN 自动化尚无 CI 环境；capture 共享 origin 设备级用例为 ignored（需真实 V4L2/ALSA）。
- 明确留待后续版本：RTSP 2.0（RFC 7826）、SRT rendezvous、WebRTC simulcast、RTMP 客户端等。

## [0.11.0] — 2026-12（DASH 热重配、事件驱动等待与 SRT 31 位序号）

### Added

- DASH live 与 LL-DASH 热重配：关键帧检测到分辨率/帧率/fmtp 变化时重建对应切片器、清空
  segment 窗口并更新 init/轨道描述；MPD 的 init/media URL 追加 `?g=N` 缓存 token，
  LL-DASH 同时重置段号。
- WHIP 远端轨发现改为事件驱动：`PcHandler::on_track` 通过 `Notify` 唤醒 ingest，不再每 20ms
  轮询 `get_receivers()`；`Mount` 增加 `subscribers_notify`，file 源 `pause_when_idle` 改为
  等待该通知（`LocalPublisher::wait_for_subscriber()`），不再每 20ms 轮询。
- 公开 `hls::segmenter::video_layout`、`keyframe_fmtp` 与 `VideoLayout`，供 DASH 热重配复用。

### Changed

- SRT 序列号算术统一按 31 位回绕（`SEQUENCE_MASK = 0x7FFF_FFFF`），与 wire 掩码、sender 的
  序列生成一致；TSBPD/NAK/DROPREQ 在 `0x7FFFFFFF → 0` 边界不再跳变。
- LL-DASH 的 track 描述与 init 段改为 `RwLock`，支持在运行中更新；DASH live 的轨道描述
  改为共享可变句柄，MPD 每次请求读取最新值。
- 新增 `docs/guides/migration/0.10-to-0.11.md`。

### Fixed

- 修复 DASH/LL-DASH 描述快照冻结导致热重配后仍发旧 init/旧分辨率、MPD 与码流不一致的问题。
- 修复 SRT 31 位序号在 2^31 包回绕时 `seq_after`/`seq_distance` 错判（此前按 32 位回绕）。
- 修复 WHIP 轨发现与 file `pause_when_idle` 的空转轮询。

### Known issues

- GStreamer Transcoder worker 仍使用 10ms `recv_timeout` 轮询，尚未完全 Notify 化。
- 7 个基线超大文件（admin/api、dash/mpd、hls/ll、server/api、server/config、server/server、hls tests）
  尚未拆分；`proxy_runtime` 重连/退避仍是重复实现。
- WHEP 鉴权与 capture 共享 origin 仍缺端到端用例；8 小时 soak/ARM/浏览器/WAN/TURN 自动化
  与剩余 P3 项（WHEP Drop DELETE/队列满语义、stale=true 鉴权等）仍待补。

## [0.10.0] — 2026-12（剩余协议边界、RTMP 增强与输出一致性）

### Added

- RTMP：Enhanced RTMP 播放输出（H.265 `hvc1`、VP9 `vp09`、AV1 `av01`），G.711 与 Opus 发布/播放，
  `pause` / `seek` 命令处理；`on_metadata_for()` 按挂载点实际 codec/分辨率/帧率生成 onMetaData。
- HLS：注册表 live 路径支持热重配（关键帧处按描述/参数集重建切片器、清窗口并换缓存 token），
  与经典路径对齐；HLS/DASH 的 live 与 VOD fMP4 路径过滤不可播轨道（如 G.711）。
- HTTP-FLV：不支持的 codec 跳过时计数并记录限频警告（`FlvMuxer::unsupported_skipped()`）。
- 新增 `docs/guides/migration/0.9-to-0.10.md`。

### Changed

- SRT：重复 NAK 按未变化损失集指数退避（上限 1s），损失集变化时立即重报；TSBPD 交付推进后
  及时补发 ACK；sender 在 ACK 停滞后自动重传最老未确认包（尾丢包恢复）；sender 解析 NAK 改为
  遍历有界发送缓冲并限制跨度；密钥刷新改为收到 KMRSP 后才切换发送密钥，KMRSP 丢失 1s 后重发；
  caller 用对端结论报文中的 ISN 初始化 TSBPD；TS demux 的音频 RTP 时间戳按轨道时钟域换算，
  AAC 每帧严格 +1024。
- RTP：VP8 X 扩展（PictureID/TL0PICIDX/TID）与 VP9 L 层索引（含非灵活模式双字节）正确跳过，
  VP9 scalability/flexible reference 显式拒绝；H.263 自动识别 RFC 2190 mode A 与 RFC 4629 输入，
  续片头长度与起始片一致；MP3 按 RFC 2250（MBZ + Frag_offset）重组分片；JPEG 解包契约在代码中
  明确为仅返回熵编码扫描数据（不重建 DQT/DHT/SOF/SOS）。
- RTCP：ReceptionStats 增加有界重复/乱序窗口，重传包不再重复计入 received 与抖动。
- SRTP：SSRC 表改为验签通过后才创建接收状态并限制为 32 个；注释/测试明确 RFC 3711 只加密
  payload、扩展头仅认证；`SessionKeys` 的 Debug 输出脱敏。
- RTMP：publish/play 要求先 connect；播放暂停时丢弃实时帧并在恢复后等待关键帧；
  Abort 丢弃对应 chunk stream 的未完成消息，Aggregate 展开为有序子消息；H.265 等增强格式输出
  改为 Enhanced RTMP（旧版 H.265 codec id 12 仍可解析输入）。
- 工程：proxy 描述缓存文件名加入路径哈希（修复 `/a/b` 与 `/a_b` 冲突并限制名字长度）；
  HLS live 首分片等待改走 Notify；SRT sender 统计的 retransmitted 字段不再恒定 0。

### Fixed

- 修复 SRT 尾包丢失（无后续包触发 NAK）时永久等待、`report_block` 式 ACK 不推进导致发送端
  重复首包的问题。
- 修复 RTMP 未 connect 可向 `//stream` 发布/播放、H.265/VP9/AV1 播放生成空标签、G.711/Opus
  发布被丢弃、播放元数据固定宣称 H.264/AAC 的问题。
- 修复 RTP H.263 分片往返损坏、MP3 分片被拆成多个样本、VP8/VP9 元数据字节混入帧数据、JPEG
  头契约不清的问题。
- 修复 SRTP 伪造 SSRC 可在验签前慢速耗尽内存、SessionKeys Debug 泄露密钥字节的问题。

### Known issues

- DASH live/LL-DASH 的热重配仍待补齐；WHIP 发现、Transcoder 空转、file pause_when_idle 等
  轮询点尚未全部 Notify 化。
- SRT 序列号算术仍按 32 位回绕，与 sender 的 31 位掩码在跨 2^31 包边界时不一致（长跑才触发）。
- 8 小时 soak、ARM/真实浏览器/跨机 WAN/TURN 自动化仍未纳入本轮。

## [0.9.0] — 2026-12（协议边界安全、统一时钟与客户端收尾）

### Added

- RTSP 发布客户端支持暂停/恢复：服务端允许 Recording 阶段的 PAUSE，并以 RECORD 从 Paused 恢复；
  "RecordSession::pause()/resume()/is_paused()" 可用；暂停期间 "push()" 返回明确错误，不再静默写入。
- WHEP 客户端 HTTP 鉴权："WhepClientOptions.authorization"（Authorization 头值，POST 与 DELETE 都会携带）。
- 媒体时钟：GStreamer "setup_push_callback_with_clock()" 允许同一流水线的音视频共用一个 origin/base；
  "rtflow-capture" 新增 "CameraSource::spawn_with_origin()"、"spawn_encoded_with_origin()" 与
  "MicrophoneSource::spawn_with_origin()"；"camera_live" 让视频与麦克风共享 origin。
- 新增 "docs/guides/migration/0.8-to-0.9.md"（本版本无破坏性 API 变更，记录行为变化）。

### Changed

- SRT listener：DROPREQ 限制序列跨度（"MAX_DROP_SPAN"）并按已缓冲键清理，不再按序号遍历；
  同地址重连替换旧连接并注销旧 mount；pending cookie 上限 1024；非 handshake 控制包校验
  目标 socket id 与已知 peer。
- RTSP 客户端：Digest qop=auth 使用随机 cnonce，并对同一 nonce 递增 nc；"describe()"/"publish()"
  消费 URL userinfo 凭据并剥离；"connect_with_description()" 支持 "UpstreamTransport::Auto"
  （SETUP 461 后复用连接转 TCP interleaved）。
- RTSP 服务端：发布连接可 PAUSE（Recording → Paused）并由 RECORD 恢复，暂停不结束会话。
- 媒体时钟：GStreamer 音视频共用 base（首个样本定基准，保留 A/V 相对偏移），每轨固定
  PTS/Arrival 时钟域；缺 PTS 时按到达间隔续推，不与其他时基混排；大回退只重锚本轨。
- WHEP：NACK 重传改为按序列号索引的 256 包定长环（O(1) 查找）；WHIP PATCH 按 Content-Type
  区分 trickle sdpfrag 与重协商（未知类型返回 415）。
- RTP：H.264/H.265 拒绝无效/保留 NAL 类型；PCMA/PCMU/Opus/G.726 拒绝超过 MTU 的访问单元。
- CI：fuzz-smoke 覆盖全部 7 个 target；soak 默认 1800s（workflow_dispatch 可调）；文档 crate
  计数修正为 31 个发布 / 33 个 workspace 包。

### Fixed

- 修复 SRT 恶意 DROPREQ 可长期占用 listener、同地址重连泄漏 mount/连接槽位、pending cookie
  无上限、伪造控制包可按 socket id 影响其他流的问题。
- 修复 RTSP 客户端 Digest 重放计数恒为 1 / cnonce 可预测、"describe()" 与 "publish()" 的 URL
  凭据失效、"connect_with_description()" 不随 Auto 回退的问题。
- 修复 RTSP 发布会话无法 PAUSE 后由 RECORD 恢复的问题。
- 修复 GStreamer 每轨独立 PTS 归零导致多轨输出丢失 A/V 偏移、None-PTS 与真实 PTS 混排；
  修复 capture 摄像头与麦克风各自计时的问题。
- 修复 WHEP NACK 线性扫描与 WHIP PATCH 误把 trickle sdpfrag 当完整 offer 的问题。
- 修复 H.264/H.265 无效 NAL 被透传、超 MTU 音频包发出后才在路径上被丢弃的问题。

## [0.8.0] — 2026-12（RTSP 低延时、本机采集与全协议审核）

### Added

- **本机摄像头与麦克风采集**：新增 `rtflow-capture` crate（feature `capture`，Linux）。
  `CameraSource` 通过 V4L2 MMAP 采集（默认 `/dev/video0` 640x480@30；MJPEG 直接作为
  `Codec::Jpeg` 推入 mount，NV12/YUYV 交给应用实现的 `VideoEncoder`）；
  `MicrophoneSource` 通过 ALSA 采集 16-bit PCM 并编码为 G.711 A-law/μ-law
  （8 kHz、20 ms 包），可加入同一挂载点。新示例 `camera_live` 与指南
  `docs/guides/camera.md`（`--list-formats`、`--mic`、设备/格式/分辨率参数）。
- **GStreamer 编码元素** `rtflow-gst::encode::Transcoder`（实现 `Element`）：
  `appsrc → jpegdec → videoconvert → x264enc/硬编 → h264parse → appsink`，
  输入 JPEG、输出 Annex-B H.264，`process()` 只提交帧不阻塞管线。
- **音频采样率/声道可配置**：`GstPipelineBuilder` 的 `AudioSourceConfig` 现在决定
  AAC 的采样率与声道（`audioresample` + capsfilter），SDP 与 RTP 时钟率随之改变；
  `camera_h264_aac` 的 `--mic-rate`/`--mic-channels` 可用。
- **摄像头 H.264 + Opus 示例** `camera_h264_opus`（RTSP 8545）：GStreamer 音频链新增
  `Codec::Opus`（`opusenc`、RTP 时钟固定 48 kHz、20 ms 帧、独立 payload type）与
  `EncoderConfig::opus()`；同一挂载点可直接复用于 WebRTC。
- **低延时直播**：GStreamer 采集源响应挂载点的关键帧请求（`keyframe_requests` →
  上游 `GstForceKeyUnit`）；`GstPipelineBuilder::gop()` 与示例 `--gop`（默认 15 帧
  = 0.5 s）可配关键帧间隔；`MountHandle::set_startup_window()` 与示例
  `--startup-window-ms`（默认 0）可关闭/缩短启动补帧回放；RTSP 服务端每次 PLAY 请求 IDR。
- **RTSP 低延时配置面**（见 `docs/audits/2026-12-rtsp-latency.md`）：
  `ServerConfig.startup_replay` / `startup_window`（默认 500 ms）、
  `ServerConfigBuilder::low_latency()`、`Mount::subscribe_with_startup_window()`；
  `rtflow-server` 的 `[rtsp]` 新增 `startup_replay` 与 `startup_window`；
  `ClientOptions` 新增 `nack_first_delay` / `nack_retry` 与 `ClientOptions::low_latency()`
  预设（30 ms jitter、10/15 ms NACK、16 帧输出队列）。
- **RTSP 服务端 SSRC 与时区**：SDP 由 mount 统一签发 `a=ssrc:<id> cname:`（DESCRIBE、
  SETUP 回显 `ssrc=`/`mode=`、RTP 头与组播 sender 一致）；`set_utc_offset_secs()` 使
  SR 锚点、`Date` 与 `TimelineMode::Unix` 在运行期读取进程时区；SDP 新增 `a=x-dimensions`；
  畸形请求行返回 400。`rtflow-http` 响应统一补 `Date`（IMF-fixdate GMT）。
- **RTSP 会话关闭**：客户端不发 TEARDOWN 直接断开或空闲超时都按正常结束处理；
  非 Recording 连接在宣告的 `Session timeout` 后保留 5 s 宽限（与 C 实现一致）。
- **HLS**：`HlsHandlers::stop_idle()` 停止空闲切片器并释放分片缓冲；`stop()` 立即停止。
- **HTTP**：新增 `HttpServerHandle`（`add_route` / `local_addr` / `shutdown` /
  `cancellation_token`）；`Gateway::start_http()` 现在绑定后立即 spawn accept loop，
  `Gateway::http()` 返回该 handle。

### Changed (breaking)

- `Gateway::http()` 由 `Option<&HttpServer>` 改为 `Option<HttpServerHandle>`；
  `start_http()` 此前只 bind 不服务，现在会立即运行 HTTP 接受循环。启动后通过 handle
  添加路由，`shutdown()` 取消服务（见迁移指南）。
- **RTSP RTP 时间戳按会话归零**：每个 sender 在会话首个 RTP 包把时间戳重基为 0，
  RTP-Info 给出 `rtptime=0` 与随机首包序列号（对齐 C 实现，修复 VLC 进度/时间轴跳动）。
  依赖绝对 RTP 时间戳的客户端应改用 RTP-Info / NPT 相对时间；会话内媒体时间间隔不变。
- **RTSP 连接级鉴权**改为按 `(AccessRole, 路径)` 发放：OPTIONS 不发放授权，同一连接
  跨角色或跨路径必须重新认证（读凭据连接不再能直接转为发布）。
- RTSP 保活细节：`GET_PARAMETER` 的 control URL 带结尾斜杠（VLC/live555）按挂载点
  规范化识别；空闲宽限见上。`ClientOptions` 新增字段与 `ServerConfig` 新增字段均带
  默认值，旧代码/配置无需修改。
- `AmfError` 新增变体 `TooDeep`（AMF0 嵌套深度 >32）；对外穷举匹配需要补分支。
- 依赖解析固定：`broadcast-common =15.0.0`、`broadcast-dash =0.4.0`、
  `transmux =0.34.0`；发布到 crates.io 的 `rtflow` 同样带上这些约束，避免下游在无
  lock file 时解析到互不兼容的版本。

### Changed

- RTSP 会话日志对称化：`RTSP PLAY started` 现在有对应的收尾日志（TEARDOWN 打
  `INFO RTSP TEARDOWN`，直接断开/空闲超时打 `INFO RTSP session closed` 带 reason）；
  未进入播放的连接仍只记 debug。
- RTSP UDP 传输协商：识别 live555/VLC 用重复端口表达的 RTCP-mux
  （`client_port=51713-51713`、`interleaved=0-0`），不再回 461 导致客户端回退 TCP；
  SETUP 的 Transport 头以 debug 记录。
- GStreamer 时间戳改用采集 PTS（每轨首帧归零、严格单调、大回退重锚），音视频共用
  挂载点起点，消除 UVC 实际帧率不足导致的流时钟漂移与 VLC 周期性重同步；关键帧间隔
  默认 0.5–1 s（可配）。
- HLS 热重配：LL-HLS 参数集变化时切换 init 段并打断点；经典 HLS 热重配后重建切片器
  并打断点；`keyframe_fmtp`/`VideoLayout` 收敛到 segmenter。
- TLS：rustls `builder()` 迁移到 `builder_with_provider()`，适配新版 rustls。

### Fixed

- RTSP UDP 发送器**每帧重复发 SR** 的缺陷：`first_report_sent` 原先在帧循环内重置，
  导致 30 Hz 发 SR；现在首包立即发一次 SR，之后按 `rtcp_report_interval`（默认 2 s）。
- RTSP 客户端关键帧请求在 SDP `a=ssrc` 与首包匹配时从未发出（`media_ssrc` 只在
  首包到达后赋值，匹配分支不写入）：UDP 与 interleaved 现在都用 `a=ssrc` 预置 SSRC，
  PLAY 后即可发送 PLI/FIR；新增回归测试。
- RTSP 低延时性能：interleaved 发送不再为每个访问单元新建 batch 并整帧拷贝（交织头
  写进 `WireFrame` arena，一次 `write_all`；NACK 重传复用缓冲）；客户端接收循环复用
  jitter/NACK 的 `Sleep`，不再每收一包重建两个 `sleep_until`。
- 全面审核修复（`docs/audits/2026-12-full-protocol-performance-audit.md`）：SRT TS 解复用
  越界 panic、RTMP AMF0 无界递归、AV1 重组无界内存、RTSP 鉴权 latch、Gateway HTTP
  未运行（均已加回归测试；安全项见下）。
- 浏览器 HLS 播放：G.711 音频不再封入 fMP4；`EXT-X-MAP` 带介质序列号代数；热重配
  重建后清理旧窗口/空列表不再返回 503。
- WebRTC/WHEP：AAC 音频轨不再进入浏览器协商；音频编码按音频订阅者启停；WHEP 只向
  订阅了对应轨道的观众发送。
- GStreamer 采集/编码链：补 `h264parse`（每 IDR 重发 SPS/PPS）、优先 MJPEG 采集、
  显式 `key-int-max`、ALSA/Pulse device、AAC 剥离 ADTS 头、`tune`/`speed-preset`
  改用 `set_property_from_str`（原写法运行期 panic）、编码器前强制系统内存；
  `camera_h264_aac` 的 `--startup-window-ms` 之前未生效的问题已修。
- RTSP 反馈/低延时文档与回归测试：新增 `tests/client/latency.rs`（稳态分位数、起播、
  低延时预设）、`ssrc_anchor` 早期 PLI 用例、`gop_alignment` 零窗口用例，并修正
  时间戳按会话归零/5 s 保活宽限后过时的 gop/vfr/VOD/session_state/conformance 用例。
- CI/门禁：修复 apt 安装续行与字面量换行；固定 `transmux` 与 `broadcast-*` 版本；
  补录 `rtflow-hls/src/ll.rs` 与 `rtflow-server` 大文件到 tree 基线，恢复 `check-tree`。

### Security

- RTSP 连接级鉴权按 `(AccessRole, 路径)` 发放，OPTIONS 不发放；修复读凭据连接
  同连接切换发布角色的权限提升。
- 解析健壮性：SRT PAT/PMT 与 section_length 边界检查；RTMP AMF0 深度上限 32；
  AV1 depacketizer 组装上限 16 MiB。畸形/恶意输入不再 panic 或无限占用内存。

## [0.7.0] — 2026-12（RTSP/WebRTC 一致性、弱网恢复、SDP 扩展、Windows 发布）

### Added

- RTSP 客户端：接收侧 RTCP NACK（RFC 4585）——缺口后 15 ms 定时触发首次请求（早于 40 ms jitter buffer 的播放截止）、30 ms 重试、每序列最多 3 次、跳变 ≥128 视为流重启；UDP（`rtcp-mux` 与非复用）与 interleaved 三条路径都发送，SRTP 会话走 SRTCP 保护。端到端用例 `tests/client/nack_loss.rs`（脚本化上游丢包 → 断言 NACK 序列号 → 重传后恢复出帧）。
- RTSP 关键帧请求：`PlaySession::request_keyframe(track_id)` / `keyframe_handle()`，同时发送 PLI（RFC 4585）与 FIR（RFC 5104，序号递增）；代理新增 `mount.keyframe_requests` → 上游请求（300 ms/轨节流），观众加入不再等一个完整 GOP。
- RTSP `Range: clock=`（绝对时间）：`rtflow_rtsp::ClockRange`（ISO 8601 basic UTC，含反向区间校验），在 `ServerUptime`/`Unix`/`Absolute` 时间轴映射到 NPT，`Relative` 直播与 VOD 仍按 457 拒绝。
- SDP：`parse_with_extras` 与 `SdpExtras`，解析 `a=rtcp-mux`（RFC 5761）、`a=source-filter`（RFC 4570）、`a=ssrc`（RFC 5576）、`a=setup`（RFC 4145）；畸形条目跳过而不拒绝整条流。客户端据此跟随 `rtcp-mux`，并用 `a=ssrc` 预锚定发送端 SSRC（首个媒体包前即可丢弃杂包；SDP 与实际不符时 2 秒宽限后自适应并告警）。
- RTSP 响应统一补 `Date`（RFC 1123）与 `Server: rtflow/<version>`（RFC 2326 §12.18；调用方已设置则不覆盖）。
- WHEP 客户端（roadmap M5.3）：`rtflow::client::whep::WhepClient`（feature `webrtc`），真实 ICE/DTLS/SRTP 收流并按 `AccessUnit` 出帧；`close()` 会 DELETE 会话 URL。`rtflow-rtsp-client` 新增 `webrtc` feature。
- 一致性矩阵：`tests/rtsp/conformance.rs`（Range/Accept/Transport/Session/RTP-Info/505/Date）、`tests/protocols/webrtc_conformance.rs`（Location/ETag/trickle ICE/ICE restart/TURN Link/404）、`docs/architecture/webrtc-matrix.md`。
- `[[proxy.mounts.upstreams]].jitter = { max_delay, max_packets, max_reorder_window }`：per-upstream jitter buffer 配置（默认沿用客户端 40 ms），零值被拒绝。
- 发布：GitHub Release 附带 `rtflow-server` 的 Linux（x86_64-unknown-linux-gnu）与 Windows（x86_64-pc-windows-msvc）二进制及 sha256；CI 新增 Windows 构建与单测任务。

### Changed (breaking)

- `AuthDecision::DigestChallenge` 新增 `stale: bool`（自定义 `Authenticator` 需填 `false` 或按 nonce 状态填写）；同时导出 `DigestStatus` 与 `NonceStatus`，供自定义实现回答 `401 stale=true`。
- 服务端 Digest 认证改用托管校验：nonce 的 TTL/签名/重放计数现在生效（此前只比对摘要）；nonce 过期返回 `401 stale=true`。不发送 `qop`/`nc`/`cnonce` 的旧客户端会被拒绝（挑战一直宣告 `qop="auth"`）。
- RTSP `Transport` 省略 `unicast`/`multicast` 时按 unicast 处理（此前返回 461）。
- 非 `RTSP/1.0` 的请求行返回 **505 RTSP Version Not Supported**（此前按解析错误断开）。
- `ClientOptions::rtcp_mux` 为 `None` 时现在真正跟随服务端 SDP 的 `a=rtcp-mux`（由 SDP 解析结果决定，不再扫描原始文本）。

### Fixed

- RTSP 客户端：`rtsp://user:password@host/...` 的 userinfo 转为认证凭据并剥离（请求 URI 不再泄露密码；显式 `ClientOptions::credentials` 优先）。
- WHEP 播放任务通过 `mount.publisher()` 请求关键帧，而 proxy/VOD mount 的 `publisher()` 返回错误，导致这类挂载点的观众从不触发 IDR 请求；改用 `MountHandle::request_keyframe`。
- RTSP `DESCRIBE`：客户端 `Accept` 不含 SDP 时返回 406（RFC 2326 §10.2）。
- WebRTC 201/OPTIONS 的 `Link: rel="ice-server"` 携带 TURN `username`/`credential`/`credential-type`（RFC 9725 §4.3），WHIP 同样输出；WHIP `DELETE` 未知会话返回 404。

### Security

- HTTP：按路径前缀覆盖请求体上限（`route_body_limits`），未认证请求在读完头后即以 413 拒绝，不再先把大包读进内存。
- 鉴权与日志：Digest 托管校验统一；请求日志对敏感字段脱敏；补充安全响应头。
## [0.6.0] — 2026-12（描述 Arc 化、Metrics 填充、pipeline 去 relay、认证身份限流）

### Changed (breaking)

- `MountHandle::description()` 与 `Mount::description_snapshot()` 返回 `Arc<MediaDescription>`（原为按值克隆），`MountHandle::description` 字段同步改为 `Arc<MediaDescription>`，`Mount::description` 内部改为 `RwLock<Arc<MediaDescription>>`；控制面每请求/每分片不再深拷贝轨道描述。需要拥有值时用 `(*handle.description()).clone()`。
- `MetricsRegistry` 的原子计数字段改为 `CachePadded<AtomicU64>` / `CachePadded<AtomicI64>`（cache line 填充，避免多 worker 写同一行）。`Deref` 让 `.load()` / `.fetch_add()` 调用点保持不变；显式类型标注或 `AtomicU64::new(..)` 构造需改为 `CachePadded::new(AtomicU64::new(..))`。
- pipeline：去掉每条 link 的独立通道与中继任务，上游元素直接把帧投递到目标元素 ingress（每帧少一次任务唤醒与一次通道跳）。`PipelineBuilder::link` 的 `queue.capacity` 现在只**抬高**目标 ingress 容量（不会低于目标自身 input 容量），`overflow` 与 `block_timeout` 仍在上游投递时生效。
- 认证限流从 per-IP 扩展到 per-IP + per-identity：`Guard::admit_verification(peer, identity: Option<&str>)`（用户名或密钥 id；默认 5 次/秒、突发 2×，`RTFLOW_AUTH_RATE_IDENTITY` 可调），挡住「大量来源轮换同一账号/密钥」；`AppAuth` 传用户名、`KeyStore::verify` 传密钥 id、管理台登录传配置的用户名。

### Performance

- HLS/DASH VOD 的 `ensure()` 增加内存级「已验证」标记（与指纹同 TTL，目录变更即失效）：播放列表 + N 个分片请求不再每个请求做 `is_file` + `.fingerprint` 读取；缓存重建时的 `remove_dir_all` 移到 `spawn_blocking`。
- 分配预算用例新增 RTSP 请求解析（实测 12 次/请求），用于守住控制面解析的回归。

## [0.5.0] — 2026-12（运行时性能与实时性）

### Added

- `rtflow_rtp::WireFrame`：整帧 wire 缓冲（一次分配 + `Bytes` 切片，帧间保留容量），UDP 与 interleaved 发送共用。
- `rtflow_mount::derived::DerivedPayloadCache`：按 `Arc<AccessUnit>` 身份共享「派生负载」，HTTP-FLV 与 RTMP 播放共用同一份 Annex-B→AVCC 转换结果。
- `Guard::admit_verification`：昂贵凭证校验（Argon2）的 per-IP 配额，`RTFLOW_AUTH_RATE_PER_IP` 可调。
- `SegmentRing::latest_sequence` / `notified`：HLS 阻塞重载的通知接口（不再轮询整窗快照）。
- `rtflow_rtmp::flv::{build_video_tag_cached, video_payload_cached}`：播放侧复用 mount 共享的 AVCC 负载。
- 基准与工具：criterion 基准 `rtp_send`/`mount_fanout`/`flv_mux`/`depacketize`/`rtmp_play`，`scripts/perf-baseline.sh`，`tests/alloc` 每帧分配预算断言，`tests/system/fanout_threads.rs` 多线程扇出测量。

### Changed

- `AccessUnit::nal_offsets` 现在由 depacketizer 填好（`[nal_start…, len]`）：代理重打包走偏移切片，不再扫描 Annex-B 起始码；不读取该字段的消费者行为不变。
- 组播与 SRT 收包缓冲改为显式 `SO_RCVBUF`（组播 4 MiB 收 / 1 MiB 发；SRT 使用 `SrtConfig::recv_buffer_size` + 4 MiB 发），超出 `net.core.rmem_max` 仍会被内核截断。
- HLS/DASH VOD 的源指纹按 id 缓存 2 s（仍在录制的目录最多 2 s 后可见变化），管理台 VOD 列表的缓存统计移出运行时。
- 认证：`$argon2id$…` 凭证的校验结果缓存 60 s（拒绝 10 s），并新增 per-IP 校验配额（默认 10 次/秒、突发 2×）。
- `[profile.release.package.rtflow-{rtp,srtp,rtcp}] opt-level = 3`，其余保持 `s`（`rtflow-server` release 体积 +0.21%）。
- `rtflow-admin` 的登录处理器拆分到 `api/login.rs`（`api/mod.rs` 894 → 846 行）。

### Fixed

- WS-FLV：`write_vectored` 单次调用返回短写时尾部字节被丢弃（慢客户端/弱网下 FLV 帧错位、播放器花屏）。改为推进 iovec 直到整帧写完，并用定时器 `interval` 取代每帧新建的 200 ms `sleep`。
- RTSP：`FrameBus` 的 `Notify` 未提前注册，`send` 落在「状态检查」与「await」之间时唤醒丢失（低帧率流多等一帧、发布端暂停时最后一帧滞留）。改为 `Notified::enable()` 后再查状态，并补竞争回归测试。
- RTSP：删除发送任务中不可达的周期 RR 分支（`last_sr_ntp` 从未赋值；接收侧 RR 由 `RtcpSession::poll_report` 发送）。
- WHEP：SDP 应答里的 H.264 `profile-level-id` 改为取自实际码流的 SPS（mount 从首个关键帧注入的 fmtp、启动缓存或静态描述），不再固定/回显媒体引擎默认的 Baseline 3.1；高层级（如 5 MP）码流在浏览器侧看到的 profile/level 与 SDP 一致。SDP 重协商（PATCH）同样应用；媒体引擎协商用的 track fmtp 保持在其支持范围内，避免 `add_track` 因未知 profile 失败。

### Performance

- RTP 发送：新增整帧 `WireFrame`（`rtflow_rtp::WireFrame`），UDP 与 interleaved 发送从「每包一个 `BytesMut` + `split().freeze()`」改为「整帧一块 arena + `Bytes` 切片」，并在帧间保留容量（26 包整帧由约 27 次分配降到 2 次）。
- `sendmmsg` 批发送在 `EWOULDBLOCK` 时按 socket 可写重试剩余包，不再退化为逐包 `send_to().await`（IDR 突发时最明显）。
- HTTP-FLV：Annex-B→AVCC 每帧只转换一次并在 mount 内共享给所有订阅者（`DerivedPayloadCache`，按 `Arc` 身份匹配），单遍「分类→尺寸→转换」取代 3~4 遍全帧扫描；60 KB 帧每订阅者编码由 102 µs 降到 0.7 µs，2 个订阅者共享同一帧时每帧分配量由线性翻倍降到 0.25 次。
- 出口码率记账去掉每次写一次的 `RwLock` 读，写侧每 64 KiB 汇总上报；`egress_total` 按 cache line 对齐。
- RTSP 写路径：`TimedWriter` 每条连接复用一个 `Sleep`，删除重复的外层 `timeout`（原先每次写一次堆分配 + 两次定时器注册）。
- NACK 重传缓存改为 `seq & mask` 定长环（O(1) 查找，原为每次最多 512 项线性扫描），并直接复用已解析的 `RtpPacket`。
- 新增 bench `rtp_send`、`mount_fanout`、`flv_mux` 与 `[profile.bench] opt-level=3`；`tests/alloc` 增加每帧分配预算断言；新增 `scripts/perf-baseline.sh`。
- 修复既有 SRTP bench：复用同一序号会被 SRTP 重排/重放检查拒绝（`unwrap` panic），改为每次递增序号；unprotect 改为 protect+unprotect 往返。
- SRTP/SRTCP：`Aes128Cm::apply` 改为栈上 16 字节块原地 XOR，认证新增分段 `tag_parts`/`verify_parts`，protect/unprotect 直接在输出缓冲内加解密。每包分配 protect 4→2、unprotect 6→1（`tests/alloc` 断言）。
- JitterBuffer：`BTreeMap` 改为 `sequence & mask` 定长环，去掉每包一次节点分配/释放与释放最早包的全表重扫（行为由既有重排/去重/回绕/超时用例锁定）。
- 组播与 SRT 收包缓冲：此前用内核默认 `SO_RCVBUF`（约 208 KiB，20 Mbit/s 下不足 80 ms），IDR 突发直接丢包；现设 4 MiB 接收（`SrtConfig::recv_buffer_size` 此前无读者）与 1 MiB/4 MiB 发送。
- 管理服务：录制目录 `VodCatalog::refresh`（每 2 s）与 `prune` 从 tokio worker 移到 `spawn_blocking`，大目录不再卡住数据面。
- 小项：`MountId: Borrow<str>`（注册表查找不再每次分配 `Arc<str>`）、管线 `One` 输出零分配迭代、SDES CNAME 的 `HOSTNAME` 缓存为进程内 `OnceLock`。
- 构建：`[profile.release.package.rtflow-{rtp,srtp,rtcp}] opt-level = 3`，其余保持 `s`（`rtflow-server` release 体积 +0.21%）。
- RTMP 解块：每个 chunk 的 `to_vec` + `extend_from_slice` 双拷贝改为 `split_to` 零拷贝挂接（单 chunk 消息完全不拷贝，多 chunk 消息完成时合并一次），并补上此前只声明未使用的 `MAX_REASSEMBLY_BYTES` 重组预算检查。
- HLS：`_HLS_msn` 阻塞重载改为「`SegmentRing` push 通知 + 先注册再复查」，不再每 50 ms 克隆整窗轮询；LL-HLS 只在实际产出 part/segment 时 `notify_waiters`（原为每帧），阻塞重载由 100 ms 轮询改为一次等待剩余预算，flush 路径补通知。
- `/metrics`：计数器/仪表/直方图渲染改用 `writeln!` 直写，去掉每指标 3 次 `format!` 临时分配。
- RTP 接收：H.264/H.265/opaque 视频的访问单元改为直接在单块 `BytesMut` 内按 Annex-B 组装并在标记包处 `freeze` 交付，每 AU 的整帧拷贝由 2 遍降为 1 遍；`AccessUnit::nal_offsets` 由 depacketizer 填好，代理重打包不再扫描起始码。新增 `depacketize` bench 与每 AU 分配预算断言。
- RTMP 播放：Annex-B→AVCC 转换结果按 `Arc` 身份缓存在 mount 的 `DerivedPayloadCache` 上（与 HTTP-FLV 共用），同一 mount 的第 2 个及以后播放者不再重复转换；新增 `rtmp_play` bench 与缓存命中用例。
- HLS/DASH VOD：`ensure()` 此前每次请求（含每个分片请求）都在运行时线程上遍历录制目录计算指纹（一天 10 s 分片约 8600 次 `stat`）；改为按 id 缓存 2 s 并在 `spawn_blocking` 计算，管理台 VOD 列表的缓存目录统计同样移出运行时。
- 认证：`$argon2id$…` 用户口令/流密钥的 Argon2 校验此前在每次认证请求上执行（release 实测约 30 ms/次，HTTP/HLS 每个分片一次）；新增短 TTL 校验缓存（接受 60 s / 拒绝 10 s，键为身份+口令摘要，不存明文），管理员登录的校验改到 `spawn_blocking`。
- 认证：新增 `Guard::admit_verification` per-IP 令牌桶（默认 10 次/秒、突发 2×，`RTFLOW_AUTH_RATE_PER_IP` 可调），只对 Argon2 缓存未命中计费，已接入 RTSP/RTMP/SRT/HTTP/管理台登录，防止轮换凭证耗尽 CPU；管理台登录处理器拆到 `api/login.rs`（`api/mod.rs` 894→846 行）。

## [0.4.0] — 2026-11（浏览器分发、实验协议与依赖基线）

### Added

- 管理台：新增“测试体验”页，可启动受控的 RTMP/RTSP/SRT 测试推流（ffmpeg testsrc2），查看任务/ stderr/播放地址并停止；默认关闭，固定参数、本机目标、并发/时长/分辨率限制，shutdown 回收子进程。

- 控制台内置 dash.js：直播/点播按 URL 自动选择 HLS 或 DASH 播放，路径/详情/卡片提供 DASH 播放与地址复制。

- LL-DASH：新增 `/dash-ll/*`，按轨 `LlSegmenter` + HTTP chunked transfer，MPD 标 `availabilityTimeComplete=false`、`availabilityTimeOffset`、`ServiceDescription/Latency` 和 `UTCTiming`；控制台直播详情可预览。

- DASH UTCTiming：服务端新增 `/api/v1/time`，MPD 使用 `http-iso` 时间源；库默认回退 `direct`。

- DASH ABR-ready：直播/VOD 多视频轨生成同一 AdaptationSet 下多个 Representation（独立 init/segment、codecs、宽高、frameRate）；直播/VOD 多音轨生成独立 AdaptationSet/Representation。

- DASH VOD：录制目录通过独立 fMP4 缓存生成 static MPD（`/dash-vod/{id}/...`），支持 token、缓存失效和点播页地址；H.265 codec 改从 hvcC 提取；frameRate 从 fMP4 trun 样本时长估算。

- DASH 直播完善：参考 SRS 的按轨独立 fMP4 布局（`video-init.mp4`/`audio-init.mp4` 与 `video-N.m4s`/`audio-N.m4s`），服务端 MPD/init/segment 路由修正为相对 URL，token query 透传到 init/分片，新增 `[dash]` 分片/窗口/缓冲配置、`UTCTiming`、按实际分片估算带宽，发布者重连时保持 AST 并接续时间轴；新增 MPD/服务端端到端测试与 DASH 指南。

- RTSP 拉流定时窗口：`schedule` 支持按周几和本地时间启停拉流，跨天窗口、窗口外状态 `scheduled`，停止时自动结束录制；控制台提供定时表单与列表标记。

- ONVIF 设备发现（`onvif` feature，默认关闭）：新增独立 crate `rtflow-onvif`（WS-Discovery、设备信息/GetProfiles/GetStreamUri、HTTP Basic/Digest），`rtflow` 门面导出为 `rtflow::onvif`；控制台“发现设备”可预填 RTSP 拉流。

- RTSP 拉流输出：`outputs` 支持 RTSP/HLS/DASH/HTTP-FLV/WebRTC 直播、录制与最大观看数；创建/修改拉流源时自动创建受管路径策略，删除时清理，重启后自动恢复。

- 拉流录制闭环：录制器识别代理 streaming 状态，拉流源可按路径自动录制，录制分段进入点播目录。

- 管理台“RTSP 代理”更名为“RTSP 拉流”，列表展示输出与录制状态，详情提供直播/点播入口；路径页标识拉流受管策略。

- SQLite schema v2：`proxy_mounts` 增加 `outputs` 列，旧数据库自动迁移。

- SRT 端点详情抽屉（连接、远端、延迟、加密、流量、错误）与编辑/启停/删除入口。

- 概览新增接收帧速率曲线（近 2 分钟、当前/峰值），随自动刷新更新。

- 管理台新增审计日志页（`/audit`），读取最近 300 条控制面/认证事件，支持搜索、
  变更/认证分类与结果标记。

- 业务数据改用 SQLite（`state/rtflow.db`，WAL）：路径、推流密钥、RTSP 代理、
  SRT pull/push、幂等键；TOML 服务配置保持不变，旧 JSON/TOML 业务数据首次启动
  一次性导入。秘密字段 AES-256-GCM 加密，DB/主密钥 0600。

- 管理台新增代理/SRT 列表与创建/删除/重启操作，业务 CRUD 走
  `/admin/api/v1`；代理/SRT 端点支持 revision + If-Match，SRT 单端点热更新。

- RTSP 拉流代理：`[proxy]`/`[[proxy.mounts]]` 配置、按需/常连、失败退避重试、
  per-mount `idle_grace`、SIGHUP 增删改、上游 host/CIDR/私网策略、DNS 固定、
  重定向策略、并发/数量上限、运行时持久化、缓存 SDP 快速重连、媒体空闲看门狗、
  周期描述刷新、RTCP SR 多轨 A/V 对齐。

- 代理管理 API：`GET/POST/PATCH/DELETE /admin/api/v1/proxies`、restart、probe，
  状态含 attempts/retry/last_error/bytes；代理 configured/streaming 指标与管理页
  只读表格。

- 代理传输矩阵测试：UDP/TCP/461 回退/multicast/SRTP/RTSPS/跨源 redirect，
  下游 Basic 鉴权、GStreamer/ffmpeg 互操作、10 代理自动化与 50 代理/200 路 HLS
  短时冒烟。

- SRT 新增连接统计（监听端、caller、sender），通过 `/api/v1/srt`、
  `/admin/api/v1/srt` 暴露 peer、mount、RTT、丢包/跳包、加解密与推拉流状态。

- SRT 新增 sender（推流）角色与 `SrtSender`：数据分包、重传窗口、ACK/NAK、
  ACKACK、keepalive、加密发送与密钥刷新（可配置包数间隔）；`rtflow-server` 支持 `[[srt.push]]`，将 mount
  复用为 MPEG-TS 后推送到远端 listener（指数退避重连）。

- SRT 新增 caller（拉流）角色与 `SrtCaller` API；`rtflow-server` 支持
  `[[srt.pull]]` 主动拉取 SRT 源并注册为可播放/可录制 mount（断线指数退避）。

- SRT 支持 HaiCrypt AES-CTR 加密（passphrase/pbkeylen/enforced_encryption），
  监听端解包 KMREQ、回显 KMRSP、解密数据并处理运行中密钥刷新；错误口令与
  明文对端按规范拒绝。

- SRT 协议与 libsrt 系工具（ffmpeg/OBS）互通：修正握手类型/字段、HSREQ/HSRSP、
  Stream ID（含字节序与 `#!::` 解析）、完整 ACK/ACKACK/RTT、NAK、keepalive、
  shutdown、DROPREQ；TSBPD 使用协商延迟并支持 TLPKTDROP 跳包与 fake ACK；
  被拒绝的连接返回 `1000+reason` 而非静默超时；新增 SRT RTT/丢包/跳包/
  握手失败指标；fuzz 修复并新增 SRT 目标。

- SRT 推流支持 HMAC token/流密钥校验；HTTP 内置 HTTPS；RTSP 会话结束触发
  `on_play_done` 钩子；RTMP 流密钥 `max_connections` 生效；控制 API 支持
  会话 cookie、Basic 与 Bearer token 三种认证。

- `rtflow-server` 增加审计日志（JSONL 轮转）、SIGHUP 热加载、RTSP TLS、
  路径观看配额、RTMP 异步认证钩子、应用级 Prometheus 指标，以及管理台
  “路径与密钥”控制页。

- 新增官方应用 `rtflow-server`：TOML 配置、RTSP/RTMP/SRT/WebRTC/HLS/LL-HLS/DASH/FLV、
  自动录制、VOD catalog、路径注册/发现、API 流密钥与 HTTP 钩子，以及
  systemd/Docker 部署资产。

- 统一结构化日志：新增 `rtflow::logging`（可选 `logging` feature，`full`
  默认包含）、`DEBUG_FILTER` 与 `docs/guides/logging.md`；覆盖 RTSP
  服务端/客户端、mount、HLS、HTTP、RTMP、WebRTC、admin 与会话 span。

- RTSP 发布增强：`ServerConfig::dynamic_publishers`（opt-in）允许 ANNOUNCE
  为未知路径创建 Publisher mount，断线且无订阅者时自动清理；

- UDP 发布端接收 RTCP SR 并回送 RR/SDES，支持独立端口与 `rtcp-mux`；
  发布端 SR 统计新增 `rtcp_publisher_sender_reports`；

- TCP interleaved 发布端同样回送 RR/SDES；

- SETUP 校验 transport mode 与 mount 角色；RECORD 必须先 ANNOUNCE；

- UDP 发布来源按 Peer IP 锁定、首个合法包学习源端口，容忍 NAT 端口变化；

- `live_vod_gateway` 开启动态 RTSP Publisher，ffmpeg 可直接推流。

- RTMP：`onMetaData` 宽高/帧率进入动态 `MediaDescription`，AVC/HEVC/AAC
  sequence header 自动建立 track；`RtmpSessionConfig::token` 支持 OBS
  stream key `name?token=...`（HMAC，日志脱敏）。

- HLS：注册表驱动的 `/hls/{mount}/index.m3u8` 直播端点，动态 RTMP mount
  无需预注册 handler；`/vod/{id}` 从录制目录或 MP4/MKV/TS 文件生成磁盘
  缓存的 VOD playlist/segment。

- 管理前端：独立 `admin` feature（`rtflow::admin::{Admin,AdminConfig}`，
  自包含登录页/仪表盘/直播管理/点播管理/系统状态；HttpOnly 会话 Cookie、
  Argon2id 口令、CSRF 校验、写操作只读开关）。默认 `full` 不编译该模块。

- `FileVodSource`；`live_vod_gateway` 示例（RTMP + HLS + admin 控制台）。

### Changed

- WebRTC：增加会话/track/frame/candidate/生命周期上限，失败/关闭的 ICE 会话可回收；修复 WHEP/WHIP 浏览器 SDP、鉴权路径和响应 Content-Length；按浏览器 offer 过滤 codec；新增 STUN/TURN 配置、PATCH trickle ICE/ICE restart、ETag/CORS；WHEP 启动裁剪到最近 150 ms 关键帧窗口并请求源端 IDR；接入 WebRTC 会话指标；转发浏览器 PLI/FIR 为源端 IDR 请求，声明/处理 NACK 并缓存最近 256 个 RTP 包重传，每秒发送 RTCP Sender Report；本机基线约 46 MB（RTMP/HLS），第 1 路 WHEP +3 MB、4 路 +3.5 MB；release 构建本机 640×360/720p/1080p 视频-only 软件源基准 p95 约 78–125ms（debug 构建会显著更高） p50≈30–70 ms、p95≈50–170 ms（含 x264 编码，硬件 VENC 不计此队列）。

- 依赖升级到当前最新版本：`tokio` 1.54、`bytes` 1.12、`clap` 4.6、`toml` 1.2、`getrandom` 0.4、`aes-gcm` 0.11、`argon2` 0.6、`quick-xml` 0.42、`reqwest` 0.13、`rusqlite` 0.43、`nix` 0.32、`broadcast-common` 15、`transmux` 0.34、`rtc`/`webrtc` 0.21、`mp4box` 0.14 等，并迁移对应 API（`getrandom::fill`、`PasswordHasher::hash_password_with_salt`、`aes-gcm` 的 nonce、`quick-xml` 0.42 的文本/实体引用事件）。`transmux` 0.34 把容器管线改成 Stage（`feed`/`poll`）：TS-HLS 与 LL-DASH 分段器按其 `MuxInput`/`MuxOutput` 驱动，`TsMuxStage` 取代 `StreamingTsMux`，LL-DASH 分片按 `styp` 切分；`Timescale`/`TrackId` 移到 `broadcast-core`，AVC/HEVC/esds box 移到 `isobmff`，未产出同步样本时的缓冲上限由调用方给出（7200 样本 / 32 MiB）。`reqwest` 改用 `rustls-no-provider` 以保持全工程单一 TLS 后端（ring），创建客户端前安装进程级 crypto provider。最低 Rust 版本随 `transmux`/`broadcast-common` 15 提升到 1.95（CI 的 MSRV 任务同步到 1.95.0）。

- 桌面数据表按页设定列宽并统一截断，分页条贴合表格面板，长内容不再挤压操作列。

- 桌面侧栏开关改为顶栏左侧的菜单按钮：桌面端点击收起/展开侧栏，移动端沿用同一按钮打开抽屉；侧栏品牌行恢复简洁，状态持久化与 aria-expanded 同步保留。

- 表单抽屉改为自上而下自然排布：分区标题、字段标签/提示与双列字段不再被纵向拉伸，输入框与下拉框统一高度；分区与字段间距收紧。抽屉和对话框标题栏的关闭按钮与标题对齐。

- 审计日志时间列拆为日期/时间两行，桌面宽度下不再截断；点播工具栏的统计与批量操作收拢为一组，窄窗口整组换行；系统页基地址/命令的复制按钮与值首行对齐。

- 代理/SRT 密码字段声明 new-password 并关闭拼写检查。

- 表单文本输入默认关闭自动大写、自动填充与拼写检查，适合路径/URL/ID。

- 侧栏与面包屑补充导航 landmark/aria-label。

- 移动端侧栏打开聚焦首个导航项，Esc/遮罩关闭后焦点回到菜单按钮，侧栏内 Tab 循环。

- 顶栏健康状态标签使用 aria-live=polite 播报变化。

- 命令面板按钮补充 dialog/键盘快捷键语义；侧栏折叠按钮同步 aria-expanded。

- 管理页增加 robots noindex,nofollow，避免被搜索引擎索引。

- 顶栏运行状态每 30 秒检查 /healthz，异常显示红点与“异常”。

- 排序按钮补充“按字段排序（升/降序）”aria-label。

- 各列表搜索框补充 aria-label，辅助技术可识别搜索对象。

- 点播页工具栏显示最近刷新时间。

- 审计页工具栏显示最近刷新时间。

- 录制页工具栏显示最近刷新时间。

- 宽表格容器增加 tabindex/role=region，键盘可聚焦并横向滚动。

- 统一细滚动条样式，颜色跟随主题。

- 管理页增加 nosniff、DENY、no-referrer 与 frame-ancestors 安全响应头。

- 管理视图点击 hash 复制完整分享链接。

- 管理端静态资源增加 ETag 与 304 协商缓存，减少重复下载。

- 打印页脚显示 rtflow 与页码（counter(page)/counter(pages)）。

- toast 悬停暂停消失、移出后 1.2 秒关闭，点击立即关闭。
