# RFC 0004：FTP 凭据、传输与恢复 / FTP credentials, transfer and recovery
- 状态：提案；固定依赖与协议实现仍须分别验证。日期：2026-11-07；基线：`503a3e79d89b8937b1373fc668209ec9fca43bef`（PR #84）。
  Status: proposed; pinned dependencies and protocol implementation require separate verification. Date: 2026-11-07; baseline: `503a3e79d89b8937b1373fc668209ec9fca43bef` (PR #84).

## 目标与实际基线 / Goal and actual baseline

首发必须支持匿名及用户名／密码 FTP 单文件下载，并通过 CLI 和原生 Desktop 的创建、排队、进度、暂停／恢复、取消、重启恢复与完整性检查。F0 已由 Registry 工厂进入既有 HTTP session；`ResolveKind` 仍没有 FTP，Desktop 两层来源校验与 Server 传输派发仍限 HTTP(S)，但 Server 的旧 `task.create → Core::create_task` 已接受 Magnet／Local 并保存原始 source，没有对应传输引擎。`ResumableEngine` 没有可用实现。本 RFC 是后续实施契约，不是 FTP 已支持的声明。

The first release must support anonymous and username/password FTP file downloads through CLI and native Desktop creation, queueing, progress, pause/resume, cancellation, restart recovery and integrity checks. F0 routes existing HTTP sessions through Registry factories. `ResolveKind` still lacks FTP. Both Desktop validation layers and Server transfer dispatch remain HTTP(S)-only, but legacy Server `task.create → Core::create_task` already accepts Magnet/Local and stores raw source without a transfer engine. `ResumableEngine` has no usable implementation. This RFC specifies future implementation rather than declaring FTP support.

保留 [RFC 0003](0003-registry-transfer-sessions.md) 的同步 Adapter 兼容、锁外启动、启动失败收尾与取消不重试，以及 [ADR 0003](../decisions/0003-http-transfer-controls.md)、[0004](../decisions/0004-cross-restart-http-resume.md)、[0007](../decisions/0007-http-completion-reconciliation.md) 的槽位、文件保护、控制、完成凭证和原子最终进度／Completed。不得只把 FTP 字符串送入 HTTP helper。

Preserve RFC 0003's synchronous-adapter compatibility, startup outside the lock, failed-start cleanup and cancellation without retry, plus ADRs 0003/0004/0007 for slots, file protection, controls, receipts and atomic final progress/Completed. FTP strings must not simply enter HTTP helpers.

## 首发范围与依赖 / First-release scope and dependency

采用 TYPE I、单控制连接及最多一条被动数据连接。首发要求普通 FTP；显式 TLS 作为独立能力实施／验收，输入设置为 `plain` 或 `required_explicit_tls`，后者必须在认证前执行 AUTH TLS 并保护数据通道，失败不得降级。未实现的模式立即拒绝。`ftps://` 的隐式 TLS 不自动映射为显式 TLS。目录浏览、递归、上传、主动模式、SFTP 和 FTP 多连接不属于本 RFC。

Use TYPE I, one control connection and at most one passive data connection. Plain FTP is required for the first release. Implement and validate explicit TLS as a separate capability selected by `plain` or `required_explicit_tls`; the latter requires AUTH TLS before authentication and a protected data channel, without downgrade on failure. Reject unavailable modes immediately. Do not silently interpret implicit `ftps://` as explicit TLS. Directory browsing, recursion, uploads, active mode, SFTP and FTP multi-connection are outside this RFC.

显式 TLS 必须按原始来源主机名校验控制与数据两通道的证书链／主机名，不把被动连接的 peer IP 当作新的 TLS 身份。AUTH TLS 后成功完成 `PBSZ 0` 和 `PROT P` 再接收文件数据；拒绝 `PROT C`、`CCC`、跳过验证和任何明文降级。fixture 验证控制证书不受信／错主机名时不发送密码，数据 TLS 失败时不接收明文数据或发布文件；不能声称后者会撤回此前已向通过验证的控制端发送的认证。[RFC 4217](https://www.rfc-editor.org/rfc/rfc4217.html)

For explicit TLS, validate certificate chains/hostnames on both channels against the original source hostname, not the passive peer IP as a new TLS identity. After AUTH TLS, require successful `PBSZ 0` and `PROT P` before file data. Reject `PROT C`, `CCC`, verification bypass and downgrade. Fixtures verify no password is sent on control certificate/hostname failure and no plaintext data is accepted/published on data-TLS failure; the latter cannot retract authentication already sent to a verified control endpoint. [RFC 4217](https://www.rfc-editor.org/rfc/rfc4217.html)

候选固定为 `suppaftp = 12.2.1`（上游提交 `18e0a88b0047dcffbf778c59ed5900b7e19251db`），关闭默认特性，先验证 `tokio-rustls-ring`。上游 workspace 声明 Rust 1.88；项目当前说明为 1.85+，依赖实施包必须明确调整／验证最低工具链，不能用新 stable 编译证明 1.85 兼容。依赖须进入锁文件并检查传递许可证、平台构建和 TLS provider。libcurl 是备选，新增 C/TLS 打包成本应单独比较。[固定清单](https://github.com/veeso/suppaftp/blob/18e0a88b0047dcffbf778c59ed5900b7e19251db/Cargo.toml) · [特性](https://github.com/veeso/suppaftp/blob/18e0a88b0047dcffbf778c59ed5900b7e19251db/crates/suppaftp/Cargo.toml)

Pin candidate `suppaftp = 12.2.1` (upstream commit `18e0a88b0047dcffbf778c59ed5900b7e19251db`), disable defaults and first verify `tokio-rustls-ring`. Its workspace declares Rust 1.88, while this project documents 1.85+. The dependency slice must explicitly update/test the minimum toolchain; compilation on a newer stable does not prove 1.85 compatibility. Lock dependencies and check transitive licenses, platform builds and TLS providers. Compare libcurl separately if needed, including C/TLS packaging costs. [Pinned manifest](https://github.com/veeso/suppaftp/blob/18e0a88b0047dcffbf778c59ed5900b7e19251db/Cargo.toml)

该版本 Tokio 控制实现会 trace 完整命令；认证库的日志不得泄漏 USER／PASS。`no-log` 映射到全局 `log/max_level_off`，不能未经评估静默关闭全仓日志。依赖实施须选择可审查的脱敏修复或不可被运行配置重开的日志隔离，并在最高日志级别以哨兵密码检查 stdout、stderr、Debug 和错误。未通过前不接收产品密码。[控制源码](https://github.com/veeso/suppaftp/blob/18e0a88b0047dcffbf778c59ed5900b7e19251db/crates/suppaftp/src/async_ftp/tokio_ftp/control.rs)

The candidate's Tokio control implementation traces rendered commands. Library logging must not expose USER/PASS. `no-log` enables global `log/max_level_off`, so assess application-wide effects before choosing it. The dependency slice must adopt reviewed redaction or logging isolation that runtime configuration cannot reopen, with sentinel-password checks at maximum verbosity across stdout, stderr, Debug and errors. Product passwords remain unavailable until this passes. [Control source](https://github.com/veeso/suppaftp/blob/18e0a88b0047dcffbf778c59ed5900b7e19251db/crates/suppaftp/src/async_ftp/tokio_ftp/control.rs)

## 来源与凭据契约 / Source and credential contract

普通 FTP 允许用户名和密码登录。提交凭据前，CLI 在标准错误中提示，下载时 Nexum Server 会以明文向 FTP 源站发送用户名和密码。Desktop 接入 FTP 后，在提交按钮旁展示相同含义的本地化提示。提示不含用户名、密码或来源 URL。客户端通过已验证的 TLS 连接将凭据提交给 Nexum Server。

Plain FTP permits username/password login. Before submitting credentials, the CLI warns on stderr that Nexum Server will send the username and password to the FTP origin unencrypted during download. The Desktop FTP form will show the same localized warning beside its submit button. The warning omits the username, password and source URL. Clients submit credentials to Nexum Server over verified TLS.

### 旧来源入口保护切片 / Legacy source boundary slice

本切片基线为 `c1bd721d828349e31b395056085ed41656db69d9`。旧 `task.create` 共用参数预检，检查 id、source、destination 的字符串参数，并按 Resolver 的两端空白与 ASCII 大小写规则只接受 HTTP／HTTPS scheme。Server 在清理完成凭证之前预检，通用 dispatcher 使用同一校验。非 HTTP 请求在任务持久化及事件产生前返回固定错误，非 HTTP 通知在相同边界被拒绝并保持无响应。

This slice starts from `c1bd721d828349e31b395056085ed41656db69d9`. Legacy `task.create` shares parameter validation for string id/source/destination values and permits HTTP/HTTPS schemes using the Resolver's trim and ASCII-case rules. The Server validates before completion-receipt cleanup, and the generic dispatcher uses the same check. Non-HTTP requests return fixed errors before task persistence or event creation. Non-HTTP notifications are rejected at the same boundary and produce no response.

历史非 HTTP 任务的 get／list 通过 TaskView 输出固定来源占位文字，已有错误转换为显式重新导入提示。SQLite 保存原记录，公开状态、进度和目标字段继续提供实际任务信息。真实 Server 回归覆盖拒绝时保留完成 sidecar、通知、TLS RPC／HTTPS、历史记录重启及并行 HTTP 下载。此包先落实凭据接入所需的旧来源边界，后续 F1 接入版本化类型入口及 Keychain／SQLite pending 协调。

TaskView get/list responses use a fixed source placeholder for historical non-HTTP tasks and convert existing errors into explicit reimport guidance. SQLite retains the original records, while public state/progress/destination fields describe the actual tasks. Real Server regressions cover preserved completion sidecars on rejection, notifications, TLS RPC/HTTPS, historical-record restarts and concurrent HTTP downloads. This package establishes the legacy-source boundary for credential ingestion. Subsequent F1 work adds the versioned typed entry and Keychain/SQLite pending coordination.

完整门槛中两项既有 managed 用例通过 Magnet 占位任务验证鉴权／事件和 EOF 保存。按新的入口约定，改用未排队的 HTTP 任务，保留全部鉴权、事件、退出预算、锁释放及重开比对，并增加来源和 Created 状态断言。新增回归单独覆盖旧非 HTTP 请求的拒绝与历史记录保留。

Two existing managed tests used Magnet placeholders to verify authentication/events and EOF persistence. Under the new ingestion contract they use unqueued HTTP tasks, retaining authentication, event, exit-budget, lock-release and relaunch comparisons while adding source/Created-state assertions. New regressions separately cover rejection of legacy non-HTTP requests and retention of historical records.

Persistence 用例按同一约定迁移。历史状态恢复和不支持来源保持排队的用例从私有 SQLite 预置旧 Magnet 记录，经过真实 Server 启动与恢复。鉴权和清理用例使用有效 HTTP 来源，HTTP 桥接的排队检查改为受控响应的 Downloading → Completed 并核对文件字节，CORS 与认证断言继续执行。完整 72 项 persistence 测试通过，原先 6 项旧占位输入失败的日志保留。

Persistence fixtures follow the same contract. Historical-state recovery and inert unsupported-source tests seed legacy Magnet records in private SQLite and exercise real Server startup/recovery. Authentication/cleanup fixtures use valid HTTP sources. The HTTP bridge queue check follows a controlled response through Downloading → Completed and verifies file bytes, retaining CORS/authentication assertions. All 72 persistence tests pass, with logs retained for the six former placeholder-input failures.

新增能力协商及版本化 `task.create_transfer`，与 BT 共用显式类型化入口；旧 `task.create`、TaskView 和 HTTP 调用保留。旧 Server 对新方法返回 method-not-found，客户端不得退回会忽略新参数的旧创建方法。FTP 输入包含 `source_url`、安全模式、`path_mode` 和匿名／凭据输入；URL userinfo 在客户端入口拆出，Server 再次校验，持久来源只保留无 userinfo 的规范 URL。仅接受有效 UTF-8 路径，按 URL 组件解码一次并拒绝 CR、LF、NUL 及编码的分隔符。剥去 URL 语法的首个 `/` 后，默认 `login_relative`，`absolute` 则加回根 `/`；二者分别把 `ftp://host/pub/a.bin` 解释为 `pub/a.bin` 和 `/pub/a.bin`。将 path_mode 绑定恢复记录，拒绝旧 `%2F` 绝对路径缩写并提示使用显式模式，不猜测编码或本地路径。

Add capability negotiation and versioned `task.create_transfer`, sharing an explicit typed entry with BT while retaining legacy `task.create`, TaskView and HTTP calls. Old Servers return method-not-found; clients must not fall back to an old method that ignores new arguments. FTP input includes `source_url`, security, `path_mode` and anonymous/credential input. Split userinfo at client ingestion and validate again on the Server; persist a canonical URL without userinfo. Require valid UTF-8, decode URL components once and reject CR/LF/NUL and encoded separators. Strip the URL's first syntax `/`: default `login_relative` maps `ftp://host/pub/a.bin` to `pub/a.bin`, while `absolute` prepends `/` to produce `/pub/a.bin`. Bind path_mode in recovery and reject legacy `%2F` absolute-path shorthand with guidance to use explicit mode, without guessing encodings or local paths.

来源密码属于拥有任务的 Server，与 Desktop 的 RPC 凭据服务完全隔离。macOS 首发使用 Server 可调用的 Keychain provider，服务名独立，account 绑定随机 Server 数据实例 ID、origin、随机 credential ID 和 revision。SQLite 只保存不含密码的引用；密码字段只写，不进入任务、事件、TaskView、恢复／完成凭证、日志或 Debug。CLI 使用隐藏输入或 stdin，不提供密码命令行参数。提交密码只允许验证了 Server 身份且加密的 TLS；托管模式通过拥有的启动管道绑定临时 TLS 证书 pin、端点及进程 generation，在同一 TLS 连接验证通过后才发送密码，不在旧明文入口传密码。

The task-owning Server owns origin passwords separately from Desktop RPC credentials. On macOS, use a separate Keychain service scoped by random Server-data-instance ID, origin, random credential ID and revision. SQLite stores secret-free references. Passwords are write-only and excluded from tasks, events, TaskView, recovery/completion records, logs and Debug. CLI uses hidden input or stdin rather than password arguments. Submit passwords only over encrypted TLS with verified Server identity. Managed mode binds an ephemeral TLS certificate pin, endpoint and process generation through the owned bootstrap pipe, verifies that TLS connection, then sends the password; never use the legacy plaintext entry for passwords.

仅固定回环端口／PID／generation 并发送 Bearer 只能认证客户端，不能排除子进程退出后的端口替代 listener。F1 须先定义兼容的托管 bootstrap／TLS pin 协商，再允许来源密码；旧 HTTP 客户端和旧托管协议可保留，但不声明新认证 FTP 能力。外部 Server 使用已验证证书链／主机名的 TLS；测试用替代 listener、证书换代／错误 pin、断连重连和模式切换证明密码未发往替代端。

Pinning a loopback port/PID/generation and sending a bearer authenticates only the client, without excluding a replacement listener after child exit. F1 must define compatible managed-bootstrap/TLS-pin negotiation before accepting origin passwords. Retain old HTTP clients/managed protocol without advertising new authenticated FTP capability. External Servers use TLS with validated chains/hostnames. Test replacement listeners, certificate rotation/wrong pins, reconnects and mode switches to prove passwords are not sent to substitutes.

`server.capabilities.ftp.durable_credentials` 仅在当前 RPC 连接已完成 TLS 握手且 Server 提供 macOS Keychain 持久化时返回 true。旧托管 v1 及独立 Server 的明文 TCP／HTTP 连接仍声明匿名 FTP 元数据创建和种子检查能力。

`server.capabilities.ftp.durable_credentials` is true only after the current RPC connection completes a TLS handshake and the Server provides macOS Keychain persistence. Legacy managed v1 and standalone plaintext TCP/HTTP still advertise anonymous FTP metadata creation and torrent inspection.

任务引用 `credential_id + revision`；更新密码使旧恢复绑定失效并重新验证来源。缺少、锁定、拒绝访问或删除的凭据报告可操作错误，不匿名重试、不使用其他 Server 的密码。其他平台 provider 未交付前仍可运行现有 HTTP 功能，但不声明支持持久化的认证 FTP；测试的内存 provider 不能充当产品持久化实现。

Tasks bind `credential_id + revision`. Updating a secret invalidates the old recovery binding and requires source revalidation. Missing, locked, denied or removed credentials yield actionable errors without anonymous retries or credentials from another Server. Existing HTTP remains available on other platforms; persistent authenticated FTP requires a delivered provider. A test-only memory provider is not product persistence.

新 Server 保留旧 `task.create` 的 HTTP(S) 行为；在任何持久化／事件前拒绝该旧方法新增的非 HTTP 任务，并返回需使用类型化入口的错误，这是对原来不可传输占位创建的明确兼容限制。旧 Magnet／Local 记录保持不自动派发，只允许显式迁移／重新导入；旧记录的公开展示也须脱敏。新 FTP 在领取前必须具备合法 origin／安全模式绑定，新 BT 必须具备 metainfo／inspection 与文件选择绑定；不能仅因 Resolver 或 Registry 开始识别新协议就领取旧任务，不能从旧 source 自动导入密码或客户端文件路径。

The new Server retains legacy `task.create` behavior for HTTP(S). Before any persistence/events, reject new non-HTTP tasks through that legacy method with a typed-entry-required error: an explicit compatibility restriction on previously non-transferable placeholders. Existing Magnet/Local records remain inert until explicit migration/reimport, with redacted public display. Before claiming, FTP requires valid origin/security bindings and BT requires metainfo/inspection/selection bindings. New Resolver/Registry support must not auto-claim old records or import passwords/client paths from legacy source strings.

新增按任务关联的版本化 origin 记录，创建分三步：先持久化 pending 引用，再写入该引用对应的 Keychain 项，最后用一次数据库事务创建任务并激活关联。任务 ID 是幂等键；同 ID 不重复创建任务或凭据，输入不符返回冲突，不隐式覆盖密码。崩溃后 pending 项可恢复或按明确的孤儿规则清理，不能把其他任务项当作垃圾。最终数据库保存失败应补偿已创建的凭据，补偿失败保留 pending 证据。更新密码也先写新 revision 的 pending 项和 provider 项，再事务激活新关联并记录旧 revision 清理意图，不覆盖仍被旧尝试使用的项。

Add versioned task-associated origin records. Creation first persists a pending reference, then writes its Keychain item, then creates the task and activates the association in one database transaction. Task ID is the idempotency key: do not duplicate tasks/credentials; conflicting input fails without implicitly replacing passwords. Recover pending items after crashes or clean them under explicit orphan rules, never treating other task items as garbage. Compensate created credentials after final database failure and retain pending evidence if compensation fails. Updates similarly create pending/provider items for a new revision, then transactionally activate it and record cleanup intent for the old revision without overwriting an item still used by an old attempt.

删除任务先停止传输；数据库删除任务与保存 provider cleanup tombstone 必须是同一事务。tombstone 不随 task 外键级联删除，保留 Server 实例、origin、credential ID、revision 和操作 ID，清理特定 provider 项成功／已不存在后才删除。崩溃和 Keychain 清理失败在重启后继续，不能复活任务；旧 revision 也只有全部读者退出后按同一机制清理。测试覆盖每个跨 Keychain／SQLite 窗口、更新中重启、删除提交后尚未清理及重复补偿。

Stop transfers before removal, and commit task deletion plus a provider cleanup tombstone in one database transaction. The tombstone survives task foreign-key cascades and binds Server instance, origin, credential ID, revision and operation ID. Remove it only after that specific provider item is deleted/already absent. Resume cleanup after crashes/Keychain failure without resurrecting tasks; retire old revisions through the same mechanism only after readers exit. Test every Keychain/SQLite boundary, update/restart, deletion-before-cleanup and duplicate compensation.

## 会话、控制与错误 / Sessions, controls and errors

### 托管 TLS 身份切片 / Managed TLS identity slice

基线为 `4d59d02079f333d8fbda775cdc373842cb3bf1fc`。保留控制版本 1 的 `start`、五字段就绪帧及明文端点。新增显式 `start_tls` 和控制版本 2，携带原有版本／Bearer 字段及父进程每次启动随机生成的 32 字节十六进制 `generation`。Server 每次启动生成内存专用自签名证书与私钥，只通过拥有句柄的 stdout 管道返回版本、PID、端点、原样 generation 和有界 DER 证书。版本 2 的 shutdown 必须使用版本 2。新 Desktop 只请求版本 2，拒绝旧就绪帧、错误 generation 及无效证书。

The baseline is `4d59d02079f333d8fbda775cdc373842cb3bf1fc`. Retain control-version-1 `start`, its five-field readiness frame and plaintext endpoint. Add explicit `start_tls` with control version 2, the existing version/bearer fields and a fresh parent-generated 32-byte hexadecimal `generation`. Each Server launch generates an in-memory self-signed certificate/private key. Its owned stdout pipe returns versions, PID, endpoint, the unchanged generation and bounded DER certificate. Version-2 shutdown requires version 2. New Desktop requests only version 2 and rejects old readiness, mismatched generations and invalid certificates.

后端路由绑定该端点、代次与完整证书。每次 RPC／事件连接仅允许 TLS 1.3，在同一连接上完成完整证书固定、WebPKI 名称／有效期及握手签名校验后才加载并发送 Bearer。禁用 TLS 恢复和 early data，不信任系统根来扩展此托管身份，不回退明文。证书／私钥／端点不会进入设置或前端事件。外部模式沿用独立的系统证书验证和按地址凭据。

The backend route binds this endpoint, generation and complete certificate. Every RPC/event connection requires TLS 1.3 and completes exact-certificate pinning, WebPKI name/time validation and handshake-signature verification on that connection before loading/sending the bearer. Disable TLS resumption and early data. Managed identity uses its pinned certificate as the sole trust root and has no plaintext fallback. Certificates/private keys/endpoints stay outside settings and frontend events. External mode retains independent system-root verification and address-scoped credentials.

2026-11-12 的并行测试实证了 Darwin `pipe → CLOEXEC` 创建窗口中的跨子进程继承。基线 `853432e7` 的测试 fixture 已协调自身所有进程创建，产品 About 与托管创建仍可能重叠。以下切片将协调扩展至当前产品入口，并验证私有 bootstrap FD 隔离及父进程异常退出后的 EOF 边界。

Parallel tests on 2026-11-12 demonstrate cross-child inheritance in Darwin's `pipe → CLOEXEC` creation window. At baseline `853432e7`, the fixture coordinates its process creation, while production About can overlap managed startup. The following slice extends coordination to the current product entry points and verifies private bootstrap FD isolation and EOF after abnormal parent exit.

#### 原生进程创建协调 / Native process launch coordination

本切片基线为 `853432e747b0152f0f67930d8577483355fc8718`。Desktop 库持有唯一的进程创建锁，当前托管 Server 和 macOS About 的三个固定项目 URL 均通过该库创建子进程。锁覆盖 stdio 创建、fork／spawn 和 exec 返回。托管启动在取得锁前后检查已有 enabled 取消标记及共享的 6 秒期限，等待超时或取消时直接结束启动。Start 帧、Ready、TLS 探活、子进程等待及重启退避在锁外执行。

This slice starts from `853432e747b0152f0f67930d8577483355fc8718`. The Desktop library owns one process-launch lock, shared by managed Server creation and the three fixed macOS About project URLs. The lock covers stdio creation, fork/spawn and exec completion. Managed startup checks its existing enabled cancellation flag and shared six-second deadline before and after acquiring the lock, ending startup on timeout/cancellation. Start frames, Ready, TLS probing, child waits and restart backoff run outside the lock.

macOS 的 About 入口使用与当前锁定 opener 相同的 `/usr/bin/open -- URL` 及 null stdio，创建后在锁外等待退出状态。其他平台沿用现有 opener 入口。测试辅助进程也通过同一创建函数，长时间的编译／helper 等待放在锁外。验证包含持锁时取消／超时且未创建子进程、长期 helper 不阻塞托管 Ready、helper 在 exec 后报告额外 FD 的类型、异常终止父进程后 Server 收到 EOF 退出，以及 helper 继续存活时同数据目录可重新启动。

The macOS About entry uses the locked opener's `/usr/bin/open -- URL` behavior and null stdio, waiting for exit status outside the lock. Other platforms retain their existing opener entry. Test helpers use the same spawn function, with compilation/helper waits outside the lock. Verification covers cancellation/deadline expiry under contention without creating a child, managed Ready while a helper remains alive, post-exec helper reports of extra FD types, Server EOF exit after abnormal parent termination, and same-data-directory restart while that helper stays alive.

受控 helper 枚举 `/dev/fd` 全部条目并拒绝任何额外 pipe，覆盖父进程已关闭的子端读句柄。真实随包 Server 已验证 helper 持续存活时的 Ready、父进程 SIGKILL 后 EOF 退出及同数据目录重启。原生 `.app` 验证三个固定链接、HTTP 完整文件、App 异常退出及正常退出／重开，见[发布记录](../RELEASE.md#native-process-isolation-native-qa)。

The controlled helper enumerates every `/dev/fd` entry and rejects any extra pipe, covering child read ends already closed by the parent. The real bundled Server verifies Ready, EOF exit after parent SIGKILL and same-directory restart while the helper remains alive. The native `.app` verifies all three fixed links, complete HTTP bytes, abnormal App exit and normal quit/relaunch. See the [release record](../RELEASE.md#native-process-isolation-native-qa).

测试宿主可以向测试程序继承已有 FD。隔离测试父进程先枚举已有非 stdio 句柄，记录类型与原始标志，并为这些句柄设置 close-on-exec，然后才创建 bootstrap 管道、helper 和并发屏障。helper 继续对全部额外 pipe 执行严格断言。句柄枚举期间完成标志操作，读取或设置失败会使 fixture 失败。该边界通过受控注入一条已有管道的两个 FD 验证。

The test host can pass existing FDs into the test executable. Before creating bootstrap pipes, helpers or the concurrency barrier, the isolated test parent enumerates its existing non-stdio handles, records types/original flags and marks them close-on-exec. The helper retains its strict assertion against every extra pipe. Flag operations occur while enumeration remains open, and inspection/update failures fail the fixture. Controlled injection of a preexisting pipe's two descriptors verifies this boundary.

验收包括旧版本 1 的原始帧兼容、新版本 RPC／HTTP／事件鉴权、错误证书及同端口替代 listener、重启换证／旧路由拒绝、事件重连和模式隔离，并从实际 `.app` 验证托管启动及 HTTP 下载。来源密码的输入、Keychain／SQLite 协调和认证 FTP 能力仍由后续 F1 切片交付。

Acceptance covers raw version-1 compatibility, new-version RPC/HTTP/event authentication, wrong certificates and replacement listeners on the same port, certificate rotation/stale-route rejection, event reconnects and mode isolation, plus managed startup and HTTP download through the actual `.app`. Subsequent F1 slices deliver origin-password input, Keychain/SQLite coordination and authenticated FTP capability.

新 FTP 工厂经 Registry 显式选择并在锁外返回受控 session。暂不改变旧 `TransferSessionRequest` 的公共 struct literal；新增类型化请求／扩展工厂方法时保留默认不支持实现，HTTP 仍使用旧入口。来源、认证、连接、读取和最终回复不持有 Core 锁。工厂早期失败也须终结控制；任何已创建 worker 必须在返回错误前停止并 join。

Select the new FTP factory explicitly through Registry and return a controlled session outside the Core lock. Preserve existing public `TransferSessionRequest` struct literals: typed requests/extended factory methods need default unsupported implementations, while HTTP retains its entry. Resolve/authenticate/connect/read/finalize outside the Core lock. Early factory failure finishes controls, stopping and joining any created workers before returning an error.

EPSV 优先；仅在明确不支持时回退一次 PASV。数据连接固定到控制连接实际 peer IP，忽略 PASV 提供的主机地址，不连接第三方地址。初始连接／欢迎／单命令／最终回复期限各 5 秒；数据读取每 1 秒检查控制，连续 8 次无数据判为停滞，所有等待可取消。沿用删除的 10 秒 worker 等待预算，超时保留占用并报告，不能假定阻塞文件 I/O 已退出。暂停等待 worker 停写并取得同一边界的进度快照，持久化后才返回。取消唤醒暂停和限速等待，join 后才释放目标与槽位；不能以 sleep 证明退出。

Prefer EPSV, falling back once to PASV only when explicitly unsupported. Pin data connections to the actual control peer IP, ignoring the PASV host and preventing third-party connections. Initially bound connection/banner/individual commands/final replies to five seconds each. Data reads check controls every second and fail after eight consecutive empty windows; all waits are cancellable. Retain the ten-second removal wait, keeping reservations and reporting timeout rather than assuming blocked file I/O exited. Pause waits for quiescence, snapshots progress at that boundary and persists it before replying. Cancellation wakes pause/throttling waits and joins before releasing destinations/slots; sleep is not proof of exit.

重试由 Scheduler 统一计数；FTP 库不另开无限重试。临时网络／适用 4xx 可在预算内重试；认证／权限、取消、本地安全、凭证和最终保存错误不自动重试。用结构化内部错误分类，再生成脱敏可读消息，不按错误字符串猜测类别。HTTP 暂停进度的继承问题已按 [RFC 0003](0003-registry-transfer-sessions.md#http-pause-progress-boundary) 实施修复和确定性回归。FTP 消费者仍须验证各自的停写边界、进度持久化与取消清理。

The Scheduler owns retry accounting, without an independent unbounded library loop. Transient network/applicable 4xx errors may retry within budget. Authentication/permission, cancellation, local safety, receipt and final-persistence errors do not. Classify internal errors structurally before rendering redacted messages, rather than parsing strings. [RFC 0003](0003-registry-transfer-sessions.md#http-pause-progress-boundary) records the HTTP pause-progress fix and deterministic regressions for the inherited issue. The FTP consumer still requires its own write boundary, progress persistence and cancellation cleanup verification.

<a id="held-file-receive"></a>

### 持有文件接收切片 / Held-file receive slice

基线为 `c1a03660db9a80be14a07531a563278bebfa470c`。本切片在 Engine 中接收已解析的端点、已解码的命令路径、匿名或用户名／密码输入和调用方独占的空文件句柄。复用现有 Tokio 和单 Worker 暂停控制。调用方控制线程生命周期，在回收 Worker 后才释放文件；Engine 只写入并同步持有的对象。Server 派发、恢复记录和文件发布依赖后续边界。

This slice starts at `c1a03660db9a80be14a07531a563278bebfa470c`. Engine takes a resolved endpoint, decoded command path, anonymous or username/password input, and a caller-exclusive empty file handle. It uses the existing Tokio runtime and single-worker pause controls. The caller owns the thread lifecycle and joins before releasing the file. Engine writes and syncs the held object. Server dispatch, recovery records and publication retain their follow-up dependencies.

固定候选 suppaftp 的实际试验发现 trace 泄漏认证命令及回复，且接受缺少 CRLF 或匹配多行结束码的最终回复。本切片用有界 FTP 回复解析和固定错误类型，拒绝不完整的回复。IPv4（包括 IPv4 映射地址）仅在 EPSV 返回 500 或 502 时尝试一次 PASV，数据地址始终来自控制连接。SIZE 可用时在数据 EOF、226／250 及最终 SIZE 后检查长度一致。暂停时间从主动网络等待预算中扣除。恢复撤销尚未确认的暂停时，暂停调用结束并报告未停写。

The pinned suppaftp probe exposed login commands and replies in trace logs and accepted final replies without CRLF or a matching multiline terminator. This slice uses bounded FTP reply parsing and structured errors that reject incomplete replies. On IPv4, including mapped addresses, only EPSV 500 or 502 permits one PASV attempt. The data address always comes from the control connection. When SIZE is available, lengths must agree after data EOF, 226/250 and the final SIZE response. Active network deadlines exclude time parked for pause. A resume that supersedes an unacknowledged pause releases its caller with an unpaused result.

实际回环消费者验证同一 RETR 暂停／恢复、停写字节快照、数据和最终回复等待中取消、目录项替换后只写原对象、IPv4 PASV 地址固定、IPv6 EPSV、回复和数据停滞上限，以及长度和认证错误。认证异常检查确认错误的 Debug 和 Display 不包含合成认证字段及源站回复。FTP 明文来源、已解析端点和持有文件是本切片的执行范围。

Actual loopback consumers verify pause/resume on one RETR, the quiescent byte snapshot, cancellation during data and final-reply waits, held-object writes across directory-entry replacement, IPv4 PASV address pinning, IPv6 EPSV, reply and data-stall bounds, and length and authentication failures. Authentication failures verify that Debug and Display omit synthetic credentials and origin replies. This slice operates on plain FTP, a resolved endpoint and a held file.

## 版本化恢复 / Versioned recovery

FTP 的 SIZE、MDTM／MLST unique 和 REST 不等于 HTTP 强 validator／If-Range；同长度、时间戳或对象 ID 不能证明内容未变。首版固定策略 `verify_prefix_same_retr`：先验证持有的本地文件身份和持久前缀摘要，再从零发一次 RETR，逐块比较已有前缀，匹配后在同一响应继续追加。REST 快速追加本轮不启用；恢复会重传前缀，界面说明这一流量成本。[RFC 3659](https://www.rfc-editor.org/rfc/rfc3659.html)

FTP SIZE, MDTM/MLST unique and REST are not HTTP strong validators/If-Range. Matching length, timestamps or object IDs do not prove immutable content. Initial strategy `verify_prefix_same_retr` verifies held local identity and a durable prefix digest, starts one RETR from zero, compares the saved prefix chunk by chunk, then appends from that same response. Fast REST append stays disabled. Recovery retransfers the prefix; explain this traffic cost. [RFC 3659](https://www.rfc-editor.org/rfc/rfc3659.html)

独立 `ftp-resume/v1` 最少绑定以下字段，不复用 `HttpResumeValidator` 或重解释旧 `ResumeMetadata`：

An independent `ftp-resume/v1` binds at least these fields, without reusing `HttpResumeValidator` or reinterpreting legacy `ResumeMetadata`:

| 字段 / Field | 约束 / Constraint |
| --- | --- |
| `task_id`, `attempt_generation` | 拒绝旧尝试写回；重启后用单独 generation 领取。 / Fence stale attempts with a new generation on recovery. |
| `source`, `security`, `credential_ref` | 无 userinfo 的规范来源、端点、路径、模式、凭据 revision。 / Canonical secret-free endpoint/path, mode and credential revision. |
| `destination`, `parent_identity`, `partial_identity` | 绑定目标与持有对象，拒绝不同身份的替换文件。 / Bind destination/held objects and reject replacement identities. |
| `trusted_prefix_bytes`, `prefix_sha256` | 只信已 sync 并原子提交的前缀，不能用预分配长度代替。 / Trust only synced, atomically checkpointed bytes, never preallocation length. |
| `remote_facts`, `binary_mode`, `strategy` | 可用 SIZE／modify／unique 仅为一致性辅助；固定 TYPE I 和策略。 / Available facts are consistency hints; bind TYPE I and the strategy. |

检查点顺序为数据 sync → 原子持久化前缀证明；恢复验证在 Ready 后的 worker 内执行，不阻塞六秒就绪预算。实际长度小于可信前缀或摘要不符即保留文件并报错。实际长度大于检查点时，只有在持有身份及安全修改机制证明后才能丢弃未提交尾部。未知版本保留证据并拒绝恢复。进度只计已经验证的前缀与新增字节，不重复累计网络重读。

Checkpoint ordering is data sync followed by atomic prefix-proof persistence. Validate in post-Ready workers without consuming the six-second readiness budget. A short file or digest mismatch fails with files retained. Trim an uncommitted tail only with held identity and a proven safe modification mechanism. Unknown versions fail with evidence retained. Progress counts verified prefix plus new bytes, without double-counting retransferred data.

前缀不匹配时关闭整个连接，在同一次尝试内最多重启一次零偏移下载。放弃旧 partial 必须证明拥有的对象／名称绑定；不能证明则保留并报告安全冲突，不以回退绕过。每次 RETR 都需数据 EOF、显式 `TransferStream.finish()` 正向终结回复、已知长度与最终实际长度一致，以及可用的传输前后元数据一致。EOF、REST setter 成功或 stream Drop 都不能证明完成。[传输流源码](https://github.com/veeso/suppaftp/blob/18e0a88b0047dcffbf778c59ed5900b7e19251db/crates/suppaftp/src/async_ftp/tokio_ftp/transfer_stream.rs)

On prefix mismatch, close the whole connection and permit at most one zero-offset restart in that attempt. Retiring the old partial requires proof of its object/name ownership; otherwise retain it and report a safety conflict. Every RETR requires data EOF, positive explicit `TransferStream.finish()` completion, matching known/actual length and available before/after metadata. EOF, a successful REST setter or stream Drop is insufficient. [Transfer stream source](https://github.com/veeso/suppaftp/blob/18e0a88b0047dcffbf778c59ed5900b7e19251db/crates/suppaftp/src/async_ftp/tokio_ftp/transfer_stream.rs)

普通 FTP 不能证明恶意／持续变动来源提供一致快照；本策略阻止盲目拼接未经验证的旧前缀，不声明远端不可变性。有外部预期摘要时完成必须校验，否则 SHA256 仅用于本地完成／恢复证明。

Plain FTP cannot prove a consistent snapshot from a malicious or continuously changing origin. This strategy prevents blind reuse of an unchecked prefix without asserting remote immutability. Verify an external expected digest when provided; otherwise SHA256 establishes local completion/recovery proof only.

<a id="held-prefix-recovery"></a>

### 持有文件前缀恢复切片 / Held-file prefix recovery slice

基线为 `b6c9a8936382323d9a6fefa67e1d83a874ebc672`。新增独立的 `ftp-held-prefix/v1` 证明，绑定 Server 实例、任务、无秘密来源 origin、命令路径及路径模式、目标、凭据 ID／revision、尝试 generation、父目录及文件身份、已同步前缀长度／SHA-256 和可用 SIZE。仅从持有的文件及目录句柄取得身份。编码记录最大 64 KiB，未知版本／字段和绑定不符均拒绝。

The baseline is `b6c9a8936382323d9a6fefa67e1d83a874ebc672`. An independent `ftp-held-prefix/v1` proof binds the Server instance, task, secret-free origin, command path and path mode, destination, credential ID/revision, attempt generation, parent and file identities, synced prefix length/SHA-256 and available SIZE. Identities come from held file and directory handles. Encoded records are limited to 64 KiB. Unknown versions/fields and binding mismatches fail.

创建证明先确认调用方声明的可信长度与实际长度一致，分块计算摘要并同步文件，再返回有界编码。调用方负责在其持久层原子保存、按任务领取新 generation 及序列化尝试。恢复先校验绑定、身份及本地摘要，再发一次零偏移 RETR，比较网络前缀，匹配后在同一响应追加。恢复重读不增加整文件进度，追加前再次检查暂停／取消。前缀不匹配、短文件或未确认尾部保留原对象并报告具体错误。

Proof creation requires the caller's trusted length to match the actual length, hashes chunks and syncs the file before returning bounded encoded data. The caller atomically persists it, claims a new task generation and serializes attempts. Recovery validates bindings, identities and the local digest before one zero-offset RETR, compares its prefix and appends from that same response. Prefix retransmission leaves whole-file progress unchanged. Pause/cancel is checked before appending. A mismatched prefix, short file or uncommitted tail preserves the held object and returns a specific error.

此层证明作为后续 `ftp-resume/v1` 持久化消费者的输入。持久层的原子领取、目录项所有权、安全发布及最终状态保存仍由对应消费者验收。验收使用实际进程退出、重新打开句柄及真实 FTP 回环连接，检查恢复后的字节、摘要和进度。

This layer supplies proof to the later `ftp-resume/v1` persistence consumer. Atomic claiming, directory-entry ownership, safe publication and final-state persistence retain their consumer acceptance gates. Tests use actual process exit, reopened handles and real loopback FTP connections to check recovered bytes, digest and progress.

<a id="sqlite-checkpoint-claims"></a>

### SQLite 检查点与尝试领取 / SQLite checkpoints and attempt claiming

本切片基线为 `8b90113bce4d170b67c24ef18825c2bbdf4589cc`。schema 4 新增每任务的 FTP 尝试行，在同一 SQLite 事务中保存原始有界前缀证明、可信进度及递增的检查点 revision。领取使用预期的旧 generation 比较，生成随机新 generation，保留旧证明。保存同时比较当前 generation、revision、Server 实例和完整来源 incarnation；旧尝试、重复提交及删除重建后的旧引用均拒绝。

This slice starts at `8b90113bce4d170b67c24ef18825c2bbdf4589cc`. Schema 4 adds a per-task FTP attempt row. One SQLite transaction saves the original bounded prefix proof, trusted progress and increasing checkpoint revision. Claims compare the expected old generation, assign a fresh random generation and retain the old proof. Saves compare the current generation, revision, Server instance and full origin incarnation. Stale attempts, duplicate submissions and references surviving task recreation are rejected.

Core 从独立保存的来源重建引擎 binding，使用证明的只读字段检查绑定、generation 及可信进度。数据库拒绝提交时，内存进度与事件保持原状。删除任务在同一事务中清理尝试记录，保留原有凭据 tombstone。schema 3 数据按原样迁移；旧版本程序拒绝 schema 4。

Core reconstructs Engine bindings from the independently stored origin and validates proof bindings, generation and trusted progress through read-only proof metadata. A rejected database commit preserves in-memory progress and events. Task removal clears attempt records in the same transaction while retaining existing credential tombstones. Schema 3 data migrates intact. Older programs reject schema 4.

领取标识只隔离数据库提交，该 API 不领取调度槽位。调用方仍须先停止并回收旧 Worker，持有 Server 数据目录的独占权及目标文件的独占写入权，再领取新尝试。摘要与网络操作在 Core 锁外执行，提交时重新检查领取。新 API 由跨进程消费者验证；Server 下载派发、安全发布、完成对账和 App 接线继续按后续门槛推进。

Claim tokens fence database commits. This API does not claim a scheduler slot. Before a new claim the caller still stops and joins the old worker and holds exclusive Server data-directory ownership and target-file writer access. Hashing and networking run outside the Core lock, with the claim checked again at commit. Cross-process consumers verify the new APIs. Server download dispatch, safe publication, completion reconciliation and App integration retain their later gates.

数据库拒绝新的检查点时，文件中已同步的新增字节仍保留。旧证明面对这些未提交尾部会明确失败。安全截尾和文件所有权机制完成后才能接入自动恢复。

When SQLite rejects a new checkpoint, newly synced file bytes remain. The old proof rejects that uncommitted tail explicitly. Automatic recovery requires the safe trimming and file-ownership mechanisms.

<a id="held-tail-repair"></a>

### 持有对象尾部修复 / Held-object tail repair

基线为 `7653eeba615518b47f477d4d3ef33a41f3632937`。新增显式 `repair_uncommitted_tail` 入口，复用当前来源 binding、新领取的 generation 和原前缀证明。先验证父目录／文件句柄身份及可信前缀摘要，再以原文件句柄调用 `File::set_len`，截到可信长度并同步。空前缀和已经等长的文件同样校验／同步，可用于中断后的幂等重试。普通 `resume` 继续要求精确长度，修复由拥有文件的消费者明确调用。 [Rust File](https://doc.rust-lang.org/std/fs/struct.File.html#method.set_len)

The baseline is `7653eeba615518b47f477d4d3ef33a41f3632937`. A separate `repair_uncommitted_tail` entry uses the current origin binding, newly claimed generation and original prefix proof. It validates held parent/file identities and the trusted prefix digest, then calls `File::set_len` through that file handle and syncs it. Empty prefixes and already exact-length files are validated and synced too, permitting idempotent retry after interruption. Ordinary `resume` keeps its exact-length requirement. The file-owning consumer explicitly requests repair. [Rust File](https://doc.rust-lang.org/std/fs/struct.File.html#method.set_len)

截断、同步、可信进度及修复完成在暂停／取消的同一决定锁内执行。先取得该锁的取消阻止修复，暂停使修复停驻；先取得锁的修复完成后，后到的取消观察已完成状态。本地文件 I/O 的阻塞仍受调用方退出／join 边界约束。同步失败保留具体错误和原证明，文件可能已经截断，重试会重新验证前缀并同步。

Truncation, sync, trusted progress and successful repair completion share the pause/cancel decision lock. Cancellation winning that lock prevents repair, while pause parks it. When repair wins, later cancellation observes its finished state. Blocking local file I/O still requires the caller's exit/join boundary. Sync failure preserves its specific error and the original proof. The file may already be truncated; retry revalidates and syncs the prefix.

所有修改只作用于证明绑定的对象。目录项被换成另一普通文件、符号链接或无关 hard link 时，替换对象保留。指向同一 inode 的其他名称会观察到该对象的长度变化。调用方负责回收旧 Worker、独占写入及按 SQLite claim 隔离提交；证明和数据库进度在修复期间保持原样。精确替换、控制交错、失败注入和实际子进程终止后重试均需验证。发布、名称清理和最终 Completed 继续按各自门槛推进。

All mutations affect the proof-bound object. Replacing its former entry with another regular file, symlink or unrelated hard link preserves the replacement. Other names for the same inode observe its length change. The caller joins the old worker, owns file writes and fences commits through the SQLite claim. Proof and database progress stay intact during repair. Exact replacement races, control interleavings, injected failure and retry after actual child termination require validation. Publication, name cleanup and final Completed retain their own gates.

<a id="held-completion-proof"></a>

### 持有文件完成证明切片 / Held-file completion-proof slice

基线 `48ae2a4950a6b09beee0da969a9dfb3c9c1a45c6`。本切片落实已规划的发布前证明生成及离线重核，不操作目录项。新增 `receive_complete`／`resume_complete`，只有真实 RETR 的 EOF、226／250、可用的 SIZE 一致性和同步成功后，才从持有文件生成独立 `ftp-held-completion/v1`。绑定来源／任务 incarnation／凭据 revision、独立当前 generation、父目录和文件身份、完整长度及 SHA256；严格有界编码沿用 64 KiB 上限，不把等长前缀证明当作终结回复证明。

At baseline `48ae2a4950a6b09beee0da969a9dfb3c9c1a45c6`, this slice implements planned prepublication proof generation and offline verification without directory-entry operations. New `receive_complete`/`resume_complete` generate a separate `ftp-held-completion/v1` from the held file only after actual RETR EOF, 226/250, available SIZE consistency and successful sync. Bind origin/task incarnation/credential revision, independently supplied current generation, parent/file identities, complete length and SHA256. Strict bounded encoding retains the 64 KiB cap. An exact-length prefix proof is not evidence of the terminal FTP reply.

`FtpCompletionRequest` 提供独立 binding／generation；`verify_completion` 必须精确匹配两者，并重新检查持有对象身份、长度及摘要。未知格式、前缀证明、同内容不同身份、错误来源／generation、损坏及多余尾部均拒绝。证明生成／重核期间沿用分块取消／暂停，不把摘要扫描量报告为下载量。成功结果只在最后控制决定后返回；原 receive／resume 和 HTTP v1 行为保持兼容。

`FtpCompletionRequest` supplies independent binding/generation; `verify_completion` matches both exactly and rechecks held identities, length and digest. Reject unknown formats, prefix proofs, equal-content replacement identities, wrong origin/generation, corruption and extra tails. Proof generation/verification retain chunked pause/cancellation without counting digest scanning as downloads. Return success only after the final control decision. Preserve existing receive/resume and HTTP v1 behavior.

外部结构化导入只通过有界 `decode`，公开证明类型不提供直接反序列化。离线重核的可信进度与成功完成在同一决定锁内发布；哈希后取消获胜时，不发布该核验进度。网络实写进度仍保留原有含义。

External structured imports use bounded `decode`; the public proof type provides no direct deserialization. Offline verified progress and successful completion are published under one decision lock. Cancellation winning after hashing prevents that verified progress publication. Network-written progress retains its existing meaning.

消费者用公开 Core 入口取得来源和 generation，经真实 FTP 生成证明；测试拥有并预先打开证明文件，写入／同步编码后退出进程。另一进程在源站离线时从未重新领取的 Core 尝试独立取得 binding／generation，重开持有文件并核验；错误 generation 不自动接受。此测试文件不是产品 journal 发布协议。产品 SQLite 完成证明保存、重新领取时保留旧证明授权、Ready 后恢复、最终 Completed、发布／清理和 Server 路由留给后续；不新增 schema 或产品能力声明。

A consumer obtains origin/generation through public Core APIs and generates proof over actual FTP. Its test owns an already-open proof file, writes/syncs the encoding and exits. With the origin offline, another process obtains binding/generation independently from the unreclaimed Core attempt, reopens held files and verifies; mismatched generations are not implicitly authorized. The test file is not a product journal-publication protocol. Durable product SQLite completion proofs, retained-proof authorization across reclaim, recovery after Ready, final Completed, publication/cleanup and Server routing remain later work. Add no schema or product capability claim.

实施顺序：先记录真实 FTP 成功而新入口尚未实现的失败测试；分离单流接收与控制结束，增加完整证明及重核；覆盖终结失败／SIZE 变化／未知长度／零文件、对象／来源／generation／格式异常、精确替换及摘要中暂停／取消；加入 Core 跨进程离线消费者。最后固定 SHA，完整 Rust 门槛及独立真实源站验证、审查和合并前后 CI 全通过后交付。

Execution order: record a failing real-FTP success case before implementing the new entry; separate reception from final control completion and add full proofs/verification; cover terminal failure/SIZE changes/unknown length/empty files, object/origin/generation/format failures, exact replacement and pause/cancel during hashing; add the cross-process offline Core consumer. Freeze the SHA and deliver only after complete Rust gates, independent real-origin validation/review and CI before/after merge pass.

<a id="sqlite-completion-proof"></a>
### SQLite 完成证明与离线重核 / SQLite completion proof and offline verification

最终快照检查在取消决定锁内以 SQLite `BEGIN IMMEDIATE` 持有写预约，连接 busy timeout 为 250 ms；持续持有至完成决定，再显式回滚只读事务并报告释放失败，该事务不修改数据库。禁止 guard 执行网络、重入 Core 或长时间工作。此受保护路径不向 control 发布核验进度，只有成功释放后才返回当时有效的核验证据；已保存 SQLite 进度不变，后续发布必须重新取得授权。锁冲突、读取或释放失败不报告成功，取消和验证由先获得决定锁者决定。原 Engine 无 guard 重核保留原有进度行为。

The final snapshot check runs under the cancellation decision lock with a SQLite `BEGIN IMMEDIATE` writer reservation; existing connections use a 250 ms busy timeout. It holds the reservation until the finished decision, then explicitly rolls back the read-only transaction and reports any release failure. No database changes occur in that reservation. Never perform network, reentrant Core calls or long-running work in this guard. This guarded path does not publish control progress; it returns a point-in-time verification result only after successful release. The previously saved SQLite progress remains unchanged, and a later publication must obtain fresh authorization. A lock conflict/read/release failure cannot report success; whichever action takes the decision lock first determines cancellation or verification. Existing unguarded Engine verification retains its original progress behavior.

保留的前缀证明仍可由调用方读取；本切片只拒绝完成证明存在后的数据库前缀覆盖，不能阻止调用方绕过 Core 直接调用 Engine 发起 RETR。未来 Server 派发必须先识别并离线对账已观察到的完成证明，禁止将其静默降级为普通网络重试。

The retained prefix remains readable by callers. This slice rejects database prefix replacement after completion, but cannot prevent a caller from invoking Engine RETR directly. Future Server dispatch must identify and reconcile an observed completion proof offline first, without silently falling back to ordinary network retries.

基线 `815b57bb0cbf4d7cd4c4cb1febffd3ae6c71893e`。schema 5 在 `ftp_attempts` 同一行增加独立版本化完成证明、原生产 generation 和 `completion_seen` 标记，保留 schema 4 的前缀证明。已观察标记仍在而证明字段丢失、版本未知或任务进度与证明不一致时拒绝领取并保留记录。完成证明、可信整文件进度与 revision 在同一 SQLite 事务提交；任务状态不因此变为 Completed。证明须匹配独立加载的来源 binding、当前生产 generation 和完整长度。成功前不发布 Core 内存进度或事件。

At base `815b57bb0cbf4d7cd4c4cb1febffd3ae6c71893e`, schema 5 adds separately versioned completion proof, original producing generation and a `completion_seen` marker to the same `ftp_attempts` row, preserving schema 4 prefix proofs. If the marker remains but proof fields disappear, the version is unknown, or persisted task progress differs from the proof, reject claims and retain the record. Commit completion proof, trusted whole-file progress and revision in one SQLite transaction without setting Completed. Match proof against independently loaded origin binding, current producing generation and complete length; publish no Core progress/event before commit.

领取以 instance、完整来源 incarnation、generation、revision、前缀及完成证明组成的完整快照 CAS；重新领取产生新 generation，但保留原完成证明与生产 generation，不重写或将当前 generation 冒认为原生产者。已有完成证明时拒绝后续前缀或第二份完成证明覆盖。离线重核前后均对照当前完整数据库快照，以保存的原生产 generation、来源绑定及调用方持有的文件／目录句柄调用 Engine 重核；调用方仍负责停止旧 writer、独占对象及保存时与取消协调。SQLite 授权不证明目录项所有权。

Claim via the complete snapshot of instance, origin incarnation, generation, revision, prefix and completion proof. Reclaim changes generation but preserves the completion proof and original producer; never rewrite or substitute the current generation. Reject subsequent prefix or second completion replacement. Before and after offline verification compare the current complete database snapshot, then use its retained producer, origin binding and caller-held file/directory handles for Engine verification. Callers still stop old writers, own the objects and coordinate cancellation when saving. SQLite authority does not prove pathname ownership.

迁移 schema 4 时保留旧记录和来源；未知版本、畸形／缺失字段、陈旧 revision、旧 task incarnation 和来源不一致均失败保留证据。数据库故障回滚整个证明／进度更新；删除与同 ID 重建使旧快照失效。重复领取保留证明而不授权旧快照提交。直接测试迁移、限制／冲突／故障及并发 CAS；真实 FTP 生成证明，持久化后由独立进程重开、源站离线验证，并覆盖取消与对象替换。完整检查、独立审查和前后 CI 在对应 PR 留证。此切片不发布文件、不保存 Completed、不接入 Server FTP 路由。

Migrate schema 4 without altering old records or origins. Reject unknown versions, malformed/missing fields, stale revisions, old task incarnations and origin mismatch while retaining evidence. Database failure rolls back proof/progress together. Deletion and same-ID recreation invalidate old snapshots; repeated claims retain proof without authorizing stale commits. Direct tests cover migration, limits/conflicts/failures and concurrent CAS. A real FTP producer persists proof before an independent process reopens and verifies offline, including cancellation and object replacement. Record full gates, independent review and pre/post-merge CI in the PR. No publication, Completed persistence or Server FTP routing is introduced.

## 完成、文件安全与兼容 / Completion, file safety and compatibility

<a id="held-publication-convergence"></a>
### 持有对象发布与离线完成收敛方案 / Held-object publication and offline completion convergence design

基线 `dbc479b6b52012812ef55f461a9d27c888aee9fc`。本包在已接受的普通桌面范围内使用单一 directory-relative `linkat(..., 0)` 不覆盖发布，保留来源别名，不执行自动清理或 copy／clone／rename 回退。不接 Server／CLI／App、FTPS、BT 或 M4；平台／文件系统不支持时具体失败，不宣称未验平台能力。

At the stated base, use one directory-relative linkat no-clobber publication algorithm under the accepted ordinary-desktop scope. Retain the source alias without automatic cleanup or copy/clone/rename fallback. No Server/CLI/App, FTPS, BT or M4 integration; unsupported platforms/filesystems fail explicitly without an unverified capability claim.

独立 `ftp-publication/v1` 有界 plan 绑定原完成证明、来源 incarnation、真实绝对目标、held parent、两个单叶名称、原 producer 与当前 owner/authorization。schema 6 的独立 intent 及 observed marker 先于发布保存，claim 保留旧授权但不自动 rearm。实际发布在 control 决定锁内重新核对完整 Downloading task／attempt／intent，持有 SQLite 预约跨 linkat；hash 在外。发布后错误保留 committed 事实和文件，最终进度／Completed／intent completed 另经完整 CAS 同事务保存。

A bounded versioned plan binds the original completion, origin incarnation, real absolute destination, held parent, strict leaves, original producer and current owner/authorization. Persist a separate schema-6 intent/observed marker before publication. Claims retain old authorization without automatically rearming. Under the control decision lock, revalidate the entire Downloading task/attempt/intent and hold a SQLite reservation across linkat; hash outside final locks. Preserve committed facts/files on postpublication errors, then atomically CAS final progress, Completed and completed intent separately.

专用恢复领取保留整文件进度与调度／事件原子性，Failed＋pending intent 不得被普通恢复漏掉。Completed／orphan 采用独立只读诊断接口，任务移除及同 ID 重建不能重新授权旧 journal。检测已观察记录丢失，不声称任意数据库历史防篡改。[实施计划](../superpowers/plans/2026-11-21-ftp-publication.md) 记录任务、直接测试与真实跨进程消费者；以下记录实现及消费者自测。

Dedicated recovery claims preserve whole-file progress and scheduler/event atomicity, including Failed tasks with pending intents. Separate read-only Completed/orphan diagnostics cannot reauthorize removed/recreated tasks. Detect observed-record loss without generic historical-tamper claims. The [implementation plan](../superpowers/plans/2026-11-21-ftp-publication.md) defines tasks/direct/process consumers; implementation and consumer self-tests are recorded below.

实现与自测从合并 Engine／Storage 的 Task 3 基线 `f15c9179` 继续。Core 从持久来源／尝试构建 plan，为首次 prepare 和每次 rearm 生成新授权。持有目录与文件由调用方提供。普通 claim 保留既有语义。专用 `claim_queued_ftp_completion` 保留已证整文件进度。实际 publish／reconcile 在新的 SQLite 预约内重新核对完整任务与 intent。成功证据为私有构造，单独提交 Completed。当 SQLite 提交成功，Core 才交换任务、槽位及事件。完成与孤立诊断只返回身份、revision 和阶段。

Core implementation and self-tests use the integrated Engine/Storage base `f15c9179`. Core builds plans from the persisted origin/attempt and generates fresh authorization for prepare and each rearm. The caller supplies the held directory and file. Ordinary claims keep their existing semantics. The dedicated `claim_queued_ftp_completion` preserves proven whole-file progress. Publication and reconciliation recheck the entire task and intent under a fresh SQLite reservation. Their privately constructed outcome feeds a separate Completed commit. Core swaps tasks, slots and events after successful SQLite commits. Completed and orphan diagnostics expose identity, revision and phase.

本机 APFS 测试使用真实回环 FTP 和私有 SQLite，在完成证明保存后、intent 保存且尚未 link 时、link 后及最终事务拒写后以私有管道同步 SIGKILL。独立恢复进程在源站停机后核对原 inode、字节摘要及事件，并覆盖仅余原目标的 rearm。实际文件内容哈希在 Engine 决定锁和 SQLite 预约之外执行。未来 Server 调用方仍须在长时间 I/O 前释放外层 RPC Core 锁，先回收旧 Worker 并保持目标独占写入权。250 ms SQLite busy timeout 仅限制数据库争用。其他卷、平台、原生 App 和发布产物仍待各自验收。

Local APFS tests use real loopback FTP and private SQLite with pipe-synchronized SIGKILL after proof persistence, after intent persistence before link, after link, and after final transaction rejection. A separate offline recovery process converges, including rearming from the surviving original final alone. The test checks original inode, content digest and events. Engine hashes outside its decision lock and the SQLite reservation. Future Server callers must release any outer RPC Core lock before long-running I/O, join the old worker and retain exclusive writer ownership. The 250 ms SQLite busy timeout bounds database contention. Other volumes, platforms, native App and release artifacts retain their own acceptance gates.

停写、长度验证和 sync 后先保存完成证明，再在同一取消决定锁内安全地不覆盖发布，最后原子保存最终进度和 Completed。保存失败保留证明，重启优先离线对账，不发额外 RETR。沿用旧 HTTP v1 路径／读取，FTP 新格式与目录独立版本化，不能静默修改 `http-completions` 含义。

After quiescence, length validation and sync, persist completion proof before safe no-clobber publication under the cancellation decision lock, then atomically persist final progress and Completed. Retain proof on failure and reconcile offline before another RETR. Keep legacy HTTP v1 paths/readers; separately version FTP formats/directories without silently changing `http-completions` semantics.

[RFC 0002 的首发普通桌面范围](0002-segment-file-ownership.md#ordinary-desktop-ftp-bt) 于 2026-11-21 由维护者明确接受，适用于首发 macOS FTP。保留不覆盖、符号链接、完整性、取消、恢复和身份不匹配时的失败保留，不承诺抵御同账户恶意程序持续替换目录项，不增加管理员服务。`check → rename/link/unlink` 的残余竞态并未因此修复；不能按修改者意图区分竞态，也不能把随机目录、0700 或额外 stat 称为原子所有权。此范围不改变 M4 或旧 HTTP 的保证。产品派发仍等待发布／清理实现、SQLite 完成保存、取消及离线恢复的真实消费者验收，不能因范围接受而启用。

On 2026-11-21 the maintainer explicitly accepted [RFC 0002's first-release ordinary-desktop scope](0002-segment-file-ownership.md#ordinary-desktop-ftp-bt) for macOS FTP. Retain no-clobber, symlink, integrity, cancellation, recovery and mismatch-failure preservation without promising resistance to persistent same-account namespace tampering or adding an administrator service. This does not repair residual `check → rename/link/unlink` races, distinguish the writer's intent, or turn random names, 0700 or extra stat calls into atomic ownership. It changes neither M4 nor legacy HTTP guarantees. Product dispatch still requires implemented publication/cleanup, atomic SQLite completion, cancellation and actual offline-recovery consumers; scope acceptance cannot enable it.

<a id="implementation-and-acceptance"></a>

## 实施与验收 / Implementation and acceptance

### F1 来源凭据实现状态 / F1 origin-credential implementation status

Keychain 原子新增同时把 SQLite 已持久化的 `operation_id` 保存为 `kSecAttrGeneric` 二进制所有权标记。读取和删除在同一个 provider 查询中匹配精确引用及该标记。相同 service／account 的不同 owner 新增仍返回冲突。失败新增后的 pending 丢弃即使失败或中断，恢复也只会清理该操作实际拥有的项目。

Keychain adds atomically store the already-durable SQLite `operation_id` as a binary `kSecAttrGeneric` ownership marker. Reads and deletion match both the exact reference and marker in one provider query. A different owner adding the same service/account still receives a duplicate conflict. If discarding pending after a failed add fails or is interrupted, recovery cleans only an item owned by that operation.

2026-11-14 基于 `f8b89c6` 实现 `task.create_transfer` v1、严格 FTP 路径、真实 CLI stdin 和 TCP／HTTP 的实际 TLS 校验。macOS provider 使用独立、非同步的 Keychain 项、原子 add-only 写入及非交互查询／删除。schema 3 保留随机数据实例、版本化来源、pending 与精确 cleanup tombstone，覆盖任务激活、失败补偿、删除和重启清理。provider 在 Core 锁外运行，恢复清理在 Ready 后启动。同 ID 重试比较输入及 provider 中的秘密，冲突拒绝改密。

On 2026-11-14, implement `task.create_transfer` v1, strict FTP paths, actual CLI stdin and actual TCP/HTTP TLS assurance from `f8b89c6`. The macOS provider uses separate nonsynchronized Keychain items, atomic add-only writes and noninteractive queries/deletion. Schema 3 retains random data-instance identity, versioned origins, pending and exact cleanup tombstones for activation, compensation, removal and restart cleanup. Providers run outside Core and recovery starts after Ready. Same-ID retries compare input and provider secrets, rejecting changed passwords.

本包声明元数据创建、macOS 持久凭据和 `transfer:false`。`required_explicit_tls` 在副作用前拒绝，FTP 排队／恢复也显式返回不可用。当前只创建 revision 1，秘密更新及在途 revision 退休留给传输实现。确定性测试覆盖真实 SQLite、真实匿名 Server／CLI 入口、并发重试、锁定／缺失／拒绝、激活补偿、删除回滚及 provider 等待时的 HTTP 控制。固定 SHA 的独立审查、实际 Keychain／随包 Server／CLI、原生候选和最新 CI 由本包交付记录补充。M5 及 F2／F3／F4 保持开放。

This package advertises metadata creation, macOS durable credentials and `transfer:false`. Reject `required_explicit_tls` before side effects and explicitly return unavailable for FTP queue/resume. Create revision 1, with secret updates and in-flight retirement accompanying transfers. Deterministic tests cover real SQLite, real anonymous Server/CLI ingress, concurrent retries, locked/missing/denied providers, activation compensation, removal rollback and HTTP controls during provider waits. Delivery records add fixed-SHA independent review, actual Keychain/bundled Server/CLI, native candidates and latest CI. M5 and F2/F3/F4 remain open.

2026-11-07 的隔离编译试验通过：在 macOS arm64、Rust 1.98.1 上对上述固定 FTP／BT 特性组合生成独立锁文件，再执行 `cargo check --locked` 成功；七个关键发布包源码与固定上游源码逐字节一致。产品 Cargo 文件未改变，未连接 FTP 或 peer；这不验证 MSRV、传递许可证、密码脱敏、运行行为或原生打包。

The 2026-11-07 isolated compile probe passes on macOS arm64/Rust 1.98.1: generate a separate lockfile for the pinned FTP/BT feature combination, then run `cargo check --locked`. Seven critical published source files exactly match pinned upstream sources. Product Cargo files are unchanged and no FTP/peer connection occurred. MSRV, transitive licenses, redaction, runtime behavior and native packaging remain unverified.

| 切片 / Slice | 交付与证据 / Deliverable and evidence |
| --- | --- |
| F1 依赖与凭据 / Dependency and credentials | 固定构建、MSRV／许可证、密码日志哨兵、provider 故障与 pending 创建／重启／删除补偿；HTTP 旧调用兼容。 / Pinned builds, MSRV/licenses, secret sentinels, provider failures and pending creation/restart/removal compensation, retaining legacy HTTP. |
| F2 来源与单流 / Sources and one stream | 严格解析、匿名／认证 fixture、EPSV／PASV peer 绑定、拒绝终结回复、期限与取消；直接调用及真实 Server／CLI。 / Strict parsing, auth fixtures, passive peer binding, negative completion, deadlines and cancellation through direct and real consumers. |
| F3 恢复与完成 / Recovery and completion | 同长度来源替换、前缀重验、最多一次重启、完整进度、SIGKILL、SQLite 失败、离线对账，以及最后检查后的文件替换保护。 / Same-length changes, prefix recheck, one bounded restart, full progress, crashes, database failure, offline reconciliation and precise replacement races. |
| F4 Desktop 与首发 / Desktop and first release | 同一候选匿名／认证来源、密码不回显、两种 Server 模式、切换隔离、暂停取消／槽位释放、退出重开与最终摘要。 / One candidate covers auth, write-only secrets, both Server modes, switching, controls/slots, relaunch and hashes. |

每个实现包固定 SHA 独立审查、运行完整 Rust 门槛及最新 base/head、实际 main push CI；Desktop 另执行前端与原生验收。FTP 启用前须关闭相关文件安全及控制阻断项。方案、实现和验收分别记载，M5 不因 RFC 或编译试验完成而关闭。

Each implementation slice needs fixed-SHA independent review, full Rust gates and CI for latest base/head and the actual merged main. Desktop adds frontend/native checks. Resolve file-safety/control blockers before FTP enablement. Record design, implementation and acceptance separately; an RFC or compile probe does not complete M5.

<a id="server-offline-ftp-publication-recovery"></a>

## Server 离线 FTP 发布恢复方案 / Server offline FTP publication recovery design

本切片从 `e9cc523a6ff3fd7f2c40a9f719c99755b357b10b` 开始，在已接受的普通桌面 macOS 范围内，由普通与托管 Server 在监听或成功写出 Ready 后，离线恢复已有的 FTP prepared intent。通过实际 CLI 查询同一任务。保留 schema 6、`transfer:false`、首发 FTP／Torrent／Magnet 要求、现有 HTTP 与 M4 边界。fresh FTP、只有证明的任务、认证网络传输、FTPS 与 BT 数据派发仍不可用。FTP 来源别名、最终文件与 journal 均保留。原生 App、公证、发布与 M5 分别验收。

At base `e9cc523a6ff3fd7f2c40a9f719c99755b357b10b`, standalone and managed Server recover existing prepared FTP intents offline after listening or successfully writing Ready within the accepted ordinary-desktop macOS scope. Query the same task with the actual CLI. Retain schema 6, `transfer:false`, first-release FTP/Torrent/Magnet requirements and existing HTTP and M4 boundaries. Fresh FTP, proof-only tasks, authenticated network transfers, FTPS and BT payload dispatch stay unavailable. Retain FTP source aliases, final files and journals. Native App, notarization, release and M5 have separate acceptance gates.

### 启动与执行资格 / Startup and execution eligibility

两种模式持有同一个数据目录独占锁。一次 Core 恢复 pass 同时选择 HTTP Failed v1 receipt 和 FTP Failed 有效 prepared intent。另收集原为 Queued 或由 Downloading、Paused、Retrying 规范化到 Queued 的 FTP intent。Created、proof-only、Completed 与 orphan 均不执行恢复。候选绑定完整任务、数据实例、origin operation、attempt、原证明及已观察 intent。启动只读取有界元数据。可独立定位的单项错误通过排他启动下的完整任务及 origin CAS 隔离，保留具体诊断及证据。仓库或 schema 故障阻止启动。观察到缺失或损坏的 intent 后禁止网络回退。普通监听公告或托管 Ready 成功写出后启动后台派发。FTP 与 HTTP 使用相同 scheduler 顺序与槽位，显式 `task.start` 仍使用 HTTP 语义。启动、queue、槽位释放及冲突占用释放均可唤醒派发，终态或已隔离候选不会在本进程循环重试。

Both modes hold the same exclusive data-directory lock. One Core recovery pass selects Failed HTTP v1 receipts and Failed FTP tasks with valid prepared intents. Separately collect FTP intents from tasks already Queued or normalized to Queued from Downloading, Paused or Retrying. Created, proof-only, Completed and orphan records are ineligible. Candidates bind the full task, database instance, origin operation, attempt, original proof and observed intent. Startup reads bounded metadata. Isolate a per-task error under exclusive startup ownership using full task and origin CAS, retaining a concrete diagnostic and the evidence. Repository or schema outage prevents startup. An observed missing or corrupt intent precludes network fallback. Kick background dispatch after the standalone listening announcement or successful managed Ready write. FTP and HTTP use the same scheduler order and slots. Explicit `task.start` keeps HTTP semantics. Startup, queue, slot release and lease release can wake dispatch. Terminal or isolated candidates are not redispatched within the process.

两处 HTTP 启动扫描（Failed 选择与其余非 Completed 扫描）均使用同一个有界、无写入观测入口。先记录 receipt 的存在，再尝试不创建父目录的规范化与 v1 绑定校验。父目录缺失或无法定位时保留已观察状态、凭证与具体诊断，禁止网络回退。只有 Ready 后准入并持有租约的写路径可以创建目录。HTTP 启动选择及 claim 先通过不解码 origin JSON 的持久 FTP 归属检查，再判断 URL。归属存储错误、损坏的 FTP origin 与误写成 HTTP 的 typed source 均不可落入 HTTP 执行。

Both HTTP startup scans (Failed selection and the other non-Completed tasks) use the same bounded read-only observation. Observe the receipt's presence first, then normalize and validate its v1 binding without creating a parent directory. If the parent is missing or unavailable, keep the observation sticky and retain the receipt and concrete diagnostic. No network fallback is allowed. Directory creation belongs to an admitted post-Ready writer with a lease. HTTP bootstrap and claim check durable FTP provenance without decoding origin JSON before interpreting the URL. Provenance lookup errors, malformed FTP origins and typed sources overwritten with HTTP URLs are excluded from HTTP execution.

HTTP 在首次查询 receipt 路径时遇到权限或 I/O 错误，仍不能判断凭证是否存在。Server 保持原排队任务和诊断，阻止网络请求。后续派发重新检查路径；此前已经观察到 receipt 的任务始终走完成恢复。 / If the initial receipt metadata lookup fails with an access or I/O error, its existence is uncertain. The Server keeps the original queued task and its diagnostic and blocks network access. A later dispatch checks again. Tasks with previously witnessed receipts retain recovery-only admission.

HTTP 在原 worker 的租约内先把最终进度与 Completed 一次写入 SQLite，再离开 ServerState 锁尝试清理。该任务的原进度、活动槽位及事件保持到清理返回。原 worker 使用仅限当前 Core 和任务代次的凭证公开完成，清理出错时保留证据及诊断。排队时已观察的 HTTP receipt 在领取前校验失败，Server 对原任务持久保存 Failed，保留文件与 receipt。临时租约冲突继续等待。 / Within its original lease, the HTTP worker commits final progress and Completed in one SQLite update and attempts cleanup off the ServerState lock. Prior visible progress and slot ownership last until cleanup returns. Only the issuing Core and original task incarnation can publish the completion and its events. Cleanup errors retain evidence and diagnostics. A queued task whose observed HTTP receipt fails validation before claim durably enters Failed and keeps its files and receipt. Temporary lease conflicts leave the task queued.

无法定位的坏 orphan 会阻止实例中的 HTTP 写入与清理。独立持有有效 proof 与 prepared intent 的 FTP 候选仍可按可信父目录隔离、单 writer、完整事务比较及不覆盖规则恢复。单独有效的 proof 通过稳定文件身份拦截原对象及硬链接。需要重开记录父路径的情形为带记录叶名或可信父目录隔离。 / An unlocatable corrupt orphan blocks HTTP writes and cleanup for the instance. An independently authorized prepared FTP candidate still passes through physical parent quarantine, single-writer admission, full transaction comparison and no-clobber publication. A valid standalone proof protects its original file and hard links by stable identity. Recorded names and localized quarantine require rechecking their recorded parent paths.

### Worker、文件与事务所有权 / Worker, object and transaction ownership

Core 提供不可伪造的 owned claim 与 prepared ticket。Worker 的 SQLite 连接仅打开已存在的同实例 schema 6，沿用 250 ms busy timeout。Engine 以禁跟随方式打开记录中的真实父目录并核对物理身份，按原证明打开、持有原 final 或仅在 final 返回 ENOENT 时打开原 source。使用相对目录 fd 的 nonblocking、no-follow 叶打开。重用原 regular-file、长度、完整身份、SHA-256、实际目录项拼写与发布后复查。拒绝私有 Server 数据目录及其物理别名，不创建父目录或改写记录中的目标。

Core exposes privately constructed owned claim and prepared tickets. The worker opens only the existing schema 6 database for the same instance with a 250 ms busy timeout. Engine securely opens the recorded parent without following symlinks and checks its physical identity. It opens and holds the original final, or opens the original source only on final ENOENT, using relative, nonblocking, no-follow leaf opens. Reuse existing regular-file, length, full identity, SHA-256, exact-entry-name and postpublication checks. Exclude the private Server data directory and its physical aliases. Recovery neither creates the parent nor rewrites the recorded destination.

打开文件、目录枚举、摘要、sync 与 join 在 `ServerState` 锁外。主 Core 短锁内持久领取、rearm 和终态写入。Engine 决定锁内依次获取 worker SQLite Immediate 预约、比较完整 Downloading task、实例、active origin、attempt／原证明和当前 intent owner／authorization／revision，再执行有界命名空间决定并显式释放预约。Worker 持有该预约时不获取 Core。真实文件发布或收养成功后，原线程在其栈帧中保留 prepared ticket 与借用的成功证据，短暂获取 Core 执行最终 CAS。Core 原子保存整文件进度、Completed 与 completed journal 后才安装候选状态／槽位／事件。保留已有 committed-with-error 语义和文件。

File opens, enumeration, hashing, sync and joins run outside `ServerState`. Short authoritative Core sections commit claim, rearm and terminal disposition. Under Engine's decision lock the worker acquires its SQLite Immediate reservation, compares the full Downloading task, instance, active origin, attempt/original proof and current intent owner/authorization/revision, then performs the bounded namespace decision and explicitly releases the reservation. The worker does not acquire Core while holding this reservation. After successful publication or adoption, the same worker keeps its prepared ticket and the borrowed success evidence on its stack, briefly acquiring Core for the final CAS. Core installs candidate state, capacity and events only after whole-file progress, Completed and completed journal commit atomically. Preserve existing committed-with-error semantics and files.

失败使用与被观察阶段相符的完整 CAS。rearm 前比较旧 owner 的 intent，rearm 后比较新 revision。Completed 写入失败时可有门禁地保存无重试的 Failed。两次均被拒写时保留持久 claim、对应槽位、证据及具体诊断，支持同代 remove 或进程重启。Worker 仅传回小结果，命名空间 owner 在实际 join 之后才释放。Started、Paused、Resumed、Failed、Completed 及整文件进度由对应的已持久化变更产生。

Failure uses the full CAS for the observed stage, with the old-owner intent before rearm and the new revision afterward. A rejected Completed commit may be followed by a fenced Failed commit without retry. If both writes are rejected, retain the durable claim, its slot, evidence and a concrete diagnostic for same-incarnation removal or restart. The worker returns only a small outcome. The namespace owner releases ownership after actual join. Started, Paused, Resumed, Failed, Completed and whole-file progress follow the corresponding durable mutations.

Engine 在仍持有控制 MutexGuard 的作用域内捕获决定阶段的 unwind。已取得的 SQLite 预约先释放或随 unwind 释放，控制锁正常退出，不中毒。已发生的发布事实仍保留并尝试 sync，随后返回具体失败，FinishOnDrop 唤醒等待者。Core 临界区之外的 worker panic 可在实际 join 后以原 fence 结算。共享 Core 锁中毒按进程失败处理。

Engine catches decision-stage unwind inside the scope of the live control MutexGuard. An acquired SQLite reservation is released explicitly on ordinary returns or dropped during unwind before the control guard exits normally. If publication already happened, retain the committed fact and attempt sync. Return a concrete failure and let FinishOnDrop wake waiters. A worker panic outside a Core critical section can be settled with the original fence after join. A poisoned authoritative Core lock is a process fail-stop.

### 控制、删除与退出 / Controls, removal and process exit

同一恢复操作串行处理 pause/resume。在全局锁之外等 Engine 实际 park，持久保存原已证明的整文件进度与 Paused 后释放槽位，保留命名空间占用。Resume 有容量且完整原 Downloading 快照持久恢复后才唤醒同一个 worker。暂停写入失败解停，恢复写入失败保持 park。所有更改使用原预期快照。未进入 Engine 的提早结束以原子 sealing 唤醒等待者；已启动操作由 Engine 的 FinishOnDrop 结束。

Serialize pause/resume for one recovery operation. Wait for Engine to park outside the global lock, durably save proven whole-file progress and Paused, then free capacity while retaining the namespace lease. Resume wakes that same worker only after successful admission and durable restoration of its exact original Downloading snapshot. Failed pause persistence unparks the worker. Failed resume persistence keeps it parked. All changes use their original expected snapshots. Atomic sealing wakes waiters when an operation ends before Engine starts. Engine's FinishOnDrop owns started controls.

Coordinator 在其 mutation 内保存 exact origin operation 并封住同代领取，之后在 `ServerState` 锁外取消并等待实际 join。10 秒超时返回可重试错误，保留占用与代际门禁。同 ID 重建与重叠删除不可越过原 operation fence。若取消先胜则不发布；发布先胜按真实结果结算并保留最终文件。Join 后沿用 typed remove、orphan journal 与凭据 tombstone。托管 EOF／Shutdown 仍为进程退出，不按移除处理。Desktop 现有 2 秒 kill/wait 保留。重启须先回收旧进程并取得数据目录独占锁。

Coordinator captures the exact origin operation within its mutation gate and closes admission for that incarnation. Cancellation and actual join wait occur outside `ServerState`. A ten-second timeout is retryable and preserves ownership and the incarnation gate. Overlapping removals and ID reuse cannot cross the original fence. Cancellation winning first prevents publication. If publication wins, honor the actual outcome and retain the final. After join, preserve typed removal, orphan journals and credential tombstones. Managed EOF/Shutdown remains process exit. Desktop retains the existing two-second kill/wait behavior. Restart requires the former process to be reaped and exclusive ownership of the data directory.

在准许通用 RPC 的同一个锁边界内，先判定 typed／已观察归属，再考虑 legacy 回退，含 pending、claiming、已 join 待结算、removing 与损坏 origin。通知同样只处理一次，归属读取故障返回明确错误。Scheduler 继续按全部 active 槽位计算 HTTP cap。FTP claim、pause、resume、complete、fail、remove 的持久容量变化后刷新已有 HTTP worker 的 cap。

Check typed and observed provenance before legacy fallback at the same lock boundary as generic RPC dispatch, including pending, claiming, joined but unresolved, removing and malformed origins. Route notifications once and return an explicit provenance error on lookup failure. The scheduler continues to derive HTTP caps from all active slots. Refresh existing HTTP workers after any durable slot change from FTP claim, pause, resume, complete, fail or remove.

### HTTP 与 FTP 命名空间保护 / HTTP and FTP namespace protection

Storage 的有界只读 journal header 独立返回 instance、operation、task ID、version、owner、authorization、revision 和 phase，不解码 Engine plan。Core 将严格解码的 plan 与可比较的独立列核对后，才产生 orphan 的只读命名保护；活动记录另核对 origin、attempt、完成证明与原 producer。缺失 header 与已存在但损坏的 header 分开处理。plan 不包含独立的历史 phase／revision 见证，不能据此声称任意数据库历史防篡改。

Storage returns a bounded read-only journal header containing instance, operation, task ID, version, owner, authorization, revision and phase independently of Engine plan decoding. Core compares the strict plan with the independent shared columns before deriving read-only orphan name protection. Active records also match origin, attempt, completion and the original producer. Missing headers differ from malformed present headers. The plan provides no independent historical phase/revision witness and cannot establish general database-history tamper resistance.

只读保护目录涵盖全部保留的有效 prepared、completed、orphan journal，以及独立验证的完成证明所指向的原文件。Engine 的 opaque 投影私下保留绑定父目录与原记录叶名。每次 HTTP 准入在 ServerState 锁外按物理父目录探测当前记录目录项，保护 APFS 别名和后来替换到原名称的对象，同时按原稳定文件身份保护跨目录 hard link。短锁内核对同一份保护版本与租约 owner。目录本身不能赋予 FTP I/O 权限。

The read-only catalog covers all retained valid prepared, completed and orphan journals plus the original identity from independently validated completion proof. Engine's opaque projection retains the bound parent and recorded leaves privately. Every HTTP admission probes the current recorded entries in the physical parent outside ServerState, including APFS aliases and later replacements at recorded names. It also checks original stable file identity for cross-directory hard links. The short admission lock verifies the same protection version and lease ownership. The catalog cannot grant FTP I/O authority.

任何仍可恢复且和 active origin 绑定的 prepared intent 都排除其物理父目录内的 HTTP 写入。即使记录叶名缺失、当前 Failed 或 worker 已 join，排除也持续到持久 Completed 或 typed remove。该屏障独立于 FTP 活动／暂停 writer 的租约。一个父目录可有多个待执行 owner，同一时间只有一个 FTP writer。可恢复 Failed intent 可能使同目录的 HTTP 写入等到证据解决、重启恢复或移除。其他目录可并发。Completed 或 orphan 只保留当前记录名下已存在对象与原文件身份的保护。无父目录排除且目录项互不冲突时，同目录 HTTP writer 可并发。

Every recoverable prepared intent with an active origin excludes HTTP writes in the bound physical parent, including missing recorded names, Failed tasks and already joined workers. This exclusion persists until durable Completed or typed removal, independently of the active/paused FTP writer lease. A parent can have multiple pending owners and one FTP writer. A recoverable Failed intent can hold same-directory HTTP writes until resolution, restart recovery or removal. Other directories can proceed. Completed or orphan protection narrows to the existing objects at recorded entries and the original file identities. Disjoint HTTP writers in one directory can proceed when there is no parent exclusion.

缺失 HTTP 名称之间的同父目录预约使用 macOS 原生、非本地化的大小写／规范等价比较；已有对象及 FTP 记录名仍以实际文件系统查找和物理身份为准。当前 APFS 用例覆盖大小写、组合／分解及多级路径；CoreFoundation API 不承诺任意卷与 Unicode 版本的完整文件名等价，区分大小写的卷可能额外串行。该比较不暴露或折叠 FTP 私有叶名。[CoreFoundation 比较标志](https://developer.apple.com/documentation/corefoundation/cfstringcompareflags/comparenonliteral)

Reservations between absent HTTP names under one physical parent use macOS's nonlocalized case/canonical-equivalence comparison. Actual filesystem lookup and identity remain authoritative for present objects and recorded FTP names. Native APFS tests cover case, composed/decomposed names and nested paths. CoreFoundation does not promise complete filename equivalence for arbitrary volumes and Unicode versions; case-sensitive volumes can serialize additional work. This comparison neither exposes nor folds private FTP leaves. [CoreFoundation comparison flags](https://developer.apple.com/documentation/corefoundation/cfstringcompareflags/comparenonliteral)

全部 HTTP 写入与清理均持有租约，包括稳定 partial、sidecar、final、私有 receipt、遗留任务删除及 Ready 后 Completed receipt 清理。legacy mutation 在锁外探测之前持有进程内 incarnation token，贯穿任务删除、清理及 ID 复用门禁。即使后继任务字段完全相同，原请求也不能重试到后继代。新建 legacy 或 typed 任务都经过旧清理门禁。

Lease every HTTP write and cleanup, including the stable partial, sidecar, final, private receipt, legacy task removal and post-Ready Completed receipt cleanup. A legacy mutation captures its in-process incarnation before the off-lock probe and keeps the gate through task removal, cleanup and ID reuse. The original request cannot retry against a successor, even one with identical fields. Legacy and typed creation both honor pending legacy cleanup.

按实际见证分类每条 observed-invalid 记录。可信的独立证明可定位时，隔离已绑定的物理父目录并保留文件身份。无法建立可信位置时记录数据实例级错误，包括完全不可解码的 orphan、能解码但与 journal 元数据不符的 orphan、只剩 observed marker 且没有可信位置的 active 记录。Ready、get/list 等读取仍可用，无法安全定位的 HTTP 写入／清理返回具体错误。空保护目录保留 Linux 正常 HTTP 准入；非空目录的身份或探测错误须拒绝受影响写入并报告原因。普通桌面残余的同账户路径检查到系统调用竞态仍按 RFC 0002 处理。

Classify every observed-invalid record by its actual evidence. A trustworthy independent proof localizes quarantine to its bound physical parent and retains file identity protection. When no trustworthy location survives, report an instance-level error. Cases include an undecodable orphan, a decoded orphan whose binding disagrees with journal metadata, and an active marker with no reliable location. Ready, get/list and other reads stay available. Unsafe HTTP writes and cleanup return concrete errors. An empty catalog preserves normal Linux HTTP admission. Identity or probe errors with a nonempty catalog explicitly reject affected writes. RFC 0002 still governs residual ordinary-desktop races between a path check and a same-account filesystem call.

### 验收 / Acceptance

[实施计划](../superpowers/plans/2026-11-23-ftp-server-recovery.md) 记录接口、直接红绿测试与完整门槛。使用私有 SQLite／APFS／下载目录、真实 FTP producer、管道同步 kill＋wait 和离线原站，以真实普通／托管 Server 和 CLI 覆盖仅 source、仅原 final、两名称同 inode、Failed pending、原 inode／SHA-256／整文件进度／Completed journal／单次事件及零额外 RETR 或凭据读取。私有阻塞注入验证托管 Ready 在六秒内、认证 get/list/control 保持可用。另验收复合启动、容量与控制竞态、写拒绝、真实 join、同 ID 重建、文件／父目录替换、APFS 大小写／规范化、hard link、跨协议写入和清理、不可定位损坏及非 macOS 明确 unsupported。保持 ADR 0003、0004、0007 的 HTTP 安全和恢复契约。macOS CI 增加 Server unit、managed、persistence 门槛。此切片已有源代码与固定 SHA 的本机实现／审查记录；冻结 workspace、全分支审查及合并前后 CI 按实施计划和本包 PR 留证。原生 Desktop 与新 FTP 网络传输仍独立验收。

The [implementation plan](../superpowers/plans/2026-11-23-ftp-server-recovery.md) records interfaces, direct red/green tests and full gates. Use private SQLite/APFS/download directories, a real FTP producer, pipe-synchronized kill and wait, and an offline origin. Exercise actual standalone/managed Server and CLI for source-only, final-only, both names with the original inode, Failed pending, original inode/SHA-256/full progress/Completed journal/one event, and zero additional RETR or credential reads. A private blocked verifier checks managed Ready within six seconds and responsive authenticated get/list/control. Also verify mixed startup, capacity and control races, write refusal, actual join, ID reuse, file/parent replacement, APFS case/normalization, hard links, cross-protocol writers and cleanup, unlocalizable corruption and explicit unsupported recovery off macOS. Preserve the HTTP safety and recovery contracts of ADRs 0003, 0004 and 0007. Add the Server unit, managed and persistence gates to macOS CI. This slice has implementation and fixed-SHA native review records. Frozen workspace, whole-branch review and pre/post-merge CI are recorded through the plan and this package’s PR. Native Desktop and fresh FTP network transfers retain separate acceptance.

## 新 FTP Server 派发与前缀恢复 / Fresh FTP Server dispatch and prefix recovery

本节补足新 FTP RETR worker 的 Server 接线契约。首个实现只在 macOS 覆盖 `plain` FTP、单文件下载、匿名及用户名／密码认证；`required_explicit_tls`、隐式 `ftps://` 和 FTPS 数据通道保持独立能力，不因普通 FTP 接线而启用。其他平台在 no-clobber publication、namespace protection 与凭据 provider 完整支持并经过对应平台验收前，必须保持 `ftp.transfer=false` 且显式 unsupported。

This section completes the Server wiring contract for fresh FTP RETR workers. The first implementation covers plain FTP single-file downloads with anonymous or username/password authentication on macOS only. `required_explicit_tls`, implicit `ftps://` and protected FTPS data channels remain separate capabilities and are not enabled by ordinary FTP wiring. Other platforms must keep `ftp.transfer=false` and explicitly unsupported until no-clobber publication, namespace protection and credential-provider support are complete and pass platform acceptance.

### 暂存定位记录 / Staging locator record

Storage 为新鲜 FTP staging attempt 持久化有界、无秘密、严格版本化的 `ftp-staging/v1` 记录。记录分别绑定当前 writer owner generation 和产生当前 proof 的 generation；二者必须独立保存，因为重启接管会 CAS 更新 owner generation，同时保留旧 checkpoint proof。初始 `reserved` 状态没有 proof generation；初始零字节 proof 与 `held` locator 一起保存后，proof generation 才绑定到 producer generation。记录还绑定 Server 数据实例、origin operation、task ID、目标父目录物理身份、单一 staging leaf，以及 `held` 状态下的 staging 文件身份。它还要和当前 typed origin、凭据引用及 revision、proof 内的目标／来源／父目录／文件身份逐项相符；密码、用户名、FTP 命令和凭据值不得进入记录。`reserved` locator 与 attempt claim 在同一事务提交；`held` locator、`ftp-held-prefix/v1` proof 及 TaskView 进度在同一事务提交。读取有固定字节上限，使用拒绝未知字段的版本化结构，并拒绝未知版本、空值、过长 leaf、路径分隔符和叶名不合法的记录。

Storage persists a bounded, secret-free, strictly versioned `ftp-staging/v1` record for each fresh FTP staging attempt. Bind the current writer owner generation separately from the generation that produced the current proof. Keep them separate because restart handoff CAS-updates the owner generation while retaining the old checkpoint proof. The initial `reserved` state has no proof generation. Bind the producer generation only when the initial zero-byte proof and `held` locator are saved together. Also bind the Server data instance, origin operation, task ID, physical destination-parent identity, one staging leaf and, in `held` state, the staging file identity. Cross-check every value against the current typed origin, credential reference/revision and the proof's destination/source/parent/file identity. Engine creates an opaque, bounded, versioned reservation token from the typed origin binding, a held destination-parent handle and one validated staging leaf before Storage commits the initial `reserved` locator. The token binds the parent identity and leaf without claiming the leaf is absent or opening/creating it. Engine exposes a read-only name/parent protection from this token for `reserved` only after comparing the token's binding with the independently supplied current typed origin; for `held`, it combines the token with a prefix-proof projection bound to the current owner and proof generation and the proof-derived file identity. Core and Storage may consume these Engine projections but must not synthesize Engine identities or namespace protections from locator fields. Neither projection carries publication authority. Never store passwords, usernames, FTP commands or credential values. Commit the reservation token and `reserved` locator atomically with the initial attempt claim; commit the `held` locator, `ftp-held-prefix/v1` proof and TaskView progress together. Apply a fixed read-size limit and versioned structures that reject unknown fields, unknown versions, empty values, oversized leaves, separators and invalid leaf names.

staging leaf 必须是目标父目录内的单个私有名称，绝不从 RPC 或来源 URL 接受路径。worker 安全打开目标父目录、生成 leaf 并取得 Engine reservation token。先在内存 DownloadNamespace 注册父目录/名称预约，避免并发 writer 获准，再把 attempt claim 与包含该 token 的 `reserved` locator 原子持久化；持久化失败则释放内存预约。随后使用持有的父目录句柄、exclusive create 和 no-follow 语义创建空文件、同步并捕获文件身份，提交零字节 proof 和 `held` locator。只有该事务成功后才允许解析远端或发起 RETR。每次可信 checkpoint 先同步同一持有文件，再在单个事务内提交更新 proof、locator 与整文件进度。重启选择必须分开返回 `reserved` 候选和带 proof 的 `held` prefix 候选，并把两者都纳入任务恢复选择。重启时先解码有界 reservation token、CAS 领取新 owner generation、构造 Engine 只读名称/父目录保护并在 Ready 前注册。只有 Ready 后 worker 才可打开父目录、验证物理身份并检查 reserved leaf 是否不存在；仅能通过 exclusive-create/no-follow 重新创建。若父目录变化或 reserved leaf 已存在，保留并隔离，不打开覆盖、不删除或 RETR。

The staging leaf is one private name under the destination parent and is never accepted from RPC or the source URL. The worker safely opens the destination parent, generates a leaf and obtains the Engine reservation token. Register the in-memory DownloadNamespace parent/name reservation before competing writers can be admitted, then atomically persist the initial attempt claim with a `reserved` locator containing that token. If persistence fails, release the in-memory reservation. It creates an empty file through the held parent-directory handle with exclusive-create and no-follow semantics, syncs it and captures its identity, then commits a zero-byte proof and `held` locator. It may resolve the remote or issue RETR only after that transaction succeeds. For each trusted checkpoint, sync the same held file, then commit the updated proof, locator and whole-file progress in one transaction. Startup selection returns separate `reserved` candidates and proof-bearing `held` prefix candidates, and includes both in task recovery. On restart, first decode the bounded reservation token, CAS-claim a new owner generation, construct the Engine read-only name/parent protection and register it before Ready. Only after Ready may the worker open the parent, verify its physical identity and check whether a reserved leaf is absent. Recreate it only with exclusive-create/no-follow semantics. If the parent changed or the reserved leaf already exists, retain and quarantine it. Never open over it, delete it or issue RETR.

locator 不授权发布；它只允许 Ready 后 worker 在 `destination` 的父目录中按叶名重新定位候选对象。启动扫描只读取有界数据库元数据，不创建目录、不打开或摘要文件、不读取凭据、不访问网络。每个可恢复的 prefix-only attempt 在 Ready 前取得独立的父目录排除和命名保护；保护持续到该 attempt 被安全恢复并转为持久 publication intent、持久 Completed，或 typed remove 在旧 worker 实际 join 后完成。若记录损坏但物理父目录可独立确认，只隔离该父目录并保留叶名／原文件身份；若无法可信定位，则记录 instance-level 错误并拒绝可能覆盖受影响对象的写入与清理。任何按新协议应为 prefix-only attempt 持久化 locator 却缺少记录的 attempt，都必须隔离，不能按 fresh RETR 处理。schema v6 到 v7 迁移不得伪造 locator；旧的 publication-only 历史记录继续由现有 publication 契约处理，不能作为新鲜 RETR 候选。真正的新任务尚无 attempt 记录，可以原子创建 `reserved` locator。

A locator grants no publication authority. It only lets a post-Ready worker locate the candidate by leaf under the destination's parent. Startup reads bounded database metadata only: it does not create directories, open or hash files, read credentials or access the network. Each recoverable prefix-only attempt acquires an independent parent exclusion and named protection before Ready. Keep protection until the attempt is safely resumed and represented by a durable publication intent, reaches durable Completed, or typed removal finishes after the old worker has actually joined. If a record is corrupt but its physical parent can be independently established, quarantine that parent and retain the leaf/original identity. If it cannot be located reliably, record an instance-level error and reject writes or cleanup that might overwrite affected objects. An attempt that should have a locator under this protocol but lacks one must be quarantined and never treated as fresh RETR. The schema v6-to-v7 migration must not invent locators. Existing publication-only history remains governed by the current publication contract and is not a fresh RETR candidate. A genuinely new task with no attempt record may atomically create a `reserved` locator.

### 进程 owner 与凭据读取 / Process ownership and credential reads

重启接管必须先确认旧 Server 已退出并持有同一数据目录独占锁，再通过 Storage CAS 领取新 generation。每次 claim/rearm 在同一 CAS 事务内更新 locator 的 owner generation，且保持旧 proof generation、proof 和原文件身份不变。Ready 前，reserved attempt 必须 CAS 领取新 owner generation，并从 reservation token 生成只读名称/父目录保护；held attempt 先 CAS 领取新 owner generation，再用新 owner generation、旧 proof generation 和 reservation token 请求 Engine prefix protection projection，然后建立父目录排除与 named protection。两者都必须先用当前 typed origin 独立比对 token binding，并在对应保护登记后才能 Ready。不能先以旧 generation 为 held proof 创建保护。新 checkpoint 与 held locator 一起持久化后，才把 proof generation 更新为当前 owner generation。新 worker 取得目标槽位和 FTP 父目录租约后，在 Core 锁外解析来源、验证本地对象并执行网络／摘要工作。任何退出、取消、失败或移除路径都必须先停止写入并实际 join，之后才能释放文件句柄、父目录排除、名称保护、目标预约或调度槽位。join 超时保留这些占用。相同 task ID 的新 incarnation 不能越过旧 operation 的 join 与 typed-remove 门禁。

Restart handoff requires the former Server to be reaped and the new process to hold the same exclusive data-directory lock before claiming a new generation through Storage CAS. Each claim/rearm updates the locator's owner generation in the same CAS transaction while preserving the old proof generation, proof and original file identity. Before Ready, a `reserved` attempt first CAS-claims a new owner generation, then derives read-only name/parent protection from its reservation token after independently matching the token binding to the current typed origin. A `held` attempt also first CAS-claims a new owner generation, then requests an Engine prefix-protection projection using the new owner generation, old proof generation and reservation token, and then establishes parent exclusion and named protection. Both states may signal Ready only after protection registration. Do not project a held proof using the old generation. Only when a new checkpoint and held locator are persisted together does the proof generation advance to the current owner generation. After acquiring the destination slot and FTP parent lease, the worker resolves the source, validates local objects and performs network/hash work outside the Core lock. Every exit, cancellation, failure or removal path stops writes and actually joins before releasing file handles, parent exclusions, named protections, destination reservations or scheduler slots. A join timeout retains all ownership. A new incarnation with the same task ID cannot pass the old operation's join and typed-remove gate.

worker 仅在 RPC 连接的 Server TLS 身份验证完成且 attempt owner/revision 已确认后，才在 Core 锁外按精确 credential reference 从 Keychain provider 读取密码。provider 缺失、锁定、拒绝或引用／revision 不匹配都产生可见的认证配置失败，不得匿名回退。密码仅传给 FTP Engine session，生命周期不超过该 session，并且不进入错误、事件、日志或 Debug。匿名任务不读取 provider。密码提交仍只允许经过验证的 TLS；FTP 数据连接自身按 `plain` 模式运行，不能把认证 RPC 的 TLS 描述误报为 FTPS。

The worker reads a password from the Keychain provider by exact credential reference only after Server TLS identity verification and attempt-owner/revision validation, and does so outside the Core lock. A missing, locked or rejecting provider, or a reference/revision mismatch, is a visible credential-configuration failure; never fall back to anonymous access. Pass the password only to the FTP Engine session and keep its lifetime within that session. Do not put it in errors, events, logs or Debug output. Anonymous tasks do not read the provider. Password submission still requires verified TLS. FTP data connections run in `plain` mode; do not misdescribe TLS on the credential RPC as FTPS.

### 派发、控制与验收 / Dispatch, controls and acceptance

Registry 只为 `ftp` 显式选择带类型化恢复／控制输入的 factory；保持 HTTP factory 和既有 `TransferSessionRequest` struct literal 兼容，默认不支持的新 factory 方法必须明确返回 unsupported。普通 `task.queue` 与自动 scheduler 经同一条真实 FTP 派发路径；不按 fixture 地址分支。FTP worker 与 HTTP 共用 scheduler 容量和顺序，DNS、凭据、连接、摘要、文件 I/O、等待及 join 均不持有 Core／ServerState 锁。`task.start` 的 HTTP 专用语义不改变。

Registry explicitly selects an `ftp` factory with typed recovery/control inputs. Preserve the HTTP factory and existing `TransferSessionRequest` struct literals; default unsupported factory methods must return an explicit unsupported result. Ordinary `task.queue` and automatic scheduling use the same real FTP dispatch path; do not branch on fixture addresses. FTP workers share scheduler capacity/order with HTTP. DNS, credentials, connections, hashing, file I/O, waits and joins never hold Core/ServerState locks. Keep `task.start`'s HTTP-only semantics unchanged.

暂停与恢复、取消及移除对同一任务串行化。Engine 的 pause 返回明确的 boundary-acknowledged 结果。若暂停赢得竞态，Server owner 才能在同一串行控制操作内取消该已停驻 session 并实际 join。仅当 Server 已观察到该 session 返回 pause acknowledgement 且 Server 发出的 stop 导致终态 `Cancelled` 时，才把它识别为内部 pause-stop。若 pause 输给自然完成或其他终态，按原 completion/error 路径处理，不生成 checkpoint。join 后只能使用 session 返回的原始 staging／parent handles 和同一边界 progress，创建新的 Engine control 并调用 `ftp::checkpoint`。该函数重核父目录／文件身份、精确长度与前缀摘要，并同步原文件。不得在线克隆 Unix 文件描述符供摘要或同步使用，因为克隆句柄共享 open-file-description offset。Core 在单个 SQLite 事务中 CAS 验证 attempt，将 proof、held locator、整文件 progress 与 Paused 状态一起提交；事务成功后才释放 Scheduler slot 并让 pause RPC 返回成功。恢复时重新领取 owner generation，以已保存 proof 和原句柄创建新 session，Engine 在追加前重验 prefix。<br>

Serialize pause, resume, cancellation and removal for one task. Engine pause returns an explicit boundary-acknowledged result. Only if pause wins the race may the Server owner cancel the parked session and actually join it within the same serialized control operation. Classify terminal `Cancelled` as an internal pause-stop only when Server observed the pause acknowledgement and Server itself issued the stop. If pause loses to natural completion or another terminal result, follow the original completion/error path without creating a checkpoint. After join, use only the original staging/parent handles returned by the session and progress from the same boundary. Create a fresh Engine control and call `ftp::checkpoint`. It rechecks parent/file identity, exact length and prefix digest, then syncs the original file. Do not clone a Unix file descriptor for hashing or syncing while the worker is live because cloned handles share the open-file-description offset. In one SQLite transaction, Core CAS-validates the attempt and commits the proof, held locator, whole-file progress and Paused state together. Release the Scheduler slot and return pause success only after that transaction succeeds. On resume, claim a new owner generation and create a new session using the saved proof and original handles. Engine revalidates the prefix before appending.

若暂停 acknowledgment 输给终态，按终态处理。Server owner 线程负责 Engine session 的实际 join；RPC 通过有期限的 joined receipt 等待，期限为 10 秒。期限超出时返回错误，但 owner 继续持有 handles、namespace lease、目标预约与 Scheduler slot，直至确认 join 和持久化处置完成。若 checkpoint/SQLite 保存返回错误，先重读 attempt 与 task 状态以辨认事务是否已提交；精确匹配新 proof 和 Paused 状态时将其按成功对账。若旧状态仍在，held 文件必须在允许任何恢复前按旧 proof 调用 `repair_uncommitted_tail`，把未提交尾部截回可信长度并 sync。成功修复后，Core 必须在不修改旧 proof／proof generation 的事务中持久化 Paused、旧 proof 的整文件 progress 和可见诊断，表示 pause 已回到最后一个已提交 checkpoint；该处置不启动网络或重试 failed checkpoint。只有此事务成功后才能释放 scheduler slot 和 lease。repair 或该状态事务失败、或数据库重读失败时保留 joined/unresolved owner 及所有文件／namespace／调度占用，不允许 resume、RETR 或自动重试。reserved attempt 在零字节 proof 首次保存失败时没有旧 proof 可用于修复，因此保留现有 staging 并隔离，不删除或启动网络。取消唤醒所有等待、停止并 join worker，之后才可释放租约。下载失败由 Scheduler 计数且每次 attempt 最多一次网络重试。数据 EOF、正向最终 FTP 回复、已知与实际长度一致、完成 proof 验证及 publication intent 持久化全部成功后，才可 no-clobber 发布，并在一个事务内保存 final progress 与 Completed。HTTP 目标、partial、sidecar、receipt 和 legacy cleanup 的既有保护必须继续成立。<br>

If pause acknowledgement loses to a terminal state, follow that terminal path. A Server owner thread performs the actual Engine-session join. RPC waits for a joined receipt with a 10-second deadline. On timeout, return an error while the owner retains handles, namespace lease, destination reservation and Scheduler slot until join and durable disposition are confirmed. If checkpoint/SQLite save returns an error, reread the attempt and task to determine whether the transaction committed. Reconcile an exact match for the new proof and Paused state as success. If the old state remains, pass a held file to `repair_uncommitted_tail` with the old proof before any recovery is allowed, truncating and syncing the uncommitted tail to its trusted length. After successful repair, Core must durably commit Paused plus the old proof's whole-file progress and an actionable diagnostic without changing the proof or proof generation. This disposition returns to the last committed checkpoint and performs no network operation or retry of the failed checkpoint. Release scheduler capacity and leases only after this transaction succeeds. If repair, this state transaction or the database reread fails, retain the joined/unresolved owner and all file/namespace/scheduler ownership. Do not resume, issue RETR or retry automatically. A reserved attempt has no old proof if saving its first zero-byte proof fails, so retain and quarantine its staging object without deleting it or starting network I/O. Cancellation wakes all waits and stops and joins the worker before releasing leases. The Scheduler owns download-failure counts with at most one network retry per attempt. Publish with no-clobber only after data EOF, a positive final FTP reply, matching known/actual lengths, verified completion proof and durable publication intent. Save final progress and Completed in one transaction. Preserve existing HTTP protections for destinations, partials, sidecars, receipts and legacy cleanup.

直接测试覆盖 locator 版本／大小限制、proof 与 locator 不匹配、重启 owner handoff、旧 writer 未 join、文件／父目录／leaf 替换、无身份 leaf、可信尾部修复、来源变化、凭据缺失／锁定／拒绝、密码日志哨兵、暂停／取消／join 超时和 namespace 冲突。macOS 上真实 standalone 与 managed Server/CLI 通过匿名和 TLS 认证创建、排队并下载受控 FTP 文件，核对 SHA-256、整文件进度、SQLite Completed 与事件；另覆盖暂停恢复、取消、进程强退重启、源站离线时无额外 RETR，以及 HTTP 并行回归。仅当某平台通过完整真实消费者与 no-clobber publication、namespace protection、凭据 provider 行为验收后，才可在该平台将 `ftp.transfer` 设为 true；未完成平台能力验证的系统保持 `false` 和显式 unsupported。FTPS、Desktop 原生入口和 BT 数据下载各自保留独立验收。

Direct tests cover locator version/size limits, proof/locator mismatch, restart owner handoff, an unjoined old writer, file/parent/leaf replacement, an unbound leaf, trusted-tail repair, source changes, missing/locked/rejecting credentials, password-log sentinels, pause/cancel/join timeout and namespace collisions. On macOS, real standalone and managed Server/CLI tests create, queue and download controlled FTP files anonymously and with TLS-authenticated credentials, verifying SHA-256, whole-file progress, SQLite Completed and events. Also cover pause/resume, cancellation, forced-process restart, no extra RETR with an offline origin, and concurrent HTTP regression. Enable `ftp.transfer` only on platforms that pass full real-consumer, no-clobber publication, namespace protection and credential-provider acceptance; keep it `false` and explicitly unsupported on platforms without verified support. FTPS, native Desktop entry points and BT payload download retain separate acceptance.

对于已写入完成凭证、尚未写入首份发布意图的任务，Server 在 Ready 前仅通过有界元数据核对完成凭证、旧前缀、staging locator 与当前来源。它在 Ready 后使用持有的父目录和原 staging 文件，在源站离线时完成校验与发布。首份意图保存前确认目标名空闲；原文件或定位证据缺失时保留文件并显示诊断。旧版本仅有凭证且没有 locator 的任务保留文件身份保护。每个新领取的网络 owner 最多消耗一次额外连接；普通失败会结束本次尝试。

When a completion proof survives a crash before the first publication intent, Server compares the bounded completion, prefix, staging locator and current origin before Ready. After Ready it opens the original staging object under the held parent and verifies and publishes it offline. Check that the destination name is free before saving the first intent. Missing evidence or a missing original object retains the files and produces a task diagnostic. Legacy proof-only records retain physical-file protection. Each newly claimed network owner has one additional connection attempt at most. Ordinary failure ends that attempt.

## Desktop FTP preview / Desktop FTP 预览

Desktop Add Sheet 允许选择 HTTP/HTTPS 或 FTP。FTP 仅在 `server.capabilities.ftp.transfer_preview` 或经完整验收的 `ftp.transfer` 明确为 true 时提交类型化 v1 `task.create_transfer`。macOS Server 默认注册 FTP dispatcher，并仅在 registry 实际存在该 factory 时报告 `ftp.transfer=true`；旧 Desktop 使用的 `ftp.transfer_preview` 保留为同一已注册能力的兼容别名。非 macOS 不注册该 dispatcher，保持两个 capability 为 false；传入旧 preview 开关时明确 unsupported。能力缺失、查询失败或旧 Server 均按 FTP 不可用处理，不回退到 `task.create`。

The Desktop Add Sheet offers HTTP/HTTPS or FTP. Submit typed `task.create_transfer` v1 only when `server.capabilities.ftp.transfer_preview` or fully accepted `ftp.transfer` is explicitly true. macOS Servers register the FTP dispatcher by default and report `ftp.transfer=true` only when the registry contains that factory. The legacy `ftp.transfer_preview` field remains a compatibility alias for older Desktop clients. Non-macOS builds do not register the dispatcher and keep both capabilities false; the old preview switch is explicitly unsupported there. Missing capability, query failure, or an older Server disables FTP and never falls back to `task.create`.

FTP username and password use separate form fields and the versioned authentication object; never embed userinfo in the source URL. Anonymous mode sends no credentials. Require the Desktop-owned pinned TLS route for managed Server and a verified `tls://` route for an external Server before sending password fields. Display the plaintext FTP-origin warning before submission. Keep credentials only in component memory through the request and clear them on success, failure, closing the sheet or switching connection context. Never store them in settings, task state, errors, logs or notifications.

FTP username/password are separate form fields and use the versioned authentication object; never embed userinfo in the source URL. Anonymous mode sends no credentials. Require the Desktop-managed pinned TLS route or a verified external `tls://` route before sending passwords. Show the plaintext FTP-origin warning before submission. Keep credentials only in component memory through the request, and clear them on success, failure, sheet close or connection-context change. Never store them in settings, task state, errors, logs or notifications.

Reuse the existing local folder picker, external Server absolute-path field, filename allocation and created-ID queue-retry behavior. Persist the returned task ID before queueing so a failed queue retries only `task.queue`. Changing protocol or closing the sheet invalidates pending form state. FTP filename suggestions come from the typed URL path only and are never fetched from the unauthenticated/plain FTP origin before a task exists. HTTP/HTTPS creation and queue retry remain unchanged.

Reuse the local folder picker, external Server absolute-path field, filename allocation and created-ID queue retry. Save the returned task ID before queueing so a failed queue retries only `task.queue`. Protocol changes and sheet closure invalidate pending form state. Suggest FTP filenames from the typed URL path without contacting the unauthenticated/plain FTP origin before task creation. Preserve existing HTTP/HTTPS behavior.
