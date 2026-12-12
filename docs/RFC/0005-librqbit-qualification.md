# RFC 0005 固定依赖资格检查 / RFC 0005 Pinned Dependency Qualification

基线：`1a7f76c7377d501d7a531c82b5f8816ff46b62f1`。本记录只验证 RFC 0005 固定候选 `librqbit 9.1.0`，不接入产品依赖、不改变运行行为，也不关闭 B1／B2／M6。

Baseline: `1a7f76c7377d501d7a531c82b5f8816ff46b62f1`. This record qualifies only the RFC 0005 pinned `librqbit 9.1.0` candidate. It adds no product dependency, changes no runtime behavior and closes none of B1/B2/M6.

## 固定来源与特性 / Pinned Source and Features

上游仓库 `https://github.com/ikatson/rqbit.git` 在提交 `4309d38769ef93f6ee4f01a1ab147009a197fa8f` 检出，提交说明为 `Bump version to 9.1.0 and update dependencies`。`crates/librqbit/Cargo.toml` 声明版本 `9.1.0`、edition `2024`、许可证 `Apache-2.0`。本次消费者以精确版本 `=9.1.0`、`default-features = false`、`features = ["rust-tls"]` 解析。

The upstream repository `https://github.com/ikatson/rqbit.git` was checked out at `4309d38769ef93f6ee4f01a1ab147009a197fa8f`, whose subject is `Bump version to 9.1.0 and update dependencies`. `crates/librqbit/Cargo.toml` declares version `9.1.0`, edition `2024` and `Apache-2.0`. The consumer resolved exact version `=9.1.0` with `default-features = false` and `features = ["rust-tls"]`.

临时消费者的 `cargo tree -e features -i librqbit` 只显示根依赖的 `rust-tls` 特性。请求侧为 `reqwest 0.13.5`，使用 rustls；候选增加独立于 Nexum 现有 HTTP 候选 reqwest 0.12 的 0.13 依赖线。传递解析包含 `librqbit-upnp` 默认依赖，属于所选候选当前实际解析结果。

The temporary consumer's `cargo tree -e features -i librqbit` shows only the root dependency's `rust-tls` feature. The request path resolves `reqwest 0.13.5` with rustls, adding a 0.13 dependency line beside Nexum's existing HTTP candidate on reqwest 0.12. The resolved graph includes `librqbit-upnp` through its default dependency, as part of this candidate's actual resolution.

## 命令与结果 / Commands and Results

上游 SHA、manifest 与源码核验命令如下。检出结果为固定 SHA，且 manifest 与 RFC 声明相符。

The upstream SHA, manifest and source were checked with the following commands. The checkout matched the pinned SHA and the manifest matched the RFC declarations.

```bash
git clone --filter=blob:none --no-checkout https://github.com/ikatson/rqbit.git /tmp/nexum-rqbit-4309d387
git -C /tmp/nexum-rqbit-4309d387 checkout --detach 4309d38769ef93f6ee4f01a1ab147009a197fa8f
git -C /tmp/nexum-rqbit-4309d387 rev-parse HEAD
sed -n '1,220p' /tmp/nexum-rqbit-4309d387/crates/librqbit/Cargo.toml
```

在 macOS arm64 主机 `aarch64-apple-darwin` 上，Rust `1.98.1 (48a229cea 2026-09-01)`、Cargo `1.98.1 (797e8a9bc 2026-08-05)` 的隔离消费者检查通过。它不是 Nexum workspace／产品集成构建。

On the macOS arm64 host `aarch64-apple-darwin`, an isolated consumer check passed with Rust `1.98.1 (48a229cea 2026-09-01)` and Cargo `1.98.1 (797e8a9bc 2026-08-05)`. This was not a Nexum workspace/product integration build.

```bash
cargo new --bin /tmp/nexum-rqbit-qual-cli
cargo add --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml librqbit@=9.1.0 --no-default-features --features rust-tls
cargo check --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml --locked
cargo tree --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml --locked -e features -i librqbit
cargo tree --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml --locked -e features -i reqwest
```

Rust `1.85.0` 已安装，但最低版本检查失败。分别对上游 workspace 的锁文件及上述消费者新生成的锁文件执行 `cargo +1.85.0 check --locked`，Cargo 均拒绝编译，报告解析出的依赖要求 Rust `1.86` 至 `1.95`，包括 `atoi 3.1.1`、`darling 0.24.1`、`leaky-bucket 1.1.4`、`parking_lot 0.13.0`、`serde_with 3.25.0` 与 `uuid 1.29.3`。因此本候选当前锁定依赖组合未证明兼容最低文档版本 1.85；需另行锁定 MSRV 兼容依赖并重验。

