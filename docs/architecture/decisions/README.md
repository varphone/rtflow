# 架构决策记录（ADR）

| 编号 | 标题 | 状态 |
|---|---|---|
| [0001](0001-single-crate.md) | 保持单发布 crate | 已被 0005 取代 |
| [0002](0002-file-module-parity.md) | 文件路径与模块路径一一对应 | 已采纳 |
| [0003](0003-layering-rules.md) | 模块分层与单向依赖 | 已采纳 |
| [0004](0004-compat-policy.md) | 兼容与弃用策略 | 已被 1.0 基线取代 |
| [0005](0005-multi-crate-publishing.md) | 多 crate 发布（取代 0001） | 已采纳 |
| [0006](0006-clock-and-caster.md) | 时钟抽象与外部源接入（caster）边界 | 已采纳 |
| [0007](0007-ha-consensus.md) | HA 共识机制正式化（不引入 Raft/etcd） | 已采纳 |

新增 ADR 时使用 `NNNN-短标题.md`，并在本表登记；被取代的 ADR 保留原文，只改状态行。
