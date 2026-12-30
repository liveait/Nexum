<a id="adr-0009-download-directory-confinement-and-server-managed-default"></a>
<a id="adr-0009下载目录收口与服务器受管默认目录"></a>

# ADR 0009:下载目录收口与服务器受管默认目录 / Download Directory Confinement and Server-Managed Default Directory

- 状态:设计已接受(五个待评审问题均按推荐方案解决);已随 Wave 2 实现,待独立审查与提交<br>
  Status: Accepted design (all open questions resolved per the recommended options); implemented with Wave 2, pending independent review and commit
- 日期 / Date: 2026-12-30
- 关联 / Related: [MOTRIX_REVIEW C#10](../MOTRIX_REVIEW.md)、[DEVELOPMENT_PLAN M1/M7](../DEVELOPMENT_PLAN.md)、[ADR 0006](0006-managed-macos-server.md)、[ADR 0007](0007-http-completion-reconciliation.md)、Wave 1 提交 `c5a896a`(文件名/头校验)

<a id="context"></a>
<a id="背景"></a>

## 背景 / Context

Server 目前对下载目的地的唯一约束是:末段必须是普通文件组件、父目录可 canonicalize(拒绝悬空符号链接与歧义遍历)、不得位于 `data_dir` 内、路径为合法 UTF-8(`resolve_download_path`,`apps/server/src/main.rs:1013`)。这些检查只在领取(claim)时执行;`task.create` 阶段仅做 Wave 1 加入的结构校验(长度、控制字符、bidi、首尾空白)。任何 `data_dir` 之外的绝对路径都会被接受并持久化,越权写入要到领取时才失败。

The Server's only destination constraints today are: the final component must be a normal file component, the parent must canonicalize (rejecting dangling symlinks and ambiguous traversal), the path must stay outside `data_dir`, and it must be valid UTF-8 (`resolve_download_path`, `apps/server/src/main.rs:1013`). These run at claim time only; `task.create` performs just Wave 1's structural checks (length, control characters, bidi, padding). Any absolute path outside `data_dir` is accepted and persisted, with over-broad writes failing only at claim.

三个消费者对目录的态度各不相同:

- **Desktop(托管/外部)**:按 [ADR 0006](0006-managed-macos-server.md) 第 7 条,默认保存位置是平台"下载"目录,用户可在设置中改选,每任务持久化绝对路径;App 侧做 `local_directory` 写探测与 `allocate` 碰撞分配,Server 侧无目录约束。
- **浏览器扩展**:硬编码 `/tmp/nexum-<id>`(`apps/extension/background.ts:110-112`),纯客户端约定,Server 不强制。[M7](../DEVELOPMENT_PLAN.md) 已明确「扩展不能自行拼接任意 Server 文件路径」,其工作项包含「目标目录选择或 Server 管理的默认目录」。
- **CLI**:用户自有绝对路径,同样无 Server 侧约束。

The three consumers differ: Desktop follows ADR 0006 §7 (platform Downloads default, user-selectable, per-task absolute paths, client-side write probe and collision allocation, no Server-side directory constraint); the browser extension hardcodes `/tmp/nexum-<id>` as a purely client-side convention that the Server does not enforce — [M7](../DEVELOPMENT_PLAN.md) already states the extension must not construct arbitrary server-side file paths and lists "destination selection or a server-managed default directory" as M7 work; the CLI passes user-owned absolute paths, likewise unconstrained.

Motrix 2.6.1/2.7.1 提供了成熟口径([MOTRIX_REVIEW C#10](../MOTRIX_REVIEW.md)):未配置允许目录时警告并把下载收口到默认保存目录;显式空列表全关;配对路径只接受单文件名并在启动前校验。产品尚未发布,无存量任务迁移负担(M1 已确认)。

Motrix 2.6.1/2.7.1 offers a proven pattern ([MOTRIX_REVIEW C#10](../MOTRIX_REVIEW.md)): when no allowed directory is configured, warn and confine downloads to the default save directory; an explicit empty list closes everything; paired paths accept only a single validated filename. The product is unreleased, so there is no legacy-task migration burden (M1 confirms this).

<a id="decision"></a>
<a id="决策"></a>

## 决策 / Decision

1. **允许目录为 Server 侧配置,不接受客户端声明。** 新增配置键 `allowed_save_dirs`(配置文件)与环境变量 `NEXUM_ALLOWED_SAVE_DIRS`(平台路径列表分隔符,macOS 为 `:`)。配置文件键存在时以配置文件为准;环境变量未设置视为「未配置」,设置为空字符串视为「显式全关」。启动时每个条目必须存在且为目录,否则 Server 拒绝启动并给出可操作的静态错误(诊断日志可含路径;RPC 错误一律不反射输入值)。<br>
   **The allowed-directory set is Server-side configuration; clients cannot declare it.** New config key `allowed_save_dirs` (config file) and environment variable `NEXUM_ALLOWED_SAVE_DIRS` (platform path-list separator, `:` on macOS). When the config key is present it wins; an unset environment variable means "unconfigured", an empty value means "explicitly closed". At startup every entry must exist and be a directory, otherwise the Server refuses to start with an actionable static error (diagnostic logs may name paths; RPC errors never reflect input values).

2. **生效语义对齐 Motrix 2.7.1。** 未配置(无配置键且无环境变量)→ 启动警告,下载收口到受管默认下载目录(第 3 条);显式空 → 拒绝一切 `data_dir` 之外的创建与领取(全关);非空 → 仅允许列表内的目录。`data_dir` 排除独立于允许列表,始终生效。包含判定在 canonicalize 之后用 `starts_with` 对允许目录执行;现有父目录 canonicalize 循环已拒绝符号链接遍历,领取时复检作为纵深防御。<br>
   **Effective semantics follow Motrix 2.7.1.** Unconfigured (neither key nor variable) → startup warning and confinement to the managed default download directory (item 3); explicitly empty → every create and claim outside `data_dir` is refused (fully closed); non-empty → only listed directories. The `data_dir` exclusion is independent and always applies. Containment is decided with `starts_with` against canonicalized allow directories; the existing canonicalize loop already rejects symlink traversal, and claim-time re-checking provides defense in depth.

3. **受管默认下载目录。** 新增配置键 `download_dir` / 环境变量 `NEXUM_DOWNLOAD_DIR`;缺省为 `$HOME/Downloads`(macOS;Windows/NAS 属 M8 范围,届时换平台 API)。启动时缺失或不可写 → 大声警告,且任何需要默认目录的创建被拒绝并给出可操作的静态 RPC 错误;绝不静默退回 `data_dir` 或临时目录(ADR 0006 原则)。<br>
   **A managed default download directory.** New config key `download_dir` / environment variable `NEXUM_DOWNLOAD_DIR`; defaults to `$HOME/Downloads` (macOS; Windows/NAS belong to M8 and will use platform APIs). Missing or unwritable at startup → a loud warning, and every create needing the default is refused with an actionable static RPC error; never a silent fallback to `data_dir` or a temporary directory (ADR 0006 principle).

4. **`task.create` 目的地语义扩展(增量,不升协议版本)。** 目的地仍可为绝对路径(现有行为,追加允许列表约束);新增:目的地可为裸文件名(单个普通组件、无父段)——Server 在受管默认目录内解析,套用 Wave 1 文件名规则,并按 ADR 0007 的不覆盖原则做无碰撞唯一命名(如 `name (1).ext`)。旧客户端行为不变,故不做协议版本变更;`TaskView.destination` 返回解析后的绝对路径。<br>
   **`task.create` destination semantics extend additively, with no protocol version bump.** The destination may still be an absolute path (existing behavior, now allow-list constrained); additionally it may be a bare filename (one normal component, no parent) — the Server resolves it inside the managed default directory, applies Wave 1 filename rules, and allocates a collision-free unique name per ADR 0007's no-clobber principle (e.g. `name (1).ext`). Old clients are unaffected, so no protocol version change; `TaskView.destination` reports the resolved absolute path.

5. **执行点:create 时校验 + claim 时复检;恢复不重验。** `task.create` 立即执行允许列表/默认目录/文件名解析并以静态错误拒绝(不再把越权目的地持久化到领取时才失败);worker 领取时经扩展后的 `resolve_download_path` 复检。启动恢复对已持久化任务不重验允许列表(它们是在启动时配置下合法创建的);管理员跨重启收紧配置后,受影响任务在领取时以静态错误失败、保持可检查,绝不自动删除。<br>
   **Enforcement: validate at create, re-check at claim; recovery does not re-validate.** `task.create` immediately applies the allow-list/default/filename rules and refuses with static errors, so over-broad destinations are never persisted until claim; the worker re-checks through the extended `resolve_download_path` at claim. Startup recovery does not re-validate persisted tasks against the allow list (they were lawfully created under the startup configuration); if an admin tightens configuration across restarts, affected tasks fail at claim with static errors, remain inspectable, and are never auto-deleted.

6. **消费者接线。**
   - **Desktop(托管)**:App 在托管启动时把其解析后的下载目录(设置默认 = 平台下载目录,ADR 0006 §7)注入 `allowed_save_dirs` 与 `download_dir`;用户在设置中改选下载目录 → 以新配置重启托管 Server(重启/恢复基础设施已存在,活动传输按 ADR 0004 续传)。每任务目的地仍由 Desktop 分配绝对路径。
   - **Desktop(外部)**:用户填写的远端目录字符串照旧提交绝对路径;不在远端 Server 允许列表内时由 Server 拒绝,UI 呈现静态错误。客户端校验只是 UX,不是边界。
   - **浏览器扩展**:停止硬编码 `/tmp/nexum-<id>`,改为提交裸文件名(URL 推导的建议名,客户端文件名校验保留为 UX);目录选择权归 Server(受管默认目录),满足 M7「不得自行拼接任意 Server 文件路径」的路径层面要求。M7 的配对/凭据部分仍为独立工作。
   - **CLI**:绝对路径行为不变,受 Server 配置约束。<br>
   **Consumer wiring.** Desktop (managed): the App injects its resolved download directory (settings default = platform Downloads, ADR 0006 §7) as `allowed_save_dirs` and `download_dir` at managed startup; changing the folder in Settings restarts the managed Server with the new configuration (restart/recovery infrastructure exists; active transfers resume per ADR 0004). Per-task destinations remain Desktop-allocated absolute paths. Desktop (external): the user-typed remote folder keeps submitting absolute paths; the remote Server refuses anything outside its allow list and the UI surfaces the static error — client-side checks are UX, not the boundary. Browser extension: stop hardcoding `/tmp/nexum-<id>` and submit a bare filename (the URL-derived suggestion, with client-side filename validation kept as UX); directory choice becomes Server-owned (managed default), satisfying M7's "must not construct arbitrary server-side file paths" at the path level. M7's pairing/credential work remains separate. CLI: absolute-path behavior unchanged, now constrained by Server configuration.

7. **类型化传输(FTP)同一约束。** `task.create_transfer` 的目的地写入走同一 claim 时解析,必须同样受允许列表约束;实现切片以测试验证 FTP 输出路径经过相同检查,如路径构造不同则在彼处套用同一规则。Windows 盘符、UNC、NAS 挂载不在本决策范围(M8)。<br>
   **Typed transfers (FTP) share the confinement.** `task.create_transfer` destinations write through the same claim-time resolution and must be equally allow-list constrained; the implementation slice verifies with tests that FTP output paths pass the same checks, applying the rule wherever path construction differs. Windows drive letters, UNC paths and NAS mounts are out of scope (M8).

<a id="rationale"></a>
<a id="原因"></a>

## 原因 / Rationale

- 目录边界必须是 Server 强制而非客户端约定:M7 的威胁模型里,桥接客户端(扩展、任何能访问本地端口的进程)不可信;现状 `/tmp` 约定与「任意绝对路径」都满足不了 M7 验收。
- 未配置 → 默认目录 + 警告、显式空 → 全关,是 Motrix 2.7.1 已验证的行为,且与 ADR 0006「不静默退回」原则一致。
- 裸文件名扩展是增量协议变更:旧客户端不受影响,扩展获得「Server 管理的默认目录」(M7 工作项原文),Desktop 保持其目录选择 UX。
- 启动期 fail-fast 让配置错误在部署时暴露,而不是在第一次下载时;运行期变更允许列表会引入需要鉴权的管理面,收益不抵复杂度(留作后续可能项)。

- The directory boundary must be Server-enforced, not a client convention: in M7's threat model the bridge clients (the extension, any process reaching the local port) are untrusted; today's `/tmp` convention and "any absolute path" both fail M7 acceptance.
- Unconfigured → default plus warning, and explicit empty → closed, is Motrix 2.7.1's verified behavior and matches ADR 0006's no-silent-fallback principle.
- The bare-filename extension is an additive protocol change: old clients are unaffected, the extension gets a "server-managed default directory" (M7 work item verbatim), and Desktop keeps its folder-choice UX.
- Startup fail-fast surfaces configuration mistakes at deployment instead of at first download; a runtime-mutable allow list would need an authenticated admin surface whose benefit does not justify the complexity (left as possible future work).

<a id="consequences"></a>
<a id="影响"></a>

## 影响 / Consequences

- 外部 Server 运维者必须配置允许目录/默认目录,否则下载收口或全关;RUNBOOK/开发文档需补充配置说明。
- Desktop 改选下载目录触发托管 Server 重启,期间活动传输短暂中断并按 ADR 0004 恢复。
- 扩展下载不再产生 `/tmp/nexum-*` 残留,统一落入受管默认目录;碰撞命名逻辑需要在 Server 侧新增(与 Desktop `allocate` 口径一致的不覆盖语义)。
- `TaskView.destination` 对裸文件名创建返回解析后的绝对路径,Desktop/扩展 UI 无需改动即可显示真实位置。
- 测试面:persistence 套件新增(列表外拒绝、列表内通过、符号链接逃逸拒绝、显式空全关、未配置默认收口、裸文件名解析与碰撞、FTP 同约束)、扩展经真实 Server 端到端、Desktop 托管验收(改目录→重启→下载落新目录)。
- 不在范围:M7 配对/凭据、Windows/NAS(M8)、运行期动态允许列表、插件钩子(M9)。

- External Server operators must configure an allow list/default directory or downloads stay confined or fully closed; RUNBOOK/developer docs gain the configuration section.
- Changing the Desktop download folder restarts the managed Server; active transfers briefly interrupt and resume per ADR 0004.
- Extension downloads no longer leave `/tmp/nexum-*` residue and land in the managed default directory; collision naming must be added Server-side (no-clobber semantics matching Desktop `allocate`).
- `TaskView.destination` reports the resolved absolute path for bare-filename creates, so Desktop/extension UIs show the real location without changes.
- Test surface: new persistence-suite cases (outside-list refusal, inside-list pass, symlink-escape refusal, explicit-empty closure, unconfigured default confinement, bare-filename resolution and collision, FTP under the same rule), extension end-to-end through a real Server, and Desktop managed acceptance (change folder → restart → download lands in the new folder).
- Out of scope: M7 pairing/credentials, Windows/NAS (M8), a runtime-mutable allow list, plugin hooks (M9).

<a id="alternatives"></a>
<a id="被考虑的替代方案"></a>

## 被考虑的替代方案 / Alternatives Considered

- **维持客户端约定(现状)**:不满足 M7,任何桥接客户端可写任意路径。/ Keeping client-side conventions (status quo) fails M7: any bridge client can write anywhere.
- **按客户端身份分允许列表(配对后按来源目录授权)**:需要先有 M7 配对/凭据基础设施;目录收口不应等待它,且身份模型未定。/ Per-client-identity allow lists (grant directories per paired origin) require M7 pairing/credential infrastructure first; confinement should not wait for it, and the identity model is unsettled.
- **cwd 相对路径或每连接沙箱(chroot 式)**:协议与引擎改动大;`starts_with` 包含判定以低得多的复杂度达成同一目标。/ cwd-relative paths or per-connection sandboxes (chroot-style) demand large protocol and engine changes; `starts_with` containment achieves the goal at far lower complexity.
- **只有受管默认目录、无允许列表**:破坏 ADR 0006 §7 的用户目录选择与每任务目的地。/ A managed default directory alone, without an allow list, breaks ADR 0006 §7 user folder choice and per-task destinations.
- **运行期鉴权 RPC 修改允许列表**:扩大管理面;启动期配置 + 重启更简单、可审计。/ An authenticated runtime RPC to mutate the allow list widens the admin surface; startup configuration plus restart is simpler and auditable.

<a id="open-questions"></a>
<a id="待评审问题"></a>

## 待评审问题(已解决)/ Open Questions (Resolved)

五项均按推荐方案接受(2026-12-30):

1. 优先级与空字符串语义:配置文件键存在时以配置键为准;环境变量未设置 = 未配置(收口到受管默认目录),设置为空字符串 = 显式全关。/ Precedence and empty-string semantics: the config key wins when present; an unset environment variable means unconfigured (confined to the managed default directory) and an empty value means explicitly closed.
2. Desktop 改选下载目录 → 托管 Server 重启,作为 v1 行为;动态 RPC 留作后续可能项。/ Changing the Desktop download folder restarts the managed Server as v1 behavior; a dynamic RPC stays possible future work.
3. 扩展碰撞命名:Server 侧自动加 ` (n)` 后缀,与 Desktop `allocate` 口径一致的不覆盖语义,不直接拒绝。/ Extension collisions: the Server allocates a ` (n)` suffix with Desktop-parity no-clobber semantics instead of refusing.
4. 允许列表条目无效时启动 fail-fast,给出可操作的静态诊断;不采用警告并跳过。/ Invalid allow-list entries fail startup fast with an actionable diagnostic; warn-and-skip rejected.
5. 裸文件名本期仅开放给 `task.create`;FTP(`task.create_transfer`)保持绝对路径,但经同一 claim 时解析共享收口检查。/ Bare filenames open only to `task.create` this round; FTP (`task.create_transfer`) keeps absolute paths but shares the confinement through the same claim-time resolution.