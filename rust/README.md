# NX 远控核心库

工作区使用 Rust 2021 和标准库。五个 crate均可独立于桌面程序运行测试。

- `crates/nx-proto` 定义实验性 v2 消息和能力协商。固定 8 字节大端头包含版本、类型、两个保留标志字节和 32 位正文长度。控制正文上限 4 KiB，帧载荷上限 8 MiB。调用方还需执行协商后的较小限额。
- `crates/nx-session` 由宿主管理租约和最近 64 帧的归属。帧的 session_epoch 对应宿主授权代次。请求编号在同一代次内严格递增，切窗后继续编号。仅将已确认可独立解码的帧标记为关键帧。
- `crates/nx-media` 按目标管理编码帧队列、关键帧节奏、质量档位和各来源的编码退避。宿主传入单调时钟微秒值，RTT 和确认延迟使用毫秒。切窗时新建队列并请求关键帧。

在 `rust/` 下执行以下命令。测试使用固定协议向量和合成帧，无需连接设备。

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

## Windows 子进程

- `crates/nx-win` 提供 QPC 微秒时钟和窗口目录，以 HWND、PID、进程创建时间识别窗口。持续近黑且尺寸稳定时仅请求一次探测，探测间隔至少 5 秒。WGC、D3D11、MFT 接口待绑定，调用返回 `Unsupported`。
- `crates/nx-remote` 包含会话状态机和单连接 Windows 命名管道服务。当前只传合成帧，输入仅校验和去重，不注入系统事件。

运行 `cargo build -p nx-remote` 或 `cargo build --release -p nx-remote`，生成 `target/debug/nx-remote.exe` 或 `target/release/nx-remote.exe`。执行 `cargo test -p nx-remote --test pipe` 可验证真实管道和子进程退出。

宿主以 `nx-remote.exe --private-stdio` 启动子进程，将 stdout 接到私有匿名管道。先读以 LF 结束的管道名，再读 32 字节随机 nonce，禁止记录启动输出。宿主打开该本地双向管道，先原样写入 nonce，再发送 v2 消息。服务端限制当前用户 SID 和 Windows 会话，拒绝远程客户端。

1. `Hello` 使用合成编码位 `0x80000000`，收到 `Capabilities` 后发送非零 `AuthEpoch`，以回显确认。当前实验约定租约编号等于该代次。
2. `TargetSwitch` 的修订号从 1 递增。每次切换后从序号 1 的合成关键帧开始，收到匹配的 `Presented` 确认后发送下一帧。输入通过校验时模拟返回 `InputExecuted`，拒绝时只返回 `Received`。
3. 连接、握手、授权共用 5 秒初始期限。授权后建议每秒发送携带当前代次的 `Heartbeat`。撤销、5 秒超时、协议错误或断管均清空会话并退出。重新授权需新建进程。

B-3 将绑定真实窗口和 GPU 采集编码，并接入 Python 影子模式对照验证。
