# SDD ledger — plan: docs/superpowers/plans/2026-12-09-ftp-server-cli-dispatch.md

Baseline: `fc3479238e01f00338328fe1a167e247acdf1bba`
Workspace: `/Users/archlich/.codex/worktrees/nexum-ftp-first-release/Nexum`
Branch: `codex/ftp-first-release`

## Setup

- Confirmed isolated linked worktree and clean baseline at plan start.
- Created isolated worktree attachment for this chat.
- Read AGENTS.md, CONTRIBUTING.md, docs/DEVELOPMENT.md, RFC 0003/0004 and ADR 0003/0004/0007.
- Added RFC 0004 fresh FTP dispatch/recovery supplement and implementation plan. Independent design and plan audits found and resolved owner/proof-generation ambiguity, Engine identity-projection authority, schema-v6 legacy behavior, Ready-time prefix candidate discovery, platform-gated capability enablement, and plain-FTP credential exposure. The authentication policy is pending the user's response; Engine Task 1 does not depend on it.

## Conflict scan

| Shared interface/files | Interaction | Ruling |
| --- | --- | --- |
| RFC 0004 and implementation plan | Both define the same fresh FTP lifecycle and credential/platform boundaries. | RFC is authoritative. The implementation plan narrows sequencing and acceptance and must stay consistent with it. |
| Task 1 Engine reservation/proof protections and Task 3 Core locator binding | Core needs validated name/parent protection for `reserved` and name/parent/file protection for `held` before Ready. | Engine creates the reservation token from typed binding and held parent handle. Core consumes Engine projections only. For held, startup CAS-claims a new owner before projection; both states register protection before Ready. |
| Task 1 Engine proof projection and Task 4 Engine/Registry session | Both touch FTP proof/session API in `crates/engine`. | Keep the projection authority surface independent from transfer session creation; HTTP factory remains compatible. |
| Task 2 Storage migration/locator and Task 3 Core locator binding | Core CAS/checkpoint APIs depend on schema 7 locator lifecycle. | Storage lands and directly tests v6-to-v7 migration and CAS before Core consumes the API. |
| Task 3 Core recovery catalog and Task 5 Server recovery/worker | Ready-time selection must recognize prefix-only candidates and prevent legacy attempts from falling through to fresh RETR. | Core returns typed recovery/quarantine outcomes; Server acquires filesystem namespace protections outside global locks. |
| Task 4 Engine/Registry session and Task 5 Server worker | Server dispatch must pass typed FTP controls and resume context through the selected factory. | One registry-selected FTP path; retain HTTP `TransferSessionRequest` compatibility. |
| Task 5 Server worker and Task 6 consumers | Consumer acceptance validates control, credential, retry, publication and join behavior. | Keep `ftp.transfer` false until actual standalone/managed consumers pass on supported platforms. |
| Task 6 consumers and Task 7 full gates/review/CI | Broad tests and review must include the integrated consumer path. | Final gates apply to the exact reviewed base/head combination and actual merged main SHA. |
| Each task's acceptance vs implementation scope | Tasks 1–6 have direct behavior tests; task 7 verifies the integrated tree and merge lifecycle. | No task marks a later consumer or platform capability accepted based on an upstream unit test alone. |

## Decisions

