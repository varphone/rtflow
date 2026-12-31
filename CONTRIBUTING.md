# 贡献指南

## 开发环境

- Rust 1.95+（MSRV，CI 固定 1.95 验证 `cargo check --lib`）。
- `cargo fmt`、`cargo clippy`、`cargo test` 必须全绿；布局与文档门禁统一走 `cargo xtask check`。

## 提交前检查

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo clippy --workspace --exclude rtflow-testkit --lib -- \
  -D clippy::unwrap_used -D clippy::expect_used -D clippy::panic   # panic-free 库代码门禁
cargo test --workspace --all-targets --no-fail-fast
cargo test -p rtflow --features media-protocols --test protocols   # DASH/RTMP/SRT/WebRTC
cargo test -p rtflow --features test-source --test rtsp            # 内置 SyntheticSource
cargo check -p rtflow --no-default-features --lib                  # dev harness enables srtp/multicast (见下)
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features
cargo xtask check all     # docs + versions + layering + tree + examples
npm --prefix crates/rtflow-admin/ui run verify   # tsc + Vitest + 构建
npm --prefix crates/rtflow-admin/ui run e2e      # 真实浏览器 E2E（需 Chromium 与 target/debug/rtflow-server）
```

快速一键：`./scripts/release-check.sh`。

> 说明：`rtflow-testkit` 是 dev-dependency，且 `MediaDescription` 等类型含
> feature 门控字段，因此它的 `rtflow` 依赖固定启用 `srtp`/`multicast`（两者是
> 显式 opt-in，不在默认 `full` 中）。真正的 no-default 验证用 `cargo check --no-default-features --lib`
> （该目标不构建 dev-dependencies）。

## 测试约定

每个测试二进制（`tests/<域>/main.rs`、`rtflow-server/tests/<名字>.rs`）都要在 crate 根加
进程初始化，放宽**进程级**接入防护，否则并行用例会被判成 DoS 攻击、出现「单跑绿、整套红」：

```rust
#[ctor::ctor]
fn relax_admission_guard_for_tests() {
    rtflow_testkit::relax_guard_for_tests();
}
```

依赖宿主机工具（ffmpeg、GStreamer）的用例必须做到「夹具不可用则跳过」，用
`rtflow_testkit::fixture_available(..)` / `rtflow_testkit::skip(..)`，不要用 `assert!`
断言工具存在。详见 [docs/guides/testing.md](docs/guides/testing.md)。

文档改动遵循 [docs/README.md](docs/README.md) 的「文档规范」：新增/重命名文档必须同步
索引，名称用小写 kebab-case，能力矩阵用 `<协议>-<角色>-matrix.md`。

## 模块布局规则

- 目录结构 = 模块结构，禁止 `#[path]`（ADR-0002）。
- 源码位于 `crates/<name>/src/`；协议适配器是独立 crate，经 `rtflow` 门面在 crate 根 re-export
  （`rtflow::hls`、`rtflow::dash`、`rtflow::rtmp`、`rtflow::srt`、`rtflow::webrtc`、
  `rtflow::http_flv`、`rtflow::gst`），不存在第二套 `rtflow::protocols::*` 路径。
- 依赖只允许从上层指向下层，完整依赖图（含 `.workspace = true`、内联表、表声明、
  target 依赖）由 `cargo xtask check layering` 按 `xtask/src/layout.rs` 的层表强制，
  依赖图必须无环（ADR-0003）。新增 crate 必须同时登记层表与
  [docs/architecture/crates.md](docs/architecture/crates.md)。
- 单文件软上限 600 行、硬上限 800 行；超限文件登记在
  `scripts/tree-baseline.json`，只允许减少。
- 新增公共类型时提供唯一规范路径。1.0 起不保留 0.x 的 `#[deprecated]` 兼容门面
  （ADR-0004 仅适用于 0.x 历史）；破坏性变更记入 `docs/guides/migration/` 与 CHANGELOG。

## 新增协议适配器

1. 新建 `crates/rtflow-<协议>/` crate，按 `xtask/src/layout.rs` 的层表登记层级，并在
   `docs/architecture/crates.md` 补充职责与 feature。
2. 在 `crates/rtflow/Cargo.toml` 增加 optional 依赖与 facade feature（`dep:rtflow-<协议>` 等），
   在 `crates/rtflow/src/lib.rs` 用 `#[cfg(feature = "…")] pub use rtflow_<协议> as <模块>;` 导出。
3. 只依赖更低层的 crate；层表由 `cargo xtask check layering` 校验，不得依赖同层或上层。
4. 集成测试放该 crate 的 `tests/` 或 `crates/rtflow/tests/`（按 feature 门控），共享线束复用
   `rtflow-testkit`。

## 提交信息

沿用中文 Conventional Commits：`feat(scope): …`、`fix(scope): …`、
`refactor(scope): …`、`test(scope): …`、`docs: …`、`chore: …`；
破坏性变更在标题加 `!` 并在正文说明迁移方式。
