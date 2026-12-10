# Desktop FTP Preview / Desktop FTP 预览

基线：`b60e54721cfd2e3930a8e9767ff9e3f67a1dcd7b`，PR #105。托管 Desktop Server 默认启用独立 `ftp.transfer_preview` capability；外部 Server 只有显式 preview capability 或正式 `ftp.transfer` 能力时才显示可用 FTP。正式 `ftp.transfer` 仍为 false。

Baseline: `b60e54721cfd2e3930a8e9767ff9e3f67a1dcd7b`, PR #105. Desktop-managed Server enables the separate `ftp.transfer_preview` capability by default. External Servers enable FTP only through the explicit preview capability or accepted `ftp.transfer`. The production capability remains false.

## 行为 / Behavior

- Add Sheet 提供 HTTP/HTTPS 与 FTP 分段协议选择。服务器 capability 查询失败或缺少显式 FTP 能力时，FTP 不可选。FTP 不回退到 legacy `task.create`。
- The Add Sheet provides HTTP/HTTPS and FTP segmented protocol selection. FTP is unavailable if capability lookup fails or the Server does not explicitly advertise FTP. FTP never falls back to legacy `task.create`.
- FTP URL 使用独立用户名／密码字段及 anonymous/password 类型化认证。拒绝 URL userinfo、query、fragment、控制字符和错误协议。path mode 默认 `login_relative`，可显式选择 `absolute`。
- FTP URLs use separate username/password fields and typed anonymous/password authentication. Reject userinfo, query, fragment, control characters and invalid schemes. Default `path_mode` to `login_relative` with an explicit `absolute` option.
- 密码只在 verified TLS 的 Tauri RPC 路由上发送。提交前显示 FTP 源站会收到明文用户名／密码的警示。密码只保留于组件内存，并在成功、失败、关闭表单、切换连接上下文或协议时清除。
- Send passwords only via verified TLS Tauri RPC routes. Before submission, disclose that FTP origins receive the username/password unencrypted. Keep credentials only in component memory and clear them on success, failure, sheet close, connection-context change or protocol change.
- 复用现有目标目录、文件名冲突分配、创建 ID 保存与仅重试 `task.queue` 的逻辑。FTP 文件名由 URL 路径建议，不为建议文件名提前连接未加密源站。
- Reuse existing destination selection, collision-free filename allocation, created-ID persistence and queue-only retries. Suggest FTP filenames from the URL path without contacting the plain FTP origin before task creation.

## 实现 / Implementation

1. Server 返回 `ftp.transfer_preview`，仅在 macOS 的实际 preview dispatcher 注册时为 true；正式 `ftp.transfer` 保持 false。添加受控 unit coverage。
2. Desktop 托管 Server 启动参数加入 `--ftp-transfer-preview`。外部 Server preview capability 来自其显式 Server 配置，不做自动开启。
3. Tauri 增加 capability 查询和类型化 FTP 创建命令。每次创建重新核对 capability；密码必须经现有 TLS 验证路由。目标分配复用现有后端逻辑。
4. Add Sheet 增加协议段控、FTP 匿名／密码控件及路径模式。使用独立 task helper 保存创建 ID 并复用 queue retry。HTTP 仍走原命令。
5. 中英文 locale、桌面 RFC 与实施计划同步；提交前执行 pnpm test/build、Tauri Rust tests/fmt/clippy。固定 SHA 独立审查并要求 PR 的 Rust 与 Desktop macOS CI 覆盖实际 head/base。

## 验收 / Acceptance

- `ftp.transfer_preview` 缺失、false 或查询失败时禁用 FTP；HTTP 创建和队列重试行为不变。
- Missing/false `ftp.transfer_preview` or failed capability lookup disables FTP. Existing HTTP creation and queue-retry behavior remains unchanged.
- managed Server 自动启用 preview 且 credentials 仍经过 pinned TLS。external plaintext/password submission 在调用 RPC 前拒绝；verified TLS 提交只向 FTP 源站发一次 USER/PASS。
- Managed Server enables preview and keeps credentials behind pinned TLS. Reject password submissions to external plaintext routes before RPC. Verified TLS submits exactly one USER/PASS pair to the FTP origin.
- 匿名与认证下载校验 SHA-256、SQLite progress/Completed、TaskView 脱敏和源站 warning。queue 失败后重试沿用已创建 ID，不重复创建。
- Anonymous and authenticated downloads verify SHA-256, SQLite progress/Completed, TaskView redaction and the origin warning. Queue retry reuses the created ID without duplicate task creation.
- 用户名／密码 sentinel 不得出现在 UI 通知、错误、日志或事件中；切换上下文/关闭表单清除暂存密码。
- Username/password sentinels never appear in UI notifications, errors, logs or events. Context changes and sheet closure clear in-memory secrets.

## 范围 / Scope

该切片只接入 FTP 下载预览 UI，不启用生产 FTP capability，不实现 FTPS、BT、原生 Keychain 端到端新验收或 Windows/Linux FTP。

This slice wires the FTP preview UI only. It does not enable production FTP capability, FTPS, BitTorrent, new native Keychain end-to-end acceptance, or FTP on Windows/Linux.
