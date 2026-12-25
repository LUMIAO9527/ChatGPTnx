<div align="right">

**简体中文** · [English](README.en.md)

</div>

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/nx-mark-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/nx-mark-light.png">
  <img src="docs/images/nx-mark.png" width="76" alt="ChatGPTnx">
</picture>

<h1>ChatGPTnx</h1>

<p><strong>从系统托盘查看账号额度、切换账号、接续任务，也能用手机控制电脑</strong></p>

<p>
  <a href="https://github.com/luirai/ChatGPTnx/releases/latest/download/ChatGPTnx.exe"><b>下载 ChatGPTnx.exe</b></a>
  &nbsp;·&nbsp;
  <a href="https://github.com/luirai/ChatGPTnx/releases/latest">版本说明与离线演示</a>
  &nbsp;·&nbsp;
  <a href="USAGE.md">使用说明</a>
  &nbsp;·&nbsp;
  <a href="CHANGELOG.md">更新记录</a>
</p>

<p>从 2.3.2 或更早版本升级时，如出现“发布程序不属于指定仓库和版本”，请先从托盘退出，下载并覆盖原目录中的 ChatGPTnx.exe，保留其余文件。</p>

<p>
  <img src="docs/images/badges/platform.svg" alt="支持的操作系统" height="20">
  &nbsp;
  <img src="docs/images/badges/version.svg" alt="当前发布版本" height="20">
</p>

<br>

<img src="docs/images/home-dark.png" width="236" alt="深色液态毛玻璃首页，展示当前账号、5h 与周剩余额度及下一棒">
&nbsp;&nbsp;&nbsp;
<img src="docs/images/home-light.png" width="236" alt="浅色液态毛玻璃首页，展示全部账号的实时剩余额度">

</div>

<br>

## 视频介绍

https://github.com/user-attachments/assets/e1d24f80-0716-4bba-a024-7058e5c0b2e0

## 2.4.5 更新

更新页现在会集中显示可用版本和更新说明，下载时可查看进度或取消。离线演示也可以直接打开 GitHub 项目页。

## 2.4.4 更新

手机远控换上更简洁的界面，并会记住画质选择，桌面端也重新设计了额度总览和添加账号。出站连接支持系统和环境代理，手动刷新可复查因 403 暂停的账号，设置页可一键导出脱敏诊断报告。

## 2.4.3 更新

统一桌面磨砂与纯色设置页的视觉和排版。手机端新增独立启动页，同一设备无需二次配对，连续切窗保持连接并与电脑当前窗口对齐，高清画面支持大帧分片、按屏幕像素密度和缩放区域补帧及静止画面的 PNG 锐化，新界面还支持安全上传文件到电脑、自定义组合键和快捷短语。

## 2.4.2 更新

统一桌面与手机端的浅深色界面，重整远程连接和私网配置页，返回时保留导航位置，账号默认 30 天到期，2FA 支持 otpauth://、卡网链接和 Base32 密钥。Codex CLI 登录在首屏预检并合并重复提示，改进自更新和窗口失焦保护，整库备份使用原生文件选择器，额度降至 0% 时立即自动切号，并改进接续任务归属。

## 2.4.1 更新

修复账号详情与重新登录页 2FA 动态验证码显示与复制。

## 2.4.0 更新

ChatGPTnx 2.4.0 将 Windows 桌面端迁移到 Rust，修复了接续通知文字缺失和磨砂窗口圆角裁切不完整的问题，并改进了切号后对 Orca 和桌面端原任务的识别。从 2.3.2 或更早版本升级时，请先从托盘退出旧版，下载最新版 ChatGPTnx.exe 覆盖原目录中的同名文件，保留账号和数据目录。

## 核心能力

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>多账号实时额度与智能接力</h3>
      <p>从系统托盘查看所有账号的 5 小时与周剩余额度及重置倒计时。支持手动指定「下一棒」、额度耗尽自动接力、预约恢复后切换与提前预热计时，并提供跨平台 Token 用量趋势统计。</p>
    </td>
    <td width="50%" valign="top">
      <h3>在独立窗口添加账号或重新登录</h3>
      <p>添加新账号或重新登录其他账号时，在独立登录窗口中完成授权并即时刷新额度，当前工作中的账号与对话保持运行。完成后可即时切换，也可留在当前账号继续工作。</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>切号后接续任务</h3>
      <p>切换账号并验证登录后，可在支持的桌面应用和命令行会话中继续原任务。协作窗口需要能唯一确定一条空闲对话。</p>
    </td>
    <td width="50%" valign="top">
      <h3>用手机浏览器控制电脑</h3>
      <p>扫码并在电脑上批准配对后，可查看额度、切换账号、单窗或全屏远程操控电脑。横竖屏自适应独立触控板与快捷工具栏，单窗控屏自动跟随系统文件选择器，电脑键鼠操作优先让权并在空闲约 2 秒后支持一键恢复。</p>
    </td>
  </tr>
  <tr>
    <td colspan="2" valign="top">
      <h3>本地 DPAPI 加密与完整迁移能力</h3>
      <p>登录凭据、账号密码、2FA 验证器密钥与已配对设备密钥均由系统通过 DPAPI 加密保存在本机。内置实时 TOTP 动态验证码与二维码导入，支持单账号凭据导入导出及整库密码加密 <code>.nxbackup</code> 迁移备份。</p>
    </td>
  </tr>
