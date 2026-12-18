<a id="release-process"></a>
<a id="发布流程"></a>

# 发布流程 / Release Process

导航 / Contents: [当前状态 / Current Status](#current-status) · [手动发布检查表 / Manual Release Checklist](#manual-release-checklist)

<a id="current-status"></a>
<a id="当前状态"></a>

## 当前状态 / Current Status

首发范围于 2026-11-06 按维护者要求更新，正式 macOS 候选必须同时通过 HTTP(S)、FTP、BT 种子和 Magnet 的真实 CLI／原生 Desktop 下载、控制、完整性及重启恢复验收，并完成 M0／M1／M3 的原生与分发门槛。macOS FTP 预览已接通 Server／CLI 与 Desktop，BT 仍处于元数据检查阶段。当前正式下载继续关闭。FTPS 模式、BT 版本与做种等变体须在协议 RFC 中明确范围。下文带日期和源码身份的 HTTP 证据保留其原验收范围。当前依赖顺序见[开发计划](DEVELOPMENT_PLAN.md#2-delivery-milestones)。

The maintainer's first-release scope was updated on 2026-11-06. The official macOS candidate must pass real CLI/native Desktop download, control, integrity and restart-recovery acceptance for HTTP(S), FTP, torrent files and Magnet, together with the native and distribution gates in M0/M1/M3. The macOS FTP preview is wired through Server/CLI and Desktop, while BT currently supports metadata inspection. Official downloads remain closed. Protocol RFCs must define FTPS modes, BT versions and seeding variants. Dated source-bound HTTP evidence below retains its original scope. See the [Development Plan](DEVELOPMENT_PLAN.md#2-delivery-milestones) for the dependency order.

仓库目前没有自动发布工作流，当前检出也没有版本标签。`.github/workflows/ci.yml` 在推送和 Pull Request 上执行 Rust 格式、检查、测试和 Clippy。新增的 macOS job 安装 pnpm 11.25.0 和 Node.js 22，使用冻结锁文件安装 Desktop 依赖，构建前端及 macOS `.app`，并检查语言声明、包内 Server 的哈希／版本／架构及嵌套签名，以及本机临时签名的 App 签名。CI 仍不构建 Browser 扩展，不进行分发签名或公证，也不会发布 GitHub Release。各包与应用清单目前声明 `0.1.0`，而变更日志仍将该版本标为 TBD。

There is no automated release workflow or version tag in this checkout. `.github/workflows/ci.yml` runs Rust formatting, check, tests, and Clippy on pushes and pull requests. Its macOS job installs pnpm 11.25.0 and Node.js 22, installs the Desktop dependencies from the frozen lockfile, builds the frontend and a macOS `.app`, and checks language declarations, the bundled Server hash/version/architecture and nested signature, and the locally ad-hoc-signed App signature. CI does not build the Browser extension, sign or notarize for distribution, or publish a GitHub Release. The packages and app manifests currently declare `0.1.0`, while the changelog still marks that release as TBD.

`Cargo.lock` 和 `apps/desktop/pnpm-lock.yaml` 已纳入 Git。Desktop 固定 pnpm 11.25.0 和项目内 Tauri CLI 2.11.5，构建时应使用冻结锁文件。Browser 扩展仍没有已跟踪的锁文件，全新检出可能解析到不同的前端依赖版本。构建候选版本前，应让两个已跟踪的锁文件与对应清单保持同步。

`Cargo.lock` and `apps/desktop/pnpm-lock.yaml` are tracked. The Desktop package pins pnpm 11.25.0 and the project-local Tauri CLI 2.11.5; use the frozen lockfile for Desktop builds. The Browser extension still has no tracked lockfile and can resolve different frontend dependency versions in a fresh checkout. Keep both tracked lockfiles synchronized with their manifests before building a release candidate.

验收基线说明（2026-10-14）：`3768c3a` 的 CI 实际排除了 Server unit/persistence，之后的流程文档提交未修复这些代码。下文有明确日期／产物身份的测试和原生记录是历史证据；范围验证、文件保护、最终进度和完成恢复当前需用修复后的最终 SHA 复验，并检查实际合并提交的 `main` push CI，才可发布。

Acceptance baseline (2026-10-14): CI at `3768c3a` excluded Server unit/persistence tests, and the subsequent workflow-documentation commit did not fix that code. Dated test/native records below identify historical artifacts. Revalidate range checks, file protection, final progress, and completion recovery at the final fixed SHA, then check main push CI on the actual merged commit before publishing.

### FTP 预览真实 Keychain 后端验收 / FTP preview with real Keychain in backend acceptance

macOS arm64 在源码 `903754c004cb65ebf679f68160a749e22d3ffc70` 上使用 `cargo build --locked --release -p nexum-server -p nexum-cli` 构建测试产物。在私有目录中，独立 Server 使用验证证书链的 TLS，托管 v2 使用就绪帧中的证书并核对精确 DER。每种模式通过 8 项：拒绝不受信证书、真实 Keychain 认证及暂停后强退重启恢复、匿名下载、源站拒绝密码、Keychain 项缺失、下载期间取消、原目标文件保护以及 SQLite／Server 日志／CLI 输出凭据哨兵检查。完成文件的 SHA-256、整文件进度和 SQLite 状态一致，任务移除后检查对应 Keychain 项已删除。

On macOS arm64, build the binaries from `903754c004cb65ebf679f68160a749e22d3ffc70` with `cargo build --locked --release -p nexum-server -p nexum-cli`. In private directories, verify the standalone TLS certificate chain and check the managed v2 connection against the exact DER from Ready. Eight scenarios passed per mode: untrusted certificate refusal, real Keychain authentication and restart after killing a paused transfer, anonymous transfer, origin password rejection, missing Keychain item, active cancellation, existing destination preservation, and credential sentinel checks across SQLite, Server logs and CLI output. Check completed-file SHA-256, whole-file progress and SQLite completion, then confirm removal of the exact Keychain item.

补测使用 SHA-256 一致的同一批 release 二进制。独立 TLS 和托管 TLS v2 分别扫描了 19 和 18 条事件通知，均观察到认证下载完成和错误密码导致的失败；通知中未出现合成用户名、正确密码、错误密码或 Bearer token。两种模式均通过真实认证下载生成待完成的发布记录，用私有 SQLite 触发器暂阻终态写入，再强制终止 Server、关闭 FTP 源站并移除触发器。重启后 CLI 与 SQLite 均确认 Completed 和整文件进度，发布记录转为 completed，目标文件身份与 SHA-256 一致；源站总计一次 RETR，移除任务后确认精确 Keychain 项已删除。

Supplemental checks used the same release binaries, verified by SHA-256. The standalone TLS and managed TLS v2 subscribers scanned 19 and 18 notifications, respectively. Both observed completion of an authenticated download and failure after an incorrect password. No notification contained the synthetic username, correct password, incorrect password or Bearer token. In each mode, a real authenticated download produced a prepared publication. Private SQLite triggers held terminal writes while the Server was killed. The FTP origin was shut down and the triggers dropped before restart. The CLI and SQLite then confirmed Completed and whole-file progress, the publication record reached completed, and the destination kept its file identity and SHA-256. The origin received one RETR in total, and task removal deleted the exact Keychain item.

同一候选的两种模式均在源站发送初始 `120` 且保留最终 `220` 问候期间完成暂停。CLI 与 SQLite 均确认 `Paused` 和 0 字节，源站观察到预检连接关闭且目标文件尚未发布。恢复后两种模式均经一次 `RETR` 发布 8 MiB，CLI 与 SQLite 的完成进度和文件 SHA-256 匹配，移除任务后精确 Keychain 项已删除。

Both modes of the same candidate paused after the origin sent its initial `120` reply and withheld the final `220` greeting. The CLI and SQLite confirmed `Paused` and zero bytes, the origin observed the preflight connection close, and no destination file was published. After resume, each mode published 8 MiB in one `RETR`. The final CLI and SQLite progress and file SHA-256 matched, and removing the task deleted the exact Keychain item.

2026-12-12 在 macOS arm64 上用源码 `532a662e7bf46d589233b05e7a614d1008a24e4b` 构建隔离的原生 preview QA App，并连接托管 v2 pinned-TLS Server 和本机 8 MiB FTP 源站。使用真实 macOS Keychain 凭据完成认证下载、暂停／恢复及下载中强退重开；两次完成文件 SHA-256 均为 `7d212b9c884f5c77896de960ae17cc341cda43b14d6a971f34ca29ebd4badf7f`，SQLite 为完整进度和 `Completed`。错误密码显示 `FTP Login rejected (530)` 且未发布文件；活跃任务取消后未留下目标文件；同名目标分配为 `native-authenticated (1).bin`，原文件 SHA-256 保持不变。暂停时 SQLite 进度与 `.part` 长度一致。该次重启源站不支持 FTP `REST`，恢复按 RFC 的 `verify_prefix_same_retr` 从零读取并校验持久前缀，最后完成原任务。正确密码和用户名 sentinel 未出现在应用文件或 macOS 统一日志中。

On 2026-12-12, build an isolated native preview QA app on macOS arm64 from `532a662e7bf46d589233b05e7a614d1008a24e4b`, connected to a managed v2 pinned-TLS Server and a local 8 MiB FTP origin. With real macOS Keychain credentials, complete an authenticated transfer, pause/resume, and force-quit/reopen during transfer. Both completed files have SHA-256 `7d212b9c884f5c77896de960ae17cc341cda43b14d6a971f34ca29ebd4badf7f`, and SQLite records full progress and `Completed`. A wrong password shows `FTP Login rejected (530)` without publishing a file; active cancellation leaves no destination; the colliding name is allocated as `native-authenticated (1).bin` while the original SHA-256 stays unchanged. At pause, SQLite progress matches the `.part` length. The restart fixture does not support FTP `REST`, so recovery follows RFC `verify_prefix_same_retr`, rereads from zero and verifies the persisted prefix before completing the same task. The correct-password and username sentinels were absent from app files and macOS unified logs.

上述 `532a662e` 原生包是受控 preview QA 构建，不是最终发布候选；该次运行没有测试 Desktop 外部 Server 的 verified-TLS 路径。2026-12-18 已在独立 Server／真实 CLI 补测 verified TLS 下的发布与崩溃恢复矩阵，见下文。该补测没有经 Desktop 外部或托管 UI 路径运行，也没有完成原生 UI 验收。当前正式 capability 变更使 macOS Server 仅在 FTP dispatcher 实际注册时报告 `ftp.transfer=true`；其他平台保持 `false`。

The `532a662e` native app above was a controlled preview QA build, not the final release candidate; that run did not test the Desktop external-Server verified-TLS route. On 2026-12-18, a standalone Server/real-CLI run added the verified-TLS publication and crash-recovery matrix below. It did not exercise either Desktop route or complete native UI acceptance. The production capability change reports `ftp.transfer=true` only when the macOS FTP dispatcher is actually registered; other platforms remain `false`.

<a id="ftp-external-publication-recovery"></a>

#### 最新 FTP 外部 Server 发布恢复验收 / Latest FTP external Server publication recovery acceptance

2026-12-18 在 macOS arm64 使用源码 `c15000a70669d8fc18442c2fd30cc03fe5451a2e` 构建 Release Server／CLI。`cargo build --locked --release -p nexum-server -p nexum-cli` 成功。Server SHA-256 为 `818b3da3529bf8c843197bd54093769b5cc1b5ee3a0b7721ec7934c5ffdb1888`，CLI SHA-256 为 `ac00e816abd29f564486e4b9a54ac9041db1f030ecdc87726dfdc2fd9aacb600`。真实 CLI 使用 `SSL_CERT_FILE` 信任私有 localhost 证书并连接专用 TLS Server；认证任务使用真实 macOS Keychain，所有下载、SQLite 与发布目录位于私有 QA 目录。

On 2026-12-18, build the Release Server/CLI on macOS arm64 from source `c15000a70669d8fc18442c2fd30cc03fe5451a2e`. `cargo build --locked --release -p nexum-server -p nexum-cli` succeeded. The Server SHA-256 is `818b3da3529bf8c843197bd54093769b5cc1b5ee3a0b7721ec7934c5ffdb1888`, and the CLI SHA-256 is `ac00e816abd29f564486e4b9a54ac9041db1f030ecdc87726dfdc2fd9aacb600`. The real CLI trusted a private localhost certificate through `SSL_CERT_FILE` and connected to an isolated TLS Server. The authenticated task used the real macOS Keychain, with downloads, SQLite and publication paths under private QA directories.

认证来源的 128 MiB 文件 SHA-256 为 `254bcc3fc4f27172636df4bf32de9f107f620d559b20d760197e452b97453917`。在 no-clobber `linkat` 调用前的门控处，Server 被暂停；SQLite 显示任务为 `downloading`、进度为 `134217728/134217728`、完成证明已保存、发布 journal 为 `prepared`，最终目标不存在。关闭该认证 FTP 源站并 SIGKILL Server 后，以同一数据目录重启。真实 CLI 和 SQLite 确认任务为 `Completed`、整文件进度不变、journal 转为 `completed`，目标文件身份及 SHA-256 匹配；任务移除后精确 Keychain 凭据项不存在。

The authenticated 128 MiB source has SHA-256 `254bcc3fc4f27172636df4bf32de9f107f620d559b20d760197e452b97453917`. A gate paused the Server immediately before no-clobber `linkat`. SQLite showed `downloading`, progress `134217728/134217728`, a saved completion receipt and a `prepared` publication journal, while the final name was absent. After stopping that authenticated FTP origin and SIGKILLing the Server, restart with the same data directory succeeded. The real CLI and SQLite confirmed `Completed`, unchanged whole-file progress and a `completed` journal. The destination identity and SHA-256 matched, and task removal deleted the exact Keychain item.

另一个门控在 Darwin `SYS_linkat` 成功后、调用返回及 SQLite 状态提交前暂停 Server。崩溃前 final 与 staging inode 相同，任务仍为 `downloading`，journal 仍为 `prepared`。SIGKILL 并重启后，真实 CLI／SQLite 确认恢复为 `Completed` 和 `completed`，目标 SHA-256 正确。该场景验证了文件系统发布已发生而持久状态未前进的恢复分支。

A second gate paused the Server after Darwin `SYS_linkat` succeeded, before the call returned or SQLite state advanced. Before the crash, final and staging shared an inode, the task remained `downloading`, and the journal remained `prepared`. After SIGKILL and restart, the real CLI/SQLite confirmed `Completed` and `completed`, with the correct destination SHA-256. This exercises recovery after filesystem publication but before durable state advancement.

目标名称冲突矩阵在 pre-link 门控期间分别放入 34 字节无关普通文件和指向不存在名称的符号链接，再 SIGKILL 并恢复。两项任务均进入 `Failed`，目标普通文件的原 inode／SHA-256 未变，悬空链接仍指向 `missing-target.bin` 且未创建 referent。另将新任务指向已完成任务的相同目标，`task.queue` 返回 `[-32602] HTTP write conflicts with a retained FTP directory entry`，新任务仍为 `Created`，原目标身份和摘要未变。测试覆盖同路径名称和发布状态变化，不表示跨不同目录的同名文件冲突。

The destination-name conflict matrix inserted a 34-byte unrelated regular file and a symlink to a nonexistent name while each task was paused before linkat, then SIGKILLed and recovered the Server. Both tasks became `Failed`. The regular target retained its original inode and SHA-256, while the dangling link still pointed to `missing-target.bin` and no referent was created. A new task targeting an already completed destination was also rejected by `task.queue` with `[-32602] HTTP write conflicts with a retained FTP directory entry`. It remained `Created`, and the existing destination identity and digest were unchanged. This covers same-path naming and publication-state changes, not same basenames in different directories.

验收后移除本轮六个任务，确认真实 Keychain 项已删除、在线任务表为零，私有 SQLite 备份 `external-pre-cleanup.sqlite` 的完整性检查为 `ok`，并保留源文件、冲突目标、完成文件、门控标记和测试库产物。备份 SHA-256 为 `d534258f2e2c3838d5217ec5d720982cab9c34b9ab06fd2b567a0f774cb23ada`。QA 过程中一次错误 FTP fixture 路径返回 `550`，该失败任务被移除；首版 post-link 拦截器因 `RTLD_NEXT` 递归栈溢出且未创建 final，随后改用 `SYS_linkat` 并完成真实恢复场景。Darwin 测试 shim 调用 `syscall(2)` 时编译器报告该接口已弃用；仅 QA 辅助库使用它，产品代码没有变化。这些是测试夹具失败或警告，不是产品验收结果。完整事件与统一日志哨兵扫描没有在本轮重跑。

After acceptance, remove all six tasks, confirm deletion of the real Keychain item and an empty live task table, and preserve the private SQLite backup `external-pre-cleanup.sqlite` with `integrity_check` equal to `ok`, along with source, conflict targets, completed files, gate markers and test-library artifacts. The backup SHA-256 is `d534258f2e2c3838d5217ec5d720982cab9c34b9ab06fd2b567a0f774cb23ada`. During QA, one incorrect FTP fixture path returned `550` and that failed task was removed. The first post-link interposer recursed through `RTLD_NEXT` and overflowed the stack before creating a final name. It was replaced with `SYS_linkat`, and the actual recovery scenario passed. The Darwin test shim's call to `syscall(2)` produced a compiler deprecation warning; it was used only by the QA helper library, with no product-code change. These were fixture failures or warnings, not product acceptance results. A full event and unified-log sentinel scan was not repeated in this run.

本轮只验收 standalone／External Server 加真实 CLI。Mac 锁定期间没有运行 Desktop Managed／External 原生 UI，也没有在同一候选复验 Desktop 事件显示。M5 仍开放，等待同一 crash／冲突矩阵通过原生 Desktop Managed 与 External 消费路径；M0 VoiceOver／干净用户，M1 首次启动／升级和 M3 分发门槛也仍待验收。FTPS 及其他平台的 FTP 保持不支持。

This run accepts only the standalone/External Server with the real CLI. With the Mac locked, it did not run native Desktop Managed/External UI or verify Desktop event presentation on the same candidate. M5 remains open until the same crash/conflict matrix passes through native Desktop Managed and External consumers. M0 VoiceOver/clean-user, M1 first-launch/upgrade and M3 distribution gates also remain open. FTPS and FTP on other platforms remain unsupported.

2026-12-12 补充原生验收使用候选源码 `a2bde740eeb1562d93c1d446f53c213747a1910b` 构建的同一 macOS arm64 `.app`。外部模式通过 `SSL_CERT_FILE` 信任的临时 localhost 证书连接 verified-TLS Server；Managed 模式启动随包 Server，通过 v2 管道 pin TLS 1.3 证书。两种路径均使用真实 Keychain 凭据完成原生 Add 下载，Managed 任务显示 `Server: This Mac`。Managed 原生任务行在 FTP `SIZE` 等待期间暂停，打开源站门闩后恢复并完成 1 MiB 下载；源／目标 SHA-256 为 `fbbab289f7f94b25736c58be46a994c441fd02552cc6022352e3d86d2fab7c83`，SQLite 保存整文件进度和 `Completed`。第二个 Managed 任务在 `SIZE` 阶段通过原生 Remove 取消，未产生目标文件或额外 `RETR`，任务删除同时清理其 Keychain 项。强制终止并重开 Managed Desktop 后，已完成任务恢复，源站 `RETR` 仍为一次。外部模式的原生冲突分配选择 `payload (2).bin`，保留原 `payload.bin` 的 SHA-256。精确 Keychain reference／owner 查询成功；数据库、fixture、应用／系统日志均未发现密码哨兵；对三个密码哨兵进行两小时 macOS 统一日志扫描，零匹配行。首次外部模式传输尝试因测试夹具门闩保持关闭而超时；随后由 Desktop 新建的任务分配为 `payload (2).bin` 并完成。首次 Managed 行内暂停尝试在 FTP 控制回复五秒期限内未能发出暂停；移除该任务并调整夹具后，重跑暂停／恢复场景通过。

Supplemental native acceptance on 2026-12-12 used the same macOS arm64 `.app` built from source candidate `a2bde740eeb1562d93c1d446f53c213747a1910b`. External mode connected to a verified-TLS Server using a temporary localhost certificate trusted through `SSL_CERT_FILE`; Managed mode launched the bundled Server and pinned its TLS 1.3 certificate through managed protocol v2. Native Add completed authenticated downloads through both routes using the real Keychain, and the Managed task showed `Server: This Mac`. A native Managed task-row pause succeeded while FTP waited for `SIZE`; after opening the origin gate, Resume completed a 1 MiB transfer. Source and destination SHA-256 matched at `fbbab289f7f94b25736c58be46a994c441fd02552cc6022352e3d86d2fab7c83`, and Managed SQLite stored whole-file progress and `Completed`. Native Remove cancelled a second Managed task blocked at `SIZE`, leaving no destination or extra `RETR`; task removal also deleted its Keychain item. After forcibly terminating and reopening Managed Desktop, the completed task recovered with the origin still at one `RETR`. External-mode native collision allocation selected `payload (2).bin` while preserving the original `payload.bin` SHA-256. Exact Keychain reference/owner lookup succeeded. Sentinel scans found no match in task databases, fixture reports, app logs or macOS unified logs; the unified-log scan had zero matching lines. The first external-mode transfer attempt timed out while the test-fixture gate was closed; a fresh Desktop-created task was allocated `payload (2).bin` and completed. The first Managed row-pause attempt reached the five-second FTP control-reply deadline before the pause could be issued; that task was removed, the fixture was adjusted to trigger the pause immediately, and the rerun passed.

候选包在补签本机 ad-hoc seal 后通过 `codesign --verify --deep --strict`，但 Gatekeeper `spctl` 拒绝；此候选不是正式发布包，Developer ID 签名、公证和 Staple 未验收。`c15000a7` 的 standalone Server／真实 CLI 已通过上述完成凭证前后崩溃及目标冲突矩阵；原生 Desktop Managed／External 仍需在同一候选运行该矩阵。这不改变 ad-hoc App 被 Gatekeeper 拒绝的结果。官方首发仍要求同一最终候选完成 HTTP(S)、FTP、BT／Magnet、M0／M1／M3 的全部验收后，才可开放下载。

After applying a local ad-hoc seal, the candidate passed `codesign --verify --deep --strict`, but Gatekeeper `spctl` rejected it. This is not a distribution build; Developer ID signing, notarization and stapling remain unverified. The standalone Server/real-CLI crash and destination-conflict matrix passed on `c15000a7`; native Desktop Managed/External still need the same matrix on that candidate. This does not change Gatekeeper's rejection of the ad-hoc app. Official downloads remain closed until one final candidate passes all HTTP(S), FTP, BT/Magnet and M0/M1/M3 gates.

在代码提交 `c3bab0b` 上重新构建 Server／CLI release 产物，并核对 SHA-256：`nexum-server` 为 `d8d29656b77a6d170dd1dad415383145240a434958c040e30bb4df58ffbfc4a8`，`nexum-cli` 为 `1029c2376f9704e9a749e61def1de0ade9179d584d3f768e451bdce33c269b11`。新的 macOS `server.capabilities` 真实消费者矩阵通过 16 项，standalone TLS 和 managed pinned TLS 各 8 项；覆盖不受信 TLS、Keychain 认证、匿名、错误／缺失凭据、暂停后进程重启、取消、目标冲突保护、SHA-256、SQLite 终态和秘密哨兵。补测另通过 4 项事件／离线发布检查，分别扫描 18 条 TLS 事件，强退后源站离线恢复已准备的发布且无额外 RETR；两种模式在源站最终 `220` 问候期间暂停／恢复也通过。完整结果与 harness 副本保存在本机验收备份中。

On code commit `c3bab0b`, rebuild the Server/CLI release artifacts and verify SHA-256: `nexum-server` is `d8d29656b77a6d170dd1dad415383145240a434958c040e30bb4df58ffbfc4a8`, and `nexum-cli` is `1029c2376f9704e9a749e61def1de0ade9179d584d3f768e451bdce33c269b11`. The updated macOS `server.capabilities` real-consumer matrix passed 16 cases: eight each for standalone TLS and managed pinned TLS. Coverage includes untrusted TLS, Keychain authentication, anonymous transfer, wrong/missing credentials, pause and process restart, cancellation, destination conflict protection, SHA-256, SQLite terminal state and secret sentinels. Four additional event/offline-publication checks passed, scanning 18 TLS events per mode and recovering a prepared publication after forced restart with the origin offline and no extra RETR. Preflight pause/resume during the origin's withheld final `220` greeting passed in both modes. Full results and harness copies are retained in the local acceptance backup.

<a id="manual-release-checklist"></a>
<a id="手动发布检查表"></a>

## 手动发布检查表 / Manual Release Checklist

以下步骤说明当前源码树生成候选版本所需的工作。完成验证后，再人工决定打标签和发布。

The following steps describe what the current source tree requires for a release candidate. Tagging and publishing are manual decisions after validation.

1. 在 Rust 包清单（`crates/*/Cargo.toml`、`apps/server/Cargo.toml`、`apps/cli/Cargo.toml` 和 `apps/desktop/src-tauri/Cargo.toml`）中设置目标版本，并保持 `apps/desktop/package.json`、`apps/desktop/src-tauri/tauri.conf.json`、`apps/extension/package.json`、`apps/extension/manifest.json` 的版本一致。JSON-RPC 协议版本是独立的兼容性编号。

   Set the intended version in the Rust package manifests (`crates/*/Cargo.toml`, `apps/server/Cargo.toml`, `apps/cli/Cargo.toml`, and `apps/desktop/src-tauri/Cargo.toml`), and keep `apps/desktop/package.json`, `apps/desktop/src-tauri/tauri.conf.json`, `apps/extension/package.json`, and `apps/extension/manifest.json` in sync. The JSON-RPC protocol version is a separate compatibility number.
2. 将发布内容从 `Unreleased` 移至 双语 `CHANGELOG.md` 中带日期的版本条目。

   Move the release notes from `Unreleased` into a dated entry in the shared bilingual `CHANGELOG.md`.
3. 在仓库根目录运行[开发指南](DEVELOPMENT.md#rust-检查)列出的四条 Rust CI 命令。

   Run the four Rust CI commands from the repository root as listed in the [Development Guide](DEVELOPMENT.md#rust-checks).
4. 使用 pnpm 11.25.0，在 `apps/desktop` 运行 `pnpm install --frozen-lockfile && pnpm build`。macOS CI job 会执行这两条命令。在 `apps/extension` 运行 `pnpm install && pnpm lint && pnpm build`；Desktop 锁文件和 CI job 均不覆盖扩展。

   With pnpm 11.25.0, run `pnpm install --frozen-lockfile && pnpm build` in `apps/desktop`. The macOS CI job runs both commands. In `apps/extension`, run `pnpm install && pnpm lint && pnpm build`; the extension is not covered by the Desktop lockfile or CI job.
5. 运行 `cargo build --locked --release -p nexum-server -p nexum-cli` 构建 Rust 命令行产物；可执行文件为 `target/release/nexum-server` 和 `target/release/nexum-cli`。在 `apps/desktop` 执行 `pnpm exec tauri build --bundles app`，通过项目内固定版本的 Tauri CLI 构建 macOS App，产物位于仓库根目录的 `target/release/bundle/macos/Nexum.app`。其他平台或安装包目标需分别构建和验收。

   Build the Rust command-line artifacts with `cargo build --locked --release -p nexum-server -p nexum-cli`. The binaries are `target/release/nexum-server` and `target/release/nexum-cli`. From `apps/desktop`, run `pnpm exec tauri build --bundles app` to build the macOS app with the pinned, project-local Tauri CLI. Its output is `target/release/bundle/macos/Nexum.app` at the repository root. Build and validate any other platform or installer target separately.
6. 打包扩展时包含根目录 `manifest.json`、`icons/` 和生成的 `dist/`。清单同时引用后两处的文件，仅有 `dist/` 无法作为扩展加载。

   Package the extension with its root `manifest.json`, `icons/`, and generated `dist/` directory. The manifest points to files in both locations, so `dist/` alone is not a loadable extension.
7. 在默认托管模式下启动原生 App，不另开终端 Server；粘贴 HTTP(S) URL，检查系统 Downloads 或所选目录、可编辑文件名、同名文件分配，以及退出／重开后的任务与文件。检查关闭窗口后台下载、Dock 重开、有限崩溃恢复和手动重试。另验外部模式的地址／Keychain，并确认切换和退出不停止外部 Server。然后使用本地 Server 对独立 CLI／Server 流程进行冒烟测试。通过 HTTP 提供一个已知文件，创建任务并将其 URL 加入队列；自动派发的 Worker 阻塞期间查询 `task.get` 或 `task.list`，确认能看到中间字节数；`task.start` 仍可作为排队 HTTP 任务的可选手动 kick。Worker 完成后核对目标文件字节和已持久化的 `Completed` 状态。确认失败传输保留已有目标文件，并通过任务 `error` 字段返回错误；在重试预算未耗尽时自动重试，并在预算耗尽后使用同一 `--data-dir` 重启 Server 仍保留最终错误。中断的 `Downloading` 任务恢复为 `Queued` 并清除旧错误；存在稳定部分文件和匹配校验器时，恢复的 HTTP/HTTPS 任务发送 `Range`/`If-Range` 并从已验证偏移完成；校验器缺失或变化、返回 `200`、`Content-Range` 无效或长度不一致时，从零重启。使用分块本地 fixture 验证活跃任务的 `task.pause` 会等待 `Paused`，`task.resume` 会继续同一个 Worker，`task.remove` 会取消 Worker，最多等待 10 秒后删除任务并保留原有目标文件。响应体读取以 1 秒无数据窗口检查控制，连续 8 次无数据才判为停滞；在受控停顿 fixture 中验证暂停和删除各在 5 秒内完成，删除超时返回错误并可在 Worker 退出后重试。验证没有 ETag 或 Last-Modified 的响应在中断后会从零开始，并确认成功、取消和 `task.remove` 会删除部分文件及 sidecar。确认 Server 会拒绝数据目录内和重叠的目标。自动化 TLS 测试在运行时生成证书，覆盖 TCP RPC、HTTPS `/jsonrpc` `OPTIONS`/`POST`、Browser 扩展 CORS 允许/拒绝、TCP/HTTPS 上的配置鉴权、带鉴权的 `events.subscribe`、明文拒绝、启动时拒绝不完整或无效的证书/私钥材料，以及握手时拒绝不受信任或主机名不匹配的证书。CLI 和 Desktop 测试覆盖连接失败后的凭据门控；CLI 测试还验证 TLS 失败后不会重试明文。关闭认证时，从 `apps/extension` 加载 Browser 扩展，发送已知 HTTP 链接，确认不带 scheme 的地址使用 HTTP `/jsonrpc` 桥接；启用 TLS 的 Server 上保存 `tls://host:port`，确认扩展使用 HTTPS，浏览器拒绝不受信任的证书，且不会重试 HTTP。验证网页 `Origin` 被拒绝，而扩展 Origin 在 HTTP 和 HTTPS 上都能收到 CORS 头。

   Launch the native bundle in default Managed mode without a separate terminal Server. Paste an HTTP(S) URL, verify the system Downloads or selected folder, editable filename, collision-safe allocation, and task/file persistence across Quit/relaunch. Check window-close background behavior, Dock reopen, bounded crash recovery and manual Retry. Verify External mode separately, including its address/Keychain and that switching or quitting does not stop that Server. Then smoke-test the standalone CLI/Server path against a local server. Serve a known file over HTTP, create and queue its URL, then query `task.get` or `task.list` while the automatically dispatched worker is blocked to confirm an intermediate byte count; `task.start` remains available as an optional manual kick for a queued HTTP task. Check that the destination bytes and persisted `Completed` state match after the worker finishes. Verify that a failed transfer preserves any existing destination, exposes its message through the task `error` field, automatically retries while the retry budget remains, and retains the final error after the retry budget is exhausted and a restart with the same `--data-dir`; an interrupted `Downloading` task returns to `Queued` while clearing the previous error; when a stable partial and matching validator exist, the recovered HTTP/HTTPS task sends `Range`/`If-Range` and completes from the validated offset, while a missing or changed validator, `200` response, invalid `Content-Range`, or inconsistent length causes a byte-zero restart. With a chunked local fixture, verify that active `task.pause` waits for `Paused`, `task.resume` continues the same worker, and active `task.remove` cancels the worker, waits up to 10 seconds for it to exit, removes the task, and preserves the previous destination. Body reads check controls at one-second no-data windows and fail as stalled after eight consecutive empty windows. Against a controlled stalled fixture, verify pause and removal each finish within five seconds; a timed-out remove returns an error and can be retried after the worker exits. Verify that a response without ETag or Last-Modified restarts from byte zero after interruption, and that success, cancellation, and `task remove` delete the partial file and sidecar. Check that the server rejects data-directory and overlapping destinations. The automated TLS tests generate certificates at runtime and cover successful TCP RPC, HTTPS `/jsonrpc` `OPTIONS`/`POST`, browser-extension CORS allow/reject behavior, configured TCP/HTTPS authentication, authenticated `events.subscribe`, plaintext rejection, startup rejection for incomplete or invalid certificate/key material, and handshake rejection for untrusted or wrong-hostname certificates. CLI and Desktop tests cover credential gating after failed connections; CLI tests also verify that TLS failures never retry plaintext. With authentication disabled, load the Browser extension from `apps/extension`, send a known HTTP link, and confirm that a bare address uses the HTTP `/jsonrpc` bridge; with a TLS-enabled server, save `tls://host:port` and confirm the extension uses HTTPS, the browser rejects an untrusted certificate, and no HTTP retry occurs. Verify that a web-page `Origin` is rejected while an extension `Origin` receives CORS headers over both HTTP and HTTPS.
8. 在 macOS 原生 Desktop 构建中验证键盘和可访问性行为：`⌘N` 打开 Add Download 并聚焦 Source URL；Tab 和 Shift+Tab 保持在 Sheet 内；Escape 关闭并恢复焦点。`⌘F` 打开或聚焦 Downloads 搜索，Escape 关闭搜索并恢复焦点。使用 Enter/Space 选择任务，并用上/下方向键及 Home/End 在可见任务间移动。通过 VoiceOver 检查任务操作、状态和 Inspector 进度；再启用 macOS“减少动态效果”，确认过渡和不确定进度动画停止。

   On the native macOS Desktop build, verify keyboard and accessibility behavior: `⌘N` opens Add Download with focus on Source URL; Tab and Shift+Tab stay inside the sheet; Escape closes it and returns focus. `⌘F` opens or focuses Downloads search, and Escape closes search and returns focus. Use Enter/Space to select a task and Up/Down/Home/End to move among visible tasks. Check task actions, state, and Inspector progress with VoiceOver, then enable macOS Reduce Motion and confirm transitions and indeterminate progress stop animating.
9. 在该原生 macOS Desktop 构建中保持应用打开，切换 macOS“浅色”和“深色”外观。检查两种模式下的侧边栏、Downloads 任务行及状态徽标、Inspector、设置卡片与输入框、Add Download Sheet 和键盘焦点环，并保存截图以供视觉比较。在“设置 → 外观”依次选择“跟随系统”、English 和“简体中文”，确认可见标签、提示、任务状态、校验消息、通知和 VoiceOver 名称即时切换；重启应用后确认语言选择保留。在 `Nexum.app/Contents/Info.plist` 中确认 `CFBundleLocalizations` 包含 `en` 和 `zh-Hans`。选择“跟随系统”时，在 macOS“语言与地区 → 应用程序”中分别将 Nexum 设为“简体中文”和 English，每次更改后重启应用并确认界面语言；验收后恢复原有的应用语言设置。确认 Server 和操作系统诊断原文不变，切换语言也不会改变任务协议值或请求。

   In that native macOS Desktop build, switch macOS Appearance between Light and Dark while the app is open. Inspect the sidebar, Downloads rows and status badges, Inspector, Settings cards and inputs, Add Download sheet, and keyboard focus rings in both modes; capture screenshots for a visual comparison. In Settings → Appearance, choose Follow system, English, and Simplified Chinese. Confirm that visible labels, tooltips, task states, validation messages, notifications, and VoiceOver names change immediately; restart the app to confirm the selected language persists. Confirm that `Nexum.app/Contents/Info.plist` lists `en` and `zh-Hans` under `CFBundleLocalizations`. With Follow system selected, use macOS Language & Region → Applications to set Nexum to Simplified Chinese and English in turn, relaunching after each change to verify the interface language; restore the original per-app language setting afterward. Verify that Server and operating-system diagnostic text stays verbatim and that changing language does not alter task protocol values or requests.
10. 验证实际产物后，人工创建版本标签和 GitHub Release；在发布说明中记录目标平台及尚未完成的集成。

    After verifying the actual artifacts, create a version tag and GitHub Release manually. Record target platforms and any incomplete integrations in the release notes.

<a id="local-release-build-evidence"></a>
<a id="本地-release-构建证据"></a>

### 本地 release 构建证据 / Local release-build evidence

2026 年 10 月 9 日，本机 macOS release 构建生成了 `target/release/bundle/macos/Nexum.app`、`target/release/nexum-server` 和 `target/release/nexum-cli`。使用固定的 Tauri CLI 2.11.5 构建 Desktop 也已通过。App 的 `Info.plist` 在 `CFBundleLocalizations` 下包含 `en` 和 `zh-Hans`。显式添加本机临时签名后，App 通过 `codesign --verify --deep --strict`；`spctl --assess --type execute` 仍拒绝它。分发签名、公证和 Gatekeeper 放行仍未验收。

On October 9, 2026, local macOS release builds produced `target/release/bundle/macos/Nexum.app`, `target/release/nexum-server`, and `target/release/nexum-cli`. The Desktop build with the pinned Tauri CLI 2.11.5 also completed. The app bundle's `Info.plist` contains `en` and `zh-Hans` under `CFBundleLocalizations`. After an explicit local ad-hoc signature, the app passed `codesign --verify --deep --strict`; `spctl --assess --type execute` rejected it. Distribution signing, notarization, and Gatekeeper acceptance remain unverified.

此前主检出目录的 release App 已显示已完成的 1 MB HTTP 下载，并验证了“跟随系统”下的 macOS 应用专属 English 覆盖：重启后，界面及任务、进度辅助功能名称切换为英文；移除覆盖并重启后恢复简体中文。该语言检查期间，应用的 `settings.json` 哈希未变化。此前隔离 worktree 的检查显示了已完成的已知和未知大小任务，确认测试通知可打开关联任务，并在启用“减弱动态效果”检查添加下载 Sheet 后恢复系统偏好。那些测试任务、文件和通知均已在检查后移除。

Earlier release-app checks from the main checkout displayed a completed 1 MB HTTP download and verified the macOS per-app English override with Follow system selected: UI and accessible task/progress names changed after relaunch, and removing the override restored Simplified Chinese. The app's `settings.json` hash was unchanged during that language check. Earlier isolated-worktree checks displayed completed known-size and unknown-size tasks, confirmed that a test notification opened its related task, and restored system preferences after checking the Add Download sheet with Reduce Motion enabled. Those test tasks, files, and notifications were removed after inspection.

<a id="october-10-release-candidate-native-qa"></a>
<a id="10-月-10-日-release-候选产物原生验收"></a>

#### 10 月 10 日 release 候选产物：原生验收 / October 10 release candidate: native QA

2026 年 10 月 10 日，以源码提交 `1df5eab8411081e0177037029025f6e2e81fdfcc` 使用固定 Tauri CLI 重新构建 release App，添加本机临时签名后通过 `codesign --verify --deep --strict`。[release 截图摘要](assets/native-macos/release-2026-10-10/release-capture-summary.json)记录二进制及前端哈希、截图时间、像素尺寸和图像哈希，用于识别下列检查所用的候选产物。分发签名与公证仍是独立的发布要求。

On October 10, 2026, the release app at source commit `1df5eab8411081e0177037029025f6e2e81fdfcc` was rebuilt with the pinned Tauri CLI, given a local ad-hoc signature, and passed `codesign --verify --deep --strict`. The [release capture summary](assets/native-macos/release-2026-10-10/release-capture-summary.json) records the binary and frontend hashes, capture timestamps, pixel dimensions, and image hashes. This identifies the candidate used for the following checks; distribution signing and notarization remain separate release requirements.

- **键盘**：`⌘N` 打开添加下载并聚焦来源 URL；Tab 和 Shift+Tab 可双向移动，并在 Sheet 边界循环。Escape 关闭 Sheet 并恢复焦点。`⌘F` 打开下载搜索并聚焦输入框，Escape 关闭搜索并恢复焦点。上/下方向键及 Home/End 可移动任务选择。恢复原 Server 连接后，Tab/Shift+Tab 可聚焦任务行；Space 和 Return 分别选中聚焦的任务，并让 Inspector 跟随，未更改任务数据。

  **Keyboard:** `⌘N` opened Add Download with Source URL focused; Tab and Shift+Tab moved in both directions and wrapped at the sheet boundaries. Escape closed the sheet and restored focus. `⌘F` opened Downloads search with its input focused, and Escape closed search and restored focus. Up/Down/Home/End moved task selection. After restoring the original Server connection, Tab/Shift+Tab focused task rows; Space and Return each selected the focused task and updated Inspector without changing task data.
- **任务和通知**：隔离本地 Server 提供了一个已完成的 65,536 字节已知大小任务，以及一个已完成的 90,112 字节、`total_bytes=null` 的任务。两个任务行的进度条均满格；未知大小任务的 Inspector 在原生辅助功能树中显示 100%。打开通知页后未读状态清除；点击暂停通知会选中关联任务。原生截图显示通知卡片使用内容区可用宽度。

  **Tasks and notifications:** An isolated local Server supplied a completed 65,536-byte known-size task and a completed 90,112-byte task with `total_bytes=null`. Both rows had full progress bars; the unknown-size task's Inspector exposed 100% in the native accessibility tree. Opening Notifications cleared its unread state. Clicking a pause notification selected the related task. Native screenshots show notification cards using the available content width.
- **视觉证据**：四组浅色/深色配对覆盖下载列表及 Inspector、设置、来源 URL 已聚焦的添加下载、通知，尺寸均为 2400 × 1602 像素。单独的深色截图记录系统半屏更窄窗口，尺寸为 2058 × 2458 像素。本轮 CUA 截图未测量 point 边界，窄窗口截图也不是同几何尺寸的明暗配对。

  **Visual evidence:** Four Light/Dark pairs cover Downloads with Inspector, Settings, Add Download with Source URL focused, and Notifications at 2400 × 1602 pixels. A separate Dark capture records the system's half-screen narrower window at 2058 × 2458 pixels. Point bounds were not measured for these CUA captures, and the narrower capture is not a matching-geometry pair.
- **动态效果采样**：关闭“减弱动态效果”时，未知大小任务在间隔 33.623 秒的两帧中均为 Paused；开启时，任务在间隔 68.773 秒的两帧中仍为 Downloading。每组的列表及 Inspector 进度轨道像素均一致。这只确认采样时刻的像素相同，不能证明两帧之间持续没有动态效果。[Desktop CSS](../apps/desktop/src/App.css)只为活跃的不确定进度设置动画，并在 `prefers-reduced-motion: reduce` 下关闭该动画；这项源码检查补充了原生采样证据。

  **Motion sampling:** With Reduce Motion off, the unknown-size task was Paused in two frames 33.623 seconds apart. With Reduce Motion on, it remained Downloading in two frames 68.773 seconds apart. The list and Inspector progress-track pixels were identical within each pair. These observations establish equality at the sampled times, not continuous absence of motion between frames. The [Desktop CSS](../apps/desktop/src/App.css) applies animation only to active indeterminate progress and disables it under `prefers-reduced-motion: reduce`; this source check complements the sampled native evidence.
- **恢复与剩余检查**：Server 设置已恢复为 `127.0.0.1:39100`，刷新间隔为 5 秒，语言为 `system`，并从设置文件确认。浅色外观和原窗口尺寸已恢复，原已知文件任务已选中，搜索已关闭，Inspector 保持可见。“减弱动态效果”和“旁白”恢复为关闭，旁白字幕偏好保持原值。工具无法采集旁白音频，两次尝试访问其原生字幕窗口均超时，尚未确认实际朗读内容。M0 仍待该朗读检查。

  **Restoration and remaining checks:** The Server setting was restored to `127.0.0.1:39100`, refresh interval to 5 seconds, and language to `system`, confirmed from the settings file. Light appearance and the previous window size were restored; the original known-file task was selected, search was closed, and Inspector remained visible. Reduce Motion and VoiceOver were restored to off, with the VoiceOver caption preference unchanged. The tools cannot capture VoiceOver audio, and two attempts to access its native caption window timed out; actual spoken output remains unconfirmed. M0 remains open for that speech check.
- **隔离 fixture 清理**：三个 QA 任务均成功移除，隔离任务列表为空。只停止了本轮独立的 39112 端口 Server 和 39113 端口 HTTP fixture；两个端口均已释放，其临时数据/下载目录已删除。原 39100 端口 Server 保持运行，清理前后两个原任务的状态、字节数和错误字段均一致，原已知文件下载仍保留。

  **Isolated fixture cleanup:** All three QA tasks were removed successfully and the isolated task list was empty. Only this run's separate Server on port 39112 and HTTP fixture on port 39113 were stopped; both ports were released and their temporary data/download directories were deleted. The original Server on port 39100 remained running. Its two original tasks had unchanged states, byte counts, and error fields across cleanup, and the original known-file download remained present.

<a id="managed-server-native-qa"></a>
<a id="托管-server-原生验收"></a>

#### 托管 Server 原生验收 / Managed Server native QA

2026 年 10 月 11 日，Desktop 托管 Server 切片构建为原生 release App，包含 `aarch64-apple-darwin` Server，两者版本均为 `0.1.0`，使用本机临时签名。App 与嵌套 Server 均通过严格签名检查；打包检查验证可执行权限、架构、版本和 SHA-256。[托管截图摘要](assets/native-macos/managed-2026-10-11/managed-capture-summary.json)通过源码文件及产物哈希识别基线 `4acbb162384dbf12bc6019b66ea4def86991ba13` 上的实现，并区分生命周期候选产物与修复快捷键依赖后重新构建的最终产物。

On October 11, 2026, the Desktop-managed Server slice was built as a native release App with a bundled `aarch64-apple-darwin` Server, local ad-hoc signatures, and matching `0.1.0` versions. The App and nested Server passed strict signature verification; the bundle checker verified executable permissions, architecture, version and SHA-256. The [managed capture summary](assets/native-macos/managed-2026-10-11/managed-capture-summary.json) identifies the implementation over baseline `4acbb162384dbf12bc6019b66ea4def86991ba13` using source-file and artifact hashes. It distinguishes the lifecycle candidate from the final rebuild after a shortcut dependency fix.

- **下载**：原生添加下载 Sheet 探测 `https://codeload.github.com/liveait/omlx/zip/refs/heads/main`，正确建议 `omlx-main.zip`。系统下载目录已有较早的部分文件和 sidecar，后端因此分配 `omlx-main (1).zip`。完整文件为 52,830,371 字节，ZIP 全部条目通过 CRC 校验。持久化任务为 Completed，字节数与文件一致，`total_bytes=null`；任务行及 Inspector 都暴露 100%。完成任务和文件保留供查看，原有部分文件及 sidecar 的哈希未变化。

  **Download:** The native Add Download sheet probed `https://codeload.github.com/liveait/omlx/zip/refs/heads/main` and suggested `omlx-main.zip`. The system Downloads directory already contained an older partial and sidecar, so the backend allocated `omlx-main (1).zip`. The completed file contains 52,830,371 bytes; every ZIP entry passed CRC verification. The persisted task is Completed with the same byte count and `total_bytes=null`; both task row and Inspector expose 100%. The completed task and file are retained for inspection, and the pre-existing partial and sidecar hashes are unchanged.
- **生命周期**：关闭窗口后 App 及拥有的 Server 继续运行，下载继续；退出停止两者，重开恢复完成任务。确认实际子进程的可执行文件与父进程关系后，终止该子进程，0.374 秒内出现替代进程；App 持续运行并恢复完整任务快照。这只检查一次意外退出，不代表已原生验收重启预算耗尽。

  **Lifecycle:** Closing the window kept the App and its owned Server alive while the transfer continued. Quit stopped both; relaunch restored the completed task. After verifying the actual child executable and parent relationship, terminating that child produced a replacement in 0.374 seconds; the App remained running and restored the full task snapshot. This checks one unexpected exit, not exhaustion of the restart budget.
- **外部模式**：切换到隔离的独立 Server 后，界面用其空任务列表替换托管快照，并停止 App 拥有的子进程；外部地址与 Keychain 控件显示。独立 Server 在 App 退出／重开以及切回托管后均保持运行。切回后托管完成任务恢复，清理时只停止独立 fixture。

  **External mode:** Switching to an isolated independently started Server replaced the Managed snapshot with its empty task list and stopped the owned child. The external address and Keychain controls appeared. That independent Server survived App Quit/relaunch and the switch back to Managed. The completed Managed task returned after switching back; only the separate fixture was stopped during cleanup.
- **默认目录及最终重建**：原生目录选择器选中临时文件夹，保存后正确持久化。该检查发现 `⌘N` 闭包读取旧设置，现已让快捷键和目录重置 effect 跟踪当前目录及本机／远程模式。前端测试及 TypeScript/Vite 构建通过，随后重建 release App 并通过签名／打包检查。最终 App 保存目录后首次 `⌘N` 即使用所选目录，重置后首次 `⌘N` 使用系统下载目录；重开也恢复完成任务及 100% 进度。

  **Default folder and final rebuild:** A native folder picker selected a temporary folder, and saving persisted it. This check exposed a stale `⌘N` closure; the shortcut and directory-reset effects now track the current folder and local/remote mode. Frontend tests and TypeScript/Vite build passed, followed by a new release App build and signature/bundle checks. In that final App, the first `⌘N` after saving used the selected folder, and the first `⌘N` after resetting used system Downloads. Relaunch also restored the completed task with 100% progress.
- **检查与恢复**：Rust 格式、workspace check、276 项 workspace 测试及禁止警告的 Clippy 均通过。Desktop 库有 29 项测试，其中 12 项覆盖托管生命周期／资源；binary 有 8 项测试，前端有 13 项。最终设置为托管，外部地址 `127.0.0.1:39100`、刷新 5 秒、语言 `system`，默认下载目录无自定义值。外部 fixture 目录已清理、端口已释放；App 停留在下载页面并显示 Inspector。

  **Checks and restoration:** Rust formatting, workspace check, 276 workspace tests and Clippy with warnings denied passed. The Desktop library has 29 tests, including 12 managed lifecycle/resource tests; its binary has 8 tests, and the frontend has 13. Final settings are Managed, external address `127.0.0.1:39100`, refresh 5 seconds, language `system`, and no custom default folder. The external fixture directory and port were released; the App is left on Downloads with Inspector visible.
- **边界**：本机临时签名不代表分发签名、公证或 Gatekeeper 放行。M0 的 VoiceOver 实际朗读仍未确认；此原生产物尚不包含下文的完成对账后续变更；全新用户／升级最终验收仍待完成。

  **Scope:** These local signatures do not establish distribution signing, notarization or Gatekeeper acceptance. M0 actual VoiceOver speech remains unconfirmed. This native artifact predates the completion-reconciliation follow-up below; final clean-user/upgrade acceptance remains open.

| 原生界面状态<br>Native state | 截图<br>Capture |
| --- | --- |
| 已连接的托管设置<br>Connected Managed settings | [查看](assets/native-macos/managed-2026-10-11/settings-managed.png)<br>[View](assets/native-macos/managed-2026-10-11/settings-managed.png) |
| 外部地址及 Keychain 控件<br>External address and Keychain controls | [查看](assets/native-macos/managed-2026-10-11/settings-external.png)<br>[View](assets/native-macos/managed-2026-10-11/settings-external.png) |
| 最终 App 的 codeload 完成任务与 Inspector<br>Completed codeload task and Inspector in the final App | [查看](assets/native-macos/managed-2026-10-11/download-completed.png)<br>[View](assets/native-macos/managed-2026-10-11/download-completed.png) |

三张图片均为浅色、简体中文，尺寸为 2400 × 1602 像素。设置截图拍摄于快捷键最终修复前；完成任务截图使用最终 App。下载图片中的两处本机路径已替换为明确标注脱敏的 `~/Downloads` 路径。未测量窗口 point 边界，这些截图不能作为新一轮明暗配对或 VoiceOver 朗读证据。

All three images are 2400 × 1602 pixels in Light appearance and Simplified Chinese. Settings captures precede the final shortcut fix; the completed-task capture uses the final App. Two local paths in that download image were replaced with annotated `~/Downloads` paths. Window bounds in points were not measured, and these captures are not new Light/Dark pairs or VoiceOver speech evidence.

<a id="http-completion-reconciliation-backend-evidence"></a>
<a id="http-完成对账后端证据"></a>

#### HTTP 完成对账：后端证据 / HTTP completion reconciliation: backend evidence

10 月 11 日的 [ADR 0007](decisions/0007-http-completion-reconciliation.md) 后续切片增加私有完成凭证和一次最终进度／Completed 持久化。本轮证据来自独立 engine／Core fixture 与真实 Server 子进程，未重启既有原生 App，也未修改其任务数据库和下载文件。

The October 11 follow-up under [ADR 0007](decisions/0007-http-completion-reconciliation.md) adds private completion receipts and one persisted final-progress/Completed update. This evidence uses independent engine/Core fixtures and real Server child processes, without restarting the existing native App or modifying its task database and downloads.

- **恢复**：本地 HTTP fixture 包括无 validator 且未知长度响应，关闭 HTTP listener 后仍可凭证恢复完成；分别检查发布前暂存文件和已发布目标。SQLite trigger 拒绝 Completed，另一个场景同时拒绝两个终态；终止／重启子进程后恢复相同完整字节及持久化状态。

  **Recovery:** Local HTTP fixtures include unknown-length responses without validators. Receipt-backed recovery completes after the HTTP listener has closed. Pre-publication staging and already-published files are checked separately. SQLite triggers reject `Completed` and, in another case, both terminal saves; terminating/restarting the child recovers the same complete bytes and durable state.
- **保护与生命周期**：覆盖内容相同但身份不同、摘要变化、符号链接／FIFO／超大／损坏记录、完成持久化后的 hard-link 残留、被替换暂存文件、删除清理错误、继续派发队列和任务 ID 复用。全量校验在 worker 中配合暂停／取消；启动清理只读取有界元数据和小型 sidecar。

  **Protection and lifecycle:** Tests cover different identities with identical bytes, changed digests, symlink/FIFO/oversized/corrupt records, hard-link residue after durable completion, replaced staging files, removal cleanup errors, continued queue dispatch, and task ID reuse. Full-file verification runs in the worker and obeys pause/cancel; startup cleanup reads only bounded metadata and small sidecars.
- **检查**：engine 有 39 项测试，其中新增 16 项凭证场景；Core 有 26 项。Server persistence 有 47 项进程测试，其中 11 项完成对账场景；`cargo fmt --all -- --check`、`cargo check --locked --workspace --all-targets`、全部 305 项 workspace 测试及 `cargo clippy --locked --workspace --all-targets -- -D warnings` 均通过。首次 macOS 执行遇到既有托管管道捕获超时；单独 EOF、串行与再次默认并发托管测试，以及最终默认并发完整 workspace 测试通过，未放宽进程期限。

  **Checks:** The engine has 39 tests, including 16 new receipt cases; Core has 26 tests. Server persistence has 47 process tests, including 11 completion cases. `cargo fmt --all -- --check`, `cargo check --locked --workspace --all-targets`, all 305 workspace tests, and `cargo clippy --locked --workspace --all-targets -- -D warnings` passed. An initial macOS run hit an existing managed pipe-capture timeout; the isolated EOF case, serial and repeated default-concurrency managed suites, and final full default-concurrency workspace run passed. No process deadline was relaxed.
- **边界**：这些是后端进程测试，不代表最终原生全新用户／升级验收或 VoiceOver 朗读证据。此前记录的原生 App 尚不包含本次后续变更。Windows 文件身份已实现但未在本机执行；当前 CI 检查 Linux Rust 和 macOS Desktop。硬件掉电保障依赖平台／文件系统同步语义。

  **Scope:** These are backend process tests, not final native clean-user/upgrade acceptance or VoiceOver speech evidence. The previously recorded native App predates this follow-up. Windows file identity is implemented but has not been executed locally; current CI validates Linux Rust and macOS Desktop. Power-loss durability depends on platform/filesystem synchronization.

#### 10 月 31 日恢复就绪：后端验证 / October 31 recovery readiness: backend verification

以 `cf88455` 为基线的恢复就绪切片已实现有界启动检查及 Ready 后可控对账。完整本地 Rust 门槛通过（410 项，0 失败／忽略，含 Server unit、managed、persistence）；验证器等待期间真实 managed 循环仍响应 RPC，生产 Server fixture 可离线恢复，并保留 SQLite 拒绝完成保存后的证明。Ready 不表示所有任务已到终态，客户端与验收脚本必须等待目标终态。完整覆盖见[开发计划 M1](DEVELOPMENT_PLAN.md#m1)和 [ADR 0007](decisions/0007-http-completion-reconciliation.md)。这不更新 10 月 10／11 日原生产物的验收身份。该后端验证当时未覆盖原生大文件恢复；后续源码 `85715c3` 的隔离 64GiB 受控恢复、完整哈希、暂停／恢复和重开证据见 [PR #71](https://github.com/liveait/Nexum/pull/71)，其中保留清理前二进制 QA 数据库副本缺失的证据边界。最终签名候选、VoiceOver、全新 OS 用户和升级仍待验收；PR 审查／CI、正式签名公证及发布另行核对。

The recovery-readiness slice from `cf88455` implements bounded startup checks and controllable reconciliation after Ready. Complete local Rust gates pass (410 tests, zero failures/ignored, including Server unit, managed and persistence). The real managed loop responds to RPC while verification waits; production Server fixtures recover offline and retain proofs after SQLite rejects completion. Ready does not mean every task is terminal; clients/acceptance scripts must wait for the desired terminal state. See [M1](DEVELOPMENT_PLAN.md#m1) and [ADR 0007](decisions/0007-http-completion-reconciliation.md) for coverage. This does not change the identity/acceptance of October 10/11 native artifacts. Native large-file recovery was not covered at this backend-check stage. [PR #71](https://github.com/liveait/Nexum/pull/71) records the later isolated 64GiB controlled recovery, full-file hash, pause/resume and relaunch evidence at source `85715c3`, retaining the missing pre-cleanup binary QA database-copy boundary. The final signed candidate, VoiceOver, a clean OS user and upgrade acceptance remain open. Verify PR review/CI, distribution signing/notarization and publishing separately.

<a id="november-2-native-interruption-qa"></a>

#### 11 月 2 日非空任务中断恢复：原生验收 / November 2 nonempty-task interruption recovery: native QA

固定源码 `4038834f7460e9966e33b3d17a2a2a45535cc44a` 的 macOS arm64 release App 使用私有名称 `Nexum Interruption QA`、ID `com.nexum.qa.interruption`、实际版本 `0.1.0` 和隔离数据／下载目录。QA ZIP 为 `Nexum-Interruption-QA-4038834f7460-macos-arm64.zip`，9,471,836 字节，SHA256 `8fccb92f90e10acc14949b7a59c75daeed9dfb2a4869e4e583e8a349200459d7`。构建、ad-hoc 签名、deep/strict 验签、包内 Server 校验和 ZIP CRC 通过；没有启动生产 ID 的 App 或发布安装包。

The macOS arm64 release App at fixed source `4038834f7460e9966e33b3d17a2a2a45535cc44a` uses private name `Nexum Interruption QA`, ID `com.nexum.qa.interruption`, actual version `0.1.0`, and isolated data/download directories. Its QA ZIP is `Nexum-Interruption-QA-4038834f7460-macos-arm64.zip`, 9,471,836 bytes, SHA256 `8fccb92f90e10acc14949b7a59c75daeed9dfb2a4869e4e583e8a349200459d7`. Build, ad-hoc signing, deep/strict signature verification, bundled-Server verification and ZIP CRC passed. The production-ID App was not launched and no installer was published.

通过真实 App 创建并控制四个各 64 MiB 的非空 HTTP 任务。每项只有初次 GET 200 和一次恢复 GET 206；恢复的 `Range` 精确匹配旧进程退出后的部分文件长度，`If-Range` 匹配强 ETag。四个最终文件的完整 SHA256 均与源文件一致；原生界面显示 100%，SQLite 同任务终态为 `completed`、67,108,864/67,108,864 字节、speed=0、ETA/error=NULL。

Four nonempty 64 MiB HTTP tasks were created and controlled through the real App. Each has one initial GET 200 and one recovery GET 206; recovery `Range` matches the partial length after the old process exited, and `If-Range` matches the strong ETag. All four final full-file SHA256 digests match their sources. Native UI shows 100%; each corresponding SQLite terminal snapshot is `completed`, 67,108,864/67,108,864 bytes, speed=0, ETA/error=NULL.

| 中断场景<br>Interruption | 已验证续传偏移（字节）<br>Verified resume offset (bytes) |
| --- | ---: |
| 下载中 SIGKILL App，旧 owned Server 随 EOF 退出<br>SIGKILL downloading App; old owned Server exits on EOF | 2,490,368 |
| 暂停后 SIGKILL App，重开后自动排队／续传<br>SIGKILL paused App; automatic queue/resume on relaunch | 589,824 |
| 下载中 SIGKILL owned Server，同 App 自动启动新 Server<br>SIGKILL downloading owned Server; same App starts a new Server | 1,572,864 |
| 暂停后 SIGKILL owned Server，同 App 自动恢复任务<br>SIGKILL paused owned Server; same App recovers the task | 720,896 |

三次暂停观察窗口分别为 16、11、13 秒，部分文件长度／前缀 SHA256 和暂停状态保持稳定。额外取消任务同进程恢复不增加 GET；原生移除后任务从 SQLite 消失，Engine 部分文件与 sidecar 清除，没有发布最终文件。移除一个已完成记录保留其正确文件；再次重开只有其余三个 Completed 记录，没有额外请求或任务复活。25 份 SQLite backup API 副本均通过完整性检查；无关 sentinel 未变化，结束后 QA App、owned Server 与 fixture 均已停止。

Three paused observation windows lasted 16, 11 and 13 seconds, with stable partial lengths/prefix SHA256 and paused states. Resuming the additional cancellation task in the same process adds no GET. Native removal deletes its SQLite record and Engine partial/sidecar without publishing a final file. Removing one completed record preserves its correct file; relaunch shows the remaining three Completed records without additional requests or resurrected tasks. All 25 SQLite backup-API copies pass integrity checks. The unrelated sentinel is unchanged; the QA App, owned Server and fixture are stopped afterward.

[验收摘要与产物文件哈希](assets/native-macos/interruption-2026-11-02/acceptance-summary.json)、[实际 HTTP 日志](assets/native-macos/interruption-2026-11-02/origin.jsonl)、[App 重开续传截图](assets/native-macos/interruption-2026-11-02/03-app-downloading-resumed.png)、[暂停 Server 崩溃后截图](assets/native-macos/interruption-2026-11-02/17-server-paused-restarted.png)及[最终重开截图](assets/native-macos/interruption-2026-11-02/24-final-reopen.png)随仓库保存。完整私有原始证据保留于 `desktop-interruption-20261102`，摘要记录封存清单的哈希。首次审计错误地跨进程比较 monotonic 值；已改为读取记录的 UTC，保留至少 10 秒的稳定性断言及修正说明，没有修改产品行为。

The repository retains the [acceptance summary and artifact file hashes](assets/native-macos/interruption-2026-11-02/acceptance-summary.json), [actual HTTP log](assets/native-macos/interruption-2026-11-02/origin.jsonl), [App relaunch/resume capture](assets/native-macos/interruption-2026-11-02/03-app-downloading-resumed.png), [paused-Server crash/recovery capture](assets/native-macos/interruption-2026-11-02/17-server-paused-restarted.png), and [final relaunch capture](assets/native-macos/interruption-2026-11-02/24-final-reopen.png). Complete private raw evidence is preserved under `desktop-interruption-20261102`, with its sealed-manifest hash recorded in the summary. The initial audit incorrectly compared monotonic values across processes; it now uses recorded UTC, retaining an assertion of at least 10 seconds of stability and a correction record, without changing product behavior.

**保留缺口**：Desktop 的提示元数据未生成；源码中 `savePartialMetadata` 发送 snake_case 字节参数，而默认 Tauri command 要求 camelCase，错误被调用方吞掉。此标记与正常工作的 Engine 续传元数据分离，提示生成及完成清理须单独修复／原生复验。它不阻止本次证据文档交付，但不能据此接受提示功能或发布。此次仅验证进程异常退出；不覆盖断电、原生发布／SQLite 保存之间的精确崩溃窗口、异常 Range 或来源变化。干净 OS 用户、VoiceOver 实际听读、历史安装升级及 Developer ID／公证／Gatekeeper／安装包仍待完成，M0/M1/M3 未完成，M4 多连接保持禁用。

**Remaining gaps:** Desktop hint metadata was absent. Source `savePartialMetadata` sends snake_case byte arguments while the default Tauri command requires camelCase, and the caller suppresses the error. This marker is separate from working Engine resume metadata; hint creation/completion cleanup needs a separate repair and native recheck. It does not block delivering this evidence-only document, but neither accepts the hint feature nor authorizes release. This checks process crashes, not power loss, the exact native publication/SQLite-save crash window, invalid Range responses or changed sources. Clean-OS-user, actual VoiceOver listening, historical installation upgrades, Developer ID/notarization/Gatekeeper and installer acceptance remain open. M0/M1/M3 remain incomplete and M4 multi-connection routing stays disabled.

<a id="desktop-interruption-notice-retirement"></a>

#### Desktop 旧中断提示退役 / Desktop legacy interruption-notice retirement

基线 `317dbc035fb60ffe89b0d13e9d2603ef3547ec21` 的后续切片移除旧 Desktop 提示层。该横幅仅提供刷新／关闭按钮，独立标记的参数缺陷及生命周期竞态使其不能可靠表达上次会话。任务恢复采用 SQLite 和 Engine 目标旁的校验元数据，任务列表继续呈现恢复进度、暂停、失败及完成状态。退役范围包含前端横幅／状态／读写调用、三个私有 Tauri command、Rust 标记文件辅助函数和对应的单个 round-trip 单元测试。完整 Server／Engine 恢复覆盖保留在验证门槛内。

The follow-up slice based on `317dbc035fb60ffe89b0d13e9d2603ef3547ec21` retires the legacy Desktop notice layer. The banner only offered refresh/dismiss actions; its separate marker argument defect and lifecycle races prevented reliable previous-session reporting. Task recovery uses SQLite and validated Engine metadata beside the destination, while the task list presents recovery progress, pause, failure and completion. Retirement covers frontend banner/state/file calls, three private Tauri commands, Rust marker-file helpers and their single round-trip unit test. Full Server/Engine recovery coverage remains in the verification gates.

2026-11-04 的原生复验固定源码 `7174afcde66c4665f1451a94b2ed889fcc59bf4e`、组合基线 `539ed170730c06a403f84e94a19a2435ba7b130f`。候选为 macOS arm64 release `Nexum Recovery QA`、私有 ID `com.nexum.qa.hint-retirement`、实际版本 `0.1.0`，ZIP 为 9,463,416 字节，SHA256 为 `1bff546bcc17beb7d8c527299dd669f61a8ff93e6b04fab6cfa7fc0d305b962f`。ad-hoc 严格验签、bundled Server 检查及 ZIP CRC 通过。完整 Rust 门槛通过，workspace 430 项，含 Server unit／managed／persistence 39／11／57，另执行 managed 11 项；Desktop frozen install、build 及 34 项测试通过。固定 SHA 源码、产物和原生证据独立审查均无可行动 P0／P1／P2。

Native revalidation on 2026-11-04 binds source `7174afcde66c4665f1451a94b2ed889fcc59bf4e` to combined baseline `539ed170730c06a403f84e94a19a2435ba7b130f`. The candidate is macOS arm64 release `Nexum Recovery QA`, private ID `com.nexum.qa.hint-retirement`, actual version `0.1.0`. Its ZIP is 9,463,416 bytes with SHA256 `1bff546bcc17beb7d8c527299dd669f61a8ff93e6b04fab6cfa7fc0d305b962f`. Ad-hoc strict signature verification, bundled-Server checks and ZIP CRC pass. Complete Rust gates pass with 430 workspace tests, including Server unit/managed/persistence 39/11/57, plus 11 separate managed tests. Desktop frozen install, build and all 34 tests pass. Independent fixed-SHA source, artifact and native-evidence reviews have no actionable P0/P1/P2 finding.

四个 64 MiB 任务分别在下载中／暂停后强退 App 或 owned Server，续传偏移为 7,405,568、2,752,512、1,245,184 和 196,608 字节，每项恢复请求的 Range／If-Range、最终 SHA256、整文件进度及 SQLite Completed 均正确。三段暂停观测均超过 11 秒且字节稳定，同进程恢复复用响应。取消后无任务行或 Engine 部分文件，移除已完成记录保留正确文件；本地／远程使用相同任务 ID 仍保持上下文隔离，离线重开只显示剩余三条 Completed。28 份数据库副本完整，六个历史 Desktop `.<task_id>.nexum.part.json` 文件及无关 sentinel 字节未变，最终 App、owned Server 和两个 fixture 均已停止。

Four 64 MiB tasks exercise App or owned-Server crashes while downloading or paused, resuming at 7,405,568, 2,752,512, 1,245,184 and 196,608 bytes. Each resumed Range/If-Range, final SHA256, whole-file progress and SQLite Completed state matches. Three paused observations exceed 11 seconds with stable bytes, and same-process resume reuses the response. Cancellation removes the task row and Engine partial files; completed-record removal preserves the correct file. Local/Remote contexts remain isolated with matching task IDs, and offline reopen shows only the three remaining Completed records. All 28 database backups pass integrity checks, six legacy Desktop `.<task_id>.nexum.part.json` files and the unrelated sentinel retain their bytes, and the App, owned Server and both fixtures are stopped afterward.

两项 Server 中断使用约 0.095／0.140 秒的 App SIGSTOP 观测屏障，采集旧 Server 退出后的稳定部分长度，再 SIGCONT 同一 App 验证自动监督重启。初次远程下拉选项由用户协助选择。移除记录后的 24 号数据库副本稍后在远程模式中采集；早期后台／过渡截图原样保留，完成进度采用前台稳定截图 20b 及离线重开截图 28 核对。截图实际为 JPEG，12 份早期文件已更正后缀且字节／哈希未变。自然运行时的 Server 崩溃并发时序、刷新时延及瞬态绘制原因继续保留为独立检查范围。

The two Server-crash cases use App SIGSTOP observation barriers of approximately 0.095/0.140 seconds to capture stable partial lengths after the old Server exits, followed by SIGCONT of the same App to verify automatic supervision. The user assisted the initial Remote dropdown choice. Post-removal database backup 24 was captured later in Remote mode. Original background/transition frames are retained, with completed progress checked in settled foreground frame 20b and offline-reopen frame 28. Captures contain JPEG data; twelve early suffixes were corrected with identical bytes/hashes. Natural-running Server-crash concurrency, refresh latency and transient rendering causes retain separate verification scopes.

仓库保存[验收摘要及文件哈希](assets/native-macos/hint-retirement-2026-11-04/acceptance-summary.json)、[实际 HTTP 日志](assets/native-macos/hint-retirement-2026-11-04/origin.jsonl)、[前台完成进度](assets/native-macos/hint-retirement-2026-11-04/20b-foreground-completed-progress.jpg)、[远程隔离视图](assets/native-macos/hint-retirement-2026-11-04/25-external-context.jpg)和[离线重开截图](assets/native-macos/hint-retirement-2026-11-04/28-offline-reopen.jpg)。完整私有原始证据、数据库和 QA ZIP 保留于 `desktop-hints-20261104/followup-main-539ed170`，摘要记录其封存清单哈希。源码 `4038834` 的历史记录继续保留。当前接受该候选的提示层退役及受控 HTTP 原生回归，M0／M1／M3 的剩余门槛沿用上节记录。

The repository retains the [acceptance summary and file hashes](assets/native-macos/hint-retirement-2026-11-04/acceptance-summary.json), [actual HTTP log](assets/native-macos/hint-retirement-2026-11-04/origin.jsonl), [foreground completed progress](assets/native-macos/hint-retirement-2026-11-04/20b-foreground-completed-progress.jpg), [Remote isolation view](assets/native-macos/hint-retirement-2026-11-04/25-external-context.jpg), and [offline-reopen capture](assets/native-macos/hint-retirement-2026-11-04/28-offline-reopen.jpg). Complete private raw evidence, databases and the QA ZIP remain under `desktop-hints-20261104/followup-main-539ed170`, with the sealed-manifest hash recorded in the summary. Historical records at source `4038834` remain preserved. Acceptance covers this candidate's notice-layer retirement and controlled HTTP native regression, with remaining M0/M1/M3 gates recorded above.

<a id="managed-tls-identity-native-qa"></a>

#### 11 月 11 日托管 TLS 身份原生验证 / November 11 managed TLS identity native QA

源码 `88bac20552da116683ad1bc1a99ea0c7d7216e15` 的 `Nexum TLS QA` 0.1.0 arm64 `.app` 通过本机临时签名、嵌套 Server 哈希及包校验。候选 ZIP SHA256 为 `3a875ca4191367ef5be29a74459374af63215c67e47dbd5ca8295a438ec96551`。使用独立 App 标识符、预置 QA 设置和私有数据／下载目录，实际 UI 完成两个 1 MiB HTTP 文件，均为 100%／Completed，文件 SHA256 均为 `fbbab289f7f94b25736c58be46a994c441fd02552cc6022352e3d86d2fab7c83`。

The `Nexum TLS QA` 0.1.0 arm64 `.app` from source `88bac20552da116683ad1bc1a99ea0c7d7216e15` passes local ad-hoc signing, nested Server hashing and bundle verification. Its candidate ZIP SHA256 is `3a875ca4191367ef5be29a74459374af63215c67e47dbd5ca8295a438ec96551`. Using a separate App identifier, seeded QA settings and private data/download directories, the actual UI completes two 1 MiB HTTP files at 100%/Completed. Both files have SHA256 `fbbab289f7f94b25736c58be46a994c441fd02552cc6022352e3d86d2fab7c83`.

异常终止该 QA 拥有的 Server 后，管理者自动启动新 PID，TLS 1.3 证书换代，界面重新连接并完成第二个任务。真实外部 Server 前的私有代理确认 `task.list`／`events.subscribe` 无托管凭据，远程列表为空，本地→远程→本地恢复原有两项任务。退出回收托管子进程，外部 fixture 继续运行；重开显示原 Completed 状态，来源日志无额外 GET。表单因 fixture 未实现 HEAD，各有一次 `Range bytes=0-0` 元数据探测和一次正文 GET，验收脚本已据实际调用链修正最初的请求计数断言，原失败保留。

After abnormal termination of the owned QA Server, supervision starts a new PID with a rotated TLS 1.3 certificate. The UI reconnects and completes the second task. A private proxy before a real external Server confirms `task.list`/`events.subscribe` carry no managed credential. The external list is empty, and Local → External → Local restores both original tasks. Quit reclaims the managed child while the external fixture stays alive. Relaunch shows the original Completed states without additional origin GETs. Because the fixture does not implement HEAD, each Add Sheet makes one `Range bytes=0-0` metadata probe and one body GET. The acceptance script corrects its initial request-count assertion against that actual call path, preserving the original failure.

完整构建、哈希、SQLite、来源／代理日志和原生观察记录保留于私有 `managed-tls-identity-20261111` 证据目录。[PR #88](https://github.com/liveait/Nexum/pull/88) 绑定后续仅测试／文档变更、最终候选、固定 SHA 审查和最新 CI。此记录验证托管身份及受控 HTTP 回归，预置 QA 设置的检查不覆盖全新 OS 用户。首发协议、实际 VoiceOver 朗读、真实安装升级、Developer ID 签名和公证继续按现有门槛验收。

The private `managed-tls-identity-20261111` evidence directory retains builds, hashes, SQLite, origin/proxy logs and native observations. [PR #88](https://github.com/liveait/Nexum/pull/88) binds subsequent test/documentation changes, the final candidate, fixed-SHA review and latest CI. This record verifies managed identity and controlled HTTP regression with seeded QA settings. Clean-OS-user checks, first-release protocols, actual VoiceOver listening, real installation/upgrades, Developer ID signing and notarization retain their existing acceptance gates.

<a id="native-process-isolation-native-qa"></a>

#### 11 月 13 日原生进程隔离验证 / November 13 native process isolation QA

源码 `fa61edaef66d1a2c664c323208691d14c78919eb` 的 `Nexum Launch QA` 0.1.0 arm64 `.app` 在 macOS 27.2.1 上通过临时签名、随包 Server 哈希及包校验。ZIP SHA256 为 `56eee1aa551ed7f568a3da8730b3426387c55acd72fd2431826c9f161e51404a`。使用独立 App 标识符、预置 QA 设置和私有数据／下载目录，实际 About 的官网、源码、文档按钮均在系统浏览器打开正确固定地址。

The `Nexum Launch QA` 0.1.0 arm64 `.app` from source `fa61edaef66d1a2c664c323208691d14c78919eb` passes ad-hoc signing, bundled Server hashing and bundle verification on macOS 27.2.1. Its ZIP SHA256 is `56eee1aa551ed7f568a3da8730b3426387c55acd72fd2431826c9f161e51404a`. With a separate App identifier, seeded QA settings and private data/download directories, the actual About website, source and documentation buttons open the correct fixed addresses in the system browser.

实际 UI 下载 1 MiB 文件并显示已完成／100%，SQLite 保存 `completed`、完整字节数、零速率及空 ETA／错误。文件 SHA256 为 `fbbab289f7f94b25736c58be46a994c441fd02552cc6022352e3d86d2fab7c83`。强制终止 App 后，随包 Server 本次在约 35 毫秒内收到 EOF 并退出。异常退出后重开、正常退出后重开均恢复同一完成任务，来源请求总数保持不变。表单按既有逻辑执行 HEAD、缺少 Content-Disposition 后的 `Range bytes=0-0` 探测及单次整文件 GET。验收脚本最初的状态大小写与 GET 总数假设已按存储编码和实际调用链修正，保留原失败及精确请求断言。

The actual UI downloads a 1 MiB file and shows completed/100 percent. SQLite stores `completed`, complete byte counts, zero speed and absent ETA/error. The file SHA256 is `fbbab289f7f94b25736c58be46a994c441fd02552cc6022352e3d86d2fab7c83`. After App SIGKILL, the bundled Server observes EOF and exits in about 35 milliseconds in this run. Relaunch after abnormal and normal exit restores the same completed task without increasing origin requests. Existing filename probing performs HEAD, `Range bytes=0-0` after missing Content-Disposition and one whole-file GET. The acceptance script's initial state-case and total-GET assumptions are corrected against canonical storage encoding and the actual call path, retaining failures and exact request assertions.

同一候选的随包 Server 经 Desktop 真实创建入口与长驻 About helper 并发启动。helper 枚举全部额外 FD，未持有 pipe，父进程 SIGKILL 后 Server 在 3 秒预算内退出，helper 持续响应且同数据目录可重新启动。独立审查发现原测试遗漏子端读句柄及固定扫描上限，已改为枚举全部 `/dev/fd` 并拒绝任何额外 pipe。完整 Rust 门槛通过 494 项 workspace、14 项额外 managed，Server unit／managed／persistence 为 55／14／69，前端 34 项通过。

The same candidate's bundled Server starts through the real Desktop consumer concurrently with a long-lived About helper. The helper enumerates all extra FDs and holds no pipe. After parent SIGKILL, the Server exits within the three-second budget while the helper remains responsive and the same data directory supports restart. Independent review found the original test missed child read ends and used a fixed scan limit. It now enumerates all `/dev/fd` entries and rejects any extra pipe. Complete Rust gates pass 494 workspace tests and 14 separate managed tests, with Server unit/managed/persistence at 55/14/69 and 34 frontend tests passing.

构建、进程记录、SQLite、来源日志、脚本修正及验收结果保留于私有 `native-process-pipe-isolation-20261112` 证据目录。QA App、随包 Server、HTTP fixture 及本轮浏览器标签页已结束，产物和数据保留。最终 head、固定 SHA 审查及合并前后 CI 由 [PR #89](https://github.com/liveait/Nexum/pull/89) 绑定。来源密码、FTP／BT 传输、干净 OS 用户及分发验收继续按已有计划推进。

The private `native-process-pipe-isolation-20261112` evidence directory retains builds, process records, SQLite, origin logs, script corrections and acceptance results. The QA App, bundled Server, HTTP fixture and test browser tabs are closed, with artifacts and data retained. [PR #89](https://github.com/liveait/Nexum/pull/89) binds final head, fixed-SHA review and pre/post-merge CI. Origin passwords, FTP/BT transfers, clean-OS-user checks and distribution acceptance follow the existing plan.

首次最终 head 的 Ubuntu CI 在严格 FD 断言中发现 pipe `142/145`，Rust 测试失败，macOS 打包通过。原始日志、精确 checkout 及 Rust 1.100.0／Cargo 来源保留于证据目录，两个 FD 的具体来源尚无直接记录。测试修正把已有句柄的 close-on-exec 初始化放在隔离父进程创建任何 bootstrap 管道之前，并记录原始及最终标志。受控注入一条已有管道的两个 FD 时，未初始化版本在原有严格断言处失败，初始化版本保持全部 pipe 断言并通过真实随包 Server 的退出／重启流程。最新完整门槛按 PR 最终 head 重新核对。

The first final-head Ubuntu CI finds pipe FDs `142/145` in the strict FD assertion, failing Rust tests while macOS packaging passes. The evidence directory retains raw logs, the exact checkout and pinned Rust 1.100.0/Cargo sources. The two FDs lack direct provenance records. The fixture correction initializes close-on-exec for existing handles before the isolated parent creates any bootstrap pipe, recording original/final flags. With two preexisting pipe descriptors injected, the unprepared variant fails at the existing strict assertion. The prepared variant preserves the all-pipe assertion and passes the real bundled Server's exit/restart flow. Complete latest gates are rechecked against the final PR head.

<a id="native-macos-visual-evidence"></a>
<a id="macos-原生界面截图留证"></a>

### macOS 原生界面截图留证 / Native macOS visual evidence

执行检查表第 9 项时，使用已构建并正在运行的 `Nexum.app`。配置的默认窗口尺寸为 1200 × 800 point；实际截图边界应以 JSON sidecar 为准。PNG 包含原生标题栏，并以显示器的实际像素比例保存。先在应用中打开所需的下载列表、Inspector、设置、添加下载和焦点状态，并手动把 macOS 外观切换为浅色或深色。然后在仓库根目录截图：

Use a running, built `Nexum.app` for checklist step 9. The configured default window size is 1200 × 800 points; measure the captured window's actual bounds from the JSON sidecar. The PNG includes the native title bar and uses the display's pixel scale. Open the required Downloads, Inspector, Settings, Add Download, and focused-control states in the app. Set Light or Dark in macOS Appearance yourself, then capture each state from the repository root:

```sh
mkdir -p "$PWD/../nexum-native-qa"
swift scripts/capture-native-macos-window.swift \
  --app "$PWD/target/release/bundle/macos/Nexum.app" \
  --output "$PWD/../nexum-native-qa/downloads-light.png" \
  --appearance light
```

脚本只选择该精确 App 路径和 PID 所属、标题为 `Nexum` 的一个可见 layer-0 主窗口，忽略其他标题的辅助窗口，再执行 `screencapture -x -o -l<windowid>`。窗口不存在、存在多个候选、系统外观不符或输出文件已存在时会拒绝截图；不会更改窗口、系统外观或应用设置。每张 PNG 旁边会生成 `.png.json`，记录 App 路径、PID、窗口 ID、point 尺寸、macOS 当前外观、截图时间和实际像素尺寸。对应的深色截图应使用新文件名、`--appearance dark`，并通过 `--expect-pixels WIDTHxHEIGHT` 指定浅色截图报告的像素尺寸；像素尺寸不同时脚本会拒绝截图，不会缩放图片。再比较两份 sidecar 的 point 边界和像素尺寸，检查窗口几何尺寸或显示器缩放是否变化。对每组界面状态重复截图并人工比较 PNG。终端应用可能需要“屏幕录制”权限。验收后恢复原有的 macOS 外观和临时 Nexum 设置。

The script selects one visible layer-0 primary window titled `Nexum` belonging to the exact running app bundle and PID, ignoring auxiliary windows with other titles, then calls `screencapture -x -o -l<windowid>`. It refuses missing or ambiguous windows, an appearance mismatch, and existing output files. It never changes the window, system appearance, or app settings. Each PNG has a `.png.json` sidecar with the app path, PID, window ID and bounds in points, effective macOS appearance, capture time, and actual pixel dimensions. For the matching Dark capture, use a new output name, `--appearance dark`, and `--expect-pixels WIDTHxHEIGHT` with the Light capture's reported pixel dimensions; this rejects a capture with different pixel dimensions without resizing the image. Compare both sidecars' point bounds and pixel dimensions to check for window geometry or display-scale changes. Repeat for each matching UI state and review the PNGs visually. Screen Recording permission may be needed for the terminal app. Restore the original macOS Appearance and any temporary Nexum settings after validation.

<a id="release-candidate-captures"></a>
<a id="release-候选产物截图"></a>

#### release 候选产物截图 / Release candidate captures

10 月 10 日的 release 候选产物通过 CUA 截图，应用跟随系统简体中文语言设置。下表每组浅色/深色截图的尺寸均为 2400 × 1602 像素。[release 截图摘要](assets/native-macos/release-2026-10-10/release-capture-summary.json)标明源码提交及产物哈希，描述截图状态并记录进度轨道比较。添加下载图片中的本机下载路径已明确标注脱敏；其他图片显示隔离 QA 数据。本轮截图不推测窗口的 point 边界。

The October 10 release candidate was captured through CUA while following the Simplified Chinese system language. Each Light/Dark pair below has the same 2400 × 1602-pixel dimensions. The [release capture summary](assets/native-macos/release-2026-10-10/release-capture-summary.json) identifies the source commit and artifact hashes, describes the captured states, and records progress-track comparisons. Add Download images mark the redacted local download path; the other images show isolated QA data. These captures do not infer window bounds in points.

| 界面状态<br>App state | 浅色<br>Light | 深色<br>Dark |
| --- | --- | --- |
| 下载列表、未知大小已完成任务及 Inspector<br>Downloads, completed unknown-size task, and Inspector | [查看](assets/native-macos/release-2026-10-10/downloads-light.png)<br>[View](assets/native-macos/release-2026-10-10/downloads-light.png) | [查看](assets/native-macos/release-2026-10-10/downloads-dark.png)<br>[View](assets/native-macos/release-2026-10-10/downloads-dark.png) |
| 设置首页<br>Settings overview | [查看](assets/native-macos/release-2026-10-10/settings-light.png)<br>[View](assets/native-macos/release-2026-10-10/settings-light.png) | [查看](assets/native-macos/release-2026-10-10/settings-dark.png)<br>[View](assets/native-macos/release-2026-10-10/settings-dark.png) |
| 添加下载，来源 URL 已聚焦<br>Add Download with Source URL focused | [查看](assets/native-macos/release-2026-10-10/add-download-light.png)<br>[View](assets/native-macos/release-2026-10-10/add-download-light.png) | [查看](assets/native-macos/release-2026-10-10/add-download-dark.png)<br>[View](assets/native-macos/release-2026-10-10/add-download-dark.png) |
| 通知<br>Notifications | [查看](assets/native-macos/release-2026-10-10/notifications-light.png)<br>[View](assets/native-macos/release-2026-10-10/notifications-light.png) | [查看](assets/native-macos/release-2026-10-10/notifications-dark.png)<br>[View](assets/native-macos/release-2026-10-10/notifications-dark.png) |

[更窄的深色窗口](assets/native-macos/release-2026-10-10/downloads-narrow-dark.png)尺寸为 2058 × 2458 像素，显示已暂停的未知大小任务及 Inspector，与同尺寸明暗配对分别留证。动态效果采样保存为[暂停帧 C](assets/native-macos/release-2026-10-10/paused-c.png)、[暂停帧 D](assets/native-macos/release-2026-10-10/paused-d.png)、[减弱动态效果帧 C](assets/native-macos/release-2026-10-10/reduced-motion-c.png)、[减弱动态效果帧 D](assets/native-macos/release-2026-10-10/reduced-motion-d.png)。摘要记录间隔和比较的像素区域；这些静态图片不能作为连续动画记录或旁白实际朗读证据。

The [narrower Dark window](assets/native-macos/release-2026-10-10/downloads-narrow-dark.png) is 2058 × 2458 pixels and shows the paused unknown-size task with Inspector visible; it is separate from the matching Light/Dark pairs. Progress sampling is retained as [Paused frame C](assets/native-macos/release-2026-10-10/paused-c.png), [Paused frame D](assets/native-macos/release-2026-10-10/paused-d.png), [Reduce Motion frame C](assets/native-macos/release-2026-10-10/reduced-motion-c.png), and [Reduce Motion frame D](assets/native-macos/release-2026-10-10/reduced-motion-d.png). The summary records elapsed times and the compared pixel regions; these still images are not a continuous animation recording or VoiceOver speech evidence.

<a id="earlier-debug-captures"></a>
<a id="较早的-debug-截图"></a>

#### 较早的 debug 截图 / Earlier debug captures

以下原生 debug App 截图拍摄于 2026 年 10 月 8–9 日，应用跟随 macOS 的简体中文语言设置。截图时，脚本报告各组浅色与深色截图的窗口边界均为 1200 × 801 point，图像尺寸均为 2400 × 1602 像素。[脱敏 debug 截图摘要](assets/native-macos/capture-summary.json)保留尺寸与图像哈希，不包含本机路径或 PID。

The following native debug-bundle captures were taken on October 8–9, 2026, with the app following a Simplified Chinese macOS language setting. During capture, the script reported the same 1200 × 801-point window bounds and 2400 × 1602-pixel image dimensions for each pair. The [sanitized debug capture summary](assets/native-macos/capture-summary.json) records the dimensions and image hashes without local paths or PIDs.

| 界面状态<br>App state | 浅色<br>Light | 深色<br>Dark |
| --- | --- | --- |
| 下载列表、已完成任务及 Inspector<br>Downloads, completed task, and Inspector | [查看](assets/native-macos/downloads-light.png)<br>[View](assets/native-macos/downloads-light.png) | [查看](assets/native-macos/downloads-dark.png)<br>[View](assets/native-macos/downloads-dark.png) |
| 设置首页<br>Settings overview | [查看](assets/native-macos/settings-light.png)<br>[View](assets/native-macos/settings-light.png) | [查看](assets/native-macos/settings-dark.png)<br>[View](assets/native-macos/settings-dark.png) |
| 添加下载，来源 URL 已聚焦<br>Add Download with Source URL focused | [查看](assets/native-macos/add-download-light.png)<br>[View](assets/native-macos/add-download-light.png) | [查看](assets/native-macos/add-download-dark.png)<br>[View](assets/native-macos/add-download-dark.png) |

2026 年 10 月 9 日，同一个原生 debug App 的应用内语言也完成即时切换：[英文外观页](assets/native-macos/appearance-english-light.png)与[简体中文外观页](assets/native-macos/appearance-chinese-light.png)。英文选项在应用重启后仍然生效，设置、外观和语言的辅助功能名称也随界面切换。这些较早图片仍明确属于 debug App；release 候选产物证据和剩余原生检查见上文。

On October 9, 2026, the same native debug app also switched its in-app language immediately: [English Appearance](assets/native-macos/appearance-english-light.png) and [Simplified Chinese Appearance](assets/native-macos/appearance-chinese-light.png). The English choice survived an app restart, and the accessible Settings, Appearance, and Language names changed with the interface. These earlier images retain their debug-bundle identity. The release candidate evidence and remaining native checks are recorded above.
