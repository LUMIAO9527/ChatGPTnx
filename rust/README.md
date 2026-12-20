# ChatGPTnx v3.0 全 Rust 架构

工作区使用 Rust 2021 和标准库（无第三方 crate 依赖），所有 crate 均可独立于桌面程序运行测试。v3.0 的目标是单一原生架构替换 Python + C++ + C# + Node + PowerShell；`main` 上的 v2.3.2 在完整对等验证前保持不变。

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
| `crates/nx-relay` | 计划 | 账号切换、额度查询与中继编排的统一原生服务（C-2）。 |
| `crates/nx-desktop` | 计划 | 单可执行文件桌面壳：WebView2、托盘、HTTP 控制面与原生后端装配（C-2）。 |
| Python / C++ / C# / Node / PowerShell | 迁移中 | v3.0 切换前保持 `main` 不变；C-2 起逐步由上述 Rust crate 接管。 |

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