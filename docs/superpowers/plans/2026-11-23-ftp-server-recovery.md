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
- HTTP 最终进度与 Completed 在同一 SQLite 更新中持久化。原 worker 在租约内离锁清理，再发布该代任务的状态、进度、事件并释放槽位。排队 receipt 永久校验失败持久进入 Failed，临时冲突继续等待。 / Commit final HTTP progress and Completed in one SQLite update. The original worker cleans up off-lock within its lease, then publishes that incarnation’s state, progress and events and releases the slot. Permanently invalid queued receipts settle to Failed. Transient conflicts remain queued.
- 无可信位置的 orphan 限制 HTTP 写入；有独立完整授权的 FTP 恢复继续执行可信父目录隔离及全部发布核验。仅有有效 proof 时保护物理文件身份；有记录名或可信隔离时也重查记录父目录。 / Unlocated orphans restrict HTTP writes. Independently authorized FTP recovery enforces parent quarantine and all publication checks. A standalone proof protects file identity. Named records and localized quarantines also revalidate recorded parent paths.

## 审查焦点 / Review Focus

1. 原 final 存在但换成同字节对象，不能回退原 source。只有 ENOENT 允许回退。Task 1。 / An equal-byte replacement final must not trigger source fallback. Only ENOENT allows it. Task 1.
2. 逐条按可信位置分类损坏证据。无可信位置时实例级拒绝 HTTP 写入且读取继续，空目录 Linux HTTP 兼容。启动 receipt 有界观测不 mkdir。Tasks 2–3。 / Classify corruption by trustworthy location. Missing witness means explicit instance-level HTTP write refusal with reads intact. Keep empty-catalog Linux HTTP and side-effect-free receipt observation. Tasks 2–3.
3. 错误落在 rearm 提交两侧时，状态、原 owner、revision 及事件须使用各自的完整快照。Task 2。 / Error paths on either side of rearm use their own complete state, owner and revision fences, including events. Task 2.
4. 每次检查真正记录名下的替换对象及原证据别名，prepared 文件缺失时也保留父排除。遗留清理固定进程内原 incarnation 及租约。Task 3。 / Check replacements at recorded names and original aliases at every probe. Keep prepared-parent exclusion for missing leaves. Fence legacy cleanup to its original in-process incarnation and lease. Task 3.
5. 决定锁内 panic 仍可 join。typed 通知、控制竞态与无法解码的 provenance 不落入通用路径。FTP 改变共享容量后更新 HTTP cap。Tasks 1、4。 / A panic under the decision guard remains joinable. Typed notifications and control races, plus malformed provenance, stay out of generic dispatch. Refresh HTTP caps when FTP changes shared capacity. Tasks 1 and 4.

## 文件职责 / File responsibilities

| 文件 / Files | 职责 / Responsibility |
| --- | --- |
| `crates/engine/src/ftp.rs`, `crates/engine/src/ftp/publication.rs` | 控制 sealing、严格定位、只读身份投影、保留原命名空间决定。 / Seal unused controls, locate strictly, project read-only identities and retain the namespace decision. |
| `crates/storage/src/ftp_publication.rs`, `crates/storage/src/ftp_resume.rs`, `crates/storage/src/origin.rs` | existing-only worker、逐行元数据、完整快照 CAS 与 typed 删除。 / Existing-only worker, row-classified metadata, full snapshot CAS and typed deletion. |
| `crates/core/src/ftp_publication.rs`, `crates/core/src/lib.rs`, `crates/task/src/lib.rs` | 单顺序启动恢复、opaque tickets、持久后事件与槽位。 / One-pass startup, opaque tickets, and post-commit events and slots. |
| `apps/server/src/download_namespace.rs`（新增 / new）, `apps/server/src/main.rs` | HTTP 实际路径租约、保护目录、清理和派发入口。 / Lease actual HTTP write paths and integrate catalog, cleanup and dispatch. |
| `apps/server/src/ftp_recovery.rs`（新增 / new）, `apps/server/src/main.rs`, `apps/server/src/managed.rs`, `apps/server/src/origin_credentials.rs` | Worker／join owner、受限 RPC 控制、监听后 dispatch 与移除围栏。 / Worker/join ownership, scoped RPC controls, post-listen dispatch and removal fencing. |
| `.github/workflows/ci.yml` | macOS Server 测试编入既有 CI。 / Add native Server tests to the existing macOS CI job. |
| `crates/{engine,storage,core}/tests/ftp_publication.rs`, `apps/server/tests/{persistence,managed}.rs`, `apps/server/tests/support/ftp_recovery.rs`（最后一项新增 / last one new） | 直接覆盖、私有生产者进程与真实消费者。 / Direct coverage, private producer subprocesses and actual consumers. |

## Task 1 — Engine 持有对象定位与控制结束 / Engine held-object locator and control finish

**文件 / Files**　修改 `crates/engine/src/ftp.rs`、`crates/engine/src/ftp/{completion,publication,publication_tests}.rs` 及 `crates/engine/tests/ftp_publication.rs`。 / Modify those FTP implementation and test files.

**接口 / Interfaces**　消费现有 `FtpPublicationPlan`、`FtpPublicationRequest<'_>`、`FtpCompletionRequest<'_>`、`FtpCompletionGuard`。下列结构私有构造及字段。 / Consume the existing plan, requests and guard. All new structures have private constructors and fields.

```rust
// nexum_engine::ftp
pub struct FtpRecoveryObjects { /* private */ }
pub struct FtpPublicationProtection { /* private bound parent, file, optional recorded leaves */ }
// Extend FtpPublicationError with DecisionPanicked.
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
    pub fn probe_named_entries(
        &self, directory: &File,
    ) -> Result<Vec<FtpNamespaceIdentity>, EngineError>;
}
impl FtpCompletionProof {
    pub fn protection_for(
        &self, request: &FtpCompletionRequest<'_>,
    ) -> Result<FtpPublicationProtection, FtpReceiveError>;
}
impl FtpNamespaceIdentity {
    pub fn of_directory(directory: &File) -> Result<Self, EngineError>;
    pub fn of_entry(path: &Path) -> Result<Option<Self>, EngineError>;
}
```

