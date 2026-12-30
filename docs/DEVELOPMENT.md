<a id="development-guide"></a>
<a id="开发指南"></a>

# 开发指南 / Development Guide

导航 / Contents: [环境 / Environment](#environment) · [最低受支持工具链 / Minimum supported toolchain](#msrv) · [工作区 / Workspace](#workspace) · [开发流程入口 / Development Workflow Entry](#development-workflow-entry) · [Rust 检查 / Rust Checks](#rust-checks) · [合并后的 CI 核对 / Checking CI After Merge](#checking-ci-after-merge) · [Server 与 CLI / Server and CLI](#server-and-cli) · [认证 / Authentication](#authentication) · [RPC 限流 / RPC Rate Limiting](#rpc-rate-limiting) · [Desktop](#desktop) · [浏览器扩展 / Browser Extension](#browser-extension)

<a id="environment"></a>
<a id="环境"></a>

## 环境 / Environment

Nexum 是使用 Rust 2024 edition 的工作区，桌面客户端采用 Tauri 2。桌面前端使用 TypeScript 和 React；浏览器扩展使用 TypeScript。

Nexum is a Rust 2024-edition workspace with a Tauri 2 desktop client. The desktop frontend uses TypeScript and React; the browser extension is written in TypeScript.

- Rust stable（最低 1.89，见[最低受支持工具链](#msrv)）、Cargo、`rustfmt` 和 Clippy

  Rust stable (1.89 minimum, see [Minimum supported toolchain](#msrv)), Cargo, `rustfmt`, and Clippy
- Node.js（macOS Desktop CI job 使用 Node.js 22）和 pnpm；Desktop 固定 pnpm 11.25.0，并有独立的冻结依赖锁文件

  Node.js (the macOS Desktop CI job uses Node.js 22) and pnpm; Desktop pins pnpm 11.25.0 and has its own frozen dependency lockfile
- 运行或打包原生桌面应用时所需的 Tauri 2 系统依赖；Desktop 包会安装项目内固定版本的 Tauri CLI

  Tauri 2 system dependencies when running or bundling the native desktop app; the Desktop package installs its pinned Tauri CLI locally

Ubuntu CI 在检查 Rust 工作区前安装 `libgtk-3-dev` 和 `libwebkit2gtk-4.1-dev`。本地构建还需满足对应平台的 Tauri 依赖要求。

The Ubuntu CI job installs `libgtk-3-dev` and `libwebkit2gtk-4.1-dev` before checking the Rust workspace. Platform-specific Tauri prerequisites also apply to local builds.

当前 Linux Tauri 依赖图通过 GTK 3（`gtk 0.18.2`）引入 `glib 0.18.5`。Dependabot 将其报告为 `GHSA-wrw7-89jp-8q8g` / RustSec `RUSTSEC-2024-0429`；不能把 `glib 0.20` 强制 patch 进依赖图，因为 GTK 3 的 `glib = ^0.18` 约束不兼容。Tauri 2.12.0 和 wry 0.57.0 仍声明 GTK 3 / `glib = 0.18`，常规小版本升级无法移除该告警。在上游 Tauri/wry 的 Linux runtime 迁移到已修复的 GTK binding 版本线，或项目明确迁移到兼容的 GTK 4 栈之前，应保留该告警；macOS 构建不包含这条仅 Linux 的依赖路径。

The Linux Tauri dependency graph currently includes `glib 0.18.5` through GTK 3 (`gtk 0.18.2`). This is reported by Dependabot as `GHSA-wrw7-89jp-8q8g` / RustSec `RUSTSEC-2024-0429`; do not force `glib 0.20` into the graph because GTK 3's `glib = ^0.18` requirement is incompatible. Tauri 2.12.0 and wry 0.57.0 still declare GTK 3 / `glib = 0.18`, so a routine minor upgrade does not remove the advisory. Keep the alert open until the upstream Tauri/wry Linux runtime moves to a fixed GTK binding line or the Linux desktop build is intentionally migrated to a compatible GTK 4 stack; macOS builds do not include this Linux-only dependency path.

<a id="msrv"></a>
<a id="最低受支持工具链"></a>

## 最低受支持工具链 / Minimum supported toolchain

项目的最低受支持 Rust 版本是 **1.89**。CI 的 `msrv` job 在下限工具链上运行 `cargo check --locked --workspace --all-targets`，因此该下限由 CI 保护，而不只是文档约定。工作区根与全部 14 个成员清单都声明 `rust-version = "1.89"`；抬高下限时改 CI 的 pin、这 14 行声明与本文档。

The project's minimum supported Rust version is **1.89**. The CI `msrv` job runs `cargo check --locked --workspace --all-targets` on the floor toolchain, so the floor is enforced by CI rather than being a documentation convention alone. The workspace root and all 14 member manifests declare `rust-version = "1.89"`; raising the floor means changing the CI pin, those 14 declarations and this document.

成员清单上的这行声明不只是元数据，它会约束解析。在仓库外的临时工作区里做对照实验：根只有 `resolver = "3"`、没有 `rust-version`，只在一个**成员**上声明，依赖 `librqbit = "=9.1.0"`。声明时 Cargo 报「Locking 346 packages to latest Rust **1.89** compatible versions」并显式记录 `Adding leaky-bucket v1.1.2 (available: v1.1.5, requires Rust 1.95)`；不声明时报「Locking 350 packages to latest Rust **1.98.1** compatible versions」，`leaky-bucket` 落到 **1.1.5**，包数从 347 涨到 351。也就是说成员级声明确实绑定 MSRV 感知解析——这正是接入 librqbit 后保住 `msrv` job 的机制，不需要手工钉 `leaky-bucket`。

The declaration on a member manifest is not merely metadata: it constrains resolution. A controlled experiment in a scratch workspace outside the repository — root carrying only `resolver = "3"` and no `rust-version`, the declaration placed on a single **member**, depending on `librqbit = "=9.1.0"` — reports "Locking 346 packages to latest Rust **1.89** compatible versions" with `Adding leaky-bucket v1.1.2 (available: v1.1.5, requires Rust 1.95)` recorded explicitly when declared, and "Locking 350 packages to latest Rust **1.98.1** compatible versions" when not, where `leaky-bucket` lands on **1.1.5** and the package count grows from 347 to 351. Member-level declarations therefore do bind MSRV-aware resolution. That is the mechanism that keeps the `msrv` job intact once librqbit is wired in, and it removes any need to pin `leaky-bucket` by hand.

对现有依赖没有影响：加上这 14 行后，已提交的 555 包 `Cargo.lock` 在 1.89 上仍通过 `cargo metadata --locked`，锁文件逐字节未变。现有依赖本来就全部兼容 1.89，所以这是纯声明性改动；它改变的是**将来**重新解析时的上限。

Existing dependencies are unaffected: with those 14 lines added, the committed 555-package `Cargo.lock` still passes `cargo metadata --locked` on 1.89 and is byte-for-byte unchanged. Existing dependencies were already 1.89-compatible, so this is a purely declarative change; what it changes is the ceiling on **future** re-resolution.

下列实测在 macOS `aarch64-apple-darwin`（宿主 stable Rust 1.98.1）完成；CI 在 Ubuntu 上强制同一下限，但尚未在 Linux 上重跑完整工具链矩阵。

The measurements below were taken on macOS `aarch64-apple-darwin` (host stable Rust 1.98.1); CI enforces the same floor on Ubuntu, but the full toolchain matrix has not been re-run on Linux.

### 1.89 的由来 / Why 1.89

下限由产品源码和依赖图两处约束共同决定：

The floor is set jointly by product source and the dependency graph:

- 产品源码 / Product source：`apps/server/src/main.rs` 里有两处与工具链版本相关的 API 使用。`:3014` 的 `File::try_lock`（`file_lock`）在 1.88 上报 E0658，在 1.89 上可用；`:2923` 和 `:3872` 的 `PathBuf::is_empty` 在 1.88 和 1.89 上都报 E0599（方法不存在）。把它们改写为 `PathBuf::as_os_str().is_empty()` 后，1.89 上 `--workspace --all-targets` 全绿。

  `apps/server/src/main.rs` contains two toolchain-version-sensitive API uses. `File::try_lock` (`file_lock`) at `:3014` reports E0658 on 1.88 and is available on 1.89; `PathBuf::is_empty` at `:2923` and `:3872` reports E0599 (method not found) on both 1.88 and 1.89. Rewriting them as `PathBuf::as_os_str().is_empty()` makes `--workspace --all-targets` fully green on 1.89.
- 依赖图 / Dependency graph：在 1.85 上 `cargo check --locked --workspace` 在规划阶段即失败（exit 101）——`darling 0.24.1`、`encoding_rs 0.8.41`、`icu_* 2.3.0`、`idna_adapter 1.2.2`、`plist 1.10.1`、`quick-xml 0.42.0`、`serde_with 3.23.0`、`time 0.3.55` 等声明需要 1.86 至 1.88。本文档先前的「1.85 或更新版本」因此一直不成立。

  On 1.85, `cargo check --locked --workspace` fails during planning (exit 101): `darling 0.24.1`, `encoding_rs 0.8.41`, `icu_* 2.3.0`, `idna_adapter 1.2.2`, `plist 1.10.1`, `quick-xml 0.42.0`, `serde_with 3.23.0`, `time 0.3.55` and others declare 1.86 through 1.88. The previously documented "1.85 or newer" was therefore never true.

### 验证命令与结果 / Verification commands and results

在 `main` @ `ce342b3` 的干净工作树上运行，`CARGO_TARGET_DIR` 指向 `/tmp` 下的隔离目录，避免污染仓库 `target/`：

Run on a clean worktree at `main` @ `ce342b3`, with `CARGO_TARGET_DIR` pointed at an isolated directory under `/tmp` so the repository `target/` stays untouched:

| 目标 / Target | 工具链 / Toolchain | 命令 / Command | 结果 / Result |
| --- | --- | --- | --- |
| 工作区 / Workspace | 1.85.0 | `cargo check --locked --workspace` | exit 101 —— 依赖声明 1.86–1.88 |
| 工作区 / Workspace | 1.88.0 | 同上 / same | exit 101 —— `PathBuf::is_empty`（E0599）、`File::try_lock`（E0658 `file_lock`） |
| 工作区 / Workspace | 1.89.0（修复前 / before fix） | `cargo check --locked --workspace --all-targets` | exit 101 —— 仅剩 `PathBuf::is_empty` |
| 工作区 / Workspace | 1.89.0（修复后 / after fix） | 同上 / same | **exit 0** |
| librqbit 探针 / probe | 1.85.0 | `cargo check --locked` | exit 101 —— `leaky-bucket 1.1.5`、`parking_lot 0.13.0`、`lock_api 0.5.0`、`parking_lot_core 0.10.0` 需要 1.95 |
| librqbit 探针 / probe | 1.89.0（新锁文件 / fresh lock） | 同上 / same | exit 101 —— 同上四个 1.95 包 |
| librqbit 探针 / probe | 1.89.0（`leaky-bucket` 固定 1.1.2 / pinned） | 同上 / same | **exit 0**，librqbit 全图通过 |
| librqbit 探针 / probe | 1.88.0（固定 / pinned） | 同上 / same | exit 101 —— 仅剩 `uuid 1.30.0`（需 1.89） |

librqbit 探针是工作区之外的独立消费者（`librqbit = "=9.1.0"`、`default-features = false`、`features = ["rust-tls"]`，解析出 350 个包），用于在不改动产品依赖图和不写入 `Cargo.lock` 的前提下，测出固定候选的真实下限：

The librqbit probe is a standalone consumer outside the workspace (`librqbit = "=9.1.0"`, `default-features = false`, `features = ["rust-tls"]`, resolving to 350 packages). It measures the pinned candidate's real floor without touching the product dependency graph or writing to `Cargo.lock`:

```bash
cargo +1.89.0 check --locked --target-dir /tmp/nexum-msrv-target-probe-189
cargo update -p leaky-bucket --precise 1.1.2   # 断开 1.95 依赖链 / breaks the 1.95 chain
```

固定 `leaky-bucket` 到 `1.1.2` 会移除 `lock_api 0.5.0`、`parking_lot 0.13.0`、`parking_lot_core 0.10.0` 和 `redox_syscall 0.9.5`；`1.1.4` 不够，因为它同样声明 1.95 并仍拉入 `parking_lot 0.13`。

Pinning `leaky-bucket` to `1.1.2` removes `lock_api 0.5.0`, `parking_lot 0.13.0`, `parking_lot_core 0.10.0` and `redox_syscall 0.9.5`; `1.1.4` is not enough because it also declares 1.95 and still pulls in `parking_lot 0.13`.

### 1.89 上的其他门槛 / Other gates on 1.89

CI 的 `msrv` job 只强制 `cargo check`。但本指南[「Rust 检查」](#rust-checks)一节要求开发者运行 Clippy，所以 1.89 上的 Clippy 同样必须干净，否则照文档操作的 1.89 开发者会撞上失败。1.89 与 stable 的 Clippy lint 集合不同：以下两种写法在 stable 上不报，只在 1.89 上报错，均已修正。

The CI `msrv` job enforces `cargo check` only. The [Rust Checks](#rust-checks) section of this guide requires developers to run Clippy, so Clippy must also be clean on 1.89 — otherwise a 1.89 developer following the documentation hits a failure. The 1.89 and stable Clippy lint sets differ: the two constructs below are not reported on stable and are errors on 1.89. Both are fixed.

- `clippy::needless_doctest_main`：`crates/engine/src/ftp/resume.rs` 的 `compile_fail` doctest 多套了一层 `fn main`。doctest 本身已被包裹，去掉外层即可，`compile_fail` 行为不变。

  `clippy::needless_doctest_main`: the `compile_fail` doctest in `crates/engine/src/ftp/resume.rs` wrapped its body in an extra `fn main`. Doctests are already wrapped, so removing the outer one is enough and `compile_fail` behaviour is unchanged.
- `clippy::nonminimal_bool`：`apps/desktop/src-tauri/src/desktop_lib.rs` 的 `assert!(!result.error.is_some())` 改写为 `assert!(result.error.is_none())`。

  `clippy::nonminimal_bool`: `assert!(!result.error.is_some())` in `apps/desktop/src-tauri/src/desktop_lib.rs` is rewritten as `assert!(result.error.is_none())`.

除 `cargo check --locked --workspace --all-targets` 外，1.89 上还单独通过：

Beyond `cargo check --locked --workspace --all-targets`, 1.89 also passes:

```bash
cargo +1.89.0 test --locked --workspace --doc                        # 2 passed / 0 failed
cargo +1.89.0 clippy --locked --workspace --all-targets -- -D warnings  # 0 warnings
```

### 与 librqbit 集成的关系 / Relation to the librqbit integration

`librqbit 9.1.0` 自身不声明 `rust-version`，使用 edition 2024，并在 `src/session.rs` 等处使用 let-chain，源码下限不低于 1.88。按当前解析，它经非可选依赖 `librqbit-dht` 引入 `leaky-bucket`（没有可关闭该链的 feature），而 `leaky-bucket >= 1.1.3` 拉起需要 Rust 1.95 的 `parking_lot 0.13` 链。因此 B1 引入 librqbit 的 PR 必须同时带上 `leaky-bucket` 固定；该固定不改变项目的 1.89 下限。

`librqbit 9.1.0` declares no `rust-version` of its own, uses edition 2024, and uses let-chains (for example in `src/session.rs`), putting its source floor at no lower than 1.88. As resolved today it reaches `leaky-bucket` through the non-optional `librqbit-dht` dependency (no feature disables that chain), and `leaky-bucket >= 1.1.3` pulls the `parking_lot 0.13` chain that requires Rust 1.95. The PR that integrates librqbit for B1 must therefore carry the `leaky-bucket` pin as well; the pin does not change the project's 1.89 floor.

2026-12-25 在[资格工具](#librqbit-qualification)中实测到另一条路径：该工具声明 `rust-version = "1.89"` 后，`resolver = "3"` 让 Cargo 自动选中 `leaky-bucket 1.1.2`，无需手工固定。这**不**推翻上面那句集成要求——工作区当前没有任何 manifest 声明 `rust-version`，本工具也没在产品 workspace 中验证过——但它说明固定不是唯一手段，集成时应先试声明下限再看是否仍需要固定。

A second route was measured on 2026-12-25 in the [qualification harness](#librqbit-qualification): with `rust-version = "1.89"` declared, `resolver = "3"` makes Cargo select `leaky-bucket 1.1.2` on its own, with no manual pin. This does **not** overturn the integration requirement above — no manifest in the workspace declares `rust-version` today, and the harness was never verified inside the product workspace — but it shows pinning is not the only mechanism, so an integration should declare the floor first and see whether a pin is still needed.

<a id="workspace"></a>
<a id="工作区"></a>

## 工作区 / Workspace

根目录 `Cargo.toml` 包含下列全部 crate 和 `apps/desktop/src-tauri`。浏览器扩展是独立的前端包。

The root `Cargo.toml` includes all crates below and `apps/desktop/src-tauri`. The browser extension is a separate frontend package.

```text
crates/
  core/ domain/ task/ scheduler/ storage/ resolver/
  protocol/ plugin/ security/ media/ engine/
apps/
  server/                 # nexum-server 可执行文件 / nexum-server binary
  cli/                    # nexum-cli 可执行文件 / nexum-cli binary
  desktop/                # React/Vite 和 src-tauri/ / React/Vite and src-tauri/
  extension/              # Manifest V3 扩展 / Manifest V3 extension
```

保持 UI 逻辑与 Core 分离，避免将具体 Engine 的实现细节放入 Domain Model。行为变化应补充针对性测试，并同步更新受影响单篇文档中的中英文内容。需要 RFC 的变更类型见[贡献指南](../CONTRIBUTING.md)。

Keep UI logic out of Core and engine-specific details out of the Domain Model. Add focused tests and update the Chinese and English content in affected shared documents when behavior changes. Check [Contributing](../CONTRIBUTING.md) for changes that require an RFC.

<a id="development-workflow-entry"></a>
<a id="开发流程入口"></a>

## 开发流程入口 / Development Workflow Entry

任务定义、独立 worktree、多工具协作、审查、测试门槛、合并及清理规则统一见[贡献指南](../CONTRIBUTING.md#开发流程)。本指南维护环境和运行命令；开始任务时同时阅读根目录 `AGENTS.md`。

See the [Contribution Workflow](../CONTRIBUTING.md#development-workflow) for task definition, separate worktrees, collaboration, review, test gates, merging, and cleanup. This guide maintains environment and execution commands; also read root `AGENTS.md` when starting a task.

验收状态（2026-10-31）：PR #58 已合并为 `f1817f4f4a73db4c51a3e60f085491ddf6cb936b`，[该提交的 main push CI](https://github.com/liveait/Nexum/actions/runs/38600813846) 中 Rust 与 Desktop macOS 均通过；当时本地 Server 验证为 29 项 unit、10 项 managed 和 51 项 persistence。PR #61 随后合并为 `f9ce5b6c4193c3ce8195758054686ba441780f20`，将所有大小的 HTTP/HTTPS 下载统一到单连接 session，移除自动分段／探测及按 fixture URL 绕过执行路径的逻辑；[该提交的 main push CI](https://github.com/liveait/Nexum/actions/runs/38722240545) 中两个 job 均通过，本地完整门槛记录见[开发计划](DEVELOPMENT_PLAN.md#m4)。PR #62 已合并为 `3fcd2593d2d5ab6373f9ac130cf3e9378ed2e1a6`，补齐分段原型输入／响应校验；[该提交的 main push CI](https://github.com/liveait/Nexum/actions/runs/38744241082) 两个 job 均通过。PR #63 已合并为 `d922bda766346c5e42ccda01d4be1632683b8232`，增加持有的暂存文件句柄、显式偏移写入及同步边界身份核对；[main push CI](https://github.com/liveait/Nexum/actions/runs/38753654480) 的 Rust 与 Desktop macOS 均通过，本地 351 项测试通过。PR #64 已交付所有分段 Worker 的暂停／退出屏障；PR #65 修复既有恢复测试的终态同步，已在 `f518b437604adfdd8c0a0c0f39aae3de151ed895` 的 [main push CI](https://github.com/liveait/Nexum/actions/runs/41163313585) 中通过全部门槛。PR #66 已按 [RFC 0001](RFC/0001-segment-completion-protocol.md) 交付分段完成凭证与取消／发布协调，合并为 `cf884557140a252f20b87dea71794b23bf07b6f4`；[实际合并 SHA 的 main push CI](https://github.com/liveait/Nexum/actions/runs/41191978580) 中 Rust、Desktop macOS 及全部检查步骤均通过。PR #71 的恢复就绪和完成阶段非重试已交付（`a3b48cc`，[main push CI](https://github.com/liveait/Nexum/actions/runs/41211980057) 全部门槛通过）；本轮 UI、品牌、README 与文件所有权提案的合入状态见开发计划；identity check 到基于路径的 rename／unlink 的 TOCTOU 仍未封闭，不能视为原子文件所有权。Server 多连接仍未启用，M4 尚未验收。M0 VoiceOver、M1 全新用户／中断／升级及 M3 分发验收仍待完成，M4/M5 的剩余范围见开发计划。

Acceptance status (2026-10-31): PR #58 merged as `f1817f4f4a73db4c51a3e60f085491ddf6cb936b`, with Rust and Desktop macOS passing in [that commit's main push CI](https://github.com/liveait/Nexum/actions/runs/38600813846). Local Server verification then covered 29 unit, 10 managed, and 51 persistence tests. PR #61 subsequently merged as `f9ce5b6c4193c3ce8195758054686ba441780f20`, routing HTTP/HTTPS downloads of every size through the single-connection session and removing automatic segmentation/probing and fixture-URL execution bypasses. Both jobs passed in [that commit's main push CI](https://github.com/liveait/Nexum/actions/runs/38722240545); see the [Development Plan](DEVELOPMENT_PLAN.md#m4) for local full-gate evidence. PR #62 merged as `3fcd2593d2d5ab6373f9ac130cf3e9378ed2e1a6`, adding segment prototype input/response validation; both jobs passed in [that commit's main push CI](https://github.com/liveait/Nexum/actions/runs/38744241082). PR #63 merged as `d922bda766346c5e42ccda01d4be1632683b8232`, adding held staging handles, explicit-offset writes and identity checks at synchronization boundaries; Rust and Desktop macOS passed in its [main push CI](https://github.com/liveait/Nexum/actions/runs/38753654480), with 351 local tests passing. PR #64 delivered all segment workers’ pause/termination barriers. PR #65 repaired synchronization in an existing recovery test; all gates passed in [main push CI](https://github.com/liveait/Nexum/actions/runs/41163313585) at `f518b437604adfdd8c0a0c0f39aae3de151ed895`. PR #66 delivered segment receipts and cancellation/publication coordination under [RFC 0001](RFC/0001-segment-completion-protocol.md), merged as `cf884557140a252f20b87dea71794b23bf07b6f4`. Rust, Desktop macOS and every check step passed in [main push CI for the actual merge SHA](https://github.com/liveait/Nexum/actions/runs/41191978580). PR #71 delivered recovery readiness and nonretryable completion failures at `a3b48cc`, with every gate passing in [main push CI](https://github.com/liveait/Nexum/actions/runs/41211980057). See the plan for this round's UI, branding, README and file-ownership proposal integration status. TOCTOU between identity checks and path-based rename/unlink remains open, so this is not atomic file ownership. Server multi-connection routing remains disabled, and M4 is unaccepted. M0 VoiceOver, M1 clean-user/interruption/upgrade, and M3 distribution acceptance remain open; see the plan for remaining M4/M5 scope.

合并后门槛恢复（2026-10-31）：PR #64 的实际合并提交 `b34ffc4cf3d5ed0e2d946882a088ac26fbabb23c` 在 [main push CI](https://github.com/liveait/Nexum/actions/runs/41162179834) 中 Desktop macOS 通过、Rust 失败；`second_server_cannot_recover_a_live_servers_tasks` 在监听就绪后立即预期 `Failed`，实际读到异步恢复中的 `Downloading`。该测试未由 PR #64 修改。修复仅同步既有的最终状态要求，并增加 SQLite 终态／错误断言，不把中间状态当作成功；修复后的本地完整格式、workspace check、串行 workspace test（369 项，0 失败、0 忽略）及 all-targets Clippy `-D warnings` 全通过。PR #65 已合并为 `f518b437604adfdd8c0a0c0f39aae3de151ed895`；[恢复后的 main CI](https://github.com/liveait/Nexum/actions/runs/41163313585) 已通过 Rust、Desktop macOS 及全部步骤，两个 job 实际 Checkout 和最新 main 均匹配该提交，门槛已恢复。

Post-merge gate restoration (2026-10-31): at PR #64's actual merged commit `b34ffc4cf3d5ed0e2d946882a088ac26fbabb23c`, [main push CI](https://github.com/liveait/Nexum/actions/runs/41162179834) passed Desktop macOS but failed Rust. `second_server_cannot_recover_a_live_servers_tasks` expected `Failed` immediately after listening readiness but observed a valid asynchronous recovery state, `Downloading`. PR #64 did not modify that test. The fix synchronizes the existing terminal-state requirement and adds durable SQLite state/error assertions; intermediate states are not accepted as success. After the fix, complete local formatting, workspace check, serial workspace tests (369 passed, zero failed/ignored), and all-targets Clippy `-D warnings` passed. PR #65 merged as `f518b437604adfdd8c0a0c0f39aae3de151ed895`; [restored main CI](https://github.com/liveait/Nexum/actions/runs/41163313585) passed Rust, Desktop macOS and every step. Both actual checkouts and latest main matched that commit, restoring the gates.

恢复就绪状态（2026-10-31）：原先 `open_core` 监听前同步执行完整摘要的局限已由 [PR #71](https://github.com/liveait/Nexum/pull/71) 修复。按 [ADR 0007](decisions/0007-http-completion-reconciliation.md#implementation-status) 只在启动检查有界凭证元数据，Ready 后由不持 Server 全局锁、可暂停／取消的 Worker 对账；恢复任务保留调度／目标槽位，恢复失败及完整字节的 Completed 保存失败不进入普通网络重试。`a3b48cc` 的合并后完整 CI 已通过。源码 `85715c3` 的隔离原生 64GiB 恢复、全量哈希、暂停／恢复、最终进度和退出重开证据及清理前数据库备份缺口见 [M1](DEVELOPMENT_PLAN.md#m1) 与 PR #71；Ready 只表示控制与监听可用，不代表恢复已到终态，也不完成全新 OS 用户、升级、VoiceOver、Windows 或最终分发验收。

Recovery-readiness status (2026-10-31): [PR #71](https://github.com/liveait/Nexum/pull/71) repairs the historical pre-listening full-digest work in open_core. Under [ADR 0007](decisions/0007-http-completion-reconciliation.md#implementation-status), startup inspects only bounded receipt metadata, while pause/cancel-aware workers reconcile after Ready outside the global Server lock. Recovery reserves scheduler/destination slots; recovery errors and failed Completed persistence for complete bytes never enter ordinary network retry. Complete post-merge CI passed at `a3b48cc`. [M1](DEVELOPMENT_PLAN.md#m1) and PR #71 record the isolated native 64GiB recovery, full-file hash, pause/resume, final progress and quit/relaunch evidence at source `85715c3`, including the missing pre-cleanup database-backup gap. Ready means control/listening availability rather than terminal recovery, and does not accept a clean OS user, upgrades, VoiceOver, Windows or final distribution.

<a id="rust-checks"></a>
<a id="rust-检查"></a>

## Rust 检查 / Rust Checks

在仓库根目录运行完整 Rust 门槛：

From the repository root, run the complete Rust gates:

```bash
cargo fmt --all -- --check
cargo check --locked --workspace --all-targets
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
```

仓库会提交 `Cargo.lock`，因为此工作区包含 Server、CLI 和 Desktop 可执行程序；修改 Rust 依赖时应同步更新它。CI 的 Rust job 应在 Ubuntu 上执行完整门槛，必须包含 Server 单元、`managed` 和 `persistence` 测试；是否实际执行以当前 workflow 与运行日志为准，不以绿色状态代替覆盖核对。独立的 `msrv` job 在[最低受支持工具链](#msrv)上下限版本上执行 `cargo check`，因此抬高依赖下限会让该 job 而不是文档先失败。另有 macOS job 使用 `--frozen-lockfile` 和 `apps/desktop/pnpm-lock.yaml` 安装 Desktop 依赖，执行 `pnpm build`、`pnpm test`，构建 `.app`，并检查 App 内的语言声明、签名和托管 Server 资源。它不构建 Browser 扩展，也不生成完成分发签名和公证的发布产物。

`Cargo.lock` is committed because this workspace ships Server, CLI, and Desktop binaries; keep it updated when changing Rust dependencies. The Rust CI job should run the complete gates on Ubuntu, including Server unit, `managed`, and `persistence` tests. Verify the actual workflow and logs; green status alone does not establish coverage. A separate `msrv` job runs `cargo check` on the floor version from the [Minimum supported toolchain](#msrv) section, so raising a dependency floor fails that job rather than the documentation first. A separate macOS job installs the Desktop package from `apps/desktop/pnpm-lock.yaml` with `--frozen-lockfile`, runs `pnpm build` and `pnpm test`, builds the `.app` bundle, and verifies localization declarations, signatures, and managed Server resources. It does not build the Browser extension or produce signed and notarized release artifacts.

如需排查 Server 回归，可以先在仓库根目录运行：

To investigate Server regressions, run from the repository root:

```bash
cargo test --locked -p nexum-server
cargo test --locked -p nexum-server --test persistence -- --test-threads=1
```

后一命令用于隔离定位持久化/进程场景，不能替代完整门槛。环境或时序问题需保留完整测试集合与断言，并记录执行方式调整的原因。

The latter isolates persistence/process scenarios; it does not replace the full gate. Preserve the complete test set and assertions when resolving environment/timing issues and record the reason for execution-mode changes.

Desktop 前端改动还需从 `apps/desktop` 运行 `pnpm install --frozen-lockfile`、`pnpm build` 和 `pnpm test`。涉及原生行为或打包时，还需本指南 Desktop 节中的 `.app` 构建、包验证与原生验收。纯文档改动执行 diff、内容和链接检查，不要求本地重跑无关构建。

For Desktop frontend changes, also run `pnpm install --frozen-lockfile`, `pnpm build`, and `pnpm test` from `apps/desktop`. Native behavior or packaging changes additionally require the Desktop section's app build, bundle verification, and native acceptance. Documentation-only changes need diff, content, and link inspection without unrelated local builds.

<a id="librqbit-qualification"></a>

### librqbit 资格工具 / The librqbit qualification harness

`qualification/librqbit-wrapper` 是 B1 的资格工具，不是产品代码。它自带 `[workspace]` 与 `Cargo.lock`，且不在根 `members` 中，因此上面的完整门槛看不到它，它也不会弄坏那些门槛。代价是产品门槛不会替它跑，所以 CI 有专门的 `librqbit qualification` job。改动该目录时从该目录单独运行：

`qualification/librqbit-wrapper` holds the B1 qualification harness. It is not product code. It carries its own `[workspace]` and `Cargo.lock` and is absent from the root `members`, so the complete gates above cannot see it and it cannot break them. The cost is that the product gates will not run it either, so CI has a dedicated `librqbit qualification` job. When changing that directory, run these from inside it:

```bash
cd qualification/librqbit-wrapper
cargo +1.89.0 fmt --all -- --check
cargo +1.89.0 check --locked --all-targets
cargo +1.89.0 test --locked -- --test-threads=1
cargo +1.89.0 clippy --locked --all-targets -- -D warnings
```

CI 的 `librqbit qualification` job 在下限工具链 1.89.0 上执行同样四步（`--test-threads=1`，与产品门槛一致），仅在 `qualification/librqbit-wrapper/**` 改动时运行——该目录是工具自解析、自锁定的，目录外没有东西能影响它。选 1.89 而非 stable 是因为依赖解析才是脆弱处：`leaky-bucket` 落在 1.89 兼容版本上全靠声明 `rust-version = "1.89"` 加 resolver 3。job 沿用 fail-open 写法，跑在 Ubuntu 池上，工具不需要系统依赖。

The CI `librqbit qualification` job runs the same four steps on the 1.89.0 floor toolchain with `--test-threads=1`, matching the product gates, and only when `qualification/librqbit-wrapper/**` changes — that directory self-resolves and self-locks, so nothing outside it can affect the harness. 1.89 rather than stable is chosen because dependency resolution is the fragile part: `leaky-bucket` landing on a 1.89-compatible version depends entirely on declaring `rust-version = "1.89"` under resolver 3. The job is fail-open and runs on the Ubuntu pool, since the harness needs no system packages.

测试在 loopback 上跑真实 BT 传输（seeder 经 `initial_peers` 直连，组播与 DHT 关闭），不需要网络、tracker 或外部 fixture，整轮约四秒。结果、Linux 验证缺口与其余已知缺口记录在 [RFC 0005](RFC/0005-librqbit-qualification.md)。

The tests run real BT transfers over loopback (the seeder is reached directly via `initial_peers`, with multicast and DHT disabled), needing no network, tracker or external fixture; a full run takes about four seconds. Results, the Linux verification gap and other known gaps are recorded in [RFC 0005](RFC/0005-librqbit-qualification.md).

<a id="third-party-licences"></a>

### 第三方许可 / Third-party licences

可接受的第三方许可写在 [`licensing/about.toml`](../licensing/about.toml)，由 CI 的 `notices` job 用 `cargo-about` 消费。它是一份**上限**而不是一张愿望清单：依赖的许可表达式没法从这份列表满足时构建就失败，而不是被放行到 bundle 里。列表里的每一项都是实测出来的——从空列表开始，让每次生成失败自己指出真正需要的那一项——所以将来某次失败意味着真事情，而不是噪音。

Accepted third-party licences live in [`licensing/about.toml`](../licensing/about.toml) and are consumed by the CI `notices` job with `cargo-about`. The list is a **ceiling**, not a wish list: when a dependency's licence expression cannot be satisfied from it, the build fails rather than the dependency being waved into a bundle. Every entry was derived empirically — starting from an empty list and letting each generation failure name the licence actually required — so a future failure means something real rather than noise.

改动 Rust 依赖后在仓库根目录重跑：

After changing Rust dependencies, re-run this from the repository root:

```bash
cargo fetch --locked
cargo-about generate --manifest-path Cargo.toml --config licensing/about.toml \
  --locked --offline --fail --format json --output-file nexum-notices.json
```

`--fail` 是关键：没有它，无法解析的许可只是警告。`cargo-about` 不在项目依赖里，需要单独安装（`cargo install cargo-about --version 0.9.3 --locked --features cli`）；CI 用的是钉住校验和的预编译二进制。另外两个容易踩的空：`cargo fetch` 不接受 `--workspace`——它本来就覆盖整个 workspace，没有包选择参数，带上这个 flag 会直接以用法错误退出；`--format json` 与位置参数模板互相顶撞——给了模板，handlebars 就赢，`--format json` 被静默忽略。

`--fail` is what makes it a gate: without it, an unresolvable licence is only a warning. `cargo-about` is not a project dependency and must be installed separately (`cargo install cargo-about --version 0.9.3 --locked --features cli`); CI uses a checksum-pinned prebuilt binary. Two easy traps: `cargo fetch` takes no `--workspace` — it already covers the whole workspace and has no package selection, so the flag aborts with a usage error rather than doing nothing; and `--format json` collides with a positional template — give a template and handlebars wins, silently ignoring `--format json`.

**门槛失败时怎么办。** 先读失败信息指向的 manifest 与许可表达式，判断这是不是一个可以接受的新许可。可以接受就往 `accepted` 里加一项，并在同一处写清为什么；**不要**为了变绿而加一个当前没有依赖需要的许可——那份列表里曾经有五项正是这样来的，包括 `LGPL-2.1-or-later`，它从来没有任何依赖需要，去掉它之后真正 LGPL-only 的依赖才会撞上这道门。每一项都按单个 licensee 解析，所以 `OR` 的分支要拆开、只需接受其中一支；带 `WITH` 的许可（如 `Apache-2.0 WITH LLVM-exception`）必须整条写出。

**When the gate fails.** Read the manifest and licence expression the failure points at, and decide whether this is a newly acceptable licence. If so, add one entry to `accepted` and say why right there. Do **not** add a licence no current dependency needs just to go green — five such entries had accumulated in this list, `LGPL-2.1-or-later` among them, none required by anything; dropping it is what makes a genuinely LGPL-only dependency hit the gate. Each entry parses as a single licensee, so OR branches are split and only one needs accepting, and a `WITH` licence such as `Apache-2.0 WITH LLVM-exception` must be written whole.

**这道门不管 bundle。** 它关的是许可清单。Desktop App 目前仍然不携带任何第三方许可文件：`apps/desktop/src-tauri/resources/` 是空的，而 `tauri.conf.json` 把它映射进了 bundle。把生成的报告放进包里、并在 `scripts/verify-desktop-bundle.mjs` 里加检查，属于 M3 分发工作，还没有做；许可文本完整度也还有缺口（macOS 产品图里 91 个 crate 用的是通用默认文本而不是各自包内的文件）。复核过程与全部实测数字见 [RFC 0005 的第三方许可复核一节](RFC/0005-librqbit-qualification.md#第三方许可复核--third-party-licence-review)。

**This gate does not cover the bundle.** It polices the licence list. The Desktop app still ships no third-party licence files: `apps/desktop/src-tauri/resources/` is empty even though `tauri.conf.json` maps it into the bundle. Putting a generated report into the package and checking for it in `scripts/verify-desktop-bundle.mjs` belongs to the M3 distribution work and has not been done; licence-text completeness also has a gap (91 crates in the macOS product graph are served by the generic default text rather than a file from their own package). The review itself, with all measured figures, is in the third-party licence review section of [RFC 0005](RFC/0005-librqbit-qualification.md#第三方许可复核--third-party-licence-review).

<a id="checking-ci-after-merge"></a>
<a id="合并后的-ci-核对"></a>

## 合并后的 CI 核对 / Checking CI After Merge

完整规则见[贡献指南](../CONTRIBUTING.md#合并前与合并后都要检查-ci)。使用 GitHub CLI 时，在仓库根目录查询 PR 的真实合并提交：

See the [Contribution Workflow](../CONTRIBUTING.md#verify-ci-before-and-after-merging) for the full rules. With GitHub CLI, query the actual merged commit from the repository root:

```bash
gh pr view PR_NUMBER --json state,headRefOid,baseRefName,mergeCommit,url
```

确认 `state` 为 `MERGED`、base 为 `main`，将 `mergeCommit.oid` 赋给任务变量；不要用源分支 head 代替 squash/rebase 后的 SHA：

Confirm `state` is `MERGED` and base is `main`. Put `mergeCommit.oid` in a task-specific variable; do not substitute the source head for a squash/rebase result:

```bash
task_merge_sha='ACTUAL_MERGED_SHA'
gh run list --workflow CI --branch main --event push --commit "$task_merge_sha" --json databaseId,headSha,status,conclusion,url
gh run view RUN_ID --json headSha,event,status,conclusion,jobs,url
```

核对 SHA、触发事件及必需 job 的实际结论。没有找到运行或仍在等待时，保持“已合并，等待主分支验收”；成功后在 PR/交接记录补充 run 链接。`main` 又更新时，还需验证最新 head。合并后失败的处理见贡献指南，不能用合并前或旧提交的成功替代。

Verify the SHA, event, and actual required-job conclusions. If a run is missing or pending, keep the status “merged, awaiting main acceptance.” Record the successful run link in the PR/handoff. Also verify the latest head if `main` advances. Follow the contribution guide for failures; pre-merge or older successes cannot replace this check.

<a id="server-and-cli"></a>
<a id="server-与-cli"></a>

## Server 与 CLI / Server and CLI

在一个终端启动本地 Server：

Start the local server in one terminal:

```bash
cargo run -p nexum-server -- --port 39100
```

默认绑定 `127.0.0.1:39100`，通过 TCP 提供以换行符分隔的 JSON-RPC 2.0 服务，并提供每个连接一个请求的 HTTP `POST /jsonrpc`；通过校验的浏览器扩展 Origin 会收到 CORS 头。在另一个终端运行 CLI：

It binds to `127.0.0.1:39100` by default and serves newline-delimited JSON-RPC 2.0 over TCP plus one-request HTTP `POST /jsonrpc` calls. Validated browser-extension origins receive CORS headers. Run the CLI in another terminal:

```bash
cargo run -p nexum-cli -- task list
cargo run -p nexum-cli -- task create task-1 https://example.com/ ./example.html
cargo run -p nexum-cli -- task queue task-1
```

编译出的可执行文件分别名为 `nexum-server` 和 `nexum-cli`。使用 `cargo run -p nexum-server -- --help` 和 `cargo run -p nexum-cli -- --help` 查看当前参数与命令。CLI 默认连接 `127.0.0.1:39100`；如需覆盖地址，将 `--server ADDR` 放在 `task`、`server` 或 `torrent` 前面。

The built binaries are named `nexum-server` and `nexum-cli`. Use `cargo run -p nexum-server -- --help` and `cargo run -p nexum-cli -- --help` for current flags and commands. The CLI defaults to `127.0.0.1:39100`; put `--server ADDR` before `task`, `server` or `torrent` to override it.

Server 将任务元数据和进度保存到 `--data-dir` 下的 `nexum.sqlite`（默认 `./data`，相对于 Server 工作目录）。启动时会按需创建目录，并在退出前一直持有同目录下 `nexum.lock` 的锁，因此同一数据目录只能由一个 Server 使用。Server 在监听前打开数据库并恢复任务；目录、锁、数据库或恢复失败会阻止启动。显式传入的 `--config` 文件无法读取时也会阻止启动。重启后，原先下载中、暂停或重试中的任务会在内存和 SQLite 中变为排队状态。恢复完成并开始监听后，符合条件的排队 HTTP/HTTPS 任务会自动派发；不支持的来源或受阻的目标会继续排队。`--max-connections` 限制活动 TCP 连接处理器；超过上限的连接会在请求处理前立即关闭。认证默认关闭。要强制认证，需同时设置 `require_auth=true`、`auth_scheme=Bearer|ApiKey` 和非空 `auth_token`；`server.auth` 只返回当前 scheme，不返回 secret。认证配置不完整或不受支持时会阻止启动。
要启用 Server TLS 监听器，请在 key-value 配置中同时设置 `tls_cert_path` 与 `tls_key_path`，或传入 `--tls-cert-path PATH --tls-key-path PATH`。Server 会在监听器接受连接前加载 PEM 证书和私钥。TLS 使用同一流承载 TCP JSON-RPC、`events.subscribe` 和 HTTP `/jsonrpc`；握手失败会关闭连接，绝不会降级到明文。CLI 和 Desktop 使用 `--server tls://host:port` 或保存的 `tls://host:port` 地址选择 TLS，加载平台根证书（也支持 `rustls-native-certs` 提供的 `SSL_CERT_FILE`/`SSL_CERT_DIR` 来源），校验 Server 名称，并且只在握手验证成功后发送凭据；Browser Extension 将 `tls://host:port` 映射到 `https://host:port/jsonrpc`，使用浏览器正常的信任库，TLS 请求失败时不会改用 HTTP 重试。

The server stores task metadata and progress in `nexum.sqlite` under `--data-dir` (default `./data`, relative to the server's working directory). It creates the directory if needed and holds a lock on `nexum.lock` there until exit, so only one server can use that directory. It opens the database and recovers tasks before listening; directory, lock, database, or recovery errors stop startup. An explicitly supplied `--config` file that cannot be read also stops startup. On restart, previously downloading, paused, or retrying tasks become queued in memory and in SQLite. Once recovery and listening complete, eligible queued HTTP/HTTPS tasks are dispatched automatically; unsupported sources and blocked destinations remain queued. `--max-connections` limits active TCP connection handlers; a connection over the limit is accepted by the OS and immediately closed before request processing. Authentication is disabled by default. Set `require_auth=true` together with `auth_scheme=Bearer|ApiKey` and a non-empty `auth_token` to require credentials; `server.auth` reports the active scheme without the secret. An incomplete or unsupported credential configuration stops startup.
To enable the Server TLS listener, set both `tls_cert_path` and `tls_key_path` in the key-value config or pass `--tls-cert-path PATH --tls-key-path PATH`. The PEM certificate and private key are loaded before the listener accepts connections. TLS carries TCP JSON-RPC, `events.subscribe`, and HTTP `/jsonrpc` over the same stream; a TLS handshake failure closes the connection and never downgrades to plaintext. The CLI and Desktop select TLS with `--server tls://host:port` or the saved `tls://host:port` address, load the platform root store (or the `SSL_CERT_FILE`/`SSL_CERT_DIR` sources supported by `rustls-native-certs`), validate the server name, and send credentials only after a verified handshake. The Browser extension maps `tls://host:port` to `https://host:port/jsonrpc` and uses the browser's normal trust store; it does not retry failed TLS requests over HTTP.

`task queue` 会持久化任务并触发 Server 派发器，持续领取符合条件的排队 HTTP/HTTPS 任务，直到达到 Scheduler 并发上限或目标路径规则不允许继续领取。`task start` 仍是手动 kick，领取一个任务并启动 Worker 后返回任务 ID，再调用同一派发器填充其他槽位。所有 HTTP/HTTPS Worker 都使用单连接 `HttpTransferSession`，不预先探测 Range 或自动分段，也不根据 URL 地址选择测试专用路径。session 从实际传输字节计算进度、速率和可信长度下的 ETA；Server 在新增至少 1 MiB 或经过 250 ms 时持久化中间快照，并通过一次 repository update 同时保存最终进度和 `Completed`。Scheduler 带宽上限下发到 Worker，活跃任务数变化时重新计算。传输异步完成，可用 `task list` 或 `task get ID` 查询。

`task queue` persists a task and triggers the Server dispatcher, which claims eligible queued HTTP/HTTPS tasks until scheduler concurrency or destination rules prevent another claim. `task start` remains a manual kick: it returns the task ID after launching one worker, then invokes the same dispatcher to fill other slots. Every HTTP/HTTPS worker uses a single-connection `HttpTransferSession`, without a preliminary Range probe, automatic segments, or a URL-based test-only path. The session calculates progress, speed, and ETA for trustworthy lengths from actual transfer bytes. The Server persists intermediate snapshots after 1 MiB or 250 ms, then saves final progress and `Completed` together in one repository update. Scheduler bandwidth caps are passed to workers and recalculated as the active-task count changes. Completion is asynchronous; query it with `task list` or `task get ID`.

Server 拒绝数据目录内的目标、符号链接目标及与活动传输重叠的目标。单连接 session 写入隐藏稳定部分文件，并原子维护包含来源、目标、校验器和预期长度的 JSON sidecar；完整响应先生成私有完成凭证，再不覆盖地发布目标文件。启动检查有界凭证元数据，Ready 后由占用调度／目标槽位的 Worker 按凭证校验已发布文件或重新发布完整暂存文件，并原子保存最终状态；无法安全对账的凭证保留可见失败，不进入普通网络重试。普通传输失败保留已有目标和可恢复的部分数据，将具体错误写入任务视图的 `error`；默认最多重试三次，新一轮领取清除旧错误。

The Server rejects destinations inside its data directory, symbolic-link destinations, and overlapping active destinations. The single-connection session writes a stable hidden partial and atomically maintains a JSON sidecar containing the source, destination, validator, and expected length. A complete response receives a private completion receipt before no-clobber publication. Startup inspects bounded receipt metadata; after Ready, workers reserve scheduler/destination slots, verify published files or republish complete staging bytes from receipts, and persist final state atomically. A receipt that cannot reconcile safely produces a visible failure without ordinary network retries. Normal transfer failures preserve existing destinations and recoverable partial bytes, and retain the specific cause in the task view's `error` field. The default retry budget is three; a new claim clears the prior error.

下载目的地受 Server 侧目录收口约束([ADR 0009](decisions/0009-download-directory-confinement.md)):允许目录列表来自 `allowed_save_dirs` 配置键或 `NEXUM_ALLOWED_SAVE_DIRS` 环境变量(类 Unix 系统以 `:` 分隔、Windows 以 `;` 分隔;配置键存在时以配置键为准;仅含分隔符的值(如 `:`)解析为空列表,即显式关闭状态,与未设置(未配置)不同)。启动时每个条目必须存在且为目录,否则 Server 拒绝启动并给出可操作的诊断。三种生效状态:未配置 → 启动警告并把下载收口到受管默认下载目录;显式空列表 → 拒绝一切数据目录之外的创建与领取;非空 → 仅允许列表内的目录(canonicalize 后以 `starts_with` 判定包含)。受管默认下载目录来自 `download_dir` 配置键或 `NEXUM_DOWNLOAD_DIR` 环境变量,缺省为 `$HOME/Downloads`;启动时缺失或不可写会显著警告,此后需要默认目录的创建以静态错误拒绝,绝不静默回退。数据目录排除独立于允许列表,始终生效。`task.create` 的目的地可以是绝对路径或裸文件名:裸文件名(单个普通组件、无父目录)在受管默认目录内解析,按 Wave 1 文件名规则校验并以与 Desktop 一致的 ` (n)` 后缀做不覆盖命名;绝对路径仍在创建时校验包含性。拒绝一律返回静态错误消息,不反射提交值;`TaskView.destination` 返回解析后的绝对路径。全新领取时复检作为纵深防御;跨重启收紧配置后,受影响的任务在领取时以静态错误失败,保持可检查,绝不自动删除。FTP(`task.create_transfer`)共享该收口:任务安装排队时校验目的地,分发与恢复运行经同一 claim 复检;恢复安装本身按决策 5 豁免,不重新校验。

Download destinations are subject to Server-side directory confinement ([ADR 0009](decisions/0009-download-directory-confinement.md)): the allow list comes from the `allowed_save_dirs` config key or the `NEXUM_ALLOWED_SAVE_DIRS` environment variable (`:`-separated on Unix-like systems, `;` on Windows; the config key wins when present; a value containing only separators parses to the empty list, the explicitly closed state distinct from unset). Every entry must exist and be a directory at startup, otherwise the Server refuses to start with an actionable diagnostic. Three effective states: unconfigured warns at startup and confines downloads to the managed default download directory; an explicit empty list refuses every create and claim outside the data directory; a non-empty list allows only its directories, checked with `starts_with` after canonicalization. The managed default download directory comes from the `download_dir` config key or the `NEXUM_DOWNLOAD_DIR` environment variable and defaults to `$HOME/Downloads`; when it is missing or unwritable at startup the Server warns loudly and refuses creates that need it with a static error, never falling back silently. The data-directory exclusion is independent of the allow list and always applies. `task.create` destinations may be absolute paths or bare file names: a bare name (one normal component, no parent) resolves inside the managed default directory, passes Wave 1 filename rules, and receives Desktop-parity no-clobber ` (n)` naming; absolute paths are still validated for containment at create time. Refusals are static error messages that never reflect submitted values; `TaskView.destination` reports the resolved absolute path. Fresh claims re-check confinement as defense in depth; a config tightened across restarts makes affected tasks fail at claim with static errors while remaining inspectable, never auto-deleted. FTP (`task.create_transfer`) shares the confinement: the destination is validated when the attempt is installed for queueing and re-checked through the same claim on dispatch and resume, while the recovered install itself stays exempt under decision 5.

活跃 HTTP 传输支持协作式暂停、同进程恢复及删除取消。响应体读取以 1 秒无数据窗口检查控制请求，连续 8 次无数据才判为停滞；暂停时保留部分文件和响应。`task remove` 最多等待 Worker 退出 10 秒，超时返回错误；已有目标文件保持不变。重启续传只复用来源、目标、校验器和预期长度匹配的部分文件，并校验服务端 `206 Partial Content` 的范围和响应长度；进度包含已保存偏移，表示整个文件。`200`、校验器缺失／变化或不合法的范围使单连接路径丢弃旧部分响应并从零开始。没有校验器的未完成响应不能跨重启续传；已证明完整的字节仍可通过凭证本地对账。Magnet 和本地文件来源仍无传输 Engine。

Active HTTP transfers support cooperative pause, same-process resume, and cancellation through removal. Response-body reads check controls at one-second no-data windows and fail as stalled after eight consecutive empty windows; pause retains the partial file and response. `task remove` waits up to 10 seconds for the worker and returns an error on timeout, preserving an existing destination. Restart resume reuses partials only when the source, destination, validator, and expected length match, and validates the Server's `206 Partial Content` range and response length. Progress includes the saved offset and represents the whole file. A `200`, missing/changed validator, or invalid range discards stale partial bytes and restarts the single-connection path from zero. Incomplete responses without validators cannot resume across restart; proven-complete bytes can still reconcile locally through receipts. Magnet and local-file sources have no transfer engine yet.

<a id="managed-server-protocol-tests"></a>
<a id="托管-server-协议测试"></a>

### 托管 Server 协议测试 / Managed Server protocol tests

`--managed` 是 App 子进程的私有启动入口，要求绝对数据目录和 stdin 启动帧，不能通过 `--auth-token` 或外部配置文件提供密钥。Desktop 已通过拥有句柄的子进程管理者调用此入口；令牌只由后端持有。控制帧、就绪响应、启动等待和退出边界见 [ADR 0006](decisions/0006-managed-macos-server.md#首个实现切片server-托管启动协议)。运行隔离的协议与进程测试：

`--managed` is a private App-child entry point requiring an absolute data directory and a startup frame on stdin. Neither `--auth-token` nor an external configuration file can supply its secret. The Desktop now calls it through the owned-child supervisor; its token remains backend-only. See [ADR 0006](decisions/0006-managed-macos-server.md#first-implementation-slice-managed-server-bootstrap) for control frames, readiness, startup waiting, and exit boundaries. Run the isolated protocol and process tests:

```bash
cargo test --locked -p nexum-protocol managed::tests
cargo test --locked -p nexum-server --test managed
cargo test --locked -p nexum-desktop --lib managed_server::tests
```

进程测试自动创建并清理临时数据和下载目录，不需要停止现有的开发 Server。

The process tests create and clean their own temporary data/download directories without stopping an existing development Server.

新 Desktop 请求控制版本 2 的 `start_tls`，使用从拥有句柄的管道取得的临时证书固定 TLS 1.3 RPC／事件连接。版本 1 原始帧继续由进程测试覆盖。`managed_tls::tests` 验证完整 DER 固定及 WebPKI 名称／时间检查，Desktop 测试还覆盖错误 pin、明文替代端点和重启旧路由。Supervisor 测试以独立临时 Cargo target 离线构建 TLS fixture，沿用仓库锁文件中的依赖版本。原生验收仍使用实际 `.app`。

New Desktop requests control-version-2 `start_tls`, pinning TLS 1.3 RPC/event connections with the ephemeral certificate received through its owned pipe. Process tests retain raw version-1 coverage. `managed_tls::tests` verify exact DER pinning and WebPKI name/time checks, while Desktop tests cover wrong pins, plaintext replacements and stale routes after restart. Supervisor tests build a TLS fixture offline in a private temporary Cargo target using repository-locked dependency versions. Native acceptance still uses the actual `.app`.

TLS 握手通过绝对 I/O 期限驱动，只有 `is_handshaking()` 为 false 才允许加载凭据。部分 TLS 记录或持续小片段不能重置预算。托管 Ready 等待和健康探测共用 6 秒启动预算，探测最多使用其中剩余的 1500 ms，直到完整响应前保留期限和模式切换取消检查。正常 RPC／事件在握手后恢复既有 socket timeout 行为。

TLS handshakes use absolute I/O deadlines and permit credential loading only after `is_handshaking()` becomes false. Partial TLS records and continuous fragments cannot reset the budget. Managed Ready and health probing share the six-second startup budget, with the probe limited to at most the remaining 1500 ms. Deadline/mode-cancellation checks remain active until the complete response. Normal RPC/event connections restore existing socket-timeout behavior after the handshake.

2026-11-12 在默认并行 managed 测试中复现控制管道写端被兄弟进程继承，使 EOF 延迟。采样确认 Server 仍在监听／读取 stdin，尚未进入 Inspector shutdown。macOS 使用的固定 [Rust 1.98.1 管道实现](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/library/std/src/sys/pipe/unix.rs) 先建 pipe 再设置 CLOEXEC。测试 fixture 因此对 Server 的创建／exec 和短暂的 `/bin/ps.output()` 使用同一锁，创建后各进程及测试继续并发。新增 32 对并发启动场景保留原有 3 秒退出断言，并确认另一未初始化子进程仍活着时 EOF 已独立生效。

On 2026-11-12, default-parallel managed tests reproduce a sibling inheriting a control-pipe writer and delaying EOF. Sampling shows the Server still listening/reading stdin, before Inspector shutdown. The pinned [Rust 1.98.1 pipe implementation](https://github.com/rust-lang/rust/blob/48a229ceaefd4985c50990b14116b6d856af0985/library/std/src/sys/pipe/unix.rs) creates pipes before setting CLOEXEC on macOS. The test fixture now shares a lock across Server creation/exec and its short `/bin/ps.output()` call. Processes/tests remain concurrent after creation. A new 32-pair concurrent-launch scenario retains the existing three-second exit assertion and proves independent EOF while the other uninitialized child remains alive.

### FTP 来源元数据与凭据 / FTP origin metadata and credentials

Keychain 原子新增同时把 SQLite 已持久化的 `operation_id` 保存为 `kSecAttrGeneric` 二进制所有权标记。读取和删除在同一个 provider 查询中匹配精确引用及该标记。相同 service／account 的不同 owner 新增仍返回冲突。失败新增后的 pending 丢弃即使失败或中断，恢复也只会清理该操作实际拥有的项目。

Keychain adds atomically store the already-durable SQLite `operation_id` as a binary `kSecAttrGeneric` ownership marker. Reads and deletion match both the exact reference and marker in one provider query. A different owner adding the same service/account still receives a duplicate conflict. If discarding pending after a failed add fails or is interrupted, recovery cleans only an item owned by that operation.

F1 提供 `task.create_transfer` v1 元数据创建。CLI 从 stdin 接收最多 1 MiB 的 JSON，先验证输入和 Server 能力，再提交类型化请求。匿名请求可以使用明文连接。密码请求必须选择 `tls://host:port`，通过证书链和名称验证后才发送。客户端先拒绝原始 URL 中的查询、片段、反斜杠及控制字符，再拆分 userinfo。凭据中的保留字符须使用百分号编码。Server 输入须为无 userinfo 的 URL。`path_mode` 默认 `login_relative`，显式 `absolute` 绑定根路径。旧 `%2F` 根路径缩写返回提示，要求移除 `%2F` 并使用 `path_mode=absolute`。当前安全模式为 `plain`，`ftps://` 和 `required_explicit_tls` 在任何存储副作用前返回不可用。

F1 provides `task.create_transfer` v1 metadata creation. The CLI reads at most 1 MiB of JSON from stdin, validates input and Server capabilities, then submits the typed request. Anonymous input permits plaintext. Password input requires `tls://host:port` with verified certificate chain and server name before transmission. Client ingestion rejects raw query and fragment delimiters, backslashes and control characters before splitting userinfo. Percent-encode reserved characters in credentials. Server input requires a URL without userinfo. Default `login_relative` and explicit `absolute` bind path semantics. The legacy `%2F` root shorthand returns guidance to remove `%2F` and use `path_mode=absolute`. The current security mode is `plain`. Both `ftps://` and `required_explicit_tls` return unavailable before storage effects.

```bash
printf '%s\n' '{"version":1,"id":"ftp-metadata","destination":"./a.bin","source":{"kind":"ftp","source_url":"ftp://example.com/pub/a.bin","security":"plain","authentication":{"kind":"anonymous"}}}' | cargo run --locked -p nexum-cli -- task create-transfer
```

macOS Server 将用户名／密码保存到独立 Keychain 服务 `com.nexum.server.origin-credentials.v1`。本地、非同步项目的 account 绑定随机数据实例、origin、随机 credential ID 和 revision 1。新增禁止覆盖，所有操作禁止交互提示。SQLite schema 7 保存无秘密的来源关联、凭据引用、检查点和临时文件定位记录。同 ID 相同请求幂等，改变密码、认证、来源或目标返回冲突。provider 缺失、锁定或拒绝访问返回固定可操作错误。其他平台仍支持匿名元数据和 HTTP 功能，持久认证能力报告为 false。

The macOS Server stores usernames/passwords in the separate Keychain service `com.nexum.server.origin-credentials.v1`. Accounts for local, nonsynchronized items bind random data instance, origin, random credential ID and revision 1. Adds prevent replacement and all operations disable interactive prompts. SQLite schema 7 stores secret-free origin associations, credential references, bounded checkpoints and staging locators. Identical ID/input retries are idempotent. Changed passwords, authentication, source or destination conflict. Missing, locked or denied providers return static actionable errors. Other platforms support anonymous metadata and HTTP, with durable authenticated capability false.

创建先保留 pending，再新增 provider 项，最后原子创建任务及激活关联。激活失败通过持久 tombstone 补偿。删除任务与保存 tombstone 在同一事务，提交后清理 Keychain。失败证据在重启后的 Ready 后 Worker 继续处理。provider 操作均在 Core 锁外。get/list 校验关联后公开规范 FTP 来源，typed 删除独立于 HTTP 完成凭证。`server.capabilities` 报告 `create_transfer.versions:[1]`、`ftp.metadata_create:true`、`ftp.durable_credentials`；`ftp.transfer` 仅在注册表中存在 FTP typed transfer factory 时为 true。macOS 默认注册该 factory，其他平台保持 false。创建后的 FTP 任务仍为 `Created`，由 `task.queue` 触发调度；不支持平台的 queue 请求明确返回 unavailable。

Creation reserves pending, adds the provider item, then atomically creates the task and activates its association. Activation failure compensates through durable tombstones. Task deletion and tombstone creation share a transaction, followed by Keychain cleanup. After restart, post-Ready workers process retained cleanup evidence. Provider calls run outside Core. Get/list validate associations before projecting canonical FTP sources. Typed deletion operates independently of HTTP receipts. `server.capabilities` reports `create_transfer.versions:[1]`, `ftp.metadata_create:true` and `ftp.durable_credentials`; `ftp.transfer` is true only when the registry contains the typed FTP transfer factory. macOS registers that factory by default, while other platforms keep it false. Created FTP tasks remain `Created` until `task.queue` triggers scheduling; unsupported-platform queue requests return an explicit unavailable error.

`ftp.durable_credentials` 仅在当前 RPC 连接已完成 TLS 握手且 Server 提供 macOS Keychain 持久化时返回 true。旧托管 v1 及独立 Server 的明文 TCP／HTTP 连接均报告 false，继续声明匿名 FTP 元数据创建和种子检查能力。

`ftp.durable_credentials` is true only after the current RPC connection completes a TLS handshake and the Server provides macOS Keychain persistence. Legacy managed v1 and standalone plaintext TCP/HTTP report false while continuing to advertise anonymous FTP metadata creation and torrent inspection.

macOS 开发验收可向 Server 传入 `--ftp-transfer-preview`，独立 Server 也可在配置文件中设置 `ftp_transfer_preview = true`。使用目标文件的绝对路径，父目录须已存在且位于 Server 数据目录之外。用 `task create-transfer` 从标准输入创建任务，再用 `task queue <id>` 排队。`task get <id>` 显示整文件进度和最终状态。携带凭据时 CLI 要求验证 RPC TLS 证书，并在提交前提示下载时 **Server 会以明文向 FTP 源站发送用户名和密码**。

For macOS development acceptance, start Server with `--ftp-transfer-preview`. Standalone Server also accepts `ftp_transfer_preview = true` in its configuration file. Supply an absolute destination in an existing directory outside the Server data directory. Read the request from stdin with `task create-transfer`, then enqueue it with `task queue <id>`. Inspect whole-file progress and the terminal state with `task get <id>`. For credentials, CLI requires verified RPC TLS and warns before submission that **Server sends the username and password to the FTP origin unencrypted during download**.

### 种子内容检查 / Torrent-content inspection

CLI 先读取本地普通种子内容并上传，Server 不读取客户端路径。`inspect` 等待解析并打印 v1 infohash、原始内容 SHA256、文件清单及 padding 标记；`inspect-begin` 立即返回临时 ID，随后可查询或取消。检查不会创建任务、输出文件或联系 tracker／peer；HTTP 下载的 `.torrent` 文件仍是普通下载。客户端先核对 `server.capabilities.torrent_inspect`，不向旧 Server 回退创建占位任务。

The CLI reads local metainfo and uploads its contents; the Server never reads a client path. `inspect` waits and prints v1 infohash, raw-content SHA256, file entries and padding flags. `inspect-begin` returns a temporary ID for status/cancellation. Inspection creates no task/output and contacts no tracker/peer; HTTP `.torrent` downloads remain ordinary downloads. Clients check the capability first without falling back to legacy placeholder creation.

```bash
cargo run -p nexum-cli -- server capabilities
cargo run -p nexum-cli -- torrent inspect ./example.torrent
cargo run -p nexum-cli -- torrent inspect-begin ./example.torrent
cargo run -p nexum-cli -- torrent inspect-status INSPECTION_ID
cargo run -p nexum-cli -- torrent inspect-cancel INSPECTION_ID
```

支持最多 512 KiB 的离线 v1 metainfo，以及下面明确限定的单节点 Magnet 元数据检查；不开始 BT 下载。每 Server 最多 2 个检查 Worker、16 个存活记录，解析预算 5 秒、结果 10 分钟过期，Server 重启后旧 ID 无效。取消及后台过期清理等待 Worker 真正退出。失败响应不含原始 metainfo／tracker passkey。CLI 上传要求连接后的实际 peer 为回环地址或已验证 TLS，匿名连接也受此限制；本地明文仍有同 UID 替代 listener 的局限，不等于 FTP 来源密码所需的托管 TLS 身份证明。完整协议及后续范围见 [RFC 0005](RFC/0005-bt-storage-and-recovery.md)。

Accept offline v1 metainfo up to 512 KiB and the explicitly bounded single-peer Magnet inspection below, without BT payload transfers. Each Server permits two inspection workers and 16 live records, with a five-second parse budget and ten-minute expiry; restart invalidates old IDs. Cancellation/background expiry wait for actual worker exit. Errors omit raw metainfo/tracker passkeys. Even anonymous CLI uploads require an actual loopback peer or verified TLS. Local plaintext retains the same-UID replacement-listener limitation and does not establish the managed TLS identity required for FTP origin passwords. See RFC 0005 for the complete contract and later scope.

磁力链接可用 `torrent inspect-magnet --stdin IP:PORT` 或 `inspect-magnet-begin --stdin IP:PORT` 从一个明确指定的节点检查。stdin 仅含原始 URI（不追加换行），最多 8 KiB；IPv6 地址使用 `[::1]:PORT`。客户端检查 `magnet_peer` 能力，等待 metadata／parsing 阶段；Server 总期限 60 秒，取消、过期和关闭等待节点连接真正退出。URI 中的 Tracker／peer 参数不会授权其他连接，暂不自动发现节点或创建 BT 下载任务。返回的 `metainfo_sha256` 对应收到的原始 info 字典的构造封装，不能当作原始 `.torrent` 的摘要。具体边界和验收记录见 [RFC 0005](RFC/0005-bt-storage-and-recovery.md#bounded-magnet-peer-inspection) 及实现 PR。

Use `torrent inspect-magnet --stdin IP:PORT` or `inspect-magnet-begin --stdin IP:PORT` to inspect Magnet metadata from one explicitly supplied peer. Stdin contains only the raw URI (without an appended newline), at most 8 KiB; use `[::1]:PORT` for IPv6. The client requires `magnet_peer` capability and waits through metadata/parsing. The Server imposes a 60-second total deadline and joins the actual peer connection on cancellation, expiry and shutdown. URI tracker/peer parameters grant no other connections; automatic discovery and BT task creation remain unavailable. Returned `metainfo_sha256` binds the constructed envelope of the original received info dictionary, not an original `.torrent` file. See [RFC 0005](RFC/0005-bt-storage-and-recovery.md#bounded-magnet-peer-inspection) and the implementation PR for boundaries and acceptance evidence.

路径预检仅按固定的 Unicode 16 完整折叠表和 Unicode 18 NFD 表检查已覆盖的别名；较新字符的折叠可能漏检。它不替代目标文件系统验证；[RFC 0005](RFC/0005-bt-storage-and-recovery.md) 记录了只读切片接受此 P2 的原因与 B2 接线前门槛。

Path prechecks use pinned Unicode 16 full-folding and Unicode 18 NFD tables; newer folding aliases may be missed. They do not replace target-filesystem validation. RFC 0005 records the read-only slice's accepted P2 and the gate before B2 storage wiring.

<a id="authentication"></a>
<a id="认证"></a>

## 认证 / Authentication

Server 接受 `Bearer` 和 `ApiKey` 凭据。通过 `--config` 传入的 key-value 文件配置认证：

The server accepts `Bearer` and `ApiKey` credentials. Configure authentication in a key-value file passed with `--config`:

```ini
require_auth=true
auth_scheme=ApiKey
auth_token=replace-with-a-secret
```

也可以用命令行参数覆盖：

The same values can be supplied as command-line overrides:

```bash
cargo run -p nexum-server -- \
  --require-auth true \
  --auth-scheme ApiKey \
  --auth-token replace-with-a-secret
```

`require_auth=true` 要求受支持的 scheme 和非空 token；缺少任一字段、token 为空或 scheme 不受支持都会导致启动失败。启用后，Server 会在分发每个 RPC 前以及接受 `events.subscribe` 前校验请求凭据。scheme 和 secret 必须同时匹配。缺少或无效凭据会返回 JSON-RPC 错误 `-32001`，消息为 `authentication required`。`server.auth` 只返回已配置的 scheme，Server 日志和 Debug 输出会隐藏 token。

`require_auth=true` requires a supported scheme and non-empty token; a missing pair, empty token, or unsupported scheme makes startup fail. When enabled, the server checks the request credential before dispatching every RPC and before accepting `events.subscribe`. Both the scheme and secret must match. Missing or invalid credentials return JSON-RPC error `-32001` with message `authentication required`. `server.auth` returns only the configured scheme, and server logs and debug output redact the token.

CLI 会在保存默认 Server 地址的同一配置目录中以明文保存凭据。使用以下命令设置或清除：

The CLI stores its credential as plain text in the same config directory as the default server address. Set or clear it with:

```bash
cargo run -p nexum-cli -- auth set ApiKey replace-with-a-secret
cargo run -p nexum-cli -- auth clear
```

`auth set` 只接受 `Bearer` 或 `ApiKey`，并拒绝空 token。`auth clear` 会将 CLI 配置中的两个凭据字段值清空。CLI 可在已验证的 `tls://` 连接上附加已保存凭据；对于不带 scheme 的明文地址，CLI 会先确认实际 peer 为回环地址，否则拒绝发送凭据。在 macOS 上，先到 Desktop 通用设置选择外部模式并保存回环或 `tls://` Server 地址，再在“通用”中选择 `Bearer` 或 `ApiKey`、输入匹配的 secret 并保存。Tauri 后端按包含传输身份的账户将 scheme 与 secret 保存到 Keychain，为普通 RPC 和 `events.subscribe` 附加凭据；查询 Keychain 配置状态时只把已配置的 scheme 返回给 React。保存或清除凭据会重启事件订阅并刷新 Task 快照。secret 输入框只写；清除操作会删除 Keychain 条目。明文凭据仍只允许回环地址，已校验的 TLS 凭据可以用于配置的 Server 地址。其他平台的 Desktop 可以无认证连接，但不支持保存和清除凭据。Browser Extension 仍没有凭据设置。

`auth set` accepts only `Bearer` or `ApiKey` and rejects an empty token. `auth clear` clears both credential field values in the CLI config. The CLI may attach the saved credential to a verified `tls://` connection; for a bare plaintext address it first checks that the connected peer is loopback and refuses to send credentials otherwise. On macOS, first select External under Desktop General settings and save a loopback or `tls://` Server address. Under General, select `Bearer` or `ApiKey`, enter the matching secret, and save it. The Tauri backend keeps both values in Keychain under a transport-scoped account, sends them with ordinary RPC and `events.subscribe`, and returns only the configured scheme to React when reading Keychain state. Saving or clearing the credential restarts the event subscription and refreshes the task snapshot. The secret field is write-only; clearing removes the Keychain item. Plaintext credentials remain loopback-only; verified TLS credentials may use any configured Server address. Desktop on other platforms can connect without authentication, but saving and clearing credentials are unsupported. The Browser extension still has no credential setting.

<a id="rpc-rate-limiting"></a>
<a id="rpc-限流"></a>

## RPC 限流 / RPC Rate Limiting

逐行 TCP（含 TLS）在 UTF-8／JSON 解析、认证和方法派发前，对每帧请求施加 1 MiB 字节上限，不计 LF 或 CRLF；EOF 前没有换行的最后一帧也受同一上限约束。超限返回固定的 `-32600`、`id: null` 错误后关闭，不回显内容或排空剩余输入；拒绝响应设置一秒 socket 写超时。这会拒绝以前可进入解析的超大旧方法请求。正常多帧调用及事件订阅保留原语义。HTTP 保留 16 KiB 总 header 与 1 MiB body 上限，header 也在有界读取后才解析。

Line-delimited TCP, including TLS, limits every request frame to 1 MiB of bytes before UTF-8/JSON parsing, authentication or method dispatch, excluding LF or CRLF. A final EOF-terminated frame has the same limit. Oversized input receives a fixed `-32600`, `id: null` error and connection closure, without echoing or draining input; rejection responses use a one-second socket write timeout. This rejects oversized legacy-method requests that previously reached parsing. Normal multiple-frame calls and event subscriptions retain their semantics. HTTP retains its 16 KiB total-header and 1 MiB body limits, with bounded header reads before parsing.

限流默认关闭。要启用它，在 Server 的 key-value 配置文件中同时设置持续每秒请求数与令牌桶突发容量：

Rate limiting is disabled by default. To enable it, set both the sustained requests per second and the token-bucket burst capacity in the server's key-value configuration file:

```ini
rate_limit_rps=10
rate_limit_burst=20
```

也可以使用对应的命令行参数：

The equivalent command-line flags are:

```bash
cargo run -p nexum-server -- --rate-limit-rps 10 --rate-limit-burst 20
```

两个参数必须成对提供且取有效正值；配置无效或不完整时，Server 会拒绝启动。显式传入的 `--config` 文件无法读取时也会拒绝启动。同一进程的令牌桶由逐行 TCP 和 HTTP `POST /jsonrpc` 共用，计入已解析且通过认证的请求，包括 `events.subscribe`。认证失败不消耗令牌；Server 生成的事件 heartbeat 和 HTTP `OPTIONS` 预检请求也不消耗令牌。带 `id` 的请求超额时返回 JSON-RPC 错误 `-32002`；HTTP `/jsonrpc` 仍返回状态码 `200`，错误位于 JSON 响应体中。没有 `id` 的通知会被丢弃，不返回 JSON-RPC 响应；HTTP 使用状态码 `204`。CLI 在执行命令前会先查询版本，Desktop 启动时也会连续调用多次，因此应设置足以覆盖这些调用的突发容量（示例使用 20）。

The two settings must be supplied together and have valid positive values; invalid or incomplete settings stop startup. An explicitly supplied `--config` file that cannot be read also stops startup. One process-wide token bucket is shared by parsed, authenticated requests on both line-delimited TCP and HTTP `POST /jsonrpc`, including `events.subscribe`. Authentication failures do not consume tokens. Server-generated event heartbeats and HTTP `OPTIONS` preflight requests do not consume tokens. An over-limit call with an `id` receives JSON-RPC error `-32002`; HTTP `/jsonrpc` still responds with status `200` and the error in its JSON body. A notification without an `id` is dropped without a JSON-RPC response; HTTP uses status `204`. The CLI performs a version request before its command, and the Desktop makes multiple calls at startup, so use a burst size comfortably above these client call sequences (the example uses 20).

<a id="desktop"></a>

## Desktop

在 `apps/desktop` 启动 Vite 前端：

Start the Vite frontend from `apps/desktop`:

```bash
cd apps/desktop
pnpm install --frozen-lockfile
pnpm exec tauri dev
```

Vite 使用 `1420` 端口；浏览器预览不能代替 Tauri 命令验收。从 `apps/desktop` 执行 `pnpm exec tauri dev`：Hook 会准备显式目标架构的 Server、启动 Vite，再打开原生窗口。只有在设置中选择外部模式时才需要单独启动 Server。`pnpm exec tauri build --bundles app` 会准备 Server 并构建前端，生成 `target/release/bundle/macos/Nexum.app`；添加 `--debug` 可生成 debug 包。Hook 在计算哈希前为暂存 macOS Server 签名，`build.rs` 嵌入哈希并检查架构／包版本。普通 debug Workspace 检查允许没有暂存 Server；release 构建必须有匹配资源。使用固定 CLI 和 frozen pnpm 锁文件。在仓库根目录执行 `node scripts/verify-desktop-bundle.mjs target/release/bundle/macos/Nexum.app` 检查最终包。计算哈希后不能再签嵌套 Server；分发签名须先准备最终已签名的可执行文件，再计算哈希和编译 Desktop。

Vite uses port `1420`; browser preview alone cannot exercise Tauri commands. From `apps/desktop`, use `pnpm exec tauri dev`: its hook prepares an explicit target-architecture Server and starts Vite, then opens the native window. A separate Server is needed only when Settings selects External. `pnpm exec tauri build --bundles app` runs the Server preparation hook and frontend build, then creates `target/release/bundle/macos/Nexum.app`. Add `--debug` for a debug bundle. The hook signs the staged macOS Server before hashing, and `build.rs` embeds its hash and checks its target/package version. A plain debug workspace check may have no staged Server; a release build requires it. Use the pinned CLI and frozen pnpm lockfile. Verify the finished bundle with `node scripts/verify-desktop-bundle.mjs target/release/bundle/macos/Nexum.app` from the repository root. Do not re-sign the nested Server after hashing; a distribution signature requires preparing and hashing that final signed executable before compiling Desktop.

首次启动资格在启动 Server 前只读捕获：既无 settings 文件也无 Server 数据目录才为首次。`check_fresh_install` 返回当前进程的快照，不重新查询启动已改变的目录；前端仅在 WebView 初始化后读取；欢迎复用下载空状态的居中标题和工具栏添加说明，不显示顶部横条或额外进入按钮。工具栏＋或 ⌘N 打开表单后，当前 WebView 的任务刷新不会重开欢迎，表单取消也不恢复；筛选／搜索无结果继续使用相应提示。此流程不写入设置或标记，正常退出重开由已有 Server 目录抑制；任意 WebView 重载后永久关闭不是本轮契约。

First-run eligibility is captured read-only before starting the Server: neither settings nor a Server directory may exist. `check_fresh_install` returns that runtime snapshot instead of querying directories changed by startup. The frontend reads once per initialized WebView. Welcome reuses the centered download empty state and toolbar guidance, without a top banner or extra entry button. Opening Add from the toolbar or ⌘N ends welcome for this WebView, including after cancellation and task refreshes; filtered/search empty states retain their own guidance. This flow writes no settings/marker, and the existing Server directory suppresses welcome on normal relaunch. Permanent dismissal across arbitrary WebView reloads is outside this contract.

升级版本记录由后端管理：普通设置保存不能覆盖或确认 `last_seen_version`，首次保存将真实包版本一并写入。`get_upgrade_info` 只读并按 SemVer 优先级识别升级；`acknowledge_upgrade` 在写入成功后才更新内存。原生验收应覆盖普通保存保留待确认记录、关闭失败与重试、退出重开及其他偏好保留；预置旧版本设置只能证明受控提示流程，不能替代真实旧版安装升级。

The backend owns upgrade-version metadata: ordinary saves cannot overwrite or acknowledge `last_seen_version`, and the first save writes the actual package version. `get_upgrade_info` is read-only and identifies upgrades by SemVer precedence; `acknowledge_upgrade` updates memory only after persistence succeeds. Native checks cover ordinary saves retaining a pending record, failed dismissal/retry, relaunch and preservation of other preferences. Seeding an older settings value verifies only the controlled notice flow, not installation over a real older artifact.

本机构建 release App 后，如需验证完整包，可在 `apps/desktop` 显式添加并检查临时签名：

For local bundle validation after a release build, explicitly apply and verify an ad-hoc signature from `apps/desktop`:

```bash
codesign --force --sign - ../../target/release/bundle/macos/Nexum.app
codesign --verify --deep --strict ../../target/release/bundle/macos/Nexum.app
```

这个本地签名不能代替分发签名、公证、Gatekeeper 放行或原生界面验收。

This local signature does not replace distribution signing, notarization, Gatekeeper acceptance, or native UI validation.

macOS 优先的信息架构、任务状态、添加流程、设置、事件订阅、轮询回退和实现切片见 [Desktop UI 设计](DESKTOP_UI_DESIGN.md)。

The macOS-first information architecture, task states, add flow, settings, event subscription, polling fallback, and implementation slices are documented in [Desktop UI Design](DESKTOP_UI_DESIGN.md).

<a id="browser-extension"></a>
<a id="浏览器扩展"></a>

## 浏览器扩展 / Browser Extension

在 `apps/extension` 执行：

From `apps/extension`:

```bash
cd apps/extension
pnpm install
pnpm lint
pnpm build
```

扩展的 `pnpm dev` 会监听文件变化并重新构建。以 `apps/extension` 为目录加载未打包扩展：根目录的 `manifest.json` 引用 `dist/` 下的构建产物和 `icons/` 下的图标。

The extension's `pnpm dev` watches and rebuilds files. Load `apps/extension` as the unpacked extension: its root `manifest.json` references assets under `dist/` and icons under `icons/`.

Server 的 HTTP 桥接在 `/jsonrpc` 接受每个连接一个 JSON-RPC 请求，复用同一认证门，要求 `Content-Type: application/json`，并只向通过校验的浏览器扩展 Origin 返回 CORS 头；网页 Origin、分块请求和超过 1 MiB 的请求体会被拒绝。扩展发送流程会先调用 `task.create`，再调用 `task.queue`；它使用保存的 `server` 地址，将不带 scheme 的地址映射到 HTTP、将 `tls://` 地址映射到 HTTPS，处理 Content Script 消息，并在发送前解析相对链接。事件订阅仍只走 TCP，扩展没有凭据设置，因此使用扩展时请保持 `require_auth` 关闭。

The server's HTTP bridge accepts one JSON-RPC request per connection at `/jsonrpc`, enforces the same authentication gate, requires `Content-Type: application/json`, returns CORS headers to validated browser-extension origins, and rejects web-page origins, chunked bodies, or bodies larger than 1 MiB. The extension's send flow calls `task.create` and then `task.queue`; it uses the saved `server` address, maps bare addresses to HTTP and `tls://` addresses to HTTPS, handles content-script messages, and resolves relative links before sending. Event subscriptions remain TCP-only, and the extension has no credential settings, so leave `require_auth` disabled for extension use.
