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

临时锁文件 SHA-256 为 `791e5db3017417a767b061c6cf9547f97dda260ab74ee9b9f1116fd1ae2c130d`。`cargo metadata --locked` 检查到 350 个 registry package metadata 条目（含平台条件候选），315 个不同 crate/version 节点；350 个均声明 SPDX 许可证表达式，没有缺失表达式。解析树中包含 Unicode-3.0、MPL-2.0、CDLA-Permissive-2.0，以及 `r-efi` 的可选 LGPL-2.1-or-later 表达式。以下可复现的只读文件名审计发现 328/350 包含 `LICENSE*`、`COPYING*` 或 `NOTICE*` 文件。22 个无匹配文件的 crate 是：`assert_cfg 0.1.0`、`gloo-timers 0.4.1`、`governor 0.10.4`、`jni 0.22.4`、`jni-macros 0.22.4`、`jni-sys-macros 0.4.1`、`librqbit 9.1.0`、`librqbit-bencode 9.1.0`、`librqbit-buffers 9.1.0`、`librqbit-clone-to-owned 9.1.0`、`librqbit-core 9.1.0`、`librqbit-dht 9.1.0`、`librqbit-lsd 9.1.0`、`librqbit-peer-protocol 9.1.0`、`librqbit-sha1-wrapper 9.1.0`、`librqbit-tracker-comms 9.1.0`、`librqbit-upnp 9.1.0`、`r-efi 5.3.0`、`r-efi 7.2.0`、`rustls-platform-verifier-android 0.2.0`、`winapi-i686-pc-windows-gnu 0.4.0`、`winapi-x86_64-pc-windows-gnu 0.4.0`。固定上游仓库根目录包含 Apache-2.0 `LICENSE`，但 registry 解包的 librqbit crate 没有独立许可证文件。

```bash
cargo metadata --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml --locked --format-version 1 \
  | jq -r '.packages[] | select(.source != null) | [.name,.version,.manifest_path] | @tsv' \
  | while IFS="$(printf '\t')" read -r package_name package_version manifest_path; do
      package_dir=${manifest_path%/*}
      if ! find "$package_dir" -maxdepth 1 -type f \
        \( -iname 'license*' -o -iname 'copying*' -o -iname 'notice*' \) \
        -print -quit | rg -q .; then
        printf '%s\t%s\n' "$package_name" "$package_version"
      fi
    done
```

`cargo-about 0.9.3` 使用离线 registry 源为解析消费者生成 HTML 第三方许可证报告，包含 306 个 crate 和 100 个完整许可证文本条目；无依赖 crate 留下未解析许可证。生成文件 `/tmp/nexum-rqbit-notices.html` 为 506,205 字节，SHA-256 `0991f0c9840a37fc168b8506e4531bcfc08e56f261721d3b54b2aa7a696fc7dd`。审阅了报告中 CDLA-Permissive-2.0、MPL-2.0 与 Unicode-3.0 文本及对应 crate 归属。cargo-about 只对临时消费者根包警告缺少 license 字段。22 个无独立文件的依赖 crate 由 cargo-about 按 Cargo metadata 的 SPDX 表达式及可用本地/通用文本解析；最终分发仍需以产品目标平台和实际最终锁文件重生成报告，并由维护者确认缺文件 crate 的适用文本与 NOTICE 义务。`about.toml` 中的临时 accepted 列表和生成命令如下。

```bash
cargo install cargo-about --version 0.9.3 --locked --features cli --root /tmp/nexum-cargo-about
cd /tmp/nexum-rqbit-qual-cli
/tmp/nexum-cargo-about/bin/cargo-about init --no-handlebars
# SUPERSEDED — do not copy this list. It is the original probe's, and a later
# review found five of its entries required by nothing and one required licence
# missing from it. Use licensing/about.toml; see "Third-party licence review".
# Expand about.toml's accepted list to the values shown below before generation.
cargo_home=${CARGO_HOME:?"CARGO_HOME must point at the cargo home"}
about_template=$(find "$cargo_home/registry/src" -path '*/cargo-about-0.9.3/resources/default.hbs' -print -quit)
/tmp/nexum-cargo-about/bin/cargo-about generate \
  "$about_template" \
  --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml \
  --config /tmp/nexum-rqbit-qual-cli/about.toml --locked --offline \
  --output-file /tmp/nexum-rqbit-notices.html
```

```toml
accepted = ["0BSD", "Apache-2.0", "BSL-1.0", "BSD-2-Clause", "BSD-3-Clause", "CC0-1.0", "CDLA-Permissive-2.0", "ISC", "LGPL-2.1-or-later", "MIT", "MIT-0", "MPL-2.0", "Unicode-3.0", "Unlicense", "Zlib"]
```

The temporary lockfile SHA-256 is `791e5db3017417a767b061c6cf9547f97dda260ab74ee9b9f1116fd1ae2c130d`. `cargo metadata --locked` found 350 registry package metadata entries, including target-specific candidates, and 315 distinct crate/version nodes. All 350 declare SPDX license expressions, with none missing. The resolved graph includes Unicode-3.0, MPL-2.0, CDLA-Permissive-2.0 and an optional LGPL-2.1-or-later expression on `r-efi`. The reproducible read-only filename audit below found `LICENSE*`, `COPYING*` or `NOTICE*` files in 328/350 packages. The 22 packages without a matching file were `assert_cfg 0.1.0`, `gloo-timers 0.4.1`, `governor 0.10.4`, `jni 0.22.4`, `jni-macros 0.22.4`, `jni-sys-macros 0.4.1`, `librqbit 9.1.0`, `librqbit-bencode 9.1.0`, `librqbit-buffers 9.1.0`, `librqbit-clone-to-owned 9.1.0`, `librqbit-core 9.1.0`, `librqbit-dht 9.1.0`, `librqbit-lsd 9.1.0`, `librqbit-peer-protocol 9.1.0`, `librqbit-sha1-wrapper 9.1.0`, `librqbit-tracker-comms 9.1.0`, `librqbit-upnp 9.1.0`, `r-efi 5.3.0`, `r-efi 7.2.0`, `rustls-platform-verifier-android 0.2.0`, `winapi-i686-pc-windows-gnu 0.4.0` and `winapi-x86_64-pc-windows-gnu 0.4.0`. The pinned upstream repository root contains the Apache-2.0 `LICENSE`, though the unpacked registry crate does not contain a separate license file.

```bash
cargo metadata --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml --locked --format-version 1 \
  | jq -r '.packages[] | select(.source != null) | [.name,.version,.manifest_path] | @tsv' \
  | while IFS="$(printf '\t')" read -r package_name package_version manifest_path; do
      package_dir=${manifest_path%/*}
      if ! find "$package_dir" -maxdepth 1 -type f \
        \( -iname 'license*' -o -iname 'copying*' -o -iname 'notice*' \) \
        -print -quit | rg -q .; then
        printf '%s\t%s\n' "$package_name" "$package_version"
      fi
    done
```

`cargo-about 0.9.3` generated an offline HTML third-party license report from the resolved consumer and unpacked registry sources. It contains 306 crates and 100 full license-text entries, with no dependency crate left without a resolved license. The generated `/tmp/nexum-rqbit-notices.html` is 506,205 bytes with SHA-256 `0991f0c9840a37fc168b8506e4531bcfc08e56f261721d3b54b2aa7a696fc7dd`. I inspected the CDLA-Permissive-2.0, MPL-2.0 and Unicode-3.0 texts and their associated crates. cargo-about warned only that the temporary consumer root package had no license field. The 22 crates without a separate file were resolved using Cargo SPDX metadata and available local/generic text by cargo-about. Before distribution, regenerate the report for product target platforms and the final integration lockfile, then have the maintainer confirm applicable texts and NOTICE obligations for crates without bundled files. The report command and temporary accepted-license configuration are shown below.

