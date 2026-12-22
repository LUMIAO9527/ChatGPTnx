# ChatGPTnx v2.4.0 全 Rust 架构

工作区使用 Rust 2021，桌面端用 ruzstd 读取压缩会话（首次离线构建前运行 cargo fetch --locked），所有 crate 均可独立于桌面程序运行测试。v2.4.0 桌面程序使用 Rust 和内嵌的 WebView2 界面。桌面版本由 `crates/nx-desktop/Cargo.toml` 定义，旧版 Python 保留在 v2.3.2。

## Crate 地图

| Crate | 状态 | 职责 |
|---|---|---|
| `crates/nx-proto` | 已有 | v2 消息帧、能力协商、固定 8 字节大端头、控制正文与帧载荷上限。 |
| `crates/nx-session` | 已有 | 宿主管理租约、最近 64 帧归属、授权代次与请求编号。 |
| `crates/nx-media` | 已有 | 编码帧队列、关键帧节奏、质量档位与各来源编码退避。 |
| `crates/nx-transport` | 已有 | 非阻塞 TCP 回环发送端、能力协商、切换目标与心跳/撤销。 |
| `crates/nx-win` | 已有 | QPC 时钟、窗口目录、WGC/D3D11/MFT 辅助库探测与采集边界。 |
| `crates/nx-remote` | 已有 | 会话状态机与 Windows 命名管道单连接服务。 |
| `crates/nx-vault` | C-1 | 原生账号保险库：Windows 当前用户 DPAPI (`CryptProtectData` / `CryptUnprotectData` 直接 FFI)、私有 DACL、原子替换、无 PowerShell。兼容读写 `auth.json`、加密快照、`accounts.txt`、`state.json` 设置与 `vault.json`；提供凭据 SHA-256 摘要、单次打开凭据事实与 `commit_fence`（mtime ms）、纯额度归一化与接力选择策略（5h/周窗口、耗尽判定、下一最优账号排序、抗抖动冷却）。 |
| `crates/nx-continuation` | C-1 | 纯 Rust 接续域：单一归属分类器（仅 `structworker` / 活跃 `dispatch_contexts` assignee 保留原生，未知派工 fail-closed 为 `orca_dispatch_unknown`）、`send_once.jsonl` 只追加认领账本与崩溃恢复、`continuation.json` 兼容层、`#133` 安全不变量（切换前待定状态、快速切换路径与 owner 证明解耦、`_held_notice()` 单卡片规则、切换后重评估、严格旧进程证明与同字节回滚拒绝）、错误分类与有界指数退避、只读展示层。 |
| `crates/nx-relay` | C-2a | 单进程原生云中继可执行文件，替代 Node `tools/nx-relay/server.mjs`；零第三方 crate，提供 `/healthz`、固定 11 个手机页面资源校验与注入、主机/手机 WebSocket 与 `v2/*` 密文转发、TURN 临时凭据、10 设备槽位上限与限流。 |
| `crates/nx-desktop` | 开发中 | 已接入账号切换、跨端接续、更新、手机中继、远控媒体与输入。Windows 窗口和托盘共用消息循环，WebView2 通过内嵌页面调用 Rust。首次安装向导和部分桌面功能仍在迁移。 |
| Python / C++ / C# / Node / PowerShell | 迁移中 | 保留旧版作为行为对照，新增功能在 Rust 实现。 |

## Windows 桌面构建

安装 Rust x64 MSVC 工具链和 Windows 10 或 11 SDK，必要时将 `NX_RC` 指向 x64 目录的 `rc.exe`。单文件构建使用 Microsoft.Web.WebView2 1.0.3856.49。将环境变量 `NX_WEBVIEW2_LIB` 指向该 NuGet 包内 `build/native/x64/WebView2LoaderStatic.lib` 的绝对路径，再执行 `cargo build --locked --offline -p nx-desktop --release`。构建脚本会校验加载器的 SHA-256。未指定静态库时，开发版从程序目录或系统目录加载 `WebView2Loader.dll`。两种模式都需要已安装的 WebView2 Runtime。

隔离窗口测试要求 `NX_PANEL_FIXTURE` 指向 D 盘任务工作区下的专用测试目录。动态模式还需在该目录放置相同版本的加载器 DLL。执行 `cargo test --locked --offline -p nx-desktop --lib private_panel_round_trip -- --ignored --test-threads=1`，测试使用独立的 InPrivate 配置和空数据服务，验证页面握手、请求应答、并发限制及外部导航拦截。