Rust `1.85.0` is installed, but the minimum-version check failed. Running `cargo +1.85.0 check --locked` against both the upstream workspace lockfile and the consumer's newly generated lockfile caused Cargo to reject dependencies requiring Rust `1.86` through `1.95`, including `atoi 3.1.1`, `darling 0.24.1`, `leaky-bucket 1.1.4`, `parking_lot 0.13.0`, `serde_with 3.25.0` and `uuid 1.29.3`. The candidate's current locked dependency combinations therefore do not establish compatibility with the documented 1.85 minimum. An MSRV-compatible dependency lock and another check are required.

临时锁文件 SHA-256 为 `791e5db3017417a767b061c6cf9547f97dda260ab74ee9b9f1116fd1ae2c130d`。`cargo metadata --locked` 检查到 350 个 registry package metadata 条目（含平台条件候选），315 个不同 crate/version 节点；350 个均声明 SPDX 许可证表达式，没有缺失表达式。解析树中包含 Unicode-3.0、MPL-2.0、CDLA-Permissive-2.0，以及 `r-efi` 的可选 LGPL-2.1-or-later 表达式。对 Cargo registry 解包目录的只读文件名检查发现 328/350 包含 `LICENSE*`、`COPYING*` 或 `NOTICE*` 文件，22 个没有这些文件；候选 `librqbit` crate 解包目录没有独立许可证文件，但固定上游仓库根目录包含 Apache-2.0 `LICENSE`。该检查没有逐份审阅或合成第三方 notices，notice 验收仍未完成。集成前须依据最终锁文件生成并审阅 notices，尤其确认可选多许可证表达式的实际使用范围及缺文件包所需文本。

The temporary lockfile SHA-256 is `791e5db3017417a767b061c6cf9547f97dda260ab74ee9b9f1116fd1ae2c130d`. `cargo metadata --locked` found 350 registry package metadata entries, including target-specific candidates, and 315 distinct crate/version nodes. All 350 declare SPDX license expressions, with none missing. The resolved graph includes Unicode-3.0, MPL-2.0, CDLA-Permissive-2.0 and an optional LGPL-2.1-or-later expression on `r-efi`. A read-only filename check of unpacked Cargo registry sources found `LICENSE*`, `COPYING*` or `NOTICE*` files in 328/350 packages; 22 had none. The unpacked `librqbit` crate had no separate license file, while the pinned upstream repository root contains its Apache-2.0 `LICENSE`. This check did not review individual texts or assemble third-party notices, so notice acceptance remains open. Before integration, generate and review notices for the final lockfile, including actual use of optional multi-license expressions and required text for packages without files.

二进制估算使用两个独立最小 Tokio CLI：基线入口启动当前 Tokio runtime；候选入口执行 `Session::new(std::env::temp_dir()).await`，随后 `session.stop().await`。两项目均以 `tokio = { version = "1", features = ["rt-multi-thread", "macros"] }` 构建，候选额外声明固定 `librqbit` 依赖及特性。均以同一主机默认 release profile 编译，未另加 strip、LTO 或 Nexum 功能。创建两个项目后执行 `cargo add` 与 `cargo build --release --locked`，再以 `stat -f '%N %z bytes' <baseline-binary> <candidate-binary>` 测量。得到基线 705,792 字节、候选 13,603,568 字节，差值 12,897,776 字节，约 12.30 MiB（12.90 MB 十进制）。这只是该最小链接 CLI 的估算，不是 Nexum 实际 bundle 增量；不含产品 feature 汇合、符号剥离、签名或安装包测量。

```bash
cargo new --bin /tmp/nexum-rqbit-qual-baseline
cargo add --manifest-path /tmp/nexum-rqbit-qual-baseline/Cargo.toml tokio@1 --features rt-multi-thread,macros
cargo new --bin /tmp/nexum-rqbit-qual-cli
cargo add --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml tokio@1 --features rt-multi-thread,macros
cargo add --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml librqbit@=9.1.0 --no-default-features --features rust-tls
cargo build --manifest-path /tmp/nexum-rqbit-qual-baseline/Cargo.toml --release --locked
cargo build --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml --release --locked
stat -f '%N %z bytes' /tmp/nexum-rqbit-qual-baseline/target/release/nexum-rqbit-qual-baseline /tmp/nexum-rqbit-qual-cli/target/release/nexum-rqbit-qual-cli
```