- Ruling: Separate `owner_generation` from `proof_generation`; CAS claim/rearm updates only the former, and a newly persisted checkpoint advances the latter — otherwise a restart would rebind old bytes to the new writer — cost if wrong: valid prefix recovery could be rejected or untrusted bytes accepted.
- Ruling: Engine owns construction of validated prefix identity/protection projections; Core and Storage only consume them — locator bytes are not authority to synthesize filesystem identity — cost if wrong: forged metadata could protect or misidentify unrelated namespace objects.
- Ruling: Split startup protection by locator state. `reserved` uses an Engine-created bounded reservation token with no file-existence claim; `held` uses the token plus a prefix proof and a newly CAS-claimed owner generation. Register both protections before Ready, and check/recreate the reserved file only after Ready — otherwise the proofless crash window cannot be protected without filesystem I/O at startup, and delaying admission races HTTP writers — cost if wrong: an existing entry may be overwritten or concurrent writers may claim the name.
- Ruling: Schema v6 migration preserves existing rows without inventing staging locators; publication-only history follows its existing recovery path, while a protocol-required prefix locator missing from a resumable attempt is quarantined — cost if wrong: migration could trigger a destructive fresh RETR or strand valid publication recovery.
- Ruling: Prefix-only attempts enter startup recovery selection before Ready, and only macOS enables `ftp.transfer` in this package; other platforms remain explicitly unsupported until their publication, namespace and credential provider paths are accepted — cost if wrong: a queued task could reach a platform without safe final publication.
- Earlier independent design review found the held-prefix name and CAS ordering gaps, then a further P1 for proofless `reserved` startup. The RFC and plan now define an Engine reservation token and split `reserved`/`held` pre-Ready protection paths.
- RFC 0004 supplement fixed at `a26f31e` and independently reviewed. Review approved locator ownership, CAS and v6 compatibility without blockers; it requires implementation to choose and test an explicit byte limit. The review found no design issue that blocks Task 2.
- Task 1 implementation committed at `046d0dc9369d1da324a81cb0a5721dc4a2cf560d`; P2 fix committed at `bc8658558c4b54469f063240e451410b8b3e0af3`. The independent reviewer approved the scoped fix re-review. On the final head, `cargo test -p nexum-engine` passed 116 unit tests, 14 FTP publication tests, 32 FTP receive tests, 13 segment-completion tests, 12 segment-control tests, 13 staging tests, 13 validation tests and 1 compile-fail doctest. Focused FTP tests, doc test, formatting and diff check also passed. Core/Server acceptance remains for later tasks.
- Task 1: complete. Review packages: `.superpowers/sdd/2026-12-09-ftp-server-cli-dispatch/task-1-review.diff` and `.superpowers/sdd/2026-12-09-ftp-server-cli-dispatch/task-1-fix-review.diff`; report: `.superpowers/sdd/2026-12-09-ftp-server-cli-dispatch/task-1-report.md`.
- Task 2: in progress from reviewed base `a26f31e` (Engine implementation base `bc8658558c4b54469f063240e451410b8b3e0af3`). Scope is Storage schema 6→7, bounded locator serialization, and locator CAS lifecycle only. Plain FTP credential policy remains pending and is outside this package.
- Task 2 review at `8cce55a`: spec and quality needed fixes. P2: public `FtpStagingLocator: Deserialize` bypassed the 320 KiB bound outside SQL reads. Fix round 1 removed public deserialization, added a private strict wire type and compile-fail coverage, and was re-reviewed at `8cce55a..01f7c5e`: addressed, no new findings.
- Task 2: fix round 1/5 (1 addressed, 0 open — public locator deserialization bypass; commits `8cce55a..01f7c5e`).
- Task 2: complete (commits `a26f31e..01f7c5e`, review clean).
- Task 3: in progress from reviewed base `01f7c5e77884eb8a9242905d856f05d10641e162`. Scope is Core typed locator/proof binding, owner handoff, prefix-only recovery candidates and a separate staging-protection catalog. Server filesystem probing, Ready wiring and namespace registration remain in later packages.
- Task 3: implementation complete on `codex/ftp-first-release`; report: `.superpowers/sdd/2026-12-09-ftp-server-cli-dispatch/task-3-report.md`. Core now validates Engine reservation tokens against the current typed binding, checks locator owner/proof generations and checkpoint progress, offers locator-aware initial claim and held-owner rearm CAS wrappers, and returns prefix candidates separately from publication candidates. Startup discovery records reserved name/parent protection and, after a held owner CAS, proof-bound file protection. Invalid or missing required locator evidence is diagnosed and the task is failed through the existing unclaimed FTP failure fence, preventing fresh dispatch. RED was captured as compile errors for the missing Core methods; focused tests then passed. Final required gates passed: `cargo test --locked -p nexum-core` (29 unit, 22 FTP publication, 17 FTP resume, 2 magnet resolver; doc tests 0), `cargo check --locked -p nexum-server`, `cargo fmt --all -- --check`, and `git diff --check`. `ftp.transfer` remains disabled. Commit SHA is reported with the task completion status.
- `ftp.transfer` remains false until real standalone and managed Server/CLI acceptance and platform-specific publication, namespace and credential-provider gates pass.

### Task 3 preflight

| Shared interface/files | Interaction | Ruling |
| --- | --- | --- |
| Task 2 Storage locator CAS and Task 3 Core wrappers | Core must claim `reserved` attempts with the Engine token and rearm `held` attempts while preserving proof generation. | Use only `claim_ftp_attempt_with_locator`; reject legacy marker=0 attempts from fresh/recovery dispatch and preserve existing publication-only recovery. |
| Task 3 Core staging catalog and Task 5 Server startup/namespace wiring | Server consumes Core projections to register parent/name/file protections before Ready. | Core stores Engine-projected identity values and binding-derived parent lookup context only. No direct filesystem operations, Ready signal, namespace registration or `DownloadNamespace` mutation in Task 3. |
| Task 3 publication selection and Task 4/5 recovery consumers | Prefix-only resumable data must remain distinct from completion/publication authority. | Keep staging candidates/catalog in separate types; do not add publication plans, completion candidates or publication permissions to prefix-only candidates. |
| Task 3 files and its test requirements | Resume validation, CAS handoff, candidate selection and quarantine are all specified against the listed Core source/test files. | Self-consistent. Tests must call real Storage and Engine APIs using private temporary files and SQLite, and include both valid and stale/corrupt snapshots. |

- Ruling: `reserved` and `held` protection catalog entries retain only Engine-projected namespace identities, staging leaf and typed-binding-derived parent context; invalid/missing locator evidence produces a diagnostic/quarantine outcome and never a fresh-RETR candidate — otherwise Core would either synthesize filesystem identity or let legacy staging bytes be overwritten; cost if wrong: Server may conservatively quarantine a recoverable attempt until a later migration path exists.
- Task 3 brief generated at `.superpowers/sdd/2026-12-09-ftp-server-cli-dispatch/task-3-brief.md`; implementation base is `01f7c5e77884eb8a9242905d856f05d10641e162`.
- Task brief script cannot execute `sdd-workspace` directly because the installed helper lacks executable permission. Workaround: invoke `task-brief` through `bash` with an explicit output path, preserving the script's extraction behavior.