</table>

---

## 界面速览

| 确认账号接力 | 查阅接续记录 | 比较全部额度 |
| :---: | :---: | :---: |
| <img src="docs/images/handoff-confirm.png" width="210" alt="确认当前账号和下一棒后开始接力"> | <img src="docs/images/continue-history.png" width="210" alt="任务接续时间、结果和重试入口"> | <img src="docs/images/quota-overview.png" width="210" alt="所有账号的额度与重置时间"> |

| 用量与多平台统计 | 密码与 2FA 验证器 | 应用内版本更新 |
| :---: | :---: | :---: |
| <img src="docs/images/personal-usage.png" width="210" alt="用量的时间范围、统计和趋势"> | <img src="docs/images/account-security.png" width="210" alt="账号详情内的密码、验证器和动态码"> | <img src="docs/images/version-update.png" width="210" alt="当前版本、检查更新按钮和检查结果"> |

---

## 手机远程连接与控屏

<div align="center">
  <img src="docs/images/remote-pairing.png" width="220" alt="ChatGPTnx 远程连接页，可通过云中继、私网或 Wi-Fi 扫码配对">
</div>

<br>

在电脑上打开「远程连接」，选择线路。用手机扫码，或将网址复制到手机浏览器。核对两端的确认码，在电脑上点击「允许连接」。只要保留配对记录和浏览器站点数据，重启或升级后就能用原网址重新连接。

| 连接方式 | 适用场景 | 传输与安全机制 |
| :--- | :--- | :--- |
| **云中继（自托管）** | 跨公网、校园网或移动网络远程访问 | HTTPS + 端到端业务加密，需先[部署中继并登记电脑](tools/nx-relay/README.md) |
| **私网** | 手机和电脑加入同一个受支持的虚拟私网 | 云配对后可自动协商加密直连。单独配置的 HTTP 地址只用于可信私网 |
| **Wi-Fi** | 同一可信局域网内直连 | 局域网 HTTP 明文（8767 端口），仅限可信本地网络 |

- **单窗与全屏控屏**：在手机「窗口」页自由选择单个应用窗口或整块屏幕，并在多显示器间切换。
- **系统文件选择器跟随**：单窗控屏期间，应用弹出的系统文件选择器会自动同步到手机画面，选定文件或取消后自动回到原窗口并恢复视图比例与操作模式。
- **桌面键鼠优先**：本地操作电脑键鼠时手机自动暂停输入；停止操作约 2 秒后，仍连接的手机自动恢复控制。详细操作见[远程连接使用说明](USAGE.md#远程连接)。

---

## 切换账号后继续任务

在「设置 → 接力与接续」中开启「自动接力」与「切号后自动接续任务」：

- **桌面应用与命令行**  桌面应用优先使用「继续」，也可发送设定的接续消息。支持的命令行会话需使用默认凭据文件，通过原生恢复命令读取本机对话记录。
- **协作窗口**  使用系统凭据，关闭自动选号与共享服务器。对话达到额度上限并完成切号验证后，只有在能唯一确定空闲对话时才发送一次接续消息。编排任务与外部机器人会话会自动跳过。

---

## 快速开始

### 运行环境

| 组件 | 要求 |
| :--- | :--- |
| 操作系统 | Windows 10 / 11（64 位） |
| 桌面客户端 | 已安装并登录与 ChatGPTnx 兼容的桌面应用 |
| 运行时 | WebView2 Runtime |

### 使用步骤

1. **首次启动**：运行 `ChatGPTnx.exe` 并选择程序目录，后续直接从系统托盘打开主面板。
2. **添加账号**：点击「添加账号」在独立窗口中登录并刷新额度，完成后选择「完成」或「切换到此账号」。
3. **开启接力**：点击首页「下一棒」手动切号，或在「设置 → 接力与接续」启用「自动接力」与「任务接续」。
4. **保持最新**：在「设置 → 关于 → 版本更新」一键检查并安装新版，原有账号、用量与配置完整保留。

---

## 数据安全与源码构建

- **本地加密**：账号凭据、密码、2FA 密钥与远程设备授权均使用 DPAPI 加密存储在本地。整库迁移可通过「设置 → 账号与数据 → 导入与导出」生成密码保护的 `.nxbackup` 文件；账号详情右上角支持单账号凭据与账密导入导出。
- **从源码构建**：

```cmd
cd rust
cargo build --locked --release -p nx-desktop
```

[单文件构建说明](rust/README.md#Windows-桌面构建)

<div align="center">

[下载最新版](https://github.com/luirai/ChatGPTnx/releases/latest) · [使用说明](USAGE.md) · [自托管云中继](tools/nx-relay/README.md) · [更新记录](CHANGELOG.md) · [离线演示](ChatGPTnx-v2.4.5.html) · [MIT 许可](LICENSE)

</div>
