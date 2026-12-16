**简体中文** · [English](README.en.md)

<div align="center">
  <img src="docs/images/nx-mark.png" width="72" alt="">
  <h1>ChatGPTnx</h1>
  <p>从 Windows 托盘实时查看多个 ChatGPT 账号的额度，切号后自动接续桌面端、Codex CLI 和 Orca 任务，也可用手机浏览器远程控屏。</p>
  <p><a href="https://github.com/LUMIAO9527/ChatGPTnx/releases/latest/download/ChatGPTnx.exe"><b>下载 ChatGPTnx.exe</b></a> · <a href="https://github.com/LUMIAO9527/ChatGPTnx/releases/latest">版本说明与离线演示</a> · <a href="USAGE.md">使用说明</a></p>
  <p><img src="docs/images/badges/platform.svg" alt="Windows 10 和 11" height="20"> <img src="docs/images/badges/version.svg" alt="当前发布版本" height="20"></p>
  <img src="docs/images/home-dark.png" width="220" alt="深色首页，显示当前账号、剩余额度和下一棒">
  <img src="docs/images/home-light.png" width="220" alt="浅色首页，显示全部账号的额度">
</div>

## 开始使用

需要 Windows 10 或 11（64 位）、已登录的 ChatGPT 桌面应用、Microsoft .NET Framework 4.6.2 或更新版本，以及 Microsoft Edge WebView2 Runtime。

1. 启动 `ChatGPTnx.exe`，选择程序文件夹。以后可从 Windows 托盘打开 NX。
2. 点击「添加账号」。NX 在独立窗口中完成登录并刷新额度，当前账号和会话可继续使用。添加后点「完成」保留当前账号，或点「切换到此账号」立即切换。重新登录其他账号时也使用独立窗口。
3. 点击首页「下一棒」手动切号，或在设置中开启「自动接力」并选择参与账号，额度用尽时自动切换。
4. 从「设置 → 关于 → 版本更新」安装新版。

## 切号后接续任务

在「设置 → 接力与接续」开启「任务接续」，切号后即可自动接续 ChatGPT 桌面端的本机任务和 Codex CLI 会话。首页可实时查看各账号的剩余额度和重置时间。

在 Orca 中使用系统凭据，关闭自动选号和共享 Codex 服务器。对话触发额度限制后，自动接力或手动切号均可触发接续。NX 核实新账号后，向唯一可确认的空闲对话发送一次接续消息。编排任务和外部 Bot 会话不参与接续。

## 界面速览

| 确认账号接力 | 查阅接续记录 | 比较账号额度 |
| :---: | :---: | :---: |
| <img src="docs/images/handoff-confirm.png" width="205" alt="确认当前账号和下一棒后开始接力"> | <img src="docs/images/continue-history.png" width="205" alt="任务接续时间、结果和重试入口"> | <img src="docs/images/quota-overview.png" width="205" alt="所有账号的额度与重置时间"> |

| 查看用量趋势 | 管理密码与 2FA | 检查版本更新 |
| :---: | :---: | :---: |
| <img src="docs/images/personal-usage.png" width="205" alt="用量的时间范围、统计和趋势"> | <img src="docs/images/account-security.png" width="205" alt="账号详情内的密码、验证器和动态码"> | <img src="docs/images/version-update.png" width="205" alt="当前版本、检查更新按钮和检查结果"> |

## 远程连接

<p align="center"><img src="docs/images/remote-pairing.png" width="205" alt="选择 Tailscale 或局域网 Wi-Fi 后扫码配对"></p>

在电脑上打开「远程连接」，选择可信的局域网 Wi-Fi（HTTP 明文）或 Tailscale 私网。跨校园网或公网访问时，可使用[自托管云中继](tools/nx-relay/README.md)。二维码卡片显示有效期倒计时，可一键刷新。用手机扫码或单独复制网址到手机浏览器，核对两端确认码后在电脑上允许连接。

手机浏览器可直接查看额度、切换账号、调整接续设置和控屏，无需安装手机客户端。电脑重启或升级后，用已配对的浏览器打开原网址即可继续使用。

在「窗口」页可切换整块屏幕或单独控制一个窗口。画面与触控板分区显示，底部工具栏提供常用快捷键，布局随横竖屏自动调整。单窗口模式下，手机会跟随显示系统文件选择器，可直接选取文件或取消，随后自动回到原窗口，恢复视图比例和操作模式。电脑键鼠停止操作约 2 秒后，手机显示「电脑已空闲」，点「恢复控制」即可重新接管。[使用说明](USAGE.md#远程连接)

## 数据与源码

在账号详情中保管密码和 2FA 密钥、查看动态验证码。迁移到另一台电脑时，可在「设置 → 账号与数据 → 导入与导出」设置密码并生成加密备份。账号详情右上角的图标用于单独导入或导出该账号的登录凭据。

下载源码包后，运行 `setup.cmd` 安装依赖，再运行 `build.cmd` 构建。 [发布页](https://github.com/LUMIAO9527/ChatGPTnx/releases/latest) · [更新记录](CHANGELOG.md) · [许可](LICENSE)
