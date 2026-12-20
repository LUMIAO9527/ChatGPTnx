# Rust Option B Phase B-5：可见窗口 A/B 基准与 WebCodecs 解码验证

2026-12-21，Windows 11 10.0.26200，Python 3.13.14，rustc/cargo 1.100.1，Chrome 159.0.8154.108。
`cargo build --release -p nx-remote` 生成 `rust/target/release/nx-remote.exe`；`python tools/build_capture.py` 生成 `_wip/build/resources/nx_capture.dll`（`src/native/nx_h264.cpp` 被编译进同一 DLL，没有独立的 `nx_h264.dll`）。

- `nx-remote.exe` SHA-256：`4336463bb73f422447fa7268f0b6e409cc6582c62c6beb0b2b480dfa7d607bc7`
- `nx_capture.dll` SHA-256：`3a0e4fe321a1dbde488e7e936ed9e5c42293f8a4f8ed164614cd4d10f7eace6e`

## 方法

- **合成测试窗口**：独立进程创建 640×480 可见顶层窗口（标题 `NX-B5 Synthetic Animator`，正常可枚举窗口、非 `WS_EX_TOOLWINDOW`，置顶且不抢焦点），约 30 fps 刷新高对比色块与帧计数。没有采集任何真实应用窗口，基线/候选测试期间使用同一个窗口。动画进程统计帧率 30.02 fps。
- **基线（v2.3.2 Python/C++ 路径）**：最小 Python worker 子进程，直接使用 v2.3.2 的 `src/nx/remote_h264.py` / `remote_capture.py`（ctypes → WGC / D3D11 / 硬件 MFT），使用与候选相同的逐帧确认（stop-and-wait）节拍。空读采用生产代码 `remote_media.retry_empty` 的约 5 ms 退避；不计入 WSS 发送端的 18 fps 节拍器。启动时加载 DLL 并探测 capability 后进入编码循环。
- **候选（Rust sidecar native）**：release `nx-remote.exe --private-stdio --backend native --window HWND,PID,FILETIME`，通过 `src/nx/remote_rust.py` 的 `Client` 按完全相同的逐帧确认节拍取帧。
- **指标定义**：
  - 冷启动 + 握手：基线为进程 spawn 至 import、DLL 加载和 capability 探测后的就绪信号（基线没有独立管道握手）；候选为进程 spawn 至 AuthEpoch 回显（含 DLL 加载、capability、私有命名管道 bootstrap）。
  - 首 IDR：基线为发送首帧请求（进入 encoder 上下文，打开 WGC/MFT）至收到首个 IDR；候选为发送 `TargetSwitch` 至收到 seq 1。
  - 稳态延迟：确认上一帧后发送下一帧请求至收完整帧的时间，包含等待新 WGC 表面、编码、管道/IPC 传输。
  - CPU%：稳态循环期间子进程 user+system CPU 时间 / 墙钟时间；峰值工作集取 `psutil.Process(pid).memory_info().peak_wset`。
  - 撤销/关闭：发送关闭/Revoke 至子进程退出（含 codec/capture 释放）。
- **采样**：每 trial 100 帧，每后端 3 个 trial，顺序按 B C / C B / B C 平衡；每后端 300 个稳态延迟样本。分位数使用排序样本最近秩 `ceil(p*n)-1`。未剔除任何 trial 或样本；原始延迟与每 trial 指标保存在 `_wip/b5/bench_b5.json`。两侧首个帧均为 IDR；稳态各出现 1 次编码器周期 IDR（DLL 每 90 帧强制一次）；所有稳态 sample timestamp 均变化（`stale_samples = 0`）。

## 并排结果

| 指标 | 基线 v2.3.2 Python/C++ | 候选 Rust native sidecar |
|---|---:|---:|
| 请求 / 交付 / 失败 / 重复采样 / 稳态关键帧 | 300 / 300 / 0 / 0 / 3 | 300 / 300 / 0 / 0 / 3 |
| 冷启动 + 握手，中位数（全部 trial，ms） | 186.81（185.03–199.84） | 50.32（49.76–51.27） |
| 首 IDR，中位数（全部 trial，ms） | 218.80（216.05–236.00） | 240.28（239.18–248.30） |
| 稳态 p50 / p95 / p99（ms） | 31.76 / 48.91 / 53.23 | 33.32 / 50.10 / 50.35 |
| 稳态均值 / 最小 / 最大（ms） | 32.99 / 4.59 / 53.82 | 33.06 / 6.39 / 66.64 |
| 帧率，中位数（trial，fps） | 30.46（29.98–30.51） | 30.24（30.21–30.29） |
| 峰值工作集中位数（trial，MiB） | 127.86（127.73–127.91） | 107.44（107.38–107.82） |
| CPU 中位数（trial，%） | 4.68（4.29–8.09） | 6.14（5.67–6.63） |
| 撤销/关闭中位数（trial，ms） | 65.03（64.85–65.39） | 52.57（51.88–62.87） |