## nx-vault 要点

- DPAPI 仅使用当前 Windows 用户范围（`CRYPTPROTECT_UI_FORBIDDEN`，不加 `LOCAL_MACHINE`），熵固定为 `ChatGPTnx credentials v1`，信封格式为 `{"chatgptnx_credential":1,"protection":"dpapi-current-user","data":"..."}`。
- 凭据路径在任何 I/O 前拒绝符号链接、重解析点与多重硬链接；私有目录/文件使用仅当前用户、`SYSTEM`、`Administrators` 的受保护 DACL。
- 写入流程：同目录独占临时文件 → `fsync` → 读回校验/可选保留时间戳 → 原子替换；Windows 共享冲突按有界退避重试，失败保留原始字节并清理临时文件。
- `CredentialFacts` 从同一打开句柄读取字节与 mtime，计算原始字节摘要、解密文档摘要、`account_key`（`sub|workspace`，无主体时 fail-closed）与 `commit_fence = mtime_ns / 1_000_000`。
- 额度策略覆盖 `complete_windows` / 耗尽证据 / 后端允许或可用 credits 覆盖百分比、Plus/Pro 排序层级、显式挑选与 Pro/Plus 保留、余额均衡目标、模型拒绝与切换上限、以及自动/恢复/刷新冷却与单轮耗尽记录。
- 所有 JSON 读写与现有 Python `json` / `serde_json` 文档语义兼容（UTF-8 BOM、CRLF、Unicode 转义、整型/浮点区分、对象键顺序无关比较）。

## nx-continuation 要点

- **归属**：`classify_ownership("orca", role)` 只把 `structworker` 判为 `orca_native`；`local_bot_home`、`bot_thread`、`external_bot_thread`、`ordinary_chat`、桌面与 CLI 均由 NX 接续；未知角色或派工状态返回 `unknown` + `orca_dispatch_unknown`，`split_client_owned_events` 以同一分类器切分事件。
- **`#133` 安全不变量**：
  - `send_once.jsonl` 只追加认领；认领前 `fsync`，崩溃后 `sending` 或已认领的 `queued` 行变为 `failed` + `unresolved`（“发送结果待核实”），不会重发；不完整尾行在下次追加前截断；`manual_ack` / `pre_send_abort` 必须匹配现有 claim 才能释放。
  - 切换前未确认凭据保持待定（`queued` + `orca_credentials_unconfirmed`，原生角色为 `delegated`），不会提前显示“未发送”。
  - `apply_commit` 验证切换前摘要、目标文档摘要与存活凭据后立即记录 `SwitchFact` 并推进匹配的待定/已排队行，不依赖逐会话 owner 证明；原生角色直接 `delegated`。
  - `evaluate_held_notice` 仅允许恰好一张未编辑、无人值守、提交前（`accepted_at < commit_fence`）的 `trusted-local:orchestration:session:<sid>` 队列卡片，且状态序号必须为 `sequence - 1`；混合队列、人工卡片、未知来源、手动暂停与任何字段编辑均拒绝。
  - `prove_old_process` / `limit_switch` / `dispatch_fence_guard` 要求旧进程启动时间、运行时栅栏、绑定账号与 `auth.json` mtime 栅栏全部一致；同字节回滚（摘要相同但 mtime 变新）与目标不匹配均 fail-closed。
  - `prepare_missed_review` 仅重评估未被认领、未解决、非隐藏/暂停、最新失败回合的合格行，按 `ReviewAttempts` 有界指数退避（3s 起、每次翻倍、上限 60s）。
- 错误分类覆盖 `orca_schema_drift`、`orca_dispatch_unknown`、`orca_queue_pending`、`orca_state_pending`、`orca_credentials_unconfirmed` 等全部既有 reason code 与中文提示；`recheck` 对可复核状态给出 `wake_at = now + 3s` 与 30 秒窗口。

## 验证

在 `rust/` 下执行（fail-fast）：

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`nx-vault` 与 `nx-continuation` 的兼容性测试只使用合成 fixture（写入 `target/tmp`），不读取或修改真实 `~/.codex/auth.json`。

## nx-relay 要点（C-2a）

