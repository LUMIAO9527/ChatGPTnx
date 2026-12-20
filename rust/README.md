# NX 远控核心库

工作区使用 Rust 2021 和标准库。三个库均可独立于桌面程序运行测试。

- `crates/nx-proto` 定义实验性 v2 消息和能力协商。固定 8 字节大端头包含版本、类型、两个保留标志字节和 32 位正文长度。控制正文上限 4 KiB，帧载荷上限 8 MiB。调用方还需执行协商后的较小限额。
- `crates/nx-session` 由宿主管理租约和最近 64 帧的归属。帧的 session_epoch 对应宿主授权代次。请求编号在同一代次内严格递增，切窗后继续编号。仅将已确认可独立解码的帧标记为关键帧。
- `crates/nx-media` 按目标管理编码帧队列、关键帧节奏、质量档位和各来源的编码退避。宿主传入单调时钟微秒值，RTT 和确认延迟使用毫秒。切窗时新建队列并请求关键帧。

在 `rust/` 下执行以下命令。测试使用固定协议向量和合成帧，无需连接设备。

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```