每 trial 原始值：

- 基线 cold_ms `[186.81, 185.03, 199.84]`，first_idr_ms `[236.00, 216.05, 218.80]`，fps `[29.98, 30.51, 30.46]`，peak_mib `[127.86, 127.73, 127.91]`，cpu% `[4.68, 4.29, 8.09]`，teardown_ms `[65.39, 65.03, 64.85]`。
- 候选 cold_ms `[49.76, 51.27, 50.32]`，first_idr_ms `[240.28, 239.18, 248.30]`，fps `[30.29, 30.24, 30.21]`，peak_mib `[107.44, 107.82, 107.38]`，cpu% `[6.63, 5.67, 6.14]`，teardown_ms `[52.57, 62.87, 51.88]`。

说明：基线峰值工作集是仅含 v2.3.2 采集/编码模块的最小 Python worker，不是完整桌面程序；基线冷启动包含 Python 解释器与模块导入，而生产桌面程序内已经常驻 Python，因此实际每会话代价更接近“首 IDR”一列。两侧稳态 p50 都受动画窗口 33.3 ms 节拍主导；候选 p50 约慢 1.6 ms，CPU 中位数约高 1.5 个百分点。

## WebCodecs 解码验证

`python rust/webcodecs_check.py --frames 30` 从 `nx-remote.exe --backend native` 新鲜采集 30 帧（1 IDR + 29 P 帧，Annex B NAL 类型：首帧 `[9,7,8,6,5]`，稳态帧 `[9,8,6,1]`），转换为 avcC/AVCC 描述（codec `avc1.42401e`）后经 `127.0.0.1` 临时 HTTP 服务送入无头 Chromium 官方版 159.0.8154.108 的 `VideoDecoder`：

- `VideoDecoder.isConfigSupported`：supported = true；配置 `hardwareAcceleration: 'prefer-software'`。
- 解码结果：30 / 30 帧全部输出，无解码错误；每帧 `displayWidth=640`、`displayHeight=480`，格式 `I420`。
- 像素检查（第 6 帧，索引 5）：亮度范围 0–255，均值 186.17；非零像素 294,280 / 307,200，彩色像素 281,811 / 307,200，181 个颜色桶；画面为动画窗口的色块与帧计数，非空白。
- 截图：`_wip/b5/webcodecs_decoded.png`（640×480，SHA-256 `33e3a64c059588774651df43e43999c6f3aed7e92a2a899f9b840a188f9aab00`）。
- 限制：同一无头 Chrome 环境使用默认/`prefer-hardware` 时解码只输出 12/30 帧后未在 5 秒轮询窗口内完成且无错误回调，因此本次通过的证明使用软件解码路径；非无头桌面硬解与手机端解码仍需单独验证。

## 结论与建议

**NO-GO：本次不切默认，保持实验状态（`NX_RUST_REMOTE` 默认关闭）。**

候选与 v2.3.2 基线在可见 640×480 30 fps 窗口上吞吐持平（均约 30 fps），稳态延迟和 CPU 没有优势（p50 约慢 1.6 ms、CPU 中位数约高 1.5 个百分点），仅峰值工作集约低 20 MiB、撤销关闭约快 12 ms、sidecar 冷启动握手约快 137 ms，而首 IDR 约慢 21 ms；H.264 码流已在无头 Chromium 软件 WebCodecs 路径 30/30 帧干净解码。当前 native 路径仍只支持单窗口、模拟输入回执，且本次只验证了单机软解，尚不足以支撑 cutover；建议继续优化并补齐非无头/手机硬解与端到端 WSS 验证，再讨论切换。

## 复现

在仓库根目录设置 `PYTHONPATH=src`、`NX_RUST_REMOTE=1`、`NX_CAPTURE_DLL=<绝对路径>/nx_capture.dll`：

```sh
cargo build --release -p nx-remote --manifest-path rust/Cargo.toml
python tools/build_capture.py
python rust/bench_b5.py --frames 100 --trials 3 --json _wip/b5/bench_b5.json
python rust/webcodecs_check.py --frames 30
```