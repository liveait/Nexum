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