- [x] 编写直接红测 `recovery_locator_opens_original_final_or_exact_source`、`recovery_locator_preserves_conflicts_and_rejects_data_directory_aliases`。断言任意严格 source leaf、仅 source、仅原 final、两者同 inode；final 错误对象时原 source 无任何改动；父目录/祖先及叶 symlink、FIFO、同字节异 inode、私有数据目录物理别名。对定位后的 guarded reconcile 检验 APFS 大小写／Unicode 的真实拼写。证明同一文件被 truncate、目录项发生变化或原文件有跨目录 hard link 时，依然命中稳定身份。 / Add red tests for arbitrary strict leaves, source/final/both, no fallback from conflicting final, symlinks, FIFO, equal-byte replacements and physical private-directory aliases. Check exact APFS case and Unicode spelling at guarded reconciliation. Check stable identity after file truncation, directory entry changes and across hard links.
- [x] 编写 `finish_if_unstarted_wakes_pause_and_cannot_finish_started_attempt`。分别同步 finish 先赢、begin 先赢、预检失败/panic drop，断言 pause 有限返回且已开始的控制不提前结束。增加私有 `decision_panic_releases_guard_and_keeps_worker_joinable`，在 guard 获取／release 与决定动作触发 panic，检查锁仍可用、已取得预约析构、waiter 唤醒、真实 join、无成功证据。发布后分支保留 committed/inode 并尝试 sync。用测试子进程隔离基线双 panic。 / Add the sealing race test and private decision-panic regression. Inject guard acquisition, release and decision panics. Assert an unpoisoned control, released reservation, waiter wake-up, actual join and no success evidence. Preserve a committed inode and attempt sync on postpublication unwind. Isolate the baseline double-panic in a test child.
- [x] 运行目标 / Run the red targets. 预期旧接口无法建立这些行为，临时测试适配时保留原错误和断言记录。 / Expect missing interfaces or observable failed assertions and retain the evidence.
  ```sh
  cargo test --locked -p nexum-engine --test ftp_publication recovery_locator_
  cargo test --locked -p nexum-engine --lib decision_panic_releases_guard_and_keeps_worker_joinable
  cargo test --locked -p nexum-engine --lib finish_if_unstarted_wakes_pause_and_cannot_finish_started_attempt
  ```
- [x] 在 Engine 实现定位及只读投影。严格核对旧 request，使用 `O_NOFOLLOW_ANY|O_DIRECTORY` 验证记录父目录，以物理祖先身份排除私有数据目录及 APFS 别名。final 优先，只在叶 ENOENT 时试 source。复用 regular file、length、identity、relative no-follow/nonblocking 检查及 reconcile 的拼写、摘要、决定与 postcheck。投影使用既有稳定对象身份（设备、inode 和不可变平台身份字段）。长度、mtime、ctime 由各自证据验证。独立 proof 投影需能在损坏 plan 时提供原父目录与文件身份，且不产生 publication request 或成功证据。 / Implement strict locating and the read-only projection. Reuse existing object checks and reconciliation, and exclude the private directory physically. The projection uses stable object identity (device, inode and immutable platform identity fields). Length, mtime and ctime belong to the relevant evidence checks. The independent proof projection supplies the original parent/file identities even for a corrupt plan and grants no publication authority.
- [x] 保留 opaque plan 投影的绑定父目录及原叶名。用核对该物理父目录的 held fd，对两个真实记录叶做相对目录的 no-follow stat。返回每次探测时的现存对象身份，含替换对象和特殊类型；仅 ENOENT 表示无该对象。比较 FS 实际查找得到的身份以识别 APFS 别名。独立 proof 投影没有记录叶名，仍可保护稳定文件身份。 / Keep the bound parent and recorded leaves in the opaque plan projection. Read both names with no-follow metadata relative to the verified held directory. Include replacement objects and special types, treat only ENOENT as absence and let filesystem lookup resolve APFS aliases. Independent proof protects stable identity without recorded leaves.
- [x] 在 `ftp.rs` 用 `compare_exchange(false, true, …)` sealing 后 mark_finished/wake，已开始操作由 `begin`／`FinishOnDrop` 结束。在 `Publication::run` 决定环节于活的控制 MutexGuard 内 `catch_unwind` 包住 SQLite guard acquire、decide 和显式 release。内部预约先释放或析构，控制 guard 正常落栈。仍走 committed 的 sync 尝试，然后返回 `DecisionPanicked`，让 FinishOnDrop 唤醒 waiter。 / Seal unused controls atomically and let Engine finish started operations. In the decision loop catch unwind inside the live control guard across SQLite acquire, decide and explicit release. Release or drop the inner reservation before exiting the control guard normally. Attempt sync on a committed fact before returning DecisionPanicked and waking waiters through FinishOnDrop.
- [x] 重跑红测命令并通过下列 Engine 检查，保存结果、提交单任务并固定 SHA 审查。 / Repeat the red commands, pass the Engine gates, retain results, commit the task and record its review SHA.
  ```sh
  cargo test --locked -p nexum-engine -- --test-threads=1
  cargo check --locked -p nexum-engine --all-targets
  cargo clippy --locked -p nexum-engine --all-targets -- -D warnings
  ```

## Task 2 — Storage/Core 离线恢复授权 / Storage/Core offline recovery authority

Storage 不解码 Engine plan，独立返回有界只读 journal header。Core 核对可比较的 instance／operation／task ID、owner／authorization，并校验 version／phase／revision 合法范围后，才产生 orphan 的只读命名保护。活动行另对照 origin、attempt、completion 与 producer。缺失 header 和已存在但损坏的 header 不等价；独立可信证明仍可缩小隔离范围。 / Storage returns a bounded independent header without decoding the Engine plan. Core matches shared identifiers/authority and validates version/phase/revision constraints before deriving read-only orphan protection. Active rows additionally match origin, attempt, completion and producer. Malformed presence differs from absence; a separate trustworthy completion witness may localize quarantine.

