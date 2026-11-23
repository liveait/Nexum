# Server 离线 FTP 发布恢复实施计划 / Server offline FTP publication recovery implementation plan

> 执行代理逐任务使用 superpowers:subagent-driven-development（推荐）或 superpowers:executing-plans，按实际结果勾选。 / Agentic workers must use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans and check steps off against actual results.

**目标 / Goal**　在普通与托管 Server 就绪后离线恢复既有 FTP prepared intent，实际 CLI 可查询同一任务和完整进度。 / Recover existing FTP prepared intents offline after standalone and managed Server readiness, with the same task and whole-file progress observable from the actual CLI.

**架构 / Architecture**　受限 worker 连接核对 schema 6 SQLite 决定授权，主 Core 提交 claim、rearm 与终态，文件操作和 join 在 ServerState 锁外。跨协议保护目录与按 owner 持有的租约共同保护文件。 / A confined worker connection fences the schema 6 SQLite namespace decision. The main Core commits claims, rearm and terminal state while file work and joins run outside ServerState. A cross-protocol protection catalog and owned leases protect files.

**技术 / Tech stack**　Rust、既有 rusqlite／libc／serde／SHA-256、真实 Server／CLI、macOS APFS。 / Rust, existing rusqlite/libc/serde/SHA-256, actual Server/CLI and macOS APFS.

