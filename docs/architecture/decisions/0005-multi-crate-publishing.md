# ADR-0005：多 crate 发布（取代 ADR-0001）

- 状态：已采纳（2026-12，0.6/0.7）
- 取代：[ADR-0001](0001-single-crate.md)

## 背景

ADR-0001（2026-11）决定保持单个发布 crate。0.5 → 0.6 期间实际拆分为 32 个
crate（30 个发布，`rtflow-server` 与 `rtflow-testkit` 不发布），0.7 首次完整发布
到 crates.io。拆分带来的可验证收益：

- 按子系统独立版本、审计与发布（`rtflow-core`/`rtflow-rtsp` 等可单独修复或 yank）；
- 增量编译：改动 `rtflow-hls` 不再重编 `rtflow-rtsp`；
- 文档与测试按 crate 组织，能力矩阵与 crate 一一对应；
- docs.rs 按 crate 生成文档，依赖边界显式。

## 决策

workspace 多 crate 发布；`rtflow` 仍是唯一面向用户的**门面**（re-export + feature
开关），用户依赖 `rtflow` 即可。发布使用拓扑序脚本
[scripts/publish-crates.sh](../../../scripts/publish-crates.sh) 处理顺序与 crates.io
新 crate 限速。

## 后果

- semver 以各 crate 为准；`rtflow` 的门面版本随 workspace 统一（0.x）。
- 发布前 `scripts/release-check.sh` 校验 31 处内部依赖版本与 workspace 一致。
- 新增 crate 必须登记 [crates.md](../crates.md)，并通过 `cargo xtask check layering`。
- 回退条件：若 crates.io 发布成为无法承受的负担，或用户明确要求单一 crate，可恢复
  ADR-0001 的方案；当前无此需求。