- [x] 编写 `ftp_recovery_orphan_header_is_independent_of_plan`：逐一使可比较的标识／授权列与有效 JSON plan 不符，另验非法 version、非正 revision、未知 phase、缺失及畸形 header。断言 orphan 无候选、正确的局部或实例级诊断及禁止 HTTP 写回退。plan 没有独立的历史 phase／revision 见证，不声称检测所有合法历史值变化。 / Add the independent-header test: mismatch each shared identifier/authority column against valid JSON; separately reject invalid version, nonpositive revision, unknown phase, absent versus malformed headers. Assert no orphan candidate, the proper local/instance diagnostic and no HTTP write fallback. The plan has no independent historical phase/revision witness and cannot detect every otherwise-valid historical change.

**文件 / Files**　修改上述 Storage／Core／Task 文件及 `crates/{storage,core}/tests/ftp_publication.rs`。 / Modify the listed Storage/Core/Task files and their publication integration tests.

**接口 / Interfaces**　消费 Task 1 持有文件及身份投影，复用 `FtpAttempt`、`StoredTask`、`OriginRecord` 与现有 `PreparedFtpPublication`、`PublishedFtpCompletion<'_>`。opaque 快照和只读保护索引用不同类型。 / Consume Task 1's held objects and identity projections. Reuse the existing snapshot/authority types. Opaque executable snapshots and the read-only catalog use separate types.

