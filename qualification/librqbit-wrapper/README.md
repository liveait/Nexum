# librqbit 9.1.0 资格检查工具 / librqbit 9.1.0 Qualification Harness

这里的东西不是产品代码。它是一个可复现的消费者 crate，用来回答 [RFC 0005](../../docs/RFC/0005-librqbit-qualification.md) 提出的两个问题，这两个问题是进入 B2／M6 的门槛。

Nothing here is product code. This is a reproducible consumer crate that answers the two questions [RFC 0005](../../docs/RFC/0005-librqbit-qualification.md) raises as the gate into B2/M6.

## 它回答什么 / What it answers

1. **分片完成时的存储错误能到达调用方吗？** 上游 `torrent_state/live/mod.rs` 的 `on_piece_completed` 把存储错误写进 debug 日志后丢弃，引擎仍然报告完成。门槛 A 要求包装层不可绕过的 completion gate 拒绝这种完成。
2. **停止 Session 会停掉它的 worker 吗？** 上游 `session.rs` 的 `Session::stop` 取消后固定睡一秒就返回，不 join 任何东西。门槛 B 要求 `stop_and_join` 在存储静默之前不返回。

1. **Does a piece-completion storage failure reach the caller?** Upstream's `on_piece_completed` logs the storage error at debug level and drops it; the engine still reports completion. Gate A requires a non-bypassable wrapper completion gate to refuse that completion.
2. **Does stopping a session stop its workers?** Upstream's `Session::stop` cancels, sleeps one second and returns without joining anything. Gate B requires `stop_and_join` not to return until storage is quiet.

Both upstream behaviours were re-confirmed verbatim in the pinned source before these tests were written.

## 布局 / Layout

| 路径 | 作用 |
|------|------|
| `src/gate.rs` | `CompletionGate` — 锁存第一个分片完成错误，并据此拒绝完成。 |
| `src/storage.rs` | `GuardedStorage` 委托给 librqbit 自己的文件系统存储；`WriteGate` 让测试把一次写入停在中途并统计在飞写入。 |
| `src/fixture.rs` | 确定性 payload、内容生成，以及不需要 tracker／DHT／组播的 loopback seeder。 |
| `src/owner.rs` | `TransferOwner` — 一次传输独占一个 OS 线程和一个 Tokio runtime，跑停止序列，然后在报告完成前等待静默。 |
| `tests/piece_error_propagation.rs` | 门槛 A：注入错误 + 干净对照。 |
| `tests/worker_quiescence.rs` | 门槛 B：停住写入、停止、join、再下载并逐字节核对 payload。 |

| Path | Purpose |
|------|---------|
| `src/gate.rs` | `CompletionGate` — latches the first piece-completion error and refuses completion on that basis. |
| `src/storage.rs` | `GuardedStorage` delegates to librqbit's own filesystem storage; `WriteGate` lets a test park one write mid-flight and count what is in flight. |
| `src/fixture.rs` | Deterministic payload, content generation, and a loopback seeder needing no tracker/DHT/multicast. |
| `src/owner.rs` | `TransferOwner` — one transfer on its own OS thread and Tokio runtime, runs the stop sequence, then waits for quiescence before reporting completion. |
| `tests/piece_error_propagation.rs` | Gate A: injected failure plus a clean control. |
| `tests/worker_quiescence.rs` | Gate B: park a write, stop, join, then download again and byte-compare the payload. |

## 与工作区的隔离 / Isolation from the workspace

本目录有自己的 `[workspace]` 和 `Cargo.lock`，并且**不在**根 `Cargo.toml` 的 `members` 里。产品 workspace 与产品 `Cargo.lock` 因此不受影响：根 manifest 用显式成员列表，`leaky-bucket` 也不出现在产品锁文件里。

This directory has its own `[workspace]` and `Cargo.lock`, and is **not** in the root `Cargo.toml`'s `members`. The product workspace and product `Cargo.lock` are therefore unaffected: the root manifest uses an explicit member list, and `leaky-bucket` does not appear in the product lockfile.

依赖用 `resolver = "3"` 加 `rust-version = "1.89"` 解析，这会自动把 `leaky-bucket` 选到 `1.1.2`（RFC 里记录的 1.89 兼容下限）。不需要手工钉版本；加了反而多一处要维护的约束。

Dependencies resolve through `resolver = "3"` plus `rust-version = "1.89"`, which selects `leaky-bucket 1.1.2` on its own — the 1.89-compatible floor recorded in the RFC. No manual pin is needed; adding one would only be another constraint to maintain.

## 运行 / Running

```bash
cd qualification/librqbit-wrapper
cargo +1.89.0 fmt --all -- --check
cargo +1.89.0 check --locked --all-targets
cargo +1.89.0 test --locked -- --test-threads=1
cargo +1.89.0 clippy --locked --all-targets -- -D warnings
```

CI 的 `librqbit qualification` job 在 Rust 1.89.0 上跑同样四步，只在 `qualification/librqbit-wrapper/**` 改动时运行。用 1.89 而不是 stable，是因为 `leaky-bucket` 落在 1.89 兼容版本上全靠这里的 `rust-version = "1.89"` 加 resolver 3 —— 那种漂移在 stable 上看不出来。

The CI `librqbit qualification` job runs the same four steps on Rust 1.89.0, only when `qualification/librqbit-wrapper/**` changes. 1.89 rather than stable, because `leaky-bucket` landing on a 1.89-compatible version depends entirely on the `rust-version = "1.89"` plus resolver 3 declared here — that drift is invisible on stable.

测试在 loopback 上跑真实 BT 传输：本地 seeder 通过 `initial_peers` 直连，`disable_local_service_discovery` 与 `dht: None` 关掉组播和 DHT。不需要网络、tracker 或外部 fixture。整轮约 4 秒。

Tests run real BT transfers over loopback: a local seeder reached directly via `initial_peers`, with `disable_local_service_discovery` and `dht: None` turning off multicast and DHT. No network, tracker or external fixture is needed. A full run takes about four seconds.

## 不主张什么 / What this does not claim

- 不完成 B1、B2 或 M6。工具通过门槛不等于候选已获接受。
- 不是已集成的 Nexum wrapper。没有产品代码、持久文件存储、任务 API、SQLite 或 Server 集成经过这些测试。
- 只在 macOS arm64 上验证过。
- 每个可独立取消的传输需要自己的 Session 和 runtime；这个工具就是这样做的，但那是候选设计，不是已落地的实现。

- It closes none of B1, B2 or M6. Passing the gate is not acceptance of the candidate.
- It is not an integrated Nexum wrapper. No product code, durable file storage, task API, SQLite or Server integration is exercised.
- Verified on macOS arm64 only.
- Each independently cancellable transfer needs its own Session and runtime; that is how this harness does it, but it is a candidate design, not a landed implementation.