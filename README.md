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

<p><strong>Windows 托盘级 ChatGPT 多账号接力、自动任务接续与手机远程控屏工作台</strong></p>

<p>
  <a href="https://github.com/LUMIAO9527/ChatGPTnx/releases/latest/download/ChatGPTnx.exe"><b>下载 ChatGPTnx.exe</b></a>
  &nbsp;·&nbsp;
  <a href="https://github.com/LUMIAO9527/ChatGPTnx/releases/latest">版本说明与离线演示</a>
  &nbsp;·&nbsp;
  <a href="USAGE.md">使用说明</a>
  &nbsp;·&nbsp;
  <a href="CHANGELOG.md">更新记录</a>
</p>

<p>
  <img src="docs/images/badges/platform.svg" alt="Windows 10 和 11" height="20">
  &nbsp;
  <img src="docs/images/badges/version.svg" alt="当前发布版本" height="20">
</p>

<br>

<img src="docs/images/home-dark.png" width="236" alt="深色液态毛玻璃首页，展示当前账号、5h 与周剩余额度及下一棒">
&nbsp;&nbsp;&nbsp;
<img src="docs/images/home-light.png" width="236" alt="浅色液态毛玻璃首页，展示全部账号的实时剩余额度">

</div>

<br>

## 核心能力

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>多账号实时额度与智能接力</h3>
      <p>在 Windows 托盘一屏掌握所有账号的 5 小时与周剩余额度及重置倒计时。支持手动指定「下一棒」、额度耗尽自动接力、预约恢复后切换与提前预热计时，并提供跨平台 Token 用量趋势统计。</p>
    </td>
    <td width="50%" valign="top">
      <h3>独立环境无感添号与重登</h3>
      <p>添加新账号或重新登录其他账号时，在独立登录窗口中完成授权并即时刷新额度，当前工作中的账号与对话保持运行。完成后可即时切换，也可留在当前账号继续工作。</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>跨终端与 Orca 自动任务接续</h3>
      <p>覆盖 ChatGPT 桌面端、读取标准 <code>~/.codex/auth.json</code> 的 Codex CLI，以及使用系统凭据的 Orca 对话。切号并核验新账号后，自动向原任务或唯一可确认的空闲对话发起接续。</p>
    </td>
    <td width="50%" valign="top">
      <h3>手机浏览器免客户端远程控屏</h3>
      <p>手机浏览器扫码即连，可查看额度、切换账号、单窗或全屏远程操控电脑。横竖屏自适应独立触控板与快捷工具栏，单窗控屏自动跟随系统文件选择器，电脑键鼠操作优先让权并在空闲约 2 秒后支持一键恢复。</p>
    </td>
  </tr>
  <tr>
    <td colspan="2" valign="top">
      <h3>本地 DPAPI 加密与完整迁移能力</h3>
      <p>登录凭据、账号密码、2FA 验证器密钥与已配对设备密钥均由 Windows DPAPI 加密保存在本机。内置实时 TOTP 动态验证码与二维码导入，支持单账号凭据导入导出及整库密码加密 <code>.nxbackup</code> 迁移备份。</p>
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
  <img src="docs/images/remote-pairing.png" width="220" alt="ChatGPTnx 远程连接页，支持云中继、Tailscale 与 Wi-Fi 三模切换扫码配对">
</div>

<br>

在电脑端打开「远程连接」，选择适配当前网络环境的接入方式，用手机浏览器扫码或复制纯净网址访问，核对两端 6 位确认码并在电脑上点击「允许连接」即可建立长期配对。电脑重启或升级后，在已配对的浏览器中打开原网址即可继续使用。

| 连接方式 | 适用场景 | 传输与安全机制 |
| :--- | :--- | :--- |
| **云中继（自托管）** | 跨公网、校园网或移动网络远程访问 | HTTPS + 端到端业务加密，需先[部署中继并登记电脑](tools/nx-relay/README.md) |
| **Tailscale** | 跨设备私网直连 | Tailscale Serve HTTPS（10000 端口），两端需加入同一私网 |
| **Wi-Fi** | 同一可信局域网内极速直连 | 局域网 HTTP 明文（8767 端口），仅限可信本地网络 |

- **单窗与全屏控屏**：在手机「窗口」页自由选择单个应用窗口或整块屏幕，并在多显示器间切换。
- **系统文件选择器跟随**：单窗控屏期间，应用弹出的系统文件选择器会自动同步到手机画面，选定文件或取消后自动回到原窗口并恢复视图比例与操作模式。
- **桌面键鼠优先**：本地操作电脑键鼠时手机自动暂停输入；停止操作约 2 秒后，手机显示「电脑已空闲」，点击「恢复控制」即可重新接管。详细操作见[远程连接使用说明](USAGE.md#远程连接)。

---

## 跨终端与 Orca 任务接续

在「设置 → 接力与接续」中开启「自动接力」与「切号后自动接续任务」：

- **ChatGPT 桌面端与 Codex CLI**：桌面端优先触发原生「继续」或发送配置的接续消息；Codex CLI 终端通过原生恢复命令接续完整本机对话上下文。
- **Orca 协作**：在 Orca 中使用系统凭据，关闭自动选号与共享 Codex 服务器。对话触及额度上限后，通过自动接力或手动切号核验新账号，NX 会向唯一可确认的空闲对话发送一次接续消息（编排任务与外部 Bot 会话保持独立，自动跳过）。

---

## 快速开始

### 运行环境

| 组件 | 要求 |
| :--- | :--- |
| 操作系统 | Windows 10 / 11（64 位） |
| 桌面客户端 | 已安装并登录的 ChatGPT 桌面应用 |
| 运行时 | Microsoft .NET Framework 4.6.2+ 与 Microsoft Edge WebView2 Runtime |

### 使用步骤

1. **启动安装**：运行 `ChatGPTnx.exe` 并选择程序目录，后续直接从 Windows 系统托盘打开主面板。
2. **添加账号**：点击「添加账号」在独立窗口中登录并刷新额度，完成后选择「完成」或「切换到此账号」。
3. **开启接力**：点击首页「下一棒」手动切号，或在「设置 → 接力与接续」启用「自动接力」与「任务接续」。
4. **保持最新**：在「设置 → 关于 → 版本更新」一键检查并安装新版，原有账号、用量与配置完整保留。

---

## 数据安全与源码构建

- **安全边界**：账号凭据、密码、2FA 密钥与远程设备授权均使用 Windows DPAPI 加密存储在本地。整库迁移可通过「设置 → 账号与数据 → 导入与导出」生成密码保护的 `.nxbackup` 文件；账号详情右上角支持单账号凭据与账密导入导出。
- **从源码构建**：

```cmd
setup.cmd
build.cmd
```

<div align="center">

[下载最新版](https://github.com/LUMIAO9527/ChatGPTnx/releases/latest) · [使用说明](USAGE.md) · [自托管云中继](tools/nx-relay/README.md) · [更新记录](CHANGELOG.md) · [MIT 许可](LICENSE)

</div>
