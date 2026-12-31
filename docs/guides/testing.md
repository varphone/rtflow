# 测试约定

本文说明 rtflow 测试的组织方式、必须遵守的两条约定（**进程级接入防护初始化**、**夹具缺失则跳过**），
以及「单个用例通过、整套失败」这类问题的排查方法。

## 测试目标布局

| 位置 | 说明 |
|---|---|
| `crates/<crate>/src/**` 的 `#[cfg(test)] mod tests` | 单元测试，随 crate 编译 |
| `crates/rtflow/tests/<域>/main.rs` + 同目录 `.rs` | 每个目录是**一个**测试二进制（`main.rs` 里 `mod` 声明各用例文件） |
| `crates/rtflow-server/tests/<名字>.rs` | 每个文件就是一个测试二进制 |

一个测试二进制里的用例**并行**跑在同一个进程内，因此它们共享进程级状态——下面两条约定都由此而来。

基线命令（提交前按 `CONTRIBUTING.md` 的完整清单跑）：

```bash
cargo test --workspace --all-targets    # 全绿是基线，不允许「忽略几个红的」
cargo test -p rtflow --features srtp   # feature 门控的用例（SRTP 等）
cargo test -p rtflow --test interop -- --ignored   # 需要宿主机 ffmpeg/GStreamer 的互操作用例
```

## 约定一：测试进程必须放宽接入防护

`rtflow_security::guard::global()` 是**进程级**的接入防护，默认策略按现场 DoS 场景配置：

- 单 IP 媒体并发 8 路；
- 每 IP 每秒 10 次建连（突发 2 倍）；
- 触发后回 `503 Service Unavailable`（响应可能**不带 CSeq**，因为请求还没解析）。

测试进程里几十个连接全部来自 `127.0.0.1`，并行用例会把正常连接判成攻击，于是：

```text
服务端以 503 拒绝连接：单 IP 并发连接已达上限
服务端以 503 拒绝连接：单 IP 建连速率超限
```

结果就是**单个用例单跑是绿的，整套跑红一片**。

因此每个测试二进制的 crate 根（`tests/<域>/main.rs`，或 `tests/<名字>.rs` 的顶部）都要有如下的进程初始化：

```rust
//! <域> integration tests.

// 测试进程启动时放宽进程级接入防护：默认策略按现场 DoS 场景配置（单 IP 8 路并发、
// 每 IP 每秒 10 次建连），而这里的用例在同一个进程里并行开几十个连接（都来自 127.0.0.1），
// 会被判成攻击并收到 503「单 IP 并发连接已达上限」—— 表现为「单跑通过、整套失败」。
#[ctor::ctor]
fn relax_admission_guard_for_tests() {
    rtflow_testkit::relax_guard_for_tests();
}
```

- `ctor` 只出现在 dev-dependencies，对库与发布产物零影响；
- 初始化发生在**所有用例之前**，`cargo test -- <过滤名>` 同样生效；
- 用例内部不要自己再调一次；需要验证限流行为的用例请用**独立**的 `ServerConfig`
  （`resource_limits` / `security`），不要依赖进程级 guard 的默认值。

新增测试目标时：建目录 + `main.rs` → 贴上面的初始化 → 再写用例。

## 约定二：夹具不可用就跳过，不要断言失败

依赖宿主机工具的用例（ffmpeg、`gst-launch-1.0`、GStreamer 插件）在没装工具的机器上应当
**明确跳过**。用 `assert!` 会在所有没装工具的机器上把整套测试染红，真正的回归会被淹没。

`rtflow-testkit` 提供两个 helper：

```rust
// 工具/插件不可用时打印 `SKIP: 缺少夹具 ffmpeg（ffmpeg -hide_banner -encoders 不可用）` 并返回 false
if !rtflow_testkit::fixture_available("ffmpeg", &["-hide_banner", "-encoders"], "ffmpeg") {
    return;
}

// 其它前置条件缺失时，打印原因并直接返回（skip() 只负责打印，恒返回 true）
if !has_libx264() {
    rtflow_testkit::skip("没有 libx264 编码器");
    return;
}
```

约定：

- 需要宿主工具、且耗时较长的用例标 `#[ignore = "requires ...；run in the media interoperability job"]`，
  由媒体互操作任务显式执行（`cargo test -- --ignored`）；
- 被 `#[ignore]` 的用例**仍然**要加跳过守卫：显式运行时缺工具就跳过，而不是失败；
- 跳过时输出必须包含 `SKIP:` 前缀与具体缺什么，CI 日志里一眼能看出是「没跑」而不是「没测」。

## 排查「单个用例通过、整套失败」

1. 看 panic 里的错误类型：
   - `服务端以 4xx/5xx 拒绝连接：…` → 接入防护/ACL/限流，先确认测试进程是否做了上面的初始化；
   - `Elapsed(())` 或超时 → 多半是被上游 503 拒绝后等待数据，按上一类继续查；
   - `CSeq` 不一致 → 如果响应里根本没有 CSeq，通常是服务端在解析请求前就拒绝（防护）。
2. 用 `cargo test -p <crate> --test <目标> -- --test-threads=1` 跑一遍：若单线程全绿，
   基本就是并行用例共享了进程级状态。
3. 确认测试二进制的 crate 根有 `relax_admission_guard_for_tests`；没有就补上。

## 管理界面浏览器 E2E

`crates/rtflow-admin/ui/e2e/admin-smoke.mjs` 用 `playwright-core` 驱动真实 Chromium，
自行以临时状态目录和随机端口启动 `target/debug/rtflow-server`，覆盖：

- 登录与 12 个页面挂载；每页执行 axe-core 无障碍扫描（桌面 + 手机双视口）；
- 抽屉脏修改保护（取消保留、ESC 放弃）、命令面板开关；
- 桌面/手机零 pageerror 与 console error、手机无横向溢出、移动端侧栏导航。

运行（先 `cargo build -p rtflow-server`）：

```bash
cd crates/rtflow-admin/ui
CHROME_BIN=/path/to/chrome npm run e2e   # 或先 npx playwright-core install chromium
```

CI 的 `quality` job 在 `Frontend verify` 之后执行同一条命令。

## 相关文档

- 提交前的完整检查清单：[CONTRIBUTING.md](../../CONTRIBUTING.md)
- 服务器接入防护与安全配置：[guides/server.md](server.md)
- 嵌入式目标上的资源约束：[guides/embedded.md](embedded.md)
