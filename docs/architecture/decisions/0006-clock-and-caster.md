# ADR-0006：时钟抽象与外部源接入（caster）边界

- 状态：已采纳（2026-12）

## 背景

两类接口缺口在对照 live555、SRS、FFmpeg 后确认：其一，时间源散落在各模块（`tokio::time::Instant`、`std::time::Instant/SystemTime` 直用），
导致时序敏感逻辑（如关机宽限、快照年龄）难以做确定性测试；live555 的 `UsageEnvironment` 把调度器抽象成可替换接口，正是为单线程/虚拟时间测试而设。
其二，外部源接入（GB28181/SIP、国标级联等）尚无统一形态，SRS 用 stream caster 把这类接入收敛为独立组件，rtflow 只有挂载层的 `UpstreamSelector` trait 可作落点。

## 决策

- `rtflow-runtime` 新增 `Clock` trait（tokio 单调时钟 `now()` + wall `wall_now()`）：默认 `SystemClock` 与原直用时钟等价；`ManualClock` 供确定性测试（仅 `advance`/`set` 时推进）。
- 渐进采用：先由 `TaskSupervisor::shutdown_after` 消费注入时钟（`TaskSupervisor::new_with_clock`，`new` 签名与默认行为不变）；RTP/挂载等热路径不强制迁移，逐点迁移必须有测试锁定且不引入可测延时回归。
- 外部源 caster 统一走挂载层 `UpstreamSelector` 接口 + 独立 crate 实现，不侵入 `rtflow-server` 本体；GB28181/SIP 的具体协议栈选型不在本 ADR 内，单独立项评审（须先过互通测试方案，如 live555/交叉验证矩阵同等强度）。

## 后果

- 新增时钟注入点默认行为不变：`SystemClock::now()` 与此前直用的 `Instant::now()` 同源，`shutdown_after` 的宽限门限语义不变。
- 成本核算：`Clock` 经 `Arc<dyn Clock>` 分发，仅在关机宽限计算等冷路径调用；未迁移的热路径保持静态分发。
- 回退条件：若后续把时钟注入热路径并测得可测延时/吞吐回归，退回该路径直用时钟，保留 trait 供测试使用。
- 新 caster crate 必须登记 [crates.md](../crates.md) 并通过 `cargo xtask check layering`，且先提交互通测试方案再实现协议栈。

## 采用进展（2026-12-27）

- Muxer 适配补齐：HLS `Segmenter` 已适配为 `HlsSegmenterMuxer`（订阅广播段、拼接 init 与媒体段、flush 收尾），DASH 的 live 分段底层同为该 Segmenter 而随之覆盖；LL-DASH 的段发布仍由 handler 驱动。
- Clock 注入扩展：`PipelineBuilder::clock()` 把注入时钟传给管线 supervisor；代理运行时的选路、熔断、退避与空闲判定经 `TaskSupervisor::clock()` 取得同一时钟（会话侧直接拉起的代理亦同源），默认仍为系统时钟、行为不变。