```bash
cargo install cargo-about --version 0.9.3 --locked --features cli --root /tmp/nexum-cargo-about
cd /tmp/nexum-rqbit-qual-cli
/tmp/nexum-cargo-about/bin/cargo-about init --no-handlebars
# SUPERSEDED — do not copy this list. It is the original probe's, and a later
# review found five of its entries required by nothing and one required licence
# missing from it. Use licensing/about.toml; see "Third-party licence review".
# Expand about.toml's accepted list to the values shown below before generation.
cargo_home=${CARGO_HOME:?"CARGO_HOME must point at the cargo home"}
about_template=$(find "$cargo_home/registry/src" -path '*/cargo-about-0.9.3/resources/default.hbs' -print -quit)
/tmp/nexum-cargo-about/bin/cargo-about generate \
  "$about_template" \
  --manifest-path /tmp/nexum-rqbit-qual-cli/Cargo.toml \
  --config /tmp/nexum-rqbit-qual-cli/about.toml --locked --offline \
  --output-file /tmp/nexum-rqbit-notices.html
```

```toml
accepted = ["0BSD", "Apache-2.0", "BSL-1.0", "BSD-2-Clause", "BSD-3-Clause", "CC0-1.0", "CDLA-Permissive-2.0", "ISC", "LGPL-2.1-or-later", "MIT", "MIT-0", "MPL-2.0", "Unicode-3.0", "Unlicense", "Zlib"]
```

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

Decision: retain this SHA as a conditional B1 dependency candidate because the stable macOS arm64 compile, temporary offline third-party license report and size estimate passed. The current Rust 1.85 dependency combination failed; product-target and final-lockfile notice review remains. Reject direct B2 entry. Requalify for B2 only after a Nexum-owned wrapper provides a non-bypassable fatal/error-propagation barrier for piece errors and a provable worker-quiescence/join barrier. If the wrapper cannot establish both over the pinned API, evaluate an upstream patch/maintained fork or an alternative library. This does not complete B1, B2 or M6.

2026-12-18 upstream source recheck: `git ls-remote` reports current `main` at `f23bacdddcc5318caa813418b8eb1b1d7307faaa` (2026-11-03, `fix(lsd): allow for multiple registrations for the same infohash`); the pinned `v9.1.0` tag remains `4309d38769ef93f6ee4f01a1ab147009a197fa8f`. A direct diff of `crates/librqbit/src/torrent_state/live/mod.rs` and `crates/librqbit/src/session.rs` between these commits shows no repair to either blocker. The piece-completion callback error remains logged and discarded in `torrent_state/live/mod.rs`; `Session::stop` still cancels then sleeps for one second without joining tracked workers. This is a source-only recheck, not runtime qualification of the newer `main` branch.

Upstream source recheck on 2026-12-18: `git ls-remote` reports current `main` at `f23bacdddcc5318caa813418b8eb1b1d7307faaa` (2026-11-03, `fix(lsd): allow for multiple registrations for the same infohash`); the pinned `v9.1.0` tag remains `4309d38769ef93f6ee4f01a1ab147009a197fa8f`. A direct diff of `crates/librqbit/src/torrent_state/live/mod.rs` and `crates/librqbit/src/session.rs` between these commits shows neither blocker has been repaired. The piece-completion callback error is still logged and discarded in `torrent_state/live/mod.rs`; `Session::stop` still cancels then sleeps for one second without joining tracked workers. This is a source-only recheck, not runtime qualification of the newer `main` branch.

2026-12-18 Rust 1.85 follow-up in a temporary consumer: resolving the pinned registry package with `resolver.incompatible-rust-versions="fallback"` downgraded 24 packages but still selected `atoi 3.1.1`, which declares Rust 1.86 and has no compatible v3 release. In a temporary checkout of the pinned source, changing the workspace `atoi` requirement to v2 and `librqbit-dualstack-sockets` to v0.6.11 resolved that dependency, but `cargo +1.85.0 check --locked` still failed. The v0.7.0 dual-stack crate remains reachable through `librqbit-utp 0.7.0`, and the pinned librqbit source itself uses Rust let-chain syntax that Rust 1.85 rejects. The experimental lock SHA-256 is `d4cee0f531da6a3ebd4742bc62df1895bc82b10fca481eba3fd800784d92866e`; it points to temporary local source paths and is not a product/final lockfile or a qualified fork. This confirms MSRV cannot be established by lockfile fallback alone; a maintained source/dependency fork or a separately accepted higher MSRV would need its own complete requalification. It does not address callback error propagation or worker joins.

Rust 1.85 follow-up on 2026-12-18 in a temporary consumer: resolving the pinned registry package with `resolver.incompatible-rust-versions="fallback"` downgraded 24 packages but still selected `atoi 3.1.1`, which declares Rust 1.86 and has no compatible v3 release. In a temporary checkout of the pinned source, changing the workspace `atoi` requirement to v2 and `librqbit-dualstack-sockets` to v0.6.11 resolved that dependency, but `cargo +1.85.0 check --locked` still failed. The v0.7.0 dual-stack crate remains reachable through `librqbit-utp 0.7.0`, and the pinned librqbit source itself uses Rust let-chain syntax rejected by Rust 1.85. Experimental lock SHA-256 `d4cee0f531da6a3ebd4742bc62df1895bc82b10fca481eba3fd800784d92866e` references temporary local source paths. It is neither a product/final lockfile nor a qualified fork. This confirms lockfile fallback alone cannot establish MSRV; a maintained source/dependency fork or a separately accepted higher MSRV requires complete requalification. It does not address callback error propagation or worker joins.

## 外层任务生命周期原型 / Wrapper Task-Lifecycle Prototype

2026-12-18 在 `/tmp/nexum-rqbit-b1-wrapper` 建立临时下游消费者，依赖精确 `librqbit = 9.1.0`，关闭默认特性并启用 `rust-tls`。为实现公开的 `TorrentStorage::on_piece_completed` 测试，消费者还直接依赖 `librqbit-core = 9.1.0` 并固定 `sha1-ring`，避免 SHA 实现特性冲突。重启前保全的源码载荷清单摘要为 `cb6203ed0a87591ed7df6ad61e89cc4d7b6c86d5bcd1697f3d0954230606f44c`，与原型来源一致。归档 `Cargo.lock` SHA-256 为 `dd62355299f0ca93e9f3f6785c8e69bb18805808fbdd7d69fa8709db3da9f208`；早期草稿中的 `99c733...` 哈希及 `rust-version = "1.88"` 与这份保全副本不符。副本 manifest 当前声明 `rust-version = "1.85"`，但 vendored `librqbit/src/session.rs` 使用 Rust 1.85 不支持的 let-chain；实际最低版本尚未查明，不能把该 manifest 字段视为 MSRV 通过证据。

真实 loopback seeder／downloader 测试让自定义 Storage 的 piece-completion callback 返回注入错误。引擎的 `wait_until_completed()` 仍返回成功；原型 wrapper 的 completion gate 检查持久化错误锁存并拒绝完成。第二个测试让拥有独立 Tokio runtime 的 `TransferOwner` 执行真实取消、`Session::pause`、`Session::stop`、runtime 销毁和线程 join。受控 Storage 写入被门控时，测试确认 `Session::stop` 已返回但写入仍活动；join 在释放写入后约 1.31 秒返回，返回时活动写入为零，随后没有新的写入尝试。独立 seeder runtime 保持可用，新的 transfer owner 随后下载并逐字节核对了正确 payload。

该结果证明一个候选的整 Session 关闭边界，不提供 `librqbit` worker 的 `JoinHandle`，也不是已集成的 Nexum wrapper。候选要求每个可独立取消的 BT transfer 独占 Session 与 Tokio runtime。暂停需等所属 TransferOwner 停止并 join 后再回复，恢复时重建 Session 并重新校验 staging 中的分片。不能把 Session 放进 Server 共享 runtime，也不能在返回控制或释放任务额度前调用有超时的 runtime shutdown。worker 未退出时，集成 wrapper 必须继续保留任务、文件及资源额度。关闭 runtime 会停止其中的全部任务，因此单 Session 多任务不能由此获得单任务隔离。

验证命令与结果如下。Rust 1.89 格式检查、`check --locked --tests`、两项 loopback 消费者测试和 Clippy 均通过；Rust 1.85 检查在 vendored let-chain 语法处失败。完整 workspace all-targets check 还会编译上游默认测试依赖，并在互斥 SHA 特性同时启用时失败。上游 dual-stack 串行测试存在组播 fixture 超时，因此未将上游完整测试门槛标为通过。