```rust
// nexum_storage::ftp_publication
pub struct FtpPublicationWorkerRepository { /* private connection */ }
pub struct FtpPublicationObservation { /* private bounded row snapshot */ }
pub struct FtpPublicationJournalHeader { /* private validated journal columns */ }
impl FtpPublicationJournalHeader {
    pub fn instance_id(&self) -> &str;
    pub fn operation_id(&self) -> &str;
    pub fn task_id(&self) -> &str;
    pub fn version(&self) -> u32;
    pub fn owner_generation(&self) -> &str;
    pub fn authorization(&self) -> &str;
    pub fn revision(&self) -> u64;
    pub fn phase(&self) -> FtpPublicationPhase;
}
pub enum FtpPublicationWitness<'a> {
    Active { task: &'a StoredTask, origin: &'a OriginRecord },
    Orphan { instance_id: &'a str, operation_id: &'a str },
    Unbound { task_id: Option<&'a str>, operation_id: Option<&'a str> },
}
impl FtpPublicationObservation {
    pub fn witness(&self) -> FtpPublicationWitness<'_>;
    pub fn journal_header(&self) -> Result<Option<&FtpPublicationJournalHeader>, &str>;
    pub fn phase(&self) -> Result<Option<FtpPublicationPhase>, &str>;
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
    pub fn has_ftp_provenance(&self, id: &TaskId) -> Result<bool, StorageError>;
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
pub struct FtpProtectionCatalog { /* private, cloneable read-only evidence */ }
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
    pub fn is_empty(&self) -> bool; // includes quarantine and instance_error
    pub fn protects_file(&self, file: &FtpNamespaceIdentity) -> bool;
    pub fn blocks_prepared_parent(&self, parent: &FtpNamespaceIdentity) -> bool;
    pub fn named_entries_in<'a>(
        &'a self, parent: &'a FtpNamespaceIdentity,
    ) -> impl Iterator<Item = &'a FtpPublicationProtection> + 'a;
    pub fn end_prepared_parent_exclusion(&mut self, operation_id: &str);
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

- [x] 编写 Storage 红测 `ftp_recovery_worker_opens_only_existing_matching_schema_six`、`ftp_recovery_state_and_removal_require_full_fences`、`ftp_recovery_observation_classifies_corrupt_rows`。核对无文件不创建、错误实例、未来/旧/缺 schema 不写、不初始化、SQLite busy timeout 250 ms；缺失／有界错误 BLOB 与有效行混合、仓库故障返回 Err；旧及新 owner fence、进度／速率／ETA／error 任一变化、暂停行、ID 重用均不覆盖获胜行。 / Add the three Storage red tests for strict existing-only open, 250 ms busy timeout, per-row bounded observation versus outage, and full snapshot/incarnation fences.
- [x] 编写 Core 红测 `ftp_recovery_bootstrap_selects_mixed_failed_and_queued_once`、`ftp_recovery_catalog_covers_orphans_without_authority`、`ftp_recovery_claim_rearm_pause_and_failure_are_atomic`。核对 HTTP Failed receipt＋FTP Failed pending＋健康邻项、四种 queued 归一化来源、Created／仅前缀及 proof／Completed／orphan 不派发。删除或损坏已观察 plan 后无 claim。有效三种 journal 及合法 proof-only 行保护原文件，只有 proof 的行不能产生候选。有独立 proof 的损坏记录隔离原父，无见证 orphan 报实例故障。核对 rearm 两侧 CAS、只拒 Completed 与两个终态均拒绝、保留原 stage/slot/evidence、Paused 恢复同一快照与事件原子性。 / Add the three Core tests for mixed bootstrap, catalog-only authority including proof-only file protection, full control/failure fences, and SQLite terminal-write rejection without ghost events or slot release.
- [x] 编写红测 `ftp_recovery_provenance_and_corruption_use_trustworthy_witnesses`。覆盖 HTTP source 配坏 origin JSON、缺 origin 但仍有当前 attempt、已移除旧 orphan 后同 ID 新 legacy，证明归属检查只关联当前任务持久 provenance 且数据库读取错误不会成为 legacy。覆盖只剩 marker、可解码但绑定不符的 orphan、以及独立 proof 可信的损坏项，分别给出实例错误或原物理父隔离，并保持正常邻项读取与候选。 / Add a red test for relational FTP provenance and trusted-witness classification. Cover HTTP source with malformed origin, an attempt surviving a missing origin, same-ID legacy reuse after orphaning, repository errors, marker-only corruption, decodable but mismatched orphan and corruption with valid independent proof. Check instance errors or physical-parent quarantine while healthy neighbors and reads stay available.
- [x] 运行红测目标，记录新入口缺失或旧行为断言失败。 / Run and record the failing new targets.
  ```sh
  cargo test --locked -p nexum-storage --test ftp_publication ftp_recovery_
  cargo test --locked -p nexum-core --test ftp_publication ftp_recovery_
  ```
- [x] 在 Storage 实现 existing-only worker 和逐行观测。使用 READ_WRITE，检查唯一 schema 6 和实例，省略 CREATE／初始化／迁移。worker 仅能取得既有完整 `guard_ftp_publication`。观测同时覆盖 active FTP origin／attempt 与全部 journals，SQL 先限制 BLOB 类型/长度，区分无记录和已观察坏记录。从原绑定单独读取完成证明以保护 proof-only 文件或定位损坏项。活动记录校验阶段及完整 origin。孤立记录校验 journal 元数据与严格解码 plan 的一致性后仅供保护。单行坏 JSON 保留关系归属及 Unbound 诊断。可信位置缺失的任一已观察坏记录生成具体实例错误。查询故障整体返回。 / Observe active FTP origins/attempts plus all journals, bound blobs in SQL and distinguish absent from observed-invalid rows. Keep relational provenance and Unbound diagnostics for malformed rows. Any observed-invalid record without a trustworthy location gets an instance error. Query failures are returned separately.
- [x] 实现 Storage 事务。启动隔离仅在排他恢复及完整任务＋active origin 相同情况下落 Failed，保留 journal。Worker 更新在同一 Immediate 事务核对完整 task＋instance＋origin＋attempt＋intent/revision，允许 rearm 前旧 owner 和 rearm 后新 owner 的不同 expected；暂停/恢复/失败保留证明与 journal。类型化删除在原 `remove_with_origin` 事务内检查完整 task 和原 origin，再走 orphan/tombstone 流程。 / Implement startup isolation, claimed-task CAS and typed deletion in their existing transaction boundaries. Preserve proof, intent and original tombstone semantics.
- [x] 在 Core 组合 Failed 选择并分别收集最终 Queued 候选、建立保护目录。HTTP 选择在读 URL／receipt 前先用 `has_ftp_provenance` 检查当前关系，整个仓库错误阻止启动。有效 active-origin prepared 记录均安装父排除，包括未派发和 Failed。候选持有归一化后的完整快照和观察到的原 intent。领取重核并保留整文件进度；观察后数据丢失或改变保留诊断，不采用替代快照。off-lock locate/rearm plan 与主 Core CAS 分开；worker 用受限连接重用 Engine 的 `CompletionGuard::capture/release`。 / Implement the combined Failed pass, gate HTTP observation by durable relational provenance and collect eligible Queued candidates separately. Every valid active-origin prepared intent installs a parent exclusion, including Failed and non-dispatched records. Retain exact snapshots, split file validation from rearm persistence and reuse the fallible guard on the worker connection.
- [x] 在 Core 用候选 tasks/scheduler 实现 pause/resume/fail。暂停保存整文件进度。resume 恢复原 Downloading 各字段且先有容量。Failed 不重试，原为 Paused 时无第二次槽位释放。用专用 `TaskService::fail_parked_recovery(&mut self, id: &TaskId) -> Result<(), TaskServiceError>` 记录异常 worker 的 Paused→Failed 事件，保持通用状态图。事务成功后才安装内存与事件。沿用 `complete_ftp_publication(&PublishedFtpCompletion<'_>)`。 / Implement candidate-state pause/resume/failure with proven progress, exact Downloading restoration and no second slot release from Paused. Use the scoped parked-recovery transition for an abnormal worker while retaining the generic state graph. Reuse the existing typed completion method.
- [x] 重跑红测目标并通过受影响 crate 的完整检查，保存结果、提交本任务并固定 SHA 审查。 / Repeat the red commands, pass the full affected-crate gates, retain results, commit and record the review SHA.
  ```sh
  cargo test --locked -p nexum-storage -p nexum-core -p nexum-task -- --test-threads=1
  cargo check --locked -p nexum-storage -p nexum-core -p nexum-task --all-targets
  cargo clippy --locked -p nexum-storage -p nexum-core -p nexum-task --all-targets -- -D warnings
  ```

## Task 3 — HTTP 命名空间保护与租约 / HTTP namespace protection and leases

**文件 / Files**　新增 `apps/server/src/download_namespace.rs`；修改 `apps/server/src/{main,origin_credentials}.rs`、`apps/server/tests/persistence.rs`。入口覆盖 HTTP spawn、reconcile、完成、remove、legacy create 时清理孤立 receipt 及启动时 Completed receipt 清理。 / Add the namespace module and modify the listed Server files. Cover HTTP spawn, reconciliation, finalization, remove, orphan receipt cleanup before legacy create and Completed receipt cleanup at startup.

**接口 / Interfaces**　消费 Task 1 的 `FtpNamespaceIdentity` 与 Task 2 的 `FtpProtectionCatalog`。Engine 已有 `resumable_metadata_path(&Path) -> PathBuf` 与 `completion_receipt_path(&CompletionContext) -> PathBuf`；用真实 Engine 路径 derivation。 / Consume the Engine identity and Core catalog. Use the existing Engine helpers for actual HTTP sidecar and receipt names.

```rust
// apps/server/src/download_namespace.rs
pub(super) struct DownloadNamespace { /* catalog + owned reservations */ }
pub(super) struct HttpNamespaceProbe { /* private observation and protection version */ }
pub(super) struct FtpProtectionSnapshot { /* immutable catalog and version */ }
pub(super) struct LegacyHttpMutation { /* private task incarnation and cleanup gate */ }
pub(super) struct HttpNamespaceLease { /* opaque unique owner */ }
pub(super) struct FtpParentLease { /* opaque operation owner */ }
pub(super) enum NamespaceConflict {
    Busy,
    ProtectedEntry,
    ProtectedFile,
    PreparedParent,
    QuarantinedParent,
    ProtectionChanged,
    Unavailable(String),
}
impl HttpNamespaceProbe {
    pub(super) fn probe(
        download_entries: &[PathBuf], private_receipt: Option<&Path>,
        protections: &FtpProtectionSnapshot,
    ) -> Result<Self, NamespaceConflict>;
}
impl DownloadNamespace {
    pub(super) fn new(catalog: FtpProtectionCatalog) -> Self;
    pub(super) fn protection_snapshot(&self) -> FtpProtectionSnapshot;
    pub(super) fn end_prepared_parent_exclusion(&mut self, operation_id: &str);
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
// apps/server/src/main.rs
enum HttpReceiptObservation { Absent, BoundPending, ObservedInvalid(String) }
fn normalize_http_destination_without_creation(
    destination: &str, data_dir: &Path,
) -> io::Result<PathBuf>;
fn observe_http_receipt(task: &StoredTask, data_dir: &Path) -> HttpReceiptObservation;
fn begin_legacy_http_mutation(
    state: &mut ServerState, id: &TaskId,
) -> Result<LegacyHttpMutation, RpcErrorObject>;
fn finish_legacy_http_mutation(state: &mut ServerState, mutation: LegacyHttpMutation);
```

- [x] 编写 `download_namespace::tests::physical_aliases_and_owner_tokens_protect_http_writes` 与 `download_namespace::tests::prepared_parent_and_retained_entries_have_distinct_lifetimes`。覆盖当前 recorded leaf 的后来替换与旧 file-ID 跨目录 hard link，实际 FS 查找处理 APFS 大小写／规范化。Failed 且已 join、source 缺失时仍排除同物理父目录写入。持久 Completed 或 typed 移除后缩窄保留项，两个非碰撞同目录 HTTP writer 可同时准入。保护版本变化使锁外旧探测失效。 / Add direct tests for current replacements, APFS aliases and original cross-directory hard links. Keep the parent excluded after a final-only recovery Fails and joins with source absent. Durable Completed or typed removal narrows protection and permits disjoint same-directory HTTP writers. Reject a stale off-lock probe on protection version changes.
- [x] 编写 persistence 红测 `ftp_protection_blocks_http_cleanup_without_stealing_a_lease`、`ftp_protection_startup_receipts_never_create_parents_or_use_network`、`ftp_protection_empty_catalog_keeps_http_available`。覆盖闲置同目标 remove、FTP source 与 partial/sidecar、Completed startup 清理、后来替换的 Completed/orphan 目录项与旧 receipt hard link。用无可信位置的坏记录和两条有凭证的 Failed/Queued HTTP 任务（父目录多级缺失），断言 Ready、get/list、目录未建、凭证保留、观察诊断与零请求。空目录 Linux 使用实际 HTTP session 通过。 / Add persistence tests for stale cleanup ownership, partial/sidecar/receipt conflicts, replacement entries at Completed/orphan names, and both startup scans with an unlocalizable record and missing nested HTTP parents. Verify Ready, reads, no directory creation, retained receipt, diagnostics and zero HTTP requests. Exercise an actual HTTP session with an empty catalog on Linux.
- [x] 编写 `download_namespace::tests::legacy_remove_cannot_retarget_identical_same_id_recreation`。用屏障控制重叠 remove、探测、旧 DB 行移除和清理、字段完全相同的同 ID 后继；清理未释放前 legacy/typed create 返回占用。旧请求不得按 ID 重探测、清理或删除后继。 / Barrier-test overlapping removes and an identical same-ID recreation. Require both create paths to honor the old cleanup gate and prove a stale request never reprobes against, cleans or removes the successor.
- [x] 运行目标红测，记录缺少新接口或旧路径真的触碰文件。 / Run the red targets and record missing interfaces or the baseline write/cleanup behavior.
  ```sh
  cargo test --locked -p nexum-server --bin nexum-server download_namespace::tests
  cargo test --locked -p nexum-server --test persistence ftp_protection_ -- --test-threads=1
  ```
- [x] 为两处启动扫描接通 `observe_http_receipt`。先用 relational provenance 确定 legacy，再用无 mkdir 的规范化和有界 v1 观测。父目录缺失或 receipt 已观察但不可验证时保留 pending 标志、文件与诊断，禁网络回退。先安装 Core 返回的 catalog，再允许监听后的写入；仅实际写路径可在经过准入的已有祖先上 mkdir。 / Share the read-only HTTP observation across both scans after relational provenance excludes typed tasks. Keep observed receipts sticky and diagnostic when the parent is missing or validation fails. Install the Core catalog before admitted post-listen writes; lease the existing creation point before mkdir.
- [x] 在 ServerState 外用同一保护快照探测实际 HTTP 写入、替换、清理项及其物理父目录／已有创建点。通过 Engine 对这些父目录的当前记录叶查找，包括替换对象、特殊类型、APFS 别名；另比对原文件 ID（跨目录 hard link）。短锁核对保护版本、父排除与占用。有效 active-origin prepared 在 Failed/已 join/缺名称时仍排除物理父写入，只有明确持久 Completed 或 typed 移除才缩窄，并同步升级版本。保留独立的活动 FTP writer 租约。HTTP 租约按实际名称/物理对象处理冲突，无父排除时允许同目录不相交工作。已创建临时项沿用 exclusive create-new 与原 owner 清理。 / Probe real write targets and their physical parents/creation points under one off-lock protection snapshot. Check current recorded names, replacements, special types, APFS aliases and original hard links through Engine. Admit under the same catalog version, parent exclusions and leases. Keep the prepared parent excluded across Failed, join and missing leaves, and narrow it only after matching durable Completed or typed removal. Keep the active FTP writer lease separate. Allow disjoint same-directory HTTP work and preserve exclusive temp creation/cleanup.
- [x] 接通 HTTP 初始化、运行和清理。Task 2 的 `recover_server_publications` 建立统一观测与归属基础，Task 4 启用 FTP 候选派发。HTTP claim 先查持久 provenance，再解析 source，归属错误显式停止。把 final、partial、sidecar、真实私有 receipt 的 lease 持有至结束；Completed receipt 清理在 Ready 后运行，冲突释放可重新唤醒后台清理。legacy create/remove 和后台清理先在短锁记录 incarnation/mutation gate，再探测；删除后保留门禁至清理结束。typed/legacy 创建都检查门禁，旧 RPC 失去原代际便返回，后台可按新快照另起工作。 / Wire startup, HTTP claim and cleanup. Use Core's typed-aware recovery and defer FTP dispatch to Task 4. Require durable provenance before HTTP URL resolution. Keep exact final/partial/sidecar/private-receipt leases through cleanup, including deferred Completed cleanup. Capture the legacy incarnation and mutation gate before probing, retain through cleanup, and check it at both create paths. End stale RPCs without retargeting; background work can start a new selection under a fresh snapshot.
- [x] 接通冲突结果。临时占用与 prepared 父目录排除可在真实释放后唤醒后台项，给受影响控制具体告知。证据冲突、实例错误和非空保护时身份／探测失败返回具体错误，启动队列保留诊断且不循环。只有无保护对象、无父隔离且无实例错误时才能走空保护目录的旧 HTTP 准入（含 Linux）。保护失败和临时占用不能走 network fallback。 / Wake temporarily excluded background work when a lease or prepared exclusion actually ends. Report evidence, instance and nonempty-catalog probe/identity errors explicitly and avoid retry loops. The empty-catalog HTTP fast path requires no protections, parent quarantine or instance error. Keep it available on Linux and guard against network fallback.
- [x] 重跑目标及下列检查，记录每条实际路径的消费者断言，提交本任务并固定 SHA 审查。 / Repeat the targets and gates, retain consumer evidence per write path, commit and record the review SHA.
  ```sh
  cargo test --locked -p nexum-server -- --test-threads=1
  cargo test --locked -p nexum-server --test managed
  cargo check --locked -p nexum-server --all-targets
  cargo clippy --locked -p nexum-server --all-targets -- -D warnings
  ```

## Task 4 — Server 恢复、控制及真实进程消费者 / Server recovery, controls and real process consumers

**文件 / Files**　新增 `apps/server/src/ftp_recovery.rs`、`apps/server/tests/support/ftp_recovery.rs`；修改 `apps/server/src/{main,managed,origin_credentials}.rs`、`apps/server/tests/{managed,persistence}.rs` 与 `.github/workflows/ci.yml`。 / Add the worker and test support modules, update the startup/control routes and integration suites, and add the macOS CI gate.

**接口 / Interfaces**　消费 Tasks 1–3 的控制、capsule、catalog 和租约。以下为 Server 入口；worker 返回值不含成功证据或文件句柄。 / Consume the controls, tickets, catalog and leases from Tasks 1–3. The worker outcome contains neither success evidence nor held file handles.

```rust
// apps/server/src/ftp_recovery.rs
pub(super) struct FtpRecoveryWorkers { /* candidates, operation gates, registrations */ }
pub(super) struct FtpRemovalFence { /* original origin and optional join receipt */ }
pub(super) enum FtpWorkerOutcome { Completed, Failed, Cancelled, Unresolved }
pub(super) struct FtpControlAction { /* owned selected registration and control */ }
pub(super) enum FtpControlRoute {
    Legacy,
    Handled(Option<RpcResponse>),
    Execute(FtpControlAction),
}
impl FtpRecoveryWorkers {
    pub(super) fn from_candidates(candidates: Vec<FtpRecoveryCandidate>) -> Self;
}
pub(super) fn run_worker(
    state: Arc<Mutex<ServerState>>, claim: ClaimedFtpRecovery, control: FtpTransferControl,
) -> FtpWorkerOutcome;
pub(super) fn route_control(
    state: &ServerState, request: &RpcRequest, id: &TaskId,
) -> FtpControlRoute;
impl FtpControlAction {
    pub(super) fn execute(self, state: &Arc<Mutex<ServerState>>) -> Option<RpcResponse>;
}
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

- [x] 编写 `ftp_recovery::tests::ready_and_authenticated_controls_stay_live_while_verifier_blocks`、`ftp_recovery::tests::pause_resume_failures_and_notifications_keep_exact_worker`。用私有注入暂停实际 verifier／checkpoint，验证普通接收和托管 Ready ≤ 6 s、认证 get/list/control 可用、通知不落入通用 pause、退出早期 opener/rearm/spawn failure 和 panic 唤醒。暂停仅在 actual park 提交，暂停写拒绝解停、恢复无容量或写拒绝仍 park，恢复成功同 worker 与原 Downloading 快照，保留父目录。 / Add private dependency-injected unit tests for blocked verification, standalone acceptance and managed readiness, authenticated responsive RPC, notification routing, early failure, parked persistence and exact same-worker resume.
- [x] 编写 `ftp_recovery::tests::typed_routing_never_falls_through_between_claim_and_join` 与 `ftp_recovery::tests::ftp_slot_changes_refresh_existing_http_caps`。以通知和 barrier 覆盖 pending／claiming／已 join 待结算／removing、坏 origin＋HTTP source、归属读取错误，断言无通用写入、无 HTTP 领取。用 `BandwidthPolicyKind::Shared { total_bytes_per_second: 1024 }` 和一个始终运行的 HTTP worker，验证 1 个槽位时 cap 为 1024、同占 2 个时为 512，FTP claim、pause、resume、complete、fail、remove 持久变更即重算，拒写保持原 cap。 / Add deterministic tests for typed notifications and fallback across pending, claiming, joined-unresolved and removing, for malformed origin with HTTP source and lookup errors, and for HTTP caps after every listed FTP slot mutation. Use shared 1024 B/s with one persistent HTTP worker and assert 1024 B/s for one occupied slot and 512 B/s for two. A rejected mutation leaves its cap unchanged.
- [x] 编写 `ftp_recovery::tests::cancel_remove_waits_for_join_and_fences_id_reuse`、`ftp_recovery::tests::terminal_write_rejection_retains_exact_disposition`。用 private barrier 覆盖决定前／后取消、决定锁阻塞也包含于十秒预算、finished 后暂不退出、join 超时/重试、双 remove 与 ID 重用。核对提交成功只释放 scheduler 容量，租约须等实际 join；两个终态都不能写时无伪造事件、保留原 claim 与 prepared 父排除。用私有决定 panic 核对 SQLite 预约可再次取得、文件保留与无伪造事件。 / Add tests for cancellation on both sides of the decision, the deadline including control-lock contention, control finished before join, retryable removal and same-ID fencing. Verify slot versus lease release, the surviving prepared parent exclusion after both-terminal refusal, and actual SQLite reservation release and retained files after a private decision panic without fabricated events.
- [x] 录入 macOS 进程红测 `ftp_recovery_standalone_converges_offline_after_producer_is_reaped` 与 `ftp_recovery_managed_converges_after_eof_shutdown_and_restart`。复用 Core 已有真实 producer 流程，在测试子进程中用真实 FTP 写 proof 和 prepared intent，管道同步在 link 前/后 kill＋wait、关闭源站。使用真实 Server 二进制，覆盖 source-only、final-only、both-original、Failed pending、缺失／损坏 observed intent、mixed startup（含误写为 HTTP source 的 FTP provenance）、槽位重派发、managed EOF/Shutdown 退出后等待并重启。用认证 RPC 核对进度／事件，再读 SQLite phase 和文件 inode、字节、SHA-256；计数无额外 RETR，私有 provider spy 的 get 为零。 / Add the real macOS process tests. Reuse the Core real producer flow in a test child, use pipe-synchronized pre/post-link kill and wait and take the origin offline. Exercise mixed states, restart, capacity, final/source variants and correctly retained errors. Check authenticated RPC, events, DB phase, inode and SHA-256, no extra RETR and no provider get.
- [x] 运行红测目标，记录没有真实恢复或控制保护的失败。 / Run the red targets and record the missing recovery or control behavior.
  ```sh
  cargo test --locked -p nexum-server --bin nexum-server ftp_recovery::tests
  cargo test --locked -p nexum-server --test persistence ftp_recovery_ -- --test-threads=1
  cargo test --locked -p nexum-server --test managed ftp_recovery_
  ```
- [x] 在统一 dispatch 接入 `recover_server_publications`。沿用 HTTP v1 receipt 判定并同时恢复 FTP Failed。观察后缺失或陈旧候选在当次进程只诊断一次。复用启动时安装的 prepared HTTP 父排除，另在 Ready 前为每个待派发 operation 登记待执行 FTP writer 租约。同一父目录可以有多个待执行 owner，但同一时间只有一个活动／暂停 writer。按 scheduler 顺序激活租约并共用槽位。两种启动在监听／Ready 后后台 kick，保留显式 start 选择真正 legacy HTTP。queue、HTTP/FTP 的完成、暂停、移除与 lease/join 释放都可唤醒派发。非 macOS 对有效候选给出 unsupported 诊断。 / Wire the combined Core bootstrap. Diagnose observed-stale candidates once. Use the startup prepared HTTP parent exclusion. Before Ready register separate per-operation pending FTP writer leases, permitting multiple pending owners and one active/paused writer per parent. Activate the lease in scheduler order with shared capacity. Kick behind readiness and again at queue, completion, pause, removal and lease/join release. Preserve explicit HTTP start and report unsupported recovery on non-macOS.
- [x] 实现 worker 登记、启动屏障及实际 join owner。领取后的 registration 持有原操作代际、唯一 worker owner、控制及当前精确 fence；先交接成功的 JoinHandle 再释放 worker。私有 RAII 为 spawn 前、open、rearm、panic 的未开始分支执行 finish_if_unstarted。worker 打开 SQLite 与对象、计划 rearm；短 Core 锁持久化登记的 rearmed fence。Worker 调用 `reconcile_on_worker` 后同一栈帧持有 prepared 与借用证据，短 Core 锁提交完成或按原阶段 fenced failure。所有异常出口由唯一 join owner 结算。只在实际 join 后释放 FTP writer 租约。Prepared HTTP 父排除仅在已持久 Completed 或 typed remove 后缩窄，即使 Failed 或两个终态均拒绝也保留。deferred remove 或不可持久结算的同代登记保留。Core 临界区外的 panic 在 join 后按实际已持久阶段 fenced failure。共享 Core 锁中毒进入进程 fail-stop，不在损坏状态继续结算。 / Register and hand off the join handle before the worker starts, seal unused controls and retain the current committed phase. Release the FTP writer lease only after actual join. Narrow the prepared HTTP exclusion only after durable Completed or typed removal. Retain necessary fenced registrations after failure. Settle an off-Core panic after join using the actual persisted fence. A poisoned authoritative Core lock is fail-stop.
- [x] 实现 typed/provenance-first RPC。进入通用 RPC 的同一 ServerState guard 内，用 `route_control` 判定 Legacy、Handled（含通知的 None）或选中 Execute。只有确证 legacy 才可在该 guard 下回退。如 legacy 活动 HTTP 控制需先放锁，通用 fallback 前在最终 guard 内重新确认仍属原 legacy。检查还未派发、正在领取、已 join 待结算、正在移除及损坏的 typed 归属，读取失败给出具体错误。Execute 移出 guard 才能等控制／序列锁，写入前重核原 worker、origin 和完整快照，remove 门禁阻止重新 admission。 / Route against typed provenance under the same ServerState guard as generic dispatch. Handle notifications even without response IDs. Only a confirmed legacy task can fall back; recheck its original incarnation and provenance in the final guard if an HTTP path released the lock. Pending, claiming, joined-unresolved, removing, malformed and unreadable provenance have explicit dispositions. Run the selected action and control waits off-lock, then fence durable mutation by worker, origin and full snapshot.
- [x] 改 `Coordinator::remove`，在 mutation 门内先核对持久 typed provenance 与 legacy incarnation/mutation gate，定位原 origin 并封同代新领取。取消交给该 worker 的 owner 执行，在 ServerState 和 Coordinator mutation 外按统一 deadline 等实际 join。控制锁争用只阻塞该操作的取消投递；十秒超时时 RPC 返回可重试且门禁保留。同代 join 后重新进入 mutation／Core 核对原 origin，再执行 Task 2 typed remove 并用现有清理只处理 tombstone；不存在原代就结束，不回落到 legacy remove 或后继代。Managed EOF/Shutdown 仍走进程退出，Desktop 两秒策略不变。 / Fence removal under the Coordinator mutation gate. Deliver cancel through the worker owner and wait outside the two locks for actual join within one deadline. Retry after timeout without releasing admission. Reenter the mutation gate for exact typed removal and tombstone processing, with no stale fallback. Preserve process-exit behavior.
- [x] 在 `.github/workflows/ci.yml` 的 `Desktop macOS` job，紧随现有 Engine/Core 测试添加 `Test native Server recovery`，运行 `cargo test --locked -p nexum-server -- --test-threads=1`，覆盖原生 Server unit、managed、persistence。保留既有 macOS 步骤（workflow 声明 10→11，基线 Actions 显示 15→16），Ubuntu 仍单独按默认并行运行 managed。macOS 结果记录新的 Server suite 各计数。 / Add `Test native Server recovery` after Engine/Core in the existing Desktop macOS job. Run the exact serial Server command for unit, managed and persistence. Keep all existing macOS steps (declared workflow steps 10→11, recorded Actions steps 15→16) and Ubuntu's separate default-parallel managed run. Record the native Server test inventory.
- [x] 每次 FTP 领取、暂停、恢复、完成、失败或移除持久改变槽位时，在相同 ServerState 更新中执行原 `refresh_http_bandwidth(&ServerState)`。共享分母沿用 scheduler 全部 active 槽位。拒写不更新；租约释放但槽位无变化无需重算。 / Refresh existing HTTP workers inside the same ServerState update whenever FTP claim, pause, resume, complete, fail or remove commits a slot change. Keep the scheduler's all-active-slot denominator. Rejected writes do not change caps, and a lease-only release needs no recalculation.
- [x] 重跑目标及 Server 全套，提交本任务并固定 SHA 审查。 / Repeat the targets and full Server gates, commit and record the review SHA.
  ```sh
  cargo test --locked -p nexum-server -- --test-threads=1
  cargo test --locked -p nexum-server --test managed
  cargo check --locked -p nexum-server --all-targets
  cargo clippy --locked -p nexum-server --all-targets -- -D warnings
  ```

## 本机执行记录 / Native execution record

截至代码 `6302b96`，四个实现任务及各自固定 SHA 审查完成，所有任务级发现已修复。最后一轮 Server 186 项、默认并行 managed 15 项及 Engine 204 项通过；普通／托管 v1 的 32 个独立 Server/CLI 场景通过，TLS v2 在原生后端进程测试中核验。保持本机 macOS/APFS 范围、`transfer:false`、原文件／别名／journal 及 M4／M5／M6 的验收边界。下面的冻结／交付门槛由最终候选、PR 与实际 main push CI 逐 SHA 留证，不以任务级审查替代全分支和平台验收。

At code `6302b96`, all four implementation tasks and their fixed-SHA reviews are complete, with all task findings fixed. The last native gates pass 186 Server cases, 15 default-parallel managed cases and 204 Engine cases. The independent standalone/managed-v1 Server/CLI matrix passes 32 cases; native backend process tests separately verify TLS v2. Preserve the native macOS/APFS scope, `transfer:false`, retained files/aliases/journals and M4/M5/M6 boundaries. Final candidate, PR and actual main-push records establish the frozen/delivery gates below per SHA; task reviews do not substitute for whole-branch or platform acceptance.

## 冻结候选验收与交付 / Frozen-candidate acceptance and delivery

- [ ] 冻结候选 SHA，使用同一候选的 Server／CLI 实际执行。普通 Server 与托管 v1 都由 CLI `task get`／`task list` 读取同一个真实任务。托管 CLI 使用私有 `XDG_CONFIG_HOME` 配置地址及 bearer，不传会跳过该配置的 `--server`。托管 TLS v2 用现有 pinned TLS 消费者检验相同恢复接线。保存退出、Ready、任务、原始 SQLite 和文件身份／摘要证据。 / Freeze the candidate SHA and use its real Server and CLI. Read the real task through the CLI for standalone and managed v1. Put managed address and bearer in private `XDG_CONFIG_HOME`, omitting CLI `--server` so config credentials load. Use the existing pinned TLS consumer for managed v2, and retain process, readiness, task, SQLite and filesystem evidence.
- [ ] 以 TRACE 级联调捕获 CLI/stdout、Server/stderr、错误诊断，扫描私有凭据／认证头／URI userinfo／passkey 哨兵；记录捕获范围及结果。 / Capture CLI/stdout, Server/stderr and diagnostics during TRACE validation and scan for private credential, auth-header, URI userinfo and passkey sentinels. Record coverage and results.
- [ ] 通过完整门槛，保留 Server unit、managed、persistence 及新平台案例。对比基线本机 workspace 689、独立 managed 14、Ubuntu 657、macOS Engine/Core 251、Desktop 34，记录新增的 macOS Server unit/managed/persistence 数量、macOS job 从 15 到 16 步、适用平台和未运行项。 / Run the complete gates with Server unit, managed, persistence and the applicable new platform cases. Compare the recorded baseline counts and report additions, platform coverage and any checks not executed.
  ```sh
  cargo fmt --all -- --check
  cargo check --locked --workspace --all-targets
  cargo test --locked --workspace -- --test-threads=1
  cargo test --locked -p nexum-server --test managed
  cargo clippy --locked --workspace --all-targets -- -D warnings
  cargo build --locked -p nexum-server -p nexum-cli
  ```
- [ ] 独立审查记录 SHA、实际调用链及平台证据，复核受影响修复。核对同一 head ＋最新 main 组合 CI，既有授权下满足门槛后合并。确认实际合并 SHA 的 main push CI 所需 job 全通过。若 main 再更新，检查最新 head。保留证据至 main 门槛通过后再归档 managed worktree。按 [贡献指南](../../../CONTRIBUTING.md) 和 [开发指南](../../DEVELOPMENT.md) 记录。 / Record independent fixed-SHA review, actual call paths and platform evidence and recheck changes made during review. Verify latest-base CI before authorized merge and the actual merged-SHA main push plus newer main if it advances. Preserve evidence through main acceptance, then archive the managed worktree under the repository guides.
