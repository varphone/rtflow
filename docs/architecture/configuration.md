# 配置体系：一个入口、状态归数据库

本文件是配置体系的单一口径：**运维只写一份 TOML 配置；机器状态只进 SQLite 与一个托管 TOML；其余格式要么是机器间协议、要么是外部工具的标准格式、要么是可丢弃的缓存。**

1.0.0 是全新基线：不再读取 0.x 的 `keys.json` / `paths.json` / `proxies.toml` 与旧 schema 数据库，旧文件会被忽略、旧库（user_version > 1）会被拒绝启动；请从空状态目录重新部署。

## 格式矩阵

| 类别 | 格式 | 位置 | 说明 |
|---|---|---|---|
| 运维配置（唯一手写入口） | TOML | --config 指向的文件（默认 ./rtflow.toml） | 服务端全部参数；--print-config 输出脱敏后的生效配置 |
| 业务状态 | SQLite | state_dir/rtflow.db（storage.database 可改） | stream keys（哈希）、API 路径规则、代理挂载（凭据封存）、录制索引；跨节点经控制面同步当前覆盖 keys、API 路径与代理挂载（凭据加密传输后本地 reseal；未配 heartbeat_token 时代理同步关闭） |
| HA 本地状态 | TOML（程序生成） | state_dir/ha-state.toml | node_id、epoch 高水位、term 高水位、投票记录；程序托管勿手改 |
| 审计日志 | JSON Lines | state_dir/audit.log（audit.path 可改） | append-only 事件流，不是配置 |
| 描述缓存 | JSON | state_dir/proxy-descriptions/ | 代理上游描述缓存；可整目录删除，运行时自动重建 |
| 集群同步协议 | JSON over HTTP | /ha/heartbeat、/ha/keys、/ha/paths、/ha/proxies（加密载荷）、/ha/vote | 机器间线协议（心跳、快照与投票），不是配置文件；token 鉴权同心跳 |
| 外部工具标准格式 | YAML / JSON | Helm values 与 chart 模板、Prometheus alerts 与抓取配置、Grafana 仪表盘 JSON、GitHub Actions 工作流 | 生态强制格式，不属于应用配置面；Helm 最终仍生成 rtflow.toml 作为应用配置 |

## 生效优先级

命令行参数（`--log-level`、`--worker-threads` 等运行时覆盖）最高；其次环境变量 `RTFLOW_ADMIN_PASSWORD`、`RTFLOW_TOKEN_SECRET`（仅在配置未设置 `auth.token_secrets` 时生效）、`RUST_LOG`；然后配置文件；其余使用内置默认值。主密钥由 `[storage] master_key_env`（默认 `RTFLOW_MASTER_KEY`）指定，或使用 `master_key_file`。`--init-config` 写出带注释的示例，语义与内置默认基本一致；精确值以 `--print-config` 为准（该命令不体现日志级别与线程数的运行时覆盖）。没有配置文件且未指定 `--config` 时使用内置默认并在 stderr 提示。

## state_dir 文件地图

- rtflow.db：业务状态（见上表），唯一的权威运行时状态存储；
- ha-state.toml：HA 本地状态（身份、任期高水位），程序托管；
- audit.log：审计事件（启用审计时）；
- proxy-descriptions/：描述缓存（可删）；
- 录制目录（recording.root，默认 state_dir/recordings）：录制文件本体，不在数据库内，与数据库快照一起备份（见[运维手册](../ops/README.md)备灾章节）。

## 规则（新增配置与状态时照此办理）

1. 新的运维参数只进 rtflow.toml（走 Config 结构体与配置校验），不得新开一个并列的手写配置文件；
2. 新的运行时状态只进 SQLite；v1 基线 DDL 在 `store/schema.rs` 的 `SCHEMA`。1.x 内需要变更 schema 时，在 `UPGRADES` 追加版本化步骤、提升 `VERSION` 并补充升级路径测试（旧库打开时按版本顺序升级，历史步骤不可改）；不得在 state_dir 新增散文件，HA 本地标量状态进 ha-state.toml；
3. 缓存类文件必须可删可重建，并在本文件登记；
4. 机器间传输与管理面一律 JSON 线协议，不把 JSON 当作配置文件分发；
5. YAML 只出现在生态强制场景（Helm、Prometheus、GitHub Actions），且 Helm 侧最终产物仍是 rtflow.toml。