基线入口用 `#[tokio::main] async fn main() { let _runtime = tokio::runtime::Handle::current(); }`；候选入口用 `#[tokio::main] async fn main() { let session = librqbit::Session::new(std::env::temp_dir()).await.expect("create session"); session.stop().await; }`。

The estimate uses two minimal Tokio CLIs: the baseline entry point starts the current Tokio runtime, while the candidate calls `Session::new(std::env::temp_dir()).await` followed by `session.stop().await`. Both use `tokio = { version = "1", features = ["rt-multi-thread", "macros"] }`, and the candidate adds the pinned `librqbit` dependency and features. Both use the same host's default release profile without extra stripping, LTO or Nexum functionality. After creating both projects, run `cargo add` and `cargo build --release --locked`, then measure with `stat -f '%N %z bytes' <baseline-binary> <candidate-binary>`. The result was 705,792 bytes for the baseline and 13,603,568 bytes for the candidate, a difference of 12,897,776 bytes, about 12.30 MiB (12.90 MB decimal). This estimates only these minimally linked CLIs, not Nexum's actual bundle delta. It excludes product feature unification, symbol stripping, signing and installer measurement.

```bash
cargo new --bin /tmp/nexum-rqbit-qual-baseline
cargo add --manifest-path /tmp/nexum-rqbit-qual-baseline/Cargo.toml tokio@1 --features rt-multi-thread,macros
cargo new --bin /tmp/nexum-rqbit-qual-cli
cargo add --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml tokio@1 --features rt-multi-thread,macros
cargo add --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml librqbit@=9.1.0 --no-default-features --features rust-tls
cargo build --manifest-path /tmp/nexum-rqbit-qual-baseline/Cargo.toml --release --locked
cargo build --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml --release --locked
stat -f '%N %z bytes' /tmp/nexum-rqbit-qual-baseline/target/release/nexum-rqbit-qual-baseline /tmp/nexum-rqbit-qual-cli/target/release/nexum-rqbit-qual-cli
```

The baseline entry point is `#[tokio::main] async fn main() { let _runtime = tokio::runtime::Handle::current(); }`; the candidate entry point is `#[tokio::main] async fn main() { let session = librqbit::Session::new(std::env::temp_dir()).await.expect("create session"); session.stop().await; }`.

## 源码阻断与结论 / Source Blockers and Decision

固定 SHA 的 `crates/librqbit/src/torrent_state/live/mod.rs:850-853` 在 `files.on_piece_completed(id)` 返回错误时只写 debug 日志并丢弃该 callback 错误，之后仍继续分片状态处理；该方法后续路径仍可能因其他原因返回错误。被吞掉的 callback 错误不能作为自定义存储的持久化／发布屏障。`crates/librqbit/src/session.rs:1069-1086` 的 `Session::stop` 暂停 torrents、取消 token 后固定等待一秒并返回，没有 join 全部受管 worker 的逻辑。源码行为与 RFC 已记录的两个阻断一致。

结论：可将该 SHA 保留为有条件的 B1 依赖候选，stable macOS arm64 编译和体积估算通过；当前 Rust 1.85 依赖组合检查失败，许可证声明齐全但正式 notices 仍待集成锁文件确认。拒绝直接进入 B2。只有当自有 wrapper 对 piece 错误实施不可绕过的 fatal/error-propagation 屏障，并拥有可证明的 worker quiescence／join 屏障后，才重新资格审查 B2。若 wrapper 无法在固定 API 上做到这两点，再评估上游补丁／维护 fork 或替代库。此结论不完成 B1、B2 或 M6。

Decision: retain this SHA as a conditional B1 dependency candidate because the stable macOS arm64 compile and size estimate passed. The current Rust 1.85 dependency combination failed, and declared license metadata is complete while formal notices remain to be confirmed against an integration lockfile. Reject direct B2 entry. Requalify for B2 only after a Nexum-owned wrapper provides a non-bypassable fatal/error-propagation barrier for piece errors and a provable worker-quiescence/join barrier. If the wrapper cannot establish both over the pinned API, evaluate an upstream patch/maintained fork or an alternative library. This does not complete B1, B2 or M6.