- 仅使用标准库实现单进程 HTTP/1.1 与 RFC 6455 WebSocket 服务端，无第三方依赖；监听地址与端口由 `NX_BIND`（默认 `127.0.0.1`）和 `NX_PORT`（默认 `18767`）指定，`NX_ORIGIN` 必须是不带路径、查询或默认端口的 `https://` 来源。`NX_HOSTS`（默认 `hosts.json`）与 `NX_PUBLIC`（默认 `public`）指定主机登记表和 11 个手机静态资源目录。
- 与 `tools/nx-relay/server.mjs` 对齐：`GET /healthz` 返回 `ok`；静态资源按审阅源码 SHA-256 校验（`ae0511109e837f3f2940caaf9c09f1d93a8824a25b89677aba4e720d9cbee293`，统一 LF 后校验），缺失或截断时健康检查返回 503，首页返回手动恢复错误页，脚本与样式返回空 503；完成后注入内容版本 `?v=` 与 SRI，响应使用 `no-store`、CSP、`X-NX: 2` 等固定头。版本查询仅允许静态资源，API 不接受查询串。
- 槽位路由 `/h/<主机ID>/<槽位>/` 与 `v2/pair`、`v2/session`、`v2/status`、`v2/accounts/switch`、`v2/resume/toggle` 仅转发密文（`X-NX-Box` 或 POST 原始体，base64url 解码长度至少 40；POST 上限 12288 字节，结果正文上限 32768 字节），不持有任何业务密钥、不记录载荷或密钥。每次请求经主机 WebSocket `http` 记录转交主机处理，结果以 `result` 回传，`v2/pair` 200 可附带 `__Host-nx_<id>` 的 `Set-Cookie`（`Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=34560000`）。
- 主机通道 `/_relay/host` 与 `/_relay/frames` 使用 `nx.relay.v1` 子协议、无 `Origin`/`Cookie`、共享登记表 SHA-256 摘要校验与 16 路并发认证上限；主机最多登记 10 个槽位、最多 16 台在线电脑、32 路控制、4 路画面、128 个在途 HTTP，单台电脑最多 4 路控制和 1 路画面；超出 10 个槽位的 `bind` 与非法主机消息按原协议关闭主机连接并清理全部关联流。手机轨道通过 `v2/control` 与 `v2/frames` 建立，帧正文经 `/_relay/frames` 一次性令牌附线透传，控制与 HTTP 下行各限 32 KiB、画面单帧 256 KiB，服务端仅校验长度与顺序。
- 保留固定限流桶（全局限 300、单 IP 60、登录 5/分钟、配对 4/秒突发 8、主机 12/秒突发 24、TURN 12/分钟突发 6、控制 60/秒突发 120），超限返回 429；路径拒绝 `?`、`#`、`%`、`..`、`//` 与未登记资源；请求头总长上限 8192 字节，单个连接最多 256 路，WebSocket 每 2 秒心跳并在 5.5 秒无 pong 时终止，所有流与定时器在断开或解绑时回收。
- TURN 凭据在主机 `turn` 记录中签发：优先 `NX_TURN_SECRET`，否则读取 `/etc/turnserver/secret`，HMAC-SHA1 生成 600 秒用户名与凭据，`NX_TURN_TLS=1` 时额外返回 `turns:` 地址。Unix 上 `SIGHUP` 重新读取登记表，非法表保留上一次有效配置，摘要变化或移除的主机立即断开。
- `crates/nx-relay/tests/loopback.rs` 使用临时目录与真实本地回环 TCP/WebSocket 验证：`/healthz`、完整资源 200 与缺失/篡改 fail-closed、10 槽位上限与第 11 个拒绝、429 限流、路径穿越拒绝、请求体上限、`v2/*` HTTP 与控制/画面 WebSocket 密文透传、Cookie 下发、主机/手机解绑与断开清理、1008/1013 关闭码与 ping/pong。

运行 `cargo build --release -p nx-relay` 生成 `target/release/nx-relay.exe`（Linux 为 `nx-relay`）。测试只读取仓库内 `src/ui` 的固定资源并复制到 `target/tmp`，不修改 `src/` 或 `tools/`。

## Windows 子进程