**方案 / Spec**　[RFC 0004 Server 恢复 / Server recovery](../../RFC/0004-ftp-credentials-and-recovery.md#server-offline-ftp-publication-recovery)。基线 / Base `e9cc523a6ff3fd7f2c40a9f719c99755b357b10b`（tree `4a457881c02b68588b4138eca48ea19c8354a136`）。基线主分支 CI / Baseline main CI `45103280504`。

## 全局约束 / Global Constraints

- 普通桌面 macOS、schema 6、`ftp-publication/v1`、proof/plan 各 65536 字节上限、worker SQLite busy timeout 250 ms、托管 Ready 六秒、移除实际 join 十秒、Desktop kill/wait 两秒。 / Ordinary-desktop macOS, schema 6, `ftp-publication/v1`, 65536 byte limit per proof/plan, 250 ms worker SQLite busy timeout, six-second managed Ready, ten-second removal join, existing two-second Desktop kill/wait.
- 保留 `transfer:false`。fresh FTP、仅证明任务、认证网络传输、FTPS／BT 数据派发保持拒绝。FTP alias、final、journal 保留。显式报告非 macOS 恢复不支持。 / Keep `transfer:false`; fresh FTP, proof-only, authenticated network transfers, FTPS and BT data dispatch stay rejected. Preserve FTP aliases, finals and journals. Report unsupported recovery explicitly off macOS.
- 保留 [ADR 0003](../../decisions/0003-http-transfer-controls.md)、[ADR 0004](../../decisions/0004-cross-restart-http-resume.md)、[ADR 0007](../../decisions/0007-http-completion-reconciliation.md) 的取消、Range/validator、持久 receipt 和整文件进度；保留 RFC 0002 普通桌面残余竞态、旧 HTTP 和 M4 边界。 / Retain the ADRs' cancellation, Range/validator, durable receipt and whole-file progress contracts, plus RFC 0002's ordinary-desktop residual race boundary and the existing HTTP and M4 scope.
- 保留原 producer 及旧 intent 至 rearm 提交。打开文件、枚举、hash、sync、等待控制和 join 在 ServerState 锁外。SQLite 预约按 control → SQLite Immediate → 有界命名空间决定顺序获取并显式释放。 / Preserve the producer and old intent until rearm commits. File opens, enumeration, hashing, sync, control waits and joining run outside ServerState. Acquire and explicitly release the SQLite reservation in control → SQLite Immediate → bounded namespace decision order.
- 使用私有目录和测试内部屏障，不新增依赖、schema、生产环境测试开关、按地址绕行或弱化已有测试。原生 Desktop、签名、公证、发布与 M5 各有独立验收。 / Use private directories and test-internal barriers. Add no dependencies, schema changes, production fault switches, address bypasses or weakened tests. Native Desktop, signing, notarization, release and M5 keep their separate gates.

## 审查焦点 / Review Focus

1. 原 final 存在但换成同字节对象，不能回退原 source。只有 ENOENT 允许回退。Task 1。 / An equal-byte replacement final must not trigger source fallback. Only ENOENT allows it. Task 1.
2. 没有任务行的完全不可解码 orphan 无独立定位证据。HTTP 写入给出具体实例级错误，读请求继续工作。Tasks 2–3。 / An undecodable orphan without a task has no independent location witness. HTTP writes receive a concrete instance error while reads work. Tasks 2–3.
3. 错误落在 rearm 提交两侧时，状态、原 owner、revision 及事件须使用各自的完整快照。Task 2。 / Error paths on either side of rearm use their own complete state, owner and revision fences, including events. Task 2.
4. 私有 HTTP receipt 清理及闲置 HTTP remove 没有借用他人占用的权力。Task 3。 / A private HTTP receipt cleanup or inactive HTTP removal cannot borrow another worker's lease. Task 3.
5. 控制已结束和实际线程已 join 是不同事件。通知无 response ID 也不能落入通用 pause；删除不能在决定锁上用尽十秒后再开始计时。Task 4。 / Control finished and thread joined are different events. Notifications without response IDs must stay out of generic pause. The remove budget includes contention on the decision lock. Task 4.

## 文件职责 / File responsibilities

| 文件 / Files | 职责 / Responsibility |
| --- | --- |
| `crates/engine/src/ftp.rs`, `crates/engine/src/ftp/publication.rs` | 控制 sealing、严格定位、只读身份投影、保留原命名空间决定。 / Seal unused controls, locate strictly, project read-only identities and retain the namespace decision. |
| `crates/storage/src/ftp_publication.rs`, `crates/storage/src/ftp_resume.rs`, `crates/storage/src/origin.rs` | existing-only worker、逐行元数据、完整快照 CAS 与 typed 删除。 / Existing-only worker, row-classified metadata, full snapshot CAS and typed deletion. |
| `crates/core/src/ftp_publication.rs`, `crates/core/src/lib.rs`, `crates/task/src/lib.rs` | 单顺序启动恢复、opaque tickets、持久后事件与槽位。 / One-pass startup, opaque tickets, and post-commit events and slots. |
| `apps/server/src/download_namespace.rs`（新增 / new）, `apps/server/src/main.rs` | HTTP 实际路径租约、保护目录、清理和派发入口。 / Lease actual HTTP write paths and integrate catalog, cleanup and dispatch. |
| `apps/server/src/ftp_recovery.rs`（新增 / new）, `apps/server/src/main.rs`, `apps/server/src/managed.rs`, `apps/server/src/origin_credentials.rs` | Worker／join owner、受限 RPC 控制、监听后 dispatch 与移除围栏。 / Worker/join ownership, scoped RPC controls, post-listen dispatch and removal fencing. |
| `crates/{engine,storage,core}/tests/ftp_publication.rs`, `apps/server/tests/{persistence,managed}.rs`, `apps/server/tests/support/ftp_recovery.rs`（最后一项新增 / last one new） | 直接覆盖、私有生产者进程与真实消费者。 / Direct coverage, private producer subprocesses and actual consumers. |

## Task 1 — Engine 持有对象定位与控制结束 / Engine held-object locator and control finish

**文件 / Files**　修改 `crates/engine/src/ftp.rs`、`crates/engine/src/ftp/{completion,publication,publication_tests}.rs` 及 `crates/engine/tests/ftp_publication.rs`。 / Modify those FTP implementation and test files.

**接口 / Interfaces**　消费现有 `FtpPublicationPlan`、`FtpPublicationRequest<'_>`、`FtpCompletionRequest<'_>`、`FtpCompletionGuard`。下列结构私有构造及字段。 / Consume the existing plan, requests and guard. All new structures have private constructors and fields.

```rust
// nexum_engine::ftp
pub struct FtpRecoveryObjects { /* private */ }
pub struct FtpPublicationProtection { /* private, cloneable */ }
pub struct FtpNamespaceIdentity { /* private, Clone + Eq */ }

impl FtpTransferControl {
    pub fn finish_if_unstarted(&self) -> bool;
}
impl FtpPublicationPlan {
    pub fn open_recovery_objects(
        &self, request: &FtpPublicationRequest<'_>, private_data_dir: &Path,
    ) -> Result<FtpRecoveryObjects, FtpPublicationError>;
    pub fn protection(&self) -> FtpPublicationProtection;
}
impl FtpRecoveryObjects {
    pub fn directory(&self) -> &File;
    pub fn file(&self) -> &File;
}
impl FtpPublicationProtection {
    pub fn parent_identity(&self) -> &FtpNamespaceIdentity;
    pub fn file_identity(&self) -> &FtpNamespaceIdentity;
}
impl FtpCompletionProof {
    pub fn protection_for(
        &self, request: &FtpCompletionRequest<'_>,
    ) -> Result<FtpPublicationProtection, FtpReceiveError>;
}
impl FtpNamespaceIdentity {
    pub fn of_directory(directory: &File) -> Result<Self, EngineError>;
    pub fn of_regular_entry(path: &Path) -> Result<Option<Self>, EngineError>;
}
```

- [ ] 编写直接红测 `recovery_locator_opens_original_final_or_exact_source`、`recovery_locator_preserves_conflicts_and_rejects_data_directory_aliases`。断言任意严格 source leaf、仅 source、仅原 final、两者同 inode；final 错误对象时原 source 无任何改动；父目录/祖先及叶 symlink、FIFO、同字节异 inode、私有数据目录物理别名。对定位后的 guarded reconcile 检验 APFS 大小写／Unicode 的真实拼写。证明同一文件被 truncate、目录项发生变化或原文件有跨目录 hard link 时，依然命中稳定身份。 / Add red tests for arbitrary strict leaves, source/final/both, no fallback from conflicting final, symlinks, FIFO, equal-byte replacements and physical private-directory aliases. Check exact APFS case and Unicode spelling at guarded reconciliation. Check stable identity after file truncation, directory entry changes and across hard links.
- [ ] 编写 `finish_if_unstarted_wakes_pause_and_cannot_finish_started_attempt`。分别同步 finish 先赢、begin 先赢、预检失败/panic drop，断言 pause 有限返回、控制只能使用一次、已开始 worker 未退出前未被提前标记 finished。 / Add the control test with synchronized sealing-first, begin-first and early error/unwind, checking bounded waiter wakeups, single use and started-worker ownership.
- [ ] 运行目标 / Run the red targets. 预期旧接口无法建立这些行为，临时测试适配时保留原错误和断言记录。 / Expect missing interfaces or observable failed assertions and retain the evidence.
  ```sh
  cargo test --locked -p nexum-engine --test ftp_publication recovery_locator_
  cargo test --locked -p nexum-engine --lib finish_if_unstarted_wakes_pause_and_cannot_finish_started_attempt
  ```
- [ ] 在 Engine 实现定位及只读投影。严格核对旧 request，使用 `O_NOFOLLOW_ANY|O_DIRECTORY` 验证记录父目录，以物理祖先身份排除私有数据目录及 APFS 别名。final 优先，只在叶 ENOENT 时试 source。复用 regular file、length、identity、relative no-follow/nonblocking 检查及 reconcile 的拼写、摘要、决定与 postcheck。投影使用既有稳定对象身份（设备、inode 和不可变平台身份字段）。长度、mtime、ctime 由各自证据验证。独立 proof 投影需能在损坏 plan 时提供原父目录与文件身份，且不产生 publication request 或成功证据。 / Implement strict locating and the read-only projection. Reuse existing object checks and reconciliation, and exclude the private directory physically. The projection uses stable object identity (device, inode and immutable platform identity fields). Length, mtime and ctime belong to the relevant evidence checks. The independent proof projection supplies the original parent/file identities even for a corrupt plan and grants no publication authority.
- [ ] 在 `ftp.rs` 用 `compare_exchange(false, true, …)` sealing 后 mark_finished/wake。开始成功交由原 `begin`／`FinishOnDrop`，竞败不完成运行中的操作。 / Seal with compare_exchange and mark finished/wake only for the winner. Keep begin/FinishOnDrop in charge of started operations.
- [ ] 重跑红测命令并通过下列 Engine 检查，保存结果、提交单任务并固定 SHA 审查。 / Repeat the red commands, pass the Engine gates, retain results, commit the task and record its review SHA.
  ```sh
  cargo test --locked -p nexum-engine -- --test-threads=1
  cargo check --locked -p nexum-engine --all-targets
  cargo clippy --locked -p nexum-engine --all-targets -- -D warnings
  ```

## Task 2 — Storage/Core 离线恢复授权 / Storage/Core offline recovery authority

**文件 / Files**　修改上述 Storage／Core／Task 文件及 `crates/{storage,core}/tests/ftp_publication.rs`。 / Modify the listed Storage/Core/Task files and their publication integration tests.

**接口 / Interfaces**　消费 Task 1 持有文件及身份投影，复用 `FtpAttempt`、`StoredTask`、`OriginRecord` 与现有 `PreparedFtpPublication`、`PublishedFtpCompletion<'_>`。opaque 快照和只读保护索引用不同类型。 / Consume Task 1's held objects and identity projections. Reuse the existing snapshot/authority types. Opaque executable snapshots and the read-only catalog use separate types.

```rust
// nexum_storage::ftp_publication
pub struct FtpPublicationWorkerRepository { /* private connection */ }
pub struct FtpPublicationObservation { /* private bounded row snapshot */ }
pub enum FtpPublicationWitness<'a> {
    Active { task: &'a StoredTask, origin: &'a OriginRecord },
    Orphan { instance_id: &'a str, operation_id: &'a str },
    Unbound { task_id: Option<&'a str>, operation_id: Option<&'a str> },
}
impl FtpPublicationObservation {
    pub fn witness(&self) -> FtpPublicationWitness<'_>;
    pub fn plan_bytes(&self) -> Result<Option<&[u8]>, &str>;
    pub fn active_attempt(&self) -> Result<Option<&FtpAttempt>, &str>;
    pub fn independent_completion(&self) -> Option<&FtpCompletion>;
}
impl FtpPublicationWorkerRepository {
    pub fn open_existing(path: &Path, instance_id: &str) -> Result<Self, StorageError>;
    pub fn guard_ftp_publication(
        &self, task: &StoredTask, attempt: &FtpAttempt,
    ) -> Result<FtpAttemptGuard<'_>, StorageError>;
}
impl SqliteRepository {
    pub fn observe_ftp_publications(&self) -> Result<Vec<FtpPublicationObservation>, StorageError>;
    pub fn fail_unclaimed_ftp_publication(
        &mut self, task: &StoredTask, origin: &OriginRecord, diagnostic: &str,
    ) -> Result<StoredTask, StorageError>;
    pub fn update_ftp_recovery_task(
        &mut self, expected: &StoredTask, attempt: &FtpAttempt, updated: &StoredTask,
    ) -> Result<(), StorageError>;
    pub fn remove_ftp_operation(
        &mut self, task: &StoredTask, origin: &OriginRecord,
    ) -> Result<Option<StoredTask>, StorageError>;
}

// nexum_core::ftp_publication
pub struct FtpRecoveryCandidate { /* private task/origin/attempt/old intent */ }
pub struct ClaimedFtpRecovery { /* private; carries FtpRecoverySnapshot */ }
pub struct FtpRecoveryRearm { /* private checked plan and fresh authority */ }
pub struct FtpRecoverySnapshot { /* private, cloneable exact task/attempt */ }
pub struct FtpProtectionCatalog { /* private read-only entries */ }
pub struct ServerPublicationRecovery {
    pub restored: usize,
    pub candidates: Vec<FtpRecoveryCandidate>,
    pub protections: FtpProtectionCatalog,
}
impl FtpRecoveryCandidate {
    pub fn task_id(&self) -> &TaskId;
    pub fn operation_id(&self) -> &str;
    pub fn protection(&self) -> &FtpPublicationProtection;
}
impl ClaimedFtpRecovery {
    pub fn snapshot(&self) -> &FtpRecoverySnapshot;
    pub fn open_worker(&self, database: &Path) -> Result<FtpPublicationWorkerRepository, CoreError>;
    pub fn locate(&self, data_dir: &Path) -> Result<FtpRecoveryObjects, CoreError>;
    pub fn plan_rearm(&self, objects: &FtpRecoveryObjects) -> Result<FtpRecoveryRearm, CoreError>;
}
impl PreparedFtpPublication {
    pub fn recovery_snapshot(&self) -> FtpRecoverySnapshot;
    pub fn reconcile_on_worker<'p>(
        &'p self, worker: &FtpPublicationWorkerRepository, objects: &FtpRecoveryObjects,
        control: &FtpTransferControl,
    ) -> Result<PublishedFtpCompletion<'p>, CoreError>;
}
impl FtpProtectionCatalog {
    pub fn protects_file(&self, file: &FtpNamespaceIdentity) -> bool;
    pub fn quarantines_parent(&self, parent: &FtpNamespaceIdentity) -> bool;
    pub fn instance_error(&self) -> Option<&str>;
    pub fn diagnostics(&self) -> impl Iterator<Item = &str>;
}
impl Core<SqliteRepository> {
    pub fn read_ftp_publication_catalog(&self) -> Result<FtpProtectionCatalog, CoreError>;
    pub fn recover_server_publications(
        &mut self, has_http_receipt: impl FnMut(&StoredTask) -> bool,
    ) -> Result<ServerPublicationRecovery, CoreError>;
    pub fn claim_observed_ftp_publication(
        &mut self, candidate: &FtpRecoveryCandidate,
    ) -> Result<Option<ClaimedFtpRecovery>, CoreError>;
    pub fn persist_ftp_recovery_rearm(
        &mut self, claim: &ClaimedFtpRecovery, rearm: FtpRecoveryRearm,
    ) -> Result<PreparedFtpPublication, CoreError>;
    pub fn pause_ftp_recovery(
        &mut self, downloading: &FtpRecoverySnapshot,
    ) -> Result<FtpRecoverySnapshot, CoreError>;
    pub fn resume_ftp_recovery(
        &mut self, paused: &FtpRecoverySnapshot, downloading: &FtpRecoverySnapshot,
    ) -> Result<bool, CoreError>;
    pub fn fail_ftp_recovery(
        &mut self, expected: &FtpRecoverySnapshot, diagnostic: &str,
    ) -> Result<(), CoreError>;
    pub fn remove_ftp_operation(&mut self, origin: &OriginRecord) -> Result<DownloadTask, CoreError>;
}
```

- [ ] 编写 Storage 红测 `ftp_recovery_worker_opens_only_existing_matching_schema_six`、`ftp_recovery_state_and_removal_require_full_fences`、`ftp_recovery_observation_classifies_corrupt_rows`。核对无文件不创建、错误实例、未来/旧/缺 schema 不写、不初始化、SQLite busy timeout 250 ms；缺失／有界错误 BLOB 与有效行混合、仓库故障返回 Err；旧及新 owner fence、进度／速率／ETA／error 任一变化、暂停行、ID 重用均不覆盖获胜行。 / Add the three Storage red tests for strict existing-only open, 250 ms busy timeout, per-row bounded observation versus outage, and full snapshot/incarnation fences.
- [ ] 编写 Core 红测 `ftp_recovery_bootstrap_selects_mixed_failed_and_queued_once`、`ftp_recovery_catalog_covers_orphans_without_authority`、`ftp_recovery_claim_rearm_pause_and_failure_are_atomic`。核对 HTTP Failed receipt＋FTP Failed pending＋健康邻项、四种 queued 归一化来源、Created／仅前缀及 proof／Completed／orphan 不派发。删除或损坏已观察 plan 后无 claim。有效三种 journal 及合法 proof-only 行保护原文件，只有 proof 的行不能产生候选。有独立 proof 的损坏记录隔离原父，无见证 orphan 报实例故障。核对 rearm 两侧 CAS、只拒 Completed 与两个终态均拒绝、保留原 stage/slot/evidence、Paused 恢复同一快照与事件原子性。 / Add the three Core tests for mixed bootstrap, catalog-only authority including proof-only file protection, full control/failure fences, and SQLite terminal-write rejection without ghost events or slot release.
- [ ] 运行红测目标，记录新入口缺失或旧行为断言失败。 / Run and record the failing new targets.
  ```sh
  cargo test --locked -p nexum-storage --test ftp_publication ftp_recovery_
  cargo test --locked -p nexum-core --test ftp_publication ftp_recovery_
  ```
- [ ] 在 Storage 实现 existing-only worker 和逐行观测。使用 READ_WRITE，检查唯一 schema 6 和实例，省略 CREATE／初始化／迁移。worker 仅能取得既有完整 `guard_ftp_publication`。观测同时覆盖 active FTP origin／attempt 与全部 journals，SQL 先限制 BLOB 类型/长度，区分无记录和已观察坏记录。从原绑定单独读取完成证明以保护 proof-only 文件或定位损坏项。活动记录校验阶段及完整 origin。孤立记录校验 journal 元数据与严格解码 plan 的一致性后仅供保护。将单行解码失败隔离在观测结果内，准备／执行查询失败仍整体返回错误。 / Implement the restricted worker opener and observe active FTP origins/attempts plus all journals. Bound blobs in SQL and distinguish absent from observed-invalid rows. Independently valid proof protects proof-only objects or localizes corruption. Return per-row corruption separately from query errors.
- [ ] 实现 Storage 事务。启动隔离仅在排他恢复及完整任务＋active origin 相同情况下落 Failed，保留 journal。Worker 更新在同一 Immediate 事务核对完整 task＋instance＋origin＋attempt＋intent/revision，允许 rearm 前旧 owner 和 rearm 后新 owner 的不同 expected；暂停/恢复/失败保留证明与 journal。类型化删除在原 `remove_with_origin` 事务内检查完整 task 和原 origin，再走 orphan/tombstone 流程。 / Implement startup isolation, claimed-task CAS and typed deletion in their existing transaction boundaries. Preserve proof, intent and original tombstone semantics.
- [ ] 在 Core 组合 Failed 选择并分别收集最终 Queued 候选、建立保护目录。候选持有归一化后的完整快照和观察到的原 intent。领取重核并保留整文件进度；观察后数据丢失或改变保留诊断，不采用替代快照。off-lock locate/rearm plan 与主 Core CAS 分开；worker 用受限连接重用 Engine 的 `CompletionGuard::capture/release`。 / Implement the combined Failed pass and separate eligible Queued collection. Keep exact normalized and observed snapshots, split file validation from rearm persistence and reuse the fallible guard on the worker connection.
- [ ] 在 Core 用候选 tasks/scheduler 实现 pause/resume/fail。暂停保存整文件进度。resume 恢复原 Downloading 各字段且先有容量。Failed 不重试，原为 Paused 时无第二次槽位释放。用专用 `TaskService::fail_parked_recovery(&mut self, id: &TaskId) -> Result<(), TaskServiceError>` 记录异常 worker 的 Paused→Failed 事件，保持通用状态图。事务成功后才安装内存与事件。沿用 `complete_ftp_publication(&PublishedFtpCompletion<'_>)`。 / Implement candidate-state pause/resume/failure with proven progress, exact Downloading restoration and no second slot release from Paused. Use the scoped parked-recovery transition for an abnormal worker while retaining the generic state graph. Reuse the existing typed completion method.
- [ ] 重跑红测目标并通过受影响 crate 的完整检查，保存结果、提交本任务并固定 SHA 审查。 / Repeat the red commands, pass the full affected-crate gates, retain results, commit and record the review SHA.
  ```sh
  cargo test --locked -p nexum-storage -p nexum-core -p nexum-task -- --test-threads=1
  cargo check --locked -p nexum-storage -p nexum-core -p nexum-task --all-targets
  cargo clippy --locked -p nexum-storage -p nexum-core -p nexum-task --all-targets -- -D warnings
  ```

## Task 3 — HTTP 命名空间保护与租约 / HTTP namespace protection and leases

**文件 / Files**　新增 `apps/server/src/download_namespace.rs`；修改 `apps/server/src/main.rs`、`apps/server/tests/persistence.rs`。入口覆盖 HTTP spawn、reconcile、完成、remove、legacy create 时清理孤立 receipt 及启动时 Completed receipt 清理。 / Add the namespace module and modify the listed Server files. Cover HTTP spawn, reconciliation, finalization, remove, orphan receipt cleanup before legacy create and Completed receipt cleanup at startup.

**接口 / Interfaces**　消费 Task 1 的 `FtpNamespaceIdentity` 与 Task 2 的 `FtpProtectionCatalog`。Engine 已有 `resumable_metadata_path(&Path) -> PathBuf` 与 `completion_receipt_path(&CompletionContext) -> PathBuf`；用真实 Engine 路径 derivation。 / Consume the Engine identity and Core catalog. Use the existing Engine helpers for actual HTTP sidecar and receipt names.

```rust
// apps/server/src/download_namespace.rs
pub(super) struct DownloadNamespace { /* catalog + owned reservations */ }
pub(super) struct HttpNamespaceProbe { /* private observation */ }
pub(super) struct HttpNamespaceLease { /* opaque unique owner */ }
pub(super) struct FtpParentLease { /* opaque operation owner */ }
pub(super) enum NamespaceConflict {
    Busy,
    ProtectedFile,
    QuarantinedParent,
    Unlocalizable(String),
}
impl HttpNamespaceProbe {
    pub(super) fn probe(
        download_entries: &[PathBuf], private_receipt: Option<&Path>,
    ) -> io::Result<Self>;
}
impl DownloadNamespace {
    pub(super) fn new(catalog: FtpProtectionCatalog) -> Self;
    pub(super) fn reserve_http(
        &mut self, probe: &HttpNamespaceProbe,
    ) -> Result<HttpNamespaceLease, NamespaceConflict>;
    pub(super) fn release_http(&mut self, lease: HttpNamespaceLease);
    pub(super) fn reserve_ftp_parent(
        &mut self, parent: &FtpNamespaceIdentity, operation_id: &str,
    ) -> Result<FtpParentLease, NamespaceConflict>;
    pub(super) fn activate_ftp_parent(
        &mut self, lease: &FtpParentLease,
    ) -> Result<(), NamespaceConflict>;
    pub(super) fn release_ftp_parent(&mut self, lease: FtpParentLease);
}
```

- [ ] 编写 `download_namespace::tests::physical_aliases_and_owner_tokens_protect_http_writes` 与 `download_namespace::tests::pending_parent_and_retained_file_protection_have_distinct_lifetimes`。断言 APFS 大小写／规范化命中同物理父目录，跨目录 hardlink 命中证据文件；等待、运行和暂停时同父写被拒，其他目录继续。释放恢复租约后保留 prepared/completed/orphan 证据保护，同健康父目录的无关文件可写。 / Add direct tests proving physical APFS and hard-link alias matching, lease ownership across pending/active/paused recovery, unrelated-directory concurrency and narrow retained-file protection after lease release.
- [ ] 编写 persistence 红测 `ftp_protection_blocks_http_cleanup_without_stealing_a_lease` 与 `ftp_protection_reports_unlocalizable_orphan_and_keeps_reads_available`。覆盖闲置 HTTP 同目标移除、FTP source 分别碰撞稳定 partial/sidecar、Completed HTTP 启动清理、旧 receipt 落入硬链接、局部隔离与不可定位全实例错误。比较 before/after 原目录项、inode、内容、receipt、actual lease owner；读可继续，受影响写入给出具体错误。 / Add Server persistence tests for inactive same-target remove, distinct partial and sidecar collisions, Completed startup cleanup, hard-linked old receipt, local quarantine and the instance-level exception. Assert evidence preservation, lease ownership, working reads and actionable write errors.
- [ ] 运行目标红测，记录缺少新接口或旧路径真的触碰文件。 / Run the red targets and record missing interfaces or the baseline write/cleanup behavior.
  ```sh
  cargo test --locked -p nexum-server --bin nexum-server download_namespace::tests
  cargo test --locked -p nexum-server --test persistence ftp_protection_ -- --test-threads=1
  ```
- [ ] 在 namespace 模块把 HTTP 所有实际写入、替换、清理项构造为同一 probe/lease 流程。先在 ServerState 外无副作用探测实际对象、父目录及需要建目录时的已有祖先；再在短句柄登记下检查 catalog、pending FTP parent 与活动 HTTP owner。legacy 缺父创建也须先取得能覆盖该 mkdir 的租约。现存 regular entry 比对原文件身份；已创建临时项只用现有 exclusive create-new 和原 owner 清理。保持父、现有目标及保留记录一致性，在选中 task/租约身份改变时重新探测并重新竞争；不得凭路径字符串或猜测命名解释计划。 / Probe actual entries and physical directories off ServerState before short admission against the catalog and existing owners. Lease a creation point before legacy mkdir. Protect existing regular-file identities and retain exclusive temporary creation/owner cleanup. Revalidate admission if the task or lease ownership changes. Keep plan decoding out of Server.
- [ ] 接通 HTTP 初始化、运行和清理。用 `Core::read_ftp_publication_catalog` 在启动期取得只读 catalog，并在创建任何 HTTP writer 之前安装。当历史 catalog 有只读保护时也要在 final、partial、sidecar 和真实私有 receipt 文件上检查。worker 保持租约至其最后写入和清理；空闲 remove 必须取得自己的 cleanup lease 才能删任务及文件，不能擦除他人登记。把 Completed HTTP receipt 清理列为 Ready 后的有租约工作；若与活动 owner 冲突，保留证据并在占用释放后唤醒。 / Install the catalog before HTTP can write and lease actual final, partial, sidecar and private receipt targets. Workers retain their lease through the last write and cleanup. Inactive remove needs its own lease. Move Completed receipt cleanup behind Ready and wake temporarily blocked cleanup on lease release.
- [ ] 接通冲突结果。暂时占用可跳过并唤醒重试，持久证据冲突和实例错误直接返回具体 RPC 错误；对于启动或先前已排队项记录具体错误并退出本次派发，保留证据、不循环。read-only RPC 保持可用。保护失败和临时占用不能被 HTTP network fallback 绕过。 / Connect conflict disposition. Allow temporary lease conflicts to be retried on a release. Surface evidence and instance conflicts in RPC and concrete diagnostics for already-queued startup work. Preserve evidence, avoid spin and keep reads available.
- [ ] 重跑目标及下列检查，记录每条实际路径的消费者断言，提交本任务并固定 SHA 审查。 / Repeat the targets and gates, retain consumer evidence per write path, commit and record the review SHA.
  ```sh
  cargo test --locked -p nexum-server -- --test-threads=1
  cargo test --locked -p nexum-server --test managed
  cargo check --locked -p nexum-server --all-targets
  cargo clippy --locked -p nexum-server --all-targets -- -D warnings
  ```

## Task 4 — Server 恢复、控制及真实进程消费者 / Server recovery, controls and real process consumers

**文件 / Files**　新增 `apps/server/src/ftp_recovery.rs`、`apps/server/tests/support/ftp_recovery.rs`；修改 `apps/server/src/{main,managed,origin_credentials}.rs`、`apps/server/tests/{managed,persistence}.rs`。 / Add the worker and test support modules; modify the Server startup/control routes and the two integration suites.

**接口 / Interfaces**　消费 Tasks 1–3 的控制、capsule、catalog 和租约。以下为 Server 入口；worker 返回值不含成功证据或文件句柄。 / Consume the controls, tickets, catalog and leases from Tasks 1–3. The worker outcome contains neither success evidence nor held file handles.

```rust
// apps/server/src/ftp_recovery.rs
pub(super) struct FtpRecoveryWorkers { /* candidates, operation gates, registrations */ }
pub(super) struct FtpRemovalFence { /* original origin and optional join receipt */ }
pub(super) enum FtpWorkerOutcome { Completed, Failed, Cancelled, Unresolved }
pub(super) enum FtpControlRoute { Unhandled, Handled(Option<RpcResponse>) }
impl FtpRecoveryWorkers {
    pub(super) fn from_candidates(candidates: Vec<FtpRecoveryCandidate>) -> Self;
}
pub(super) fn run_worker(
    state: Arc<Mutex<ServerState>>, claim: ClaimedFtpRecovery, control: FtpTransferControl,
) -> FtpWorkerOutcome;
pub(super) fn control_request(
    state: &Arc<Mutex<ServerState>>, request: &RpcRequest, id: &TaskId,
) -> FtpControlRoute;
pub(super) fn begin_remove(
    state: &mut ServerState, origin: &OriginRecord,
) -> Result<FtpRemovalFence, RpcErrorObject>;
impl FtpRemovalFence {
    pub(super) fn cancel_and_wait(&self, deadline: Instant) -> Result<(), RpcErrorObject>;
    pub(super) fn origin(&self) -> &OriginRecord;
}
// apps/server/src/main.rs
fn kick_transfer_dispatch(state: &Arc<Mutex<ServerState>>);
```

- [ ] 编写 `ftp_recovery::tests::ready_and_authenticated_controls_stay_live_while_verifier_blocks`、`ftp_recovery::tests::pause_resume_failures_and_notifications_keep_exact_worker`。用私有注入暂停实际 verifier／checkpoint，验证普通接收和托管 Ready ≤ 6 s、认证 get/list/control 可用、通知不落入通用 pause、退出早期 opener/rearm/spawn failure 和 panic 唤醒。暂停仅在 actual park 提交，暂停写拒绝解停、恢复无容量或写拒绝仍 park，恢复成功同 worker 与原 Downloading 快照，保留父目录。 / Add private dependency-injected unit tests for blocked verification, standalone acceptance and managed readiness, authenticated responsive RPC, notification routing, early failure, parked persistence and exact same-worker resume.
- [ ] 编写 `ftp_recovery::tests::cancel_remove_waits_for_join_and_fences_id_reuse`、`ftp_recovery::tests::terminal_write_rejection_retains_exact_disposition`。用 private barrier 覆盖决定前／后取消、决定锁阻塞也包含于十秒预算、finished 后暂不退出、join 超时/重试、双 remove 与 ID 重用。核对提交成功只释放 scheduler 容量，租约须等实际 join；两个终态都不能写时无伪造事件、保留占用和原 claim。 / Add tests for cancellation on both sides of the decision, the deadline including control-lock contention, control finished before join, retryable removal and same-ID fencing. Verify slot versus lease release and both-terminal refusal with no fabricated events.
- [ ] 录入 macOS 进程红测 `ftp_recovery_standalone_converges_offline_after_producer_is_reaped` 与 `ftp_recovery_managed_converges_after_eof_shutdown_and_restart`。复用 Core 已有真实 producer 流程，在测试子进程中用真实 FTP 写 proof 和 prepared intent，管道同步在 link 前/后 kill＋wait、关闭源站。使用真实 Server 二进制，覆盖 source-only、final-only、both-original、Failed pending、缺失／损坏 observed intent、mixed startup 邻项、槽位重派发、managed EOF/Shutdown 退出后等待并重启。用认证 RPC 核对进度／事件，再读 SQLite phase 和文件 inode、字节、SHA-256；计数无额外 RETR，私有 provider spy 的 get 为零。 / Add the real macOS process tests. Reuse the Core real producer flow in a test child, use pipe-synchronized pre/post-link kill and wait and take the origin offline. Exercise mixed states, restart, capacity, final/source variants and correctly retained errors. Check authenticated RPC, events, DB phase, inode and SHA-256, no extra RETR and no provider get.
- [ ] 运行红测目标，记录没有真实恢复或控制保护的失败。 / Run the red targets and record the missing recovery or control behavior.
  ```sh
  cargo test --locked -p nexum-server --bin nexum-server ftp_recovery::tests
  cargo test --locked -p nexum-server --test persistence ftp_recovery_ -- --test-threads=1
  cargo test --locked -p nexum-server --test managed ftp_recovery_
  ```
- [ ] 在统一 dispatch 接入 `recover_server_publications`。沿用 HTTP v1 receipt 判定并同时恢复 FTP Failed。观察后缺失或陈旧候选在当次进程只诊断一次。Ready 前为每个待恢复 operation 登记父目录租约，同一父目录可以有多个待执行 owner，但同一时间只有一个活动／暂停 writer。按 scheduler 顺序激活租约并共用槽位。两种启动在监听／Ready 后后台 kick，保留显式 start 选择 HTTP。queue、HTTP/FTP 的完成、暂停、移除与 lease/join 释放都可唤醒派发。非 macOS 对有效候选给出 unsupported 诊断。 / Wire the combined Core bootstrap. Diagnose observed-stale candidates once. Install per-operation pending parent leases before Ready, allowing multiple pending owners of a parent and one active/paused writer. Activate the lease in scheduler order with shared capacity. Kick behind readiness and again at queue, completion, pause, removal and lease/join release. Preserve explicit HTTP start and report unsupported recovery on non-macOS.
- [ ] 实现 worker 登记、启动屏障及实际 join owner。领取后的 registration 持有原操作代际、唯一 worker owner、控制及当前精确 fence；先交接成功的 JoinHandle 再释放 worker。私有 RAII 为 spawn 前、open、rearm、panic 的未开始分支执行 finish_if_unstarted。worker 打开 SQLite 与对象、计划 rearm；短 Core 锁持久化登记的 rearmed fence。Worker 调用 `reconcile_on_worker` 后同一栈帧持有 prepared 与借用证据，短 Core 锁提交完成或按原阶段 fenced failure。所有异常出口由唯一 join owner 结算。只在 join 后释放父目录租约；deferred remove 或不可持久结算的同代登记保留，禁止同代重领。 / Implement registration, startup handoff, rearm and same-stack final commit. Keep the current snapshot from the actual committed phase, and close every early path with sealing. The unique join owner reaps panic and exits and retains fenced registrations as needed. Release the parent lease only after actual join.
- [ ] 实现 scoped pause/resume。等控制结果、控制锁和每操作序列锁均在 ServerState 外。锁内验证 worker owner、原操作和快照，再持久 mutation。处理通知要用 `FtpControlRoute`，同一个请求即便无 ID 也只路由一次。请求期间进入 remove 门禁的操作不得重新 admission。 / Implement scoped pause/resume. Wait and serialize outside ServerState, and recheck owner, operation and snapshot before the durable change. Disambiguate handled notifications. Close admission when removal starts.
- [ ] 改 `Coordinator::remove`，在 mutation 门内定位原 origin、封同代新领取。取消交给该 worker 的 owner 执行，在 ServerState 和 Coordinator mutation 外按统一 deadline 等实际 join。控制锁争用只阻塞该操作的取消投递；十秒超时时 RPC 返回可重试且门禁保留。同代 join 后重新进入 mutation／Core 核对原 origin，再执行 Task 2 typed remove 并用现有清理只处理 tombstone；不存在原代就结束，不回落到 legacy remove 或后继代。Managed EOF/Shutdown 仍走进程退出，Desktop 两秒策略不变。 / Fence removal under the Coordinator mutation gate. Deliver cancel through the worker owner and wait outside the two locks for actual join within one deadline. Retry after timeout without releasing admission. Reenter the mutation gate for exact typed removal and tombstone processing, with no stale fallback. Preserve process-exit behavior.
- [ ] 重跑目标及 Server 全套，提交本任务并固定 SHA 审查。 / Repeat the targets and full Server gates, commit and record the review SHA.
  ```sh
  cargo test --locked -p nexum-server -- --test-threads=1
  cargo test --locked -p nexum-server --test managed
  cargo check --locked -p nexum-server --all-targets
  cargo clippy --locked -p nexum-server --all-targets -- -D warnings
  ```

## 冻结候选验收与交付 / Frozen-candidate acceptance and delivery

- [ ] 冻结候选 SHA，使用同一候选的 Server／CLI 实际执行。普通 Server 与托管 v1 都由 CLI `task get`／`task list` 读取同一个真实任务。托管 CLI 使用私有 `XDG_CONFIG_HOME` 配置地址及 bearer，不传会跳过该配置的 `--server`。托管 TLS v2 用现有 pinned TLS 消费者检验相同恢复接线。保存退出、Ready、任务、原始 SQLite 和文件身份／摘要证据。 / Freeze the candidate SHA and use its real Server and CLI. Read the real task through the CLI for standalone and managed v1. Put managed address and bearer in private `XDG_CONFIG_HOME`, omitting CLI `--server` so config credentials load. Use the existing pinned TLS consumer for managed v2, and retain process, readiness, task, SQLite and filesystem evidence.
- [ ] 以 TRACE 级联调捕获 CLI/stdout、Server/stderr、错误诊断，扫描私有凭据／认证头／URI userinfo／passkey 哨兵；记录捕获范围及结果。 / Capture CLI/stdout, Server/stderr and diagnostics during TRACE validation and scan for private credential, auth-header, URI userinfo and passkey sentinels. Record coverage and results.
- [ ] 通过完整门槛，保留 Server unit、managed、persistence 及新平台案例。对比基线本机 workspace 689、独立 managed 14、Ubuntu 657、macOS Engine/Core 251、Desktop 34，记录新增项、适用平台和未运行项。 / Run the complete gates with Server unit, managed, persistence and the applicable new platform cases. Compare the recorded baseline counts and report additions, platform coverage and any checks not executed.
  ```sh
  cargo fmt --all -- --check
  cargo check --locked --workspace --all-targets
  cargo test --locked --workspace -- --test-threads=1
  cargo test --locked -p nexum-server --test managed
  cargo clippy --locked --workspace --all-targets -- -D warnings
  cargo build --locked -p nexum-server -p nexum-cli
  ```
- [ ] 独立审查记录 SHA、实际调用链及平台证据，复核受影响修复。核对同一 head ＋最新 main 组合 CI，既有授权下满足门槛后合并。确认实际合并 SHA 的 main push CI 所需 job 全通过。若 main 再更新，检查最新 head。保留证据至 main 门槛通过后再归档 managed worktree。按 [贡献指南](../../../CONTRIBUTING.md) 和 [开发指南](../../DEVELOPMENT.md) 记录。 / Record independent fixed-SHA review, actual call paths and platform evidence and recheck changes made during review. Verify latest-base CI before authorized merge and the actual merged-SHA main push plus newer main if it advances. Preserve evidence through main acceptance, then archive the managed worktree under the repository guides.
