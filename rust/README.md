# NX 远控核心库

工作区使用 Rust 2021 和标准库。六个 crate 均可独立于桌面程序运行测试。

- `crates/nx-proto` 定义实验性 v2 消息和能力协商。固定 8 字节大端头包含版本、类型、两个保留标志字节和 32 位正文长度。控制正文上限 4 KiB，帧载荷上限 8 MiB。调用方还需执行协商后的较小限额。
- `crates/nx-session` 由宿主管理租约和最近 64 帧的归属。帧的 session_epoch 对应宿主授权代次。请求编号在同一代次内严格递增，切窗后继续编号。仅将已确认可独立解码的帧标记为关键帧。
- `crates/nx-media` 按目标管理编码帧队列、关键帧节奏、质量档位和各来源的编码退避。宿主传入单调时钟微秒值，RTT 和确认延迟使用毫秒。切窗时新建队列并请求关键帧。

- `crates/nx-transport` 提供非阻塞 TCP 回环发送端。宿主负责认证、授权和定期调用 `Sender::poll`。收到 Hello 后协商能力，宿主调用 `switch` 开始新目标。控制队列上限 16 条，媒体队列上限 3 帧。发送端等待匹配的 Presented，再发送下一帧，丢弃超龄帧并在引用失效后等待新 IDR。帧载荷受协商值和 8 MiB 双重限制。心跳超时、撤销、断连均关闭连接。回环连接本身不提供身份认证。

在 `rust/` 下执行以下命令。测试使用固定协议向量和合成帧，无需连接设备。

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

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
