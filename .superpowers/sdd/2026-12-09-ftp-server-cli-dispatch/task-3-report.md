# Task 3 报告 / Task 3 Report

## 目标与基线 / Goal and baseline

在 Core 中消费 Storage schema 7 staging locator、Engine reservation token 与 held-prefix proof。实现 typed binding/proof validation、locator-aware claim/rearm CAS、独立 prefix-only recovery candidates 和 staging-protection catalog。基线为 `01f7c5e77884eb8a9242905d856f05d10641e162`，分支为 `codex/ftp-first-release`。

Core consumes the Storage schema-7 staging locator, Engine reservation token and held-prefix proof. The implementation adds typed binding/proof validation, locator-aware claim/rearm CAS, separate prefix-only recovery candidates and a staging-protection catalog. The baseline is `01f7c5e77884eb8a9242905d856f05d10641e162` on `codex/ftp-first-release`.

## 实现 / Implementation

`FtpResumeAttempt` 现在携带经校验的 reserved/held staging view。初始 claim wrapper 解码 Engine token 并核对当前 origin binding，held rearm wrapper 使用 Storage locator-aware CAS；每次 Storage 变更后都重新 typed decode。Held projection 只有在 owner generation CAS 与 proof producer generation 分离后才能成功，保存旧 checkpoint 时 locator 继续保留旧 proof generation。

`FtpResumeAttempt` now carries a validated reserved/held staging view. The initial-claim wrapper decodes the Engine token and checks it against the current origin binding. The held-rearm wrapper uses Storage's locator-aware CAS, and each Storage mutation is typed-decoded again. Held projection succeeds only after the owner-generation CAS separates the current owner from the proof producer. Until a new checkpoint is saved, the locator retains the old proof generation.

恢复结果将 `FtpPrefixRecoveryCandidate` 和 `FtpStagingProtectionCatalog` 与 publication candidate/catalog 分开。Reserved state 仅投影 parent identity 与 staging leaf；held state 在 owner CAS 后投影 proof-bound file identity。损坏或缺失的 locator evidence 进入 staging diagnostics，并通过现有 unclaimed FTP failure fence 将任务置为 Failed，避免回退为 fresh dispatch。Publication completion 与 prepared-publication recovery 继续走原路径。

Recovery results keep `FtpPrefixRecoveryCandidate` and `FtpStagingProtectionCatalog` separate from publication candidates/catalogs. Reserved state projects only the parent identity and staging leaf. Held state projects the proof-bound file identity after owner CAS. Damaged or missing locator evidence is recorded in staging diagnostics and uses the existing unclaimed FTP failure fence to mark the task Failed, preventing fresh dispatch. Publication completion and prepared-publication recovery retain their existing path.

额外修改 `crates/core/src/ftp_publication.rs` 只用于导出新增 public result/catalog 类型，使 `ServerPublicationRecovery` 的新字段可由调用方命名和访问。没有加入文件探测、目录创建、网络访问、Ready 处理、`DownloadNamespace` 登记或 Server wiring；`ftp.transfer` 仍关闭。

`crates/core/src/ftp_publication.rs` also re-exports the new public result/catalog types so callers can name and access the added `ServerPublicationRecovery` fields. No filesystem probing, directory creation, networking, Ready handling, `DownloadNamespace` registration or Server wiring was added. `ftp.transfer` remains disabled.

## RED / RED

先添加 locator claim 和 held handoff 测试，再运行 `cargo test --locked -p nexum-core --test ftp_resume locator_claim_projects_a_reserved_name_without_claiming_leaf_absence`。RED 由编译器确认，报告缺少 `claim_ftp_attempt_with_staging_reservation`；另一条 handoff 测试同时报告缺少 `rearm_ftp_attempt`。失败发生在预期的 API 缺失处。

Locator-claim and held-handoff tests were added first. Running `cargo test --locked -p nexum-core --test ftp_resume locator_claim_projects_a_reserved_name_without_claiming_leaf_absence` produced RED because `claim_ftp_attempt_with_staging_reservation` did not exist. The handoff case also identified the missing `rearm_ftp_attempt` API. Both failures occurred at the expected missing API boundary.

## 验证 / Verification

- `cargo test --locked -p nexum-core` 通过：29 个 unit tests、22 个 FTP publication tests、17 个 FTP resume tests、2 个 magnet resolver tests，doc tests 0 失败。<br>`cargo test --locked -p nexum-core` passed: 29 unit tests, 22 FTP publication tests, 17 FTP resume tests and 2 magnet resolver tests. Doc tests had 0 failures.
- `cargo check --locked -p nexum-server` 通过。<br>`cargo check --locked -p nexum-server` passed.
- `cargo fmt --all -- --check` 通过。<br>`cargo fmt --all -- --check` passed.
- `git diff --check` 通过。<br>`git diff --check` passed.
- 聚焦测试覆盖错误 reservation binding、reserved protection 不声称 leaf 缺失、held owner handoff、stale CAS、reserved/held recovery discovery、proof generation mismatch、损坏 token 和缺失 locator。Locator quarantine 测试确认无 prefix candidate、诊断存在且 task 为 Failed。<br>Focused tests cover reservation-binding mismatch, reserved protection without a leaf-absence claim, held-owner handoff, stale CAS, reserved/held recovery discovery, proof-generation mismatch, corrupt tokens and missing locators. Quarantine tests confirm no prefix candidate, diagnostics are present and the task is Failed.

## 自审与验收边界 / Self-review and acceptance boundary

自审确认 locator bytes 只经 Engine bounded decoder 验证，Core 不从 locator 合成路径或文件身份。Held protection 必须在 Storage CAS 后创建；CAS 失败时不返回 candidate。Prefix-only candidate 没有 publication plan 或 publication method，completion proof 与 prepared publication 流程保持独立。缺失/损坏 locator 的任务不会被选择为 HTTP receipt 或 prefix candidate，恢复后保留 Failed 状态。

Self-review confirmed that locator bytes are validated only through the Engine bounded decoder and Core does not synthesize paths or file identities from locator fields. Held protection is created only after Storage CAS; a failed CAS yields no candidate. Prefix-only candidates carry no publication plan or publication method. Completion-proof and prepared-publication flows remain separate. Tasks with missing or corrupt locators are selected as neither HTTP receipts nor prefix candidates and remain Failed after recovery.

本包验证 Core/Storage/Engine 行为，不验收 Server 的文件打开、Ready 前命名空间登记、真实 RETR 恢复、standalone/managed CLI 消费链或平台发布能力。以上留给后续 Task 5/6；因此 `ftp.transfer` 仍关闭。独立 fixed-SHA review 尚未执行。

This package verifies Core/Storage/Engine behavior. It does not accept Server file opening, pre-Ready namespace registration, real RETR resume, standalone/managed CLI consumer paths or platform publication capability. Those remain for Tasks 5/6, so `ftp.transfer` stays disabled. Independent fixed-SHA review has not been performed.

## Review 修复轮 1 / Review fix round 1

固定 SHA `01f7c5e..7d3b01a` 的审查发现 held owner rearm CAS 失败时只写 staging diagnostic 并丢弃 candidate，随后通用恢复仍可能把持久化的 Downloading/Paused/Retrying task 放入队列。先添加 SQLite trigger 拒绝 `staging_locator` 更新的测试。RED 结果为 task 被恢复成 `Queued`，而预期应为 `Failed`。

The review at fixed SHA `01f7c5e..7d3b01a` found that a failed held-owner rearm CAS only recorded a staging diagnostic and dropped the candidate. Generic recovery could then queue the persisted Downloading/Paused/Retrying task. A regression test was added with a SQLite trigger rejecting updates to `staging_locator`. RED showed the task recovered as `Queued` instead of the expected `Failed`.

修复将 held rearm 失败及 CAS 成功后的 held protection projection 失败都加入现有 unclaimed FTP failure fence，并在 `recover_selecting` 前处理。GREEN focused command `cargo test --locked -p nexum-core --test ftp_publication failed_held_rearm_cas_quarantines_without_queueing_the_task` 通过。测试断言无 publication/prefix candidate、持久与内存任务均为 Failed、诊断存在且 scheduler 无 active slot。

The fix routes both held-rearm CAS failures and post-CAS held-protection projection failures through the existing unclaimed FTP failure fence before `recover_selecting`. The GREEN command `cargo test --locked -p nexum-core --test ftp_publication failed_held_rearm_cas_quarantines_without_queueing_the_task` passed. The test asserts no publication or prefix candidate, Failed state in memory and SQLite, a diagnostic, and no active scheduler slot.

修复后完整验证通过：`cargo test --locked -p nexum-core`（29 unit、23 publication、17 resume、2 resolver；doc tests 0）、`cargo check --locked -p nexum-server`、`cargo fmt --all -- --check`、`git diff --check`。Controller 将对新固定 SHA 做 scoped review，本轮未另行 dispatch reviewer。

Full verification after the fix passed: `cargo test --locked -p nexum-core` (29 unit, 23 publication, 17 resume, 2 resolver tests; 0 doc-test failures), `cargo check --locked -p nexum-server`, `cargo fmt --all -- --check`, and `git diff --check`. The controller will perform a scoped review of the new fixed SHA. No additional reviewer was dispatched in this round.

## 修改文件 / Changed files

- `crates/core/src/ftp_resume.rs`
- `crates/core/src/ftp_publication/catalog.rs`
- `crates/core/src/ftp_publication.rs`（public export / public re-export）
- `crates/core/tests/ftp_resume.rs`
- `crates/core/tests/ftp_publication.rs`
- `.superpowers/sdd/2026-12-09-ftp-server-cli-dispatch/progress.md`
- `.superpowers/sdd/2026-12-09-ftp-server-cli-dispatch/task-3-report.md`
