## 变更说明

<!-- 做了什么、为什么；关联 issue/ADR。 -->

## 检查清单

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- [ ] `cargo test --workspace --all-targets --no-fail-fast`
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features`
- [ ] `cargo xtask check all`（含文档语义/链接、版本、分层、tree、examples；`check layering --matrix` 可打印依赖边矩阵）
- [ ] 前端变更：`npm --prefix crates/rtflow-admin/ui run verify`（E2E 用 `run e2e`）
- [ ] 公共 API 变更已更新 `docs/guides/migration/` 与 CHANGELOG
- [ ] 新模块遵守 `docs/architecture/decisions/0003-layering-rules.md`