The temporary downstream consumer at `/tmp/nexum-rqbit-b1-wrapper` used exact `librqbit = 9.1.0`, disabled default features and enabled `rust-tls`. To implement the public `TorrentStorage::on_piece_completed` test, it also directly depended on `librqbit-core = 9.1.0` with `sha1-ring`, avoiding conflicting SHA backend features. The source inventory digest preserved before reboot is `cb6203ed0a87591ed7df6ad61e89cc4d7b6c86d5bcd1697f3d0954230606f44c`, matching the original prototype source. The archived `Cargo.lock` SHA-256 is `dd62355299f0ca93e9f3f6785c8e69bb18805808fbdd7d69fa8709db3da9f208`; the earlier draft's `99c733...` hash and `rust-version = "1.88"` do not match this preserved copy. Its manifest currently declares `rust-version = "1.85"`, but vendored `librqbit/src/session.rs` uses let-chain syntax unsupported by Rust 1.85. The actual minimum version has not been established, so the manifest field is not MSRV acceptance evidence.

The real loopback seeder/downloader test makes a custom Storage piece-completion callback return an injected error. The engine's `wait_until_completed()` still returns success; the prototype wrapper's completion gate checks the latched storage failure and rejects completion. A second test has a `TransferOwner` with its own Tokio runtime perform actual cancellation, `Session::pause`, `Session::stop`, runtime destruction and thread join. While a controlled Storage write is blocked, the test confirms `Session::stop` has returned but the write remains active. Join returns about 1.31 seconds after cancellation begins and only after the test releases that write. There are then zero active writes and no later write attempts. A separate seeder runtime remains available, and a new transfer owner retrieves and byte-compares the correct payload.

This demonstrates a candidate whole-Session shutdown boundary. It does not provide `librqbit` worker `JoinHandle`s and is not an integrated Nexum wrapper. Each independently cancellable BT transfer would need its own Session and Tokio runtime. Pause must wait for its TransferOwner to stop and join before replying; resume would reconstruct the Session and recheck staging pieces. Do not place the Session in the Server's shared runtime or use a timed runtime shutdown before returning control or releasing the task quota. Keep the task, files and resource quota while a worker remains active. Because closing a runtime stops all tasks in it, this approach does not provide per-task isolation for a Session shared by multiple downloads.

```bash
cargo +1.89.0 fmt --all -- --check
CARGO_TARGET_DIR=<wrapper-target-dir> cargo +1.89.0 check --locked --tests
CARGO_TARGET_DIR=<wrapper-target-dir> cargo +1.89.0 test --locked --test lifecycle -- --nocapture --test-threads=1
CARGO_TARGET_DIR=<wrapper-target-dir> cargo +1.89.0 clippy --locked --tests -- -D warnings
cargo +1.89.0 tree --locked --workspace --all-targets -e features -i librqbit-sha1-wrapper
CARGO_TARGET_DIR=<wrapper-target-dir> cargo +1.85.0 check --locked --tests
CARGO_TARGET_DIR=<wrapper-target-dir> cargo +1.89.0 check --locked --workspace --all-targets
```

Rust 1.89 格式检查、`check --locked --tests`、两项 lifecycle loopback 测试及 `clippy --locked --tests -- -D warnings` 均通过。写入屏障测试记录 owner stop/join 耗时约 1.319 秒。Rust 1.85 `check --locked --tests` 在 `session.rs:1620-1621` 因 unstable let-chain 的 E0658 失败。`cargo tree` 显示上游默认测试特性同时引入 `sha1-crypto-hash`，与消费者的 `sha1-ring` 冲突；`check --locked --workspace --all-targets` 因重复 `Sha1`／`Sha256` 及 exactly-one 特性断言失败。上游 dual-stack 串行测试 15 项中 14 项通过、1 项组播超时；并行测试还出现两个组播超时，不据此声称上游完整测试通过。独立 Nexum 基线 worktree 的 Rust 1.89 完整门槛在三处未提交兼容修正后通过，但没有证明 Rust 1.85 兼容，也不接受提高 MSRV。Wrapper 原型未测试 Nexum 产品代码、持久文件存储、任务 API、SQLite、Server 集成或发布流程；B1、MSRV、最终 notices/bundle 及 wrapper 集成仍未完成。

Rust 1.89 formatting, `check --locked --tests`, both lifecycle loopback tests, and `clippy --locked --tests -- -D warnings` passed. The write-barrier test recorded owner stop/join at about 1.319 seconds. Rust 1.85 `check --locked --tests` failed with E0658 for unstable let-chain syntax at `session.rs:1620-1621`. `cargo tree` shows upstream default test features also enable `sha1-crypto-hash`, conflicting with the consumer's `sha1-ring`; `check --locked --workspace --all-targets` failed with duplicate `Sha1`/`Sha256` aliases and the exactly-one feature assertion. The upstream dual-stack serial run passed 14 of 15 tests, with one multicast timeout; two more multicast timeouts appeared in parallel execution, so the full upstream suite is not claimed as passing. The separate Nexum baseline worktree's full Rust 1.89 gates passed after three uncommitted compatibility changes, but this does not establish Rust 1.85 compatibility or accept an MSRV increase. The wrapper prototype did not exercise Nexum product code, durable file storage, task API, SQLite, Server integration or publication. B1, MSRV, final notices/bundle and wrapper integration remain open.

## MSRV 与保全状态更新 / MSRV and preservation status update

2026-12-25 补充，基线 `b06adbb`。本节不修改上面的原型结论，只记录其后发生、并与之直接相关的三件事。