- `crates/nx-win` 提供 QPC 微秒时钟和窗口目录，以 HWND、PID、进程创建时间识别窗口。持续近黑且尺寸稳定时仅请求一次探测，探测间隔至少 5 秒。Windows x64 的 `native::Backend` 动态加载可信绝对路径下的 ABI 2 辅助库。每次切窗重新打开窗口并核对身份，采集票据绑定授权代次、窗口修订号和序号。编码时辅助库从 WGC 取帧，经 D3D11 转换后交给硬件 MFT。采样时间取自 WGC，Annex B 码流中只有带 SPS、PPS 的 IDR 才标为独立帧。
- `crates/nx-remote` 包含会话状态机和单连接 Windows 命名管道服务。默认传合成帧，输入仅校验和去重，不注入系统事件。

运行 `cargo build -p nx-remote` 或 `cargo build --release -p nx-remote`，生成 `target/debug/nx-remote.exe` 或 `target/release/nx-remote.exe`。执行 `cargo test -p nx-remote --test pipe` 可验证真实管道和子进程退出。

宿主以 `nx-remote.exe --private-stdio` 启动子进程，将 stdout 接到私有匿名管道。先读以 LF 结束的管道名，再读 32 字节随机 nonce，禁止记录启动输出。宿主打开该本地双向管道，先原样写入 nonce，再发送 v2 消息。服务端限制当前用户 SID 和 Windows 会话，拒绝远程客户端。

1. `Hello` 使用合成编码位 `0x80000000`，收到 `Capabilities` 后发送非零 `AuthEpoch`，以回显确认。当前实验约定租约编号等于该代次。
2. `TargetSwitch` 的修订号从 1 递增。每次切换后从序号 1 的关键帧开始，收到匹配的 `Presented` 确认后发送下一帧。输入通过校验时模拟返回 `InputExecuted`，拒绝时只返回 `Received`。
3. 连接、握手、授权共用 5 秒初始期限。授权后建议每秒发送携带当前代次的 `Heartbeat`。撤销、5 秒超时、协议错误或断管均清空会话并退出。重新授权需新建进程。

可选探测时，将 `NX_CAPTURE_DLL` 设为本仓库当前源码构建的可信 `nx_capture.dll` 绝对路径，运行 `cargo test -p nx-win native::probe -- --nocapture`。探测只打开测试线程自建的屏幕外窗口。未指定 DLL 时跳过，桌面、采集或硬件编码不可用时输出原因。旧版 DLL 可能缺少 `h264_last_ticks`。`capture_set_fence` 视为 ABI 2 可选扩展；缺失时稀疏窗口刷新会重建采集与编码器并强制关键帧。

## Python 实验入口与本地基准

仅当 `NX_RUST_REMOTE=1` 时可创建 `nx.remote_rust.Client(exe, epoch=1)`。桌面程序未接入此入口。默认 `--backend synthetic`。Windows x64 原生模式需设置上述可信 DLL 路径，并传入 `backend="native", window=(hwnd, pid, created_filetime)`，对应命令行 `--private-stdio --backend native --window HWND,PID,FILETIME`（十进制）。H.264 编码位为 1，输出 640×480。每个进程绑定一个窗口，切换修订号会重新核验并打开同一窗口。更换窗口需新建进程。失败时 stderr 输出 JSON。

在 with 块内单线程调用 `switch()` 取得首帧，再用 `presented()` 确认当前帧并取下一帧。宿主定期调用 `heartbeat()`。退出时发送撤销并等待进程退出。输入仅模拟回执。

在仓库根目录设置 `PYTHONPATH=src` 和上述开关，release 构建后执行 `python -B rust/bench.py`（需 psutil、pywin32）。未指定 DLL 时仅测合成帧。本机单次运行结果如下，耗时单位为毫秒。

| 后端 | 后续帧数 | 启动至授权回显 | 切换至首帧 | p50 | p95 | 子进程峰值工作集 MiB | 撤销至退出 |
|---|---:|---:|---:|---:|---:|---:|---:|
| 合成 16 字节 | 100 | 34.84 | 2.51 | 2.51 | 2.62 | 5.85 | 5.96 |
| 屏幕外自建窗口 WGC / D3D11 / MFT | 20 | 76.74 | 383.83 | 331.15 | 333.87 | 108.97 | 74.13 |

分位数从确认上一帧计至 Python 收完整帧，含等待新表面、编码和管道传输。屏幕外窗口更新稀疏，等待 150 毫秒后会请求刷新。此结果不能推算可见窗口帧率或手机端延迟。

Phase B-5 的可见动画窗口 A/B 对比、原始样本与无头 Chromium WebCodecs 解码验证见 [BENCH_B5.md](BENCH_B5.md)。
