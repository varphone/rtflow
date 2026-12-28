# 配置体系：一个入口、状态归数据库

rtflow 曾经的配置来源混杂：手写配置之外还有多份运行时状态散文件、旧版 JSON 存储与 overlay 文件并存。本文件是配置体系的单一口径：**运维只写一份 TOML 配置；机器状态只进 SQLite 与一个托管 TOML；其余格式要么是机器间协议、要么是外部工具的标准格式、要么是可丢弃的缓存。**

## 格式矩阵

| 类别 | 格式 | 位置 | 说明 |
|---|---|---|---|
| 运维配置（唯一手写入口） | TOML | --config 指向的文件（默认 ./rtflow.toml） | 服务端全部参数；--print-config 输出脱敏后的生效配置 |
| 业务状态 | SQLite | state_dir/rtflow.db（storage.database 可改） | stream keys（哈希）、API 路径规则、代理挂载（凭据封存）、录制索引；跨节点经控制面同步当前覆盖 keys、API 路径与代理挂载（凭据加密传输后本地 reseal；未配 heartbeat_token 时代理同步关闭） |
| HA 本地状态 | TOML（程序生成） | state_dir/ha-state.toml | node_id、epoch 高水位、term 高水位；程序托管勿手改。旧散文件 node-id / ha-epoch / ha-term 在首次读取时一次性导入、写入后清理 |
| 审计日志 | JSON Lines | state_dir/audit.log（audit.path 可改） | append-only 事件流，不是配置 |
| 描述缓存 | JSON | state_dir/proxy-descriptions/ | 代理上游描述缓存；可整目录删除，运行时自动重建 |
| 遗留迁移 | JSON / TOML | state_dir/keys.json、paths.json（旧版 JSON 存储）、proxies.toml（旧 overlay） | 仅在业务库为空时一次性导入并归档（*.migrated-*），之后不再读写；新部署不会生成 |
| 集群同步协议 | JSON over HTTP | /ha/heartbeat、/ha/keys、/ha/paths、/ha/proxies（加密载荷）、/ha/vote | 机器间线协议（心跳、快照与投票），不是配置文件；token 鉴权同心跳 |
| 外部工具标准格式 | YAML / JSON | Helm values 与 chart 模板、Prometheus alerts 与抓取配置、Grafana 仪表盘 JSON、GitHub Actions 工作流 | 生态强制格式，不属于应用配置面；Helm 最终仍生成 rtflow.toml 作为应用配置 |

## 生效优先级

命令行参数（--log-level、--worker-threads 等运行时覆盖）最高；其次环境变量 RTFLOW_ADMIN_PASSWORD、RTFLOW_TOKEN_SECRET、RUST_LOG；然后配置文件；其余使用内置默认值（内置默认即 --init-config 写出的示例配置语义）。没有配置文件且未指定 --config 时使用内置默认并在日志中提示。

## state_dir 文件地图

- rtflow.db：业务状态（见上表），唯一的权威运行时状态存储；
- ha-state.toml：HA 本地状态（身份、任期高水位），程序托管；
- audit.log：审计事件（启用审计时）；
- proxy-descriptions/：描述缓存（可删）；
- 录制目录（recording.root，默认 state_dir/recordings）：录制文件本体，不在数据库内，与数据库快照一起备份（见运维手册备灾章节）；
- keys.json / paths.json / proxies.toml：遗留迁移文件，导入完成后改名为 *.migrated-* 归档，不再读写。

## 规则（新增配置与状态时照此办理）

1. 新的运维参数只进 rtflow.toml（走 Config 结构体与配置校验），不得新开一个并列的手写配置文件；
2. 新的运行时状态只进 SQLite（新表走 store/schema.rs 迁移），不得在 state_dir 新增散文件；HA 本地标量状态进 ha-state.toml；
3. 缓存类文件必须可删可重建，并在本文件登记；
4. 机器间传输与管理面一律 JSON 线协议，不把 JSON 当作配置文件分发；
5. YAML 只出现在生态强制场景（Helm、Prometheus、GitHub Actions），且 Helm 侧最终产物仍是 rtflow.toml。

## 遗留格式的最终命运

keys.json / paths.json 的 JSON 存储与 proxies.toml overlay 均为历史迁移路径：新装部署永远不会生成它们，存量环境在首次升级启动时完成一次性导入并归档。待确认无存量用户依赖后，可在后续大版本中删除迁移代码。