**工作区 MSRV 已确立。** 原型记录成文时 Nexum 工作区还没有声明最低工具链。[PR #125](https://github.com/liveait/Nexum/pull/125) 把 Rust 1.89 定为工作区最低受支持工具链，并由 CI 的 `msrv` job 以 `cargo check --locked --workspace --all-targets` 强制；[PR #126](https://github.com/liveait/Nexum/pull/126) 补齐了 1.89 上的 Clippy 与 doctest 门槛。因此上文「实际最低版本尚未查明」与「不接受提高 MSRV」就工作区而言已被取代，详见 [DEVELOPMENT.md 最低受支持工具链](../DEVELOPMENT.md#msrv)。上文提到的「三处未提交兼容修正」也已分别提交：#125 改 `apps/server/src/main.rs` 的 `PathBuf::is_empty`，#126 改 `crates/engine/src/ftp/resume.rs` 的 doctest 与 `apps/desktop/src-tauri/src/desktop_lib.rs` 的断言。

**librqbit 9.1.0 自身的下限已单独测出。** 在工作区之外的临时消费者（`librqbit = "=9.1.0"`、`default-features = false`、`features = ["rust-tls"]`，解析出 350 个包）上：默认解析会选中 `leaky-bucket 1.1.5`，其 `parking_lot 0.13.0` → `lock_api 0.5.0` 与 `parking_lot_core 0.10.0` 声明需要 Rust 1.95，1.85 与 1.89 的 `check --locked` 都以 exit 101 失败；把 `leaky-bucket` 钉到 `1.1.2` 后 1.89 通过（`1.1.4` 不够，它同样声明 1.95），1.88 仍只因 `uuid 1.30.0`（需 1.89）失败。`librqbit-dht` 是非可选依赖，没有特性能关掉这条链。librqbit 本身是 edition 2024、未声明 `rust-version`，`src` 内使用 let-chain，故源码下限不低于 1.88。该探测没有改动产品 `Cargo.lock`。

**原型源码已不可取回。** 记录中的 `/tmp/nexum-rqbit-b1-wrapper` 随重启消失，现存证据只有上文的载荷摘要 `cb6203ed…`、`Cargo.lock` SHA-256 `dd623552…` 与保留下来的 `<wrapper-target-dir>` 备份；复现必须按这些摘要重建消费者。B1 资格门槛本身仍未通过，B2／M6 仍不进入。

Supplemented 2026-12-25 at base `b06adbb`. This section does not change the prototype conclusions above; it records three things that happened afterwards and bear directly on them.

**The workspace MSRV is now established.** When the prototype record was written, the Nexum workspace declared no minimum toolchain. [PR #125](https://github.com/liveait/Nexum/pull/125) set Rust 1.89 as the workspace minimum supported toolchain and enforces it with the CI `msrv` job running `cargo check --locked --workspace --all-targets`; [PR #126](https://github.com/liveait/Nexum/pull/126) closed the Clippy and doctest gates on 1.89. The statements above that the actual minimum version is unknown and that an MSRV increase is not accepted are therefore superseded for the workspace; see [Minimum supported toolchain](../DEVELOPMENT.md#msrv). The "three uncommitted compatibility adjustments" above are now committed as well: #125 changed `PathBuf::is_empty` in `apps/server/src/main.rs`, and #126 changed the doctest in `crates/engine/src/ftp/resume.rs` and the assertion in `apps/desktop/src-tauri/src/desktop_lib.rs`.

**librqbit 9.1.0's own floor was measured separately.** In a temporary consumer outside the workspace (`librqbit = "=9.1.0"`, `default-features = false`, `features = ["rust-tls"]`, resolving 350 packages): default resolution selects `leaky-bucket 1.1.5`, whose `parking_lot 0.13.0` → `lock_api 0.5.0` and `parking_lot_core 0.10.0` declare Rust 1.95, so `check --locked` failed with exit 101 on both 1.85 and 1.89. Pinning `leaky-bucket` to `1.1.2` makes 1.89 pass (`1.1.4` is not enough; it also declares 1.95), while 1.88 still fails only on `uuid 1.30.0`, which needs 1.89. `librqbit-dht` is a non-optional dependency, so no feature disables that chain. librqbit itself is edition 2024, declares no `rust-version`, and uses let-chain syntax in `src`, so its source floor is at least 1.88. The probe did not modify the product `Cargo.lock`.

**The prototype source is no longer retrievable.** The recorded `/tmp/nexum-rqbit-b1-wrapper` was lost on reboot. The surviving evidence is the payload digest `cb6203ed…` and `Cargo.lock` SHA-256 `dd623552…` recorded above plus the preserved `<wrapper-target-dir>` backup; reproducing requires rebuilding the consumer from those digests. The B1 qualification gate itself still has not passed, and B2/M6 still do not start.

## 持久化资格工具与两项门槛 / Durable qualification harness and the two gates

2026-12-25 在 `qualification/librqbit-wrapper/` 重建了原型，作为工作区内可复现的消费者 crate，取代上文的 `/tmp` 载荷。它有自己的 `[workspace]` 与 `Cargo.lock`，且不在根 `Cargo.toml` 的 `members` 中，因此产品 workspace 与产品 `Cargo.lock` 不受影响。

On 2026-12-25 the prototype was rebuilt at `qualification/librqbit-wrapper/` as a reproducible in-repo consumer crate, replacing the `/tmp` payload above. It carries its own `[workspace]` and `Cargo.lock` and is absent from the root `Cargo.toml`'s `members`, so the product workspace and product `Cargo.lock` are unaffected.

**`leaky-bucket` 不需要手工钉版本。** 消费者以 `resolver = "3"` 与 `rust-version = "1.89"` 解析时，Cargo 自动选中 `leaky-bucket 1.1.2`（`cargo tree --locked -i leaky-bucket` 显示 `librqbit-dht` → `librqbit` 这条唯一链路）。上文「把 `leaky-bucket` 钉到 `1.1.2`」是 MSRV 探测中的手工手段，不是集成所需；解析共 358 个包。

**`leaky-bucket` needs no manual pin.** Resolved with `resolver = "3"` and `rust-version = "1.89"`, Cargo selects `leaky-bucket 1.1.2` on its own (`cargo tree --locked -i leaky-bucket` shows the single `librqbit-dht` → `librqbit` path). The pinning described above was a manual device of the MSRV probe, not an integration requirement; resolution totals 358 packages.

**但起作用的是 `rust-version`，不是 resolver 3——这对 MSRV 集成是关键。** 在仓库外的临时目录里对同一份 manifest 做两次 `cargo generate-lockfile`，只增减 `rust-version` 一行：带 `rust-version = "1.89"` 时输出「Locking 357 packages to latest Rust 1.89 compatible versions」并显式记录 `Adding leaky-bucket v1.1.2 (available: v1.1.5, requires Rust 1.95)`，锁文件 358 个 `[[package]]`，与已提交的锁完全一致；去掉该行后输出「Locking 361 packages to latest Rust 1.98.1 compatible versions」，锁文件涨到 362 个包，`leaky-bucket` 变为 **1.1.5**，并带入 `lock_api 0.5.0` 这条 1.95 链。

**But it is `rust-version` that does the work, not resolver 3 — which matters for MSRV integration.** Two `cargo generate-lockfile` runs against the same manifest in a scratch directory outside the repository, differing only by the `rust-version` line: with `rust-version = "1.89"` Cargo reports "Locking 357 packages to latest Rust 1.89 compatible versions" and records `Adding leaky-bucket v1.1.2 (available: v1.1.5, requires Rust 1.95)` explicitly, producing 358 `[[package]]` entries identical to the committed lock. Removing that line reports "Locking 361 packages to latest Rust 1.98.1 compatible versions", grows the lock to 362 packages, moves `leaky-bucket` to **1.1.5** and pulls in `lock_api 0.5.0`, the 1.95 chain.

**产品 workspace 原本一个 `rust-version` 都没有声明——这是 MSRV 集成的真正前置条件。** 根 `Cargo.toml` 有 `resolver = "3"`，但它的 14 个成员 manifest 与根本身全都不含 `rust-version`（逐一核对 15 个文件）。因此按当时的现状把 `librqbit 9.1.0` 加进产品 workspace，解析会走上面第二条路径，MSRV job 的 `cargo check --locked --workspace --all-targets`（Rust 1.89.0）会因 1.95 依赖失败。**前置条件是给产品 workspace 声明 `rust-version`**，而不是钉 `leaky-bucket`。

**The product workspace declared no `rust-version` anywhere — the real prerequisite for MSRV integration.** The root `Cargo.toml` has `resolver = "3"`, but neither it nor any of its 14 member manifests declared `rust-version` (all 15 files checked individually). Adding `librqbit 9.1.0` to the product workspace in that state would therefore have taken the second path above, and the MSRV job's `cargo check --locked --workspace --all-targets` (Rust 1.89.0) would have failed on the 1.95 dependencies. **The prerequisite is declaring `rust-version` for the product workspace**, not pinning `leaky-bucket`.

该声明已补上：根与 14 个成员各加一行 `rust-version = "1.89"`（14 files changed, 14 insertions，无其它改动）。**对现有依赖零影响**——加之前先验证已提交的 555 包 `Cargo.lock` 在 1.89 上通过 `cargo metadata --locked`（exit 0）且逐字节未变；加之后 `cargo +1.89.0 check --locked --workspace --all-targets` 仍为 exit 0。现有依赖本来就全部兼容 1.89，所以这是纯声明性改动，改变的是将来重新解析时的上限。

The declaration is now in place: the root and all 14 members carry `rust-version = "1.89"` (14 files changed, 14 insertions, nothing else). **It has zero effect on existing dependencies** — verified before adding, the committed 555-package `Cargo.lock` passes `cargo metadata --locked` on 1.89 (exit 0) byte-for-byte unchanged; after adding, `cargo +1.89.0 check --locked --workspace --all-targets` is still exit 0. Existing dependencies were already 1.89-compatible, so this is a purely declarative change; what it changes is the ceiling on future re-resolution.

**成员级声明确实绑定解析，不需要 workspace 继承。** 上面那次探测是在单包 workspace 上做的，而产品是 14 个成员、根不声明 `rust-version`——这两点都不同，所以另做了一次对照：仓库外临时 workspace，根只有 `resolver = "3"`，声明只放在**一个成员**上，依赖 `librqbit = "=9.1.0"`。声明时 Cargo 报「Locking 346 packages to latest Rust **1.89** compatible versions」并记录 `Adding leaky-bucket v1.1.2 (available: v1.1.5, requires Rust 1.95)`，347 个包；不声明时报「Locking 350 packages to latest Rust **1.98.1** compatible versions」，`leaky-bucket` 为 **1.1.5**，351 个包。

**Member-level declarations do bind resolution; workspace inheritance is not required.** The probe above ran on a single-package workspace, whereas the product has 14 members and a root that declares no `rust-version` — both differ — so a second controlled experiment was run: a scratch workspace outside the repository whose root carries only `resolver = "3"`, with the declaration placed on a single **member**, depending on `librqbit = "=9.1.0"`. Declared, Cargo reports "Locking 346 packages to latest Rust **1.89** compatible versions" and records `Adding leaky-bucket v1.1.2 (available: v1.1.5, requires Rust 1.95)`, 347 packages. Not declared, it reports "Locking 350 packages to latest Rust **1.98.1** compatible versions", `leaky-bucket` **1.1.5**, 351 packages.

这两次探测都只解析、不编译，且都在仓库外，未触碰产品 `Cargo.lock`。**这仍然不等于 MSRV 集成完成**：librqbit 尚未进入产品依赖图，产品目标平台的最终 notices／bundle 复核也未做。它移除的是「接入后会撞 1.95 依赖」这个已验证的障碍。

Both probes only resolved and compiled nothing, and both ran outside the repository without touching the product `Cargo.lock`. **This is still not MSRV integration complete**: librqbit is not yet in the product dependency graph, and the final notices/bundle review for product target platforms has not been done. What it removes is the verified obstacle of "wiring it in would hit 1.95 dependencies".

两项门槛都在真实 loopback BT 传输上验证，seeder 经 `initial_peers` 直连，`disable_local_service_discovery` 与 `dht: None` 关掉组播与 DHT，不需要 tracker 或外部 fixture。

Both gates were verified on real loopback BT transfers, with the seeder reached directly via `initial_peers` and `disable_local_service_discovery` plus `dht: None` disabling multicast and DHT, so no tracker or external fixture is needed.

**门槛 A：分片完成错误。** `tests/piece_error_propagation.rs` 让自定义 Storage 的 `on_piece_completed` 返回注入错误。引擎的 `wait_until_completed()` 仍报告成功 —— 上游的丢弃行为在固定 API 上可复现；包装层的 `CompletionGate` 锁存该错误并拒绝完成。对照测试确认干净传输下 gate 为干净状态，因此拒绝不是因为 gate 恒假。

**Gate A: piece-completion errors.** `tests/piece_error_propagation.rs` makes the custom Storage's `on_piece_completed` return an injected error. The engine's `wait_until_completed()` still reports success, reproducing upstream's discard over the pinned API; the wrapper's `CompletionGate` latches the error and refuses completion. A control test confirms the gate stays clean on a clean transfer, so the refusal is not the gate being unconditionally false.

**门槛 B：worker 静默。** `tests/worker_quiescence.rs` 把一次真实分片写入停在关闭的 `WriteGate` 上，从另一线程执行 `pause` → `Session::stop` → 屏障 → runtime 销毁 → 线程 join。测试确认 `Session::stop` 返回时仍有 1 个写入在飞（缺陷复现），join 在该写入释放前不返回，返回时在飞写入为零、静默后无新写入，随后新的 owner 重新下载并逐字节核对 payload，seeder 全程存活。

**Gate B: worker quiescence.** `tests/worker_quiescence.rs` parks a real piece write on a closed `WriteGate`, then from another thread runs `pause` → `Session::stop` → barrier → runtime drop → thread join. The test confirms `Session::stop` returned with 1 write still in flight (the defect reproduced), that the join does not return before that write is released, that active writes are zero on return with no later write attempts, and then that a fresh owner re-downloads and byte-compares the payload with the seeder alive throughout.

**变异测试：屏障单独充分，不依赖 `Runtime::drop`。** 第一次变异（去掉屏障的 `wait_until_quiet`、保留 `drop(runtime)`）**没有**让行为断言失败 —— 静默其实来自 Tokio `Runtime::drop` 等待 `spawn_blocking` 任务结束。为区分两种机制，屏障现在上报 `BarrierReturned` 事件与 `OwnerReport::active_at_barrier_start`，测试据此断言屏障确实在有写入在飞时开始等待。三次变异结果：

**Mutation testing: the barrier alone suffices, independently of `Runtime::drop`.** The first mutation (removing the barrier's `wait_until_quiet` while keeping `drop(runtime)`) did **not** fail the behavioural assertion — the quiescence was coming from Tokio's `Runtime::drop` waiting for `spawn_blocking` tasks. To tell the two mechanisms apart, the barrier now reports a `BarrierReturned` event and `OwnerReport::active_at_barrier_start`, and the test asserts the barrier began waiting with a write actually in flight. Three mutations:

| 变异 / Mutation | 结果 / Result |
|---|---|
| 去掉屏障，保留 `drop(runtime)` / barrier removed, `drop(runtime)` kept | 行为断言仍通过（`Runtime::drop` 顶住了），但「屏障未上报返回」失败 / behavioural assertion still passes (`Runtime::drop` holds it), but "the barrier never reported returning" fails |
| 去掉屏障并把 `drop(runtime)` 换成 `mem::forget` / barrier removed and `drop(runtime)` replaced with `mem::forget` | 失败：`stop_and_join returned while a write was still parked` / fails: `stop_and_join returned while a write was still parked` |
| **保留屏障**，把 `drop(runtime)` 换成 `mem::forget` / **barrier kept**, `drop(runtime)` replaced with `mem::forget` | **通过** —— 屏障单独提供静默 / **passes** — the barrier alone provides quiescence |

第三行是关键：门槛 B 的保证不依赖 Tokio 的 `Runtime::drop` 语义，包装层自己的屏障就是充分的。第二行说明两者都不在时保证确实会破。第一行说明单靠 `Runtime::drop` 也能顶住，但那是无期限、无法报告失败的等待；屏障给出有界超时（`QUIESCE_TIMEOUT`，60 秒）与显式失败，这一点由 `storage.rs` 的单元测试 `barrier_reports_failure_rather_than_hanging` 单独覆盖。原记录中把静默归因于 runtime 销毁的说法由此更正。

The third row is the finding that matters: Gate B's guarantee does not depend on Tokio's `Runtime::drop` semantics — the wrapper's own barrier is sufficient. The second row shows the guarantee genuinely breaks when neither is present. The first row shows `Runtime::drop` alone can also hold it, but that wait has no deadline and no way to report failure; the barrier supplies a bounded timeout (`QUIESCE_TIMEOUT`, 60 seconds) and an explicit failure, covered on its own by the `storage.rs` unit test `barrier_reports_failure_rather_than_hanging`. The earlier record's attribution of quiescence to runtime destruction is hereby corrected.

```bash
cd qualification/librqbit-wrapper
cargo +1.89.0 fmt --all -- --check
cargo +1.89.0 check --locked --all-targets
cargo +1.89.0 test --locked
cargo +1.89.0 clippy --locked --all-targets -- -D warnings
cargo +1.89.0 tree --locked -i leaky-bucket
```

在 macOS arm64（`aarch64-apple-darwin`）上，Rust `1.89.0` 的格式检查、`check --locked --all-targets`、`test --locked` 与 `clippy --locked --all-targets -- -D warnings` 全部通过。9 项测试（6 项单元、2 项门槛 A、1 项门槛 B）连续 4 轮全绿，未出现 flake；整轮约 4 秒。工具自身 `Cargo.lock` SHA-256 为 `35c091d2d324235b73fdc79e4f4129dee91dd904e16aaf278a64b005d55efa44`；对 `src/`、`tests/` 与两份 manifest 逐文件取 SHA-256 后再取其摘要，得 `5254ea6603c33122363cf807d5a56498b30c732672c937887abd94e3a0a24fb0`。产品侧核验：根 `Cargo.lock` 不含 `nexum-librqbit-qualification` 也不含 `leaky-bucket`，`cargo metadata --locked` 通过，`git status` 只显示未跟踪的 `qualification/`，无已跟踪文件被修改。

On macOS arm64 (`aarch64-apple-darwin`) with Rust `1.89.0`, formatting, `check --locked --all-targets`, `test --locked` and `clippy --locked --all-targets -- -D warnings` all passed. The 9 tests (6 unit, 2 Gate A, 1 Gate B) were green across 4 consecutive runs with no flake; a full run takes about four seconds. The harness's own `Cargo.lock` SHA-256 is `35c091d2d324235b73fdc79e4f4129dee91dd904e16aaf278a64b005d55efa44`; taking SHA-256 per file over `src/`, `tests/` and both manifests and then digesting that list gives `5254ea6603c33122363cf807d5a56498b30c732672c937887abd94e3a0a24fb0`. Product-side verification: the root `Cargo.lock` contains neither `nexum-librqbit-qualification` nor `leaky-bucket`, `cargo metadata --locked` passes, and `git status` shows only the untracked `qualification/` with no tracked file modified.

**仍未完成 / Still open.** 工具通过两项门槛不等于候选获接受：B1、MSRV 集成、最终 notices/bundle 复核与 wrapper 集成都未关闭，B2／M6 仍不进入。工具只在 macOS arm64 上验证，未触碰产品代码、持久文件存储、任务 API、SQLite 或 Server 集成；每个可独立取消的传输需独占 Session 与 runtime 这一点是候选设计，尚未落地。

**工具由专门的 CI job 运行。** 它自成一个 workspace 且不是根 `members` 的成员，所以 CI 的 `cargo fmt --all`、`check --locked --workspace --all-targets` 与 `test --locked --workspace` 都看不到它（已核验：根 `cargo metadata --no-deps` 不含该包，根 `cargo fmt --all -- --check` 通过）。这既是隔离的保证，也意味着产品门槛不会替它跑。

因此 CI 增加了 `librqbit qualification` job，在 `qualification/librqbit-wrapper/**` 改动时于 Rust 1.89.0 上执行上面那四道门（`--test-threads=1`，与产品门槛一致）。选 1.89 而不是 stable 是因为依赖解析才是脆弱处：`leaky-bucket` 落在 1.89 兼容版本上全靠工具声明 `rust-version = "1.89"` 加 resolver 3，这种漂移在 stable 上看不出来，只会让下限破掉。job 沿用 Desktop macOS job 的 fail-open 写法：main 的每次 push 都跑，路径检测失败时也跑。跑在廉价的 Ubuntu 池上，工具不需要系统依赖，不去争抢稀缺的 macOS 池。

**The harness is run by a dedicated CI job.** It is its own workspace and absent from the root `members`, so CI's `cargo fmt --all`, `check --locked --workspace --all-targets` and `test --locked --workspace` all skip it (verified: root `cargo metadata --no-deps` does not list the package, and root `cargo fmt --all -- --check` passes). That is what makes the isolation hold, and it also means the product gates will not run it.

CI therefore gains a `librqbit qualification` job that runs the four gates above on Rust 1.89.0 with `--test-threads=1`, matching the product gates, whenever `qualification/librqbit-wrapper/**` changes. 1.89 rather than stable is chosen because dependency resolution is the fragile part: `leaky-bucket` landing on a 1.89-compatible version depends entirely on the harness declaring `rust-version = "1.89"` under resolver 3, and that drift is invisible on stable while still breaking the floor. The job follows the Desktop macOS job's fail-open shape: every push to main runs it, and so does a pull request when path detection fails. It runs on the cheap Ubuntu pool, since the harness needs no system packages and should not compete for the scarce macOS one.

**Linux 已由该 job 的首次运行验证。** 上面所有本地结果都在 macOS arm64 上取得。job 在提交 `d96f368` 的 [首次运行](https://github.com/liveait/Nexum/actions/runs/51780491254/job/160078669677) 中于 `ubuntu-latest` 通过，耗时 1 分 34 秒，`Check formatting`、`Check`、`Test`、`Clippy` 四步全部执行并通过（按步骤逐项核对，不以绿色徽章代替）。路径门 `Detect qualification changes` 同时通过，说明门控真的放行而非静默跳过——后者与「一切正常」在外观上无法区分，是这个 job 最需要防的失败模式。

这构成 Linux 侧的第一份证据，但它只覆盖这个 job 本身：工具的超时预算（park 120 秒、传输 180 秒、静默 60 秒）远宽于实测耗时，单次通过不等于多次运行无 flake。Linux 上的重复稳定性仍未测量。

**Linux verified by the job's first run.** Every local result above was taken on macOS arm64. The job passed on `ubuntu-latest` in 1 minute 34 seconds at commit `d96f368` in [its first run](https://github.com/liveait/Nexum/actions/runs/51780491254/job/160078669677), with `Check formatting`, `Check`, `Test` and `Clippy` all executed and passing — checked step by step rather than inferred from a green badge. The `Detect qualification changes` gate passed in the same run, showing the gate really let the job through instead of silently skipping it; the latter is indistinguishable from "all fine" in appearance and is the failure mode this job most needs to guard against.

This is the first Linux evidence, but it covers only this job: the tool's timeouts (120s park, 180s transfer, 60s quiesce) sit far above observed durations, and a single pass does not establish the absence of flakes. Repeated stability on Linux remains unmeasured.

## 第三方许可复核 / Third-party licence review

B1 的最后一项具名缺口是「最终 notices/bundle 复核」。2026-12-25 在 `aarch64-apple-darwin`、stable Rust 1.98.1、`cargo-about 0.9.3` 上完成，结论是**产品当前一份第三方许可都不随包分发**，而候选依赖本身不引入任何 copyleft。

The last named B1 gap was the "final notices/bundle review". Completed 2026-12-25 on `aarch64-apple-darwin`, stable Rust 1.98.1, `cargo-about 0.9.3`. The conclusion is that **the product ships no third-party notices at all**, while the candidate dependency itself introduces no copyleft.

**产品侧没有任何许可交付物。** `apps/desktop/src-tauri/resources/` 是空目录，而 `tauri.conf.json` 把 `"resources/": ""` 映射进 bundle；仓库里除根 `LICENSE`（MIT）外没有任何 LICENSE/COPYING/NOTICE 被 git 跟踪；`scripts/verify-desktop-bundle.mjs` 不检查许可；`.github/workflows/` 里 `cargo-about`、license、notices 一次都没出现。仓库中匹配 `*notice*` 的文件只有 `firstRunNotice.ts` / `upgradeNotice.ts` 及其测试，属于界面文案，与许可无关。

**The product has no licence deliverable.** `apps/desktop/src-tauri/resources/` is an empty directory even though `tauri.conf.json` maps `"resources/": ""` into the bundle; apart from the root `LICENSE` (MIT) no LICENSE/COPYING/NOTICE file is tracked by git; `scripts/verify-desktop-bundle.mjs` checks no licences; and `cargo-about`, license and notices appear nowhere in `.github/workflows/`. The only `*notice*` files in the repository are `firstRunNotice.ts`, `upgradeNotice.ts` and their tests, which are UI copy unrelated to licensing.

**`nexum-desktop` 缺 `license` 字段，这会让报告直接生成失败。** 14 个成员中有 13 个声明 `license = "MIT"`，只有 Desktop 没有；根 `LICENSE` 也是 MIT，故补上同一行。缺它时 cargo-about 不是警告而是报错退出：`unable to synthesize license expression … encountered 1 errors resolving licenses, unable to generate output`。资格工具 `nexum-librqbit-qualification` 有同样问题，在 `--fail` 下同样失败，一并补上。

**`nexum-desktop` had no `license` field, and that fails generation outright.** Thirteen of the fourteen members declare `license = "MIT"`; only Desktop did not, and the root `LICENSE` is MIT, so the same line was added. Without it cargo-about does not warn but errors out: `unable to synthesize license expression … encountered 1 errors resolving licenses, unable to generate output`. The harness `nexum-librqbit-qualification` had the same defect and fails under `--fail` for the same reason; both were fixed.

**本 RFC 前面那份 accepted 列表是错的，两个方向都错。** 它被沿用到本次复核，但把它清空、让每次生成失败自己指出真正需要的许可，得到的结果完全不同：有 5 项没有任何依赖需要（`BSD-2-Clause`、`BSL-1.0`、`CC0-1.0`、`LGPL-2.1-or-later`、`Unlicense`），另有 1 项被需要却没有（`Apache-2.0 WITH LLVM-exception`，来自 Tauri 构建依赖链上的 `target-lexicon 0.12.16`）。现在仓库里的 `licensing/about.toml` 共 11 项，是产品图与候选图各自最小集的并积。

**The accepted list earlier in this RFC was wrong, in both directions.** It had been carried forward into this review, but emptying it and letting each generation failure name the licence actually required gives a different answer: five entries are needed by nothing (`BSD-2-Clause`, `BSL-1.0`, `CC0-1.0`, `LGPL-2.1-or-later`, `Unlicense`) and one required licence was missing (`Apache-2.0 WITH LLVM-exception`, from `target-lexicon 0.12.16` on Tauri's build-dependency chain). The repository's `licensing/about.toml` now holds 11 entries, the union of the two workspaces' individually minimal sets.

其中 `LGPL-2.1-or-later` 值得单说：它从来不是被需要的，`r-efi` 只是在 `MIT OR Apache-2.0 OR LGPL-2.1-or-later` 这个三重许可里把它列为选项之一，MIT 与 Apache 分支已经满足要求。把它从列表里去掉意味着以后真的出现 LGPL-only 依赖时，门槛会失败并要求一次明确决定，而不是静默放行进 bundle。

`LGPL-2.1-or-later` deserves its own sentence: it was never actually required. `r-efi` merely lists it as one option in the triple `MIT OR Apache-2.0 OR LGPL-2.1-or-later`, which the MIT and Apache branches already satisfy. Removing it from the list means a future genuinely LGPL-only dependency fails the gate and forces an explicit decision instead of slipping into a bundle.

两个解析细节踩过了才写进配置注释：`accepted` 的每一项按单个 `Licensee` 解析，`"0BSD OR MIT OR Apache-2.0"` 这种整条表达式会报 `expected a 'WITH' here`，所以 OR 的每个分支要拆开、只需接受其中一支；而 `satisfies` 会连 `WITH` 附加项一起比较，所以 `Apache-2.0 WITH LLVM-exception` 必须整条写出，单列 `LLVM-exception` 同样解析失败。

Two parsing details had to be learned before the config comments could be written: each `accepted` entry is parsed as a single `Licensee`, so a whole expression like `"0BSD OR MIT OR Apache-2.0"` fails with `expected a 'WITH' here` — the OR branches must be split and only one of them accepted; and `satisfies` compares the `WITH` addition too, so `Apache-2.0 WITH LLVM-exception` has to be written whole, while listing `LLVM-exception` on its own fails to parse as well.

**候选依赖不引入 copyleft。** 按 `--target aarch64-apple-darwin` 过滤后，候选图 257 个 crate、93 条许可文本；其中 186 个不在产品 macOS 图里，这 186 个中**copyleft 表达式为 0**。13 个 `librqbit*` crate 全部是 Apache-2.0。

**The candidate introduces no copyleft.** Filtered to `--target aarch64-apple-darwin`, the candidate graph holds 257 crates and 93 licence texts; 186 of them are not in the product's macOS graph, and **zero** of those 186 carry a copyleft expression. All thirteen `librqbit*` crates are Apache-2.0.

**真正编进 macOS 的 copyleft 只有 MPL-2.0，而且来自 Tauri，不来自 librqbit。** `cssparser 0.36.0`、`cssparser-macros 0.6.1`、`selectors 0.36.1`、`dtoa-short 0.3.5` 经 `dom_query` ← `tauri-plugin-fs`／`tauri-utils` 进入，`option-ext 0.2.0` 经 `wry` → `dirs` 进入；五个都自带许可文本（`LICENSE` 或 `LICENSE.txt`）。MPL-2.0 是文件级 copyleft：不修改不产生义务，一旦改动其中某个文件就要按 MPL 公开改动后的文件。`r-efi` 的 LGPL 选项不在 `aarch64-apple-darwin` 图内。

**The only copyleft actually compiled for macOS is MPL-2.0, and it comes from Tauri, not from librqbit.** `cssparser 0.36.0`, `cssparser-macros 0.6.1`, `selectors 0.36.1` and `dtoa-short 0.3.5` arrive via `dom_query` ← `tauri-plugin-fs` / `tauri-utils`, and `option-ext 0.2.0` via `wry` → `dirs`; all five ship their own licence text (`LICENSE` or `LICENSE.txt`). MPL-2.0 is file-level copyleft: unmodified use creates no obligation, but patching one of those files requires publishing the modified files under the MPL. The `r-efi` LGPL option is not in the `aarch64-apple-darwin` graph.

**计数与其边界。** 产品全目标图 513 个 crate、138 条许可文本；macOS 过滤后 317 个（303 个 registry 包 + 14 个工作区成员）、109 条文本。303 这个数与 `cargo tree --workspace --target aarch64-apple-darwin` 的结果**逐一相等，双向差集都是 0**——第一次比对出现 426 对 317 的差异，原因是 `--prefix none` 的输出带 `(*)` 与 `(proc-macro)` 后缀而解析脚本没剥掉，那次比对作废，此处是重做后的结果。按 normal 边只有 284 个，即报告里仍有 19 个是构建期或开发期依赖（`tauri-build`、`cc`、`pkg-config`、`vcpkg`、`embed-resource` 等），不会随包分发；五个 MPL crate 都不在这 19 个里。

**Counts, and their limits.** The product's all-targets graph is 513 crates with 138 licence texts; filtered to macOS it is 317 (303 registry packages plus 14 workspace members) with 109 texts. The 303 is **exactly equal** to `cargo tree --workspace --target aarch64-apple-darwin`, with an empty difference in both directions — an earlier comparison reporting 426 against 317 was void, because `--prefix none` output carries `(*)` and `(proc-macro)` suffixes that the parsing script did not strip; the figure here is the redo. On normal edges only there are 284, so 19 crates in the report are build-time or development-time dependencies (`tauri-build`, `cc`, `pkg-config`, `vcpkg`, `embed-resource` and others) that never ship; none of the five MPL crates is among those 19.

**许可文本的完整度有一处真实缺口。** macOS 产品图里 91 个 crate 用的是 cargo-about 的**通用默认文本**而不是各自包内的文件（70 个 Apache-2.0、20 个 MIT、1 个 BSD-3-Clause），原因是它们只声明 SPDX 表达式而没有随包放许可文件；候选图对应的是 57 个。条款本身照常适用，缺的是署名文本，这属于 notices 完整度问题而不是许可冲突，但在补齐前不能声称报告已经可分发。

**Licence-text completeness has one real gap.** In the macOS product graph, 91 crates are served by cargo-about's **generic default text** rather than a file from their own package (70 Apache-2.0, 20 MIT, 1 BSD-3-Clause), because they declare an SPDX expression without shipping a licence file; the candidate graph's figure is 57. The terms still apply — what is missing is attribution text. That is a notices-completeness problem rather than a licence conflict, but until it is closed the report cannot be claimed as distributable.

**门槛已经落地，不是临时脚本。** CI 新增 `notices` job：装钉住校验和的 cargo-about 0.9.3 预编译二进制（`x86_64-unknown-linux-musl`，SHA-256 `3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4`），`cargo fetch --locked` 把源码解到本地，再跑 `cargo-about generate --manifest-path Cargo.toml --config licensing/about.toml --locked --offline --fail --format json`，结果作为 artifact 上传。`--fail` 的两侧都实测过：产品侧 exit 0、零警告；候选侧在补 `license` 字段之前 exit 1，补之后才是干净的，所以这道门对两边都真的会响。资格工具**故意不进这道门**：它不分发任何东西，而且等 librqbit 进入产品依赖图后，这道门会自动覆盖它。

**The gate is real, not a throwaway script.** CI gains a `notices` job: it installs the checksum-pinned cargo-about 0.9.3 prebuilt binary (`x86_64-unknown-linux-musl`, SHA-256 `3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4`), runs `cargo fetch --locked` to get sources on disk, then `cargo-about generate --manifest-path Cargo.toml --config licensing/about.toml --locked --offline --fail --format json`, and uploads the result as an artifact. `--fail` was tested on both sides: the product exits 0 with zero warnings, and the candidate exited 1 before its `license` field was added and is clean after, so the gate genuinely fires for both. The harness is **deliberately not gated here**: it ships nothing, and once librqbit joins the product dependency graph this job covers it automatically.

**首次真实运行既证实了这道门，也纠正了它自己。** Run `51803383290`（`d44da13`）全绿，`Notices` 用时 1m15s，artifact `nexum-notices` 为 5,561,345 字节的 JSON，顶层键 `overview`／`licenses`／`crates`，含 **513 个 crate、138 条许可文本**——与本次复核在本地得到的 all-targets 计数完全一致，所以这道门量的确是复核时量的那张图。同一次运行也暴露了两个错误，都在我这一侧：其一，`cargo fetch --locked --workspace` 根本不是合法调用，`cargo fetch` 没有包选择参数，job 因此在 13 秒处以用法错误退出（已修）；其二，**"清空列表、让每次失败指出所需许可"这个推导方法本身对 `OR` 有误导**——一条 `OR` 表达式只要有一支被接受就算满足，所以只作为某个析取支出现的许可其实并不需要。据此从 `accepted` 去掉 `0BSD` 与 `MIT-0`：前者只被 `adler2` 的 `0BSD OR MIT OR Apache-2.0` 提及，后者只被 `dunce` 的 `CC0-1.0 OR MIT-0 OR Apache-2.0` 提及，两者的 MIT／Apache 分支都已在列表上。这不是猜测：同一次绿色运行里 `BSL-1.0`、`LGPL-2.1-or-later`、`Unlicense`、`CC0-1.0` 都不在列表上却照样通过，四个方向都证明了这条规则。列表由 11 项收到 **9 项**，其余九项各有严格依据——或是裸表达式（如 `target-lexicon` 的 `Apache-2.0 WITH LLVM-exception`），或出现在 `AND` 的每一支里。换句话说，被我从前一份列表里删掉的那类"没有依赖需要的条目"，我自己第一版又添了两个。

**The first real run both confirmed the gate and corrected it.** Run `51803383290` (`d44da13`) is fully green; `Notices` took 1m15s and its `nexum-notices` artifact is 5,561,345 bytes of JSON with top-level keys `overview`/`licenses`/`crates`, holding **513 crates and 138 licence texts** — identical to the all-targets figures this review measured locally, so the gate is measuring the same graph the review did. The same run exposed two errors, both mine. First, `cargo fetch --locked --workspace` is not a valid invocation at all: `cargo fetch` has no package selection, so the job died at 13 seconds with a usage error (fixed). Second, **the derivation method itself — empty the list and let each failure name the licence required — misleads on `OR`**: a disjunction is satisfied by any one accepted branch, so a licence that appears only as a branch is not actually required. On that basis `0BSD` and `MIT-0` were dropped from `accepted`: the first is named only by `adler2`'s `0BSD OR MIT OR Apache-2.0`, the second only by `dunce`'s `CC0-1.0 OR MIT-0 OR Apache-2.0`, and both already have their MIT/Apache branches accepted. This is not a guess — in that same green run `BSL-1.0`, `LGPL-2.1-or-later`, `Unlicense` and `CC0-1.0` are all absent from the list and the gate still passes, which proves the rule from four directions. The list goes from 11 entries to **9**; the remaining nine each have strict grounds, being either a bare expression (such as `target-lexicon`'s `Apache-2.0 WITH LLVM-exception`) or a branch of an `AND`. In other words, the very class of "entry no dependency needs" that I deleted from the earlier list, my own first version had added twice.

**收紧之后门照样过，但报告变了一处——"不需要"不等于"没在用"。** Run `51805555658`（`d28d811`）全绿，`Notices` 1m24s、七步全过，artifact 仍是 **513 个 crate**，报告出现的许可 id 全部被这 9 项覆盖，唯一 copyleft 仍只有 MPL-2.0。但许可文本从 **138 变成 137**：crate 数没变，所以不是谁丢了许可，少掉的那一条是 `adler2 2.0.1` 的 `LICENSE-0BSD`（`used_by: adler2`）。也就是说 `0BSD` 从来不是**门**所需要的——去掉它照样通过——但它此前**是被用上的**，cargo-about 拿那份文件给 `adler2` 做归因；现在归因落到 MIT／Apache 分支。报告里 `adler2` 的表达式仍如实记着 `0BSD OR MIT OR Apache-2.0`，没有被改写，而三方许可的 crate 用哪一支归因都成立，所以这个变化无害。值得记下来的是那条区分：**删掉一个 accepted 条目可能改变某个 crate 的归因文本，而不只是放宽或收紧门槛**。另外澄清一个计数口径：`licenses` 数组的 138 项是 **138 份不同的许可文本文件**，不是 138 种许可——它们只对应 9 个不同的 SPDX id，其中 MIT 一家就占 63 份。

**Tightening the list kept the gate green, but the report changed in one place — "not required" is not the same as "not used".** Run `51805555658` (`d28d811`) is fully green; `Notices` took 1m24s with all seven steps passing, the artifact still holds **513 crates**, every licence id it reports is covered by those 9 entries, and MPL-2.0 remains the only copyleft. But licence texts went from **138 to 137**: the crate count is unchanged, so nothing lost a crate, and the entry that disappeared is `adler2 2.0.1`'s `LICENSE-0BSD` (`used_by: adler2`). In other words `0BSD` was never required by the **gate** — dropping it still passes — but it *was* being used, with cargo-about taking that file to attribute `adler2`; attribution now falls to the MIT/Apache branch. The report still records `adler2`'s expression honestly as `0BSD OR MIT OR Apache-2.0` rather than rewriting it, and for a tri-licensed crate any branch is a valid attribution, so the change is benign. What is worth recording is the distinction itself: **removing an `accepted` entry can change which text a crate is attributed by, not merely loosen or tighten the gate.** One counting clarification too: those 138 `licenses` entries are **138 distinct licence text files**, not 138 distinct licences — they map to just 9 SPDX ids, 63 of them MIT.

复现命令如下。注意 `--format json` 与位置参数模板互相顶撞：只要给了模板，handlebars 就赢，`--format json` 被静默忽略——本次复核早期就因此把一份 HTML 当成了 JSON（文件字节数与同名 HTML 完全一致才发现）。要么给模板出 HTML，要么不给模板出 JSON。

The reproduction commands follow. Note that `--format json` and a positional template collide: give a template and handlebars wins, silently ignoring `--format json` — early in this review that turned an HTML report into a file named `.json`, caught only because its byte count matched the same-named HTML exactly. Either pass a template for HTML, or pass neither for JSON.

```bash
cargo install cargo-about --version 0.9.3 --locked --features cli --root /tmp/nexum-cargo-about
# JSON, no template (a positional template would silently override --format json)
/tmp/nexum-cargo-about/bin/cargo-about generate \
  --manifest-path Cargo.toml --config licensing/about.toml \
  --locked --offline --fail --format json --output-file nexum-notices.json
# The qualification harness is its own workspace:
/tmp/nexum-cargo-about/bin/cargo-about generate \
  --manifest-path qualification/librqbit-wrapper/Cargo.toml \
  --config licensing/about.toml --locked --offline --format json \
  --output-file /tmp/nexum-candidate-notices.json
```

**仍未完成 / Still open.** 这道门关的是许可清单，不是 bundle：App 目前仍然不携带任何第三方许可文件，`resources/` 依旧为空，把生成的报告放进 bundle 并在 `verify-desktop-bundle.mjs` 里加检查属于 M3 分发工作，本次没有做。91 个依赖通用默认文本的 crate 也仍未取得各自署名文本。最终报告仍需在 librqbit 真正进入产品依赖图、锁文件定型后按产品目标平台重生成。

**Still open.** This gate polices the licence list, not the bundle: the app still carries no third-party licence files, `resources/` is still empty, and putting a generated report into the bundle with a matching check in `verify-desktop-bundle.mjs` belongs to the M3 distribution work and was not done here. The 91 crates served by the generic default text still lack their own attribution text either. The final report still has to be regenerated for the product's target platforms once librqbit is actually in the product dependency graph and the lockfile has settled.
