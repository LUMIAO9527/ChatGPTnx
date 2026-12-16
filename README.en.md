[简体中文](README.md) · **English**

<div align="center">
  <img src="docs/images/nx-mark.png" width="72" alt="">
  <h1>ChatGPTnx</h1>
  <p>Track quotas across ChatGPT accounts from the Windows tray, resume tasks in ChatGPT, Codex CLI, and Orca after a switch, and control your PC from a phone browser.</p>
  <p><a href="https://github.com/LUMIAO9527/ChatGPTnx/releases/latest/download/ChatGPTnx.exe"><b>Download ChatGPTnx.exe</b></a> · <a href="https://github.com/LUMIAO9527/ChatGPTnx/releases/latest">Release notes and offline demo</a> · <a href="USAGE.md">User guide (Chinese)</a></p>
  <p><img src="docs/images/badges/platform.svg" alt="Windows 10 and 11" height="20"> <img src="docs/images/badges/version.svg" alt="Current release" height="20"></p>
  <img src="docs/images/home-dark.png" width="220" alt="Dark home panel showing the active account, quota, and next account">
  <img src="docs/images/home-light.png" width="220" alt="Light home panel showing the quotas for every account">
</div>

## Getting started

Requires 64-bit Windows 10 or 11, the ChatGPT desktop app with a signed-in account, Microsoft .NET Framework 4.6.2 or later, and Microsoft Edge WebView2 Runtime.

1. Launch `ChatGPTnx.exe` and choose a program folder. Open NX from the Windows tray after setup.
2. Select **Add account**. NX opens a separate window to sign you in and refresh your quota, so you can keep working in your current session. Choose **Done** to stay signed in to the current account or **Switch to this account** to use the new one. Signing back in to another account uses the same separate window.
3. Select **Next account** to switch manually, or enable **Automatic handoff** in Settings and choose which accounts to use when your quota runs out.
4. Install updates from **Settings → About → Version update**.

## Resume tasks after switching accounts

Enable **Task continuation** in Settings to resume local tasks in the ChatGPT desktop app and Codex CLI. NX tracks remaining quotas and reset times across accounts in real time.

In Orca, use system credentials and turn off automatic account selection and the shared Codex server. When a conversation hits a quota limit and you switch accounts manually or automatically, NX verifies the new account and sends one continuation message to the uniquely identified idle conversation. Orchestration tasks and external bot conversations are not continued.

## Screenshots

The app and demo use a Chinese interface.

| Confirm a handoff | Review continuation | Compare quotas |
| :---: | :---: | :---: |
| <img src="docs/images/handoff-confirm.png" width="205" alt="Confirm the active and next accounts before handoff"> | <img src="docs/images/continue-history.png" width="205" alt="Task continuation results, timestamps, and retry control"> | <img src="docs/images/quota-overview.png" width="205" alt="Quota and reset times across accounts"> |

| Review usage | Manage passwords and 2FA | Check for updates |
| :---: | :---: | :---: |
| <img src="docs/images/personal-usage.png" width="205" alt="Date range, token totals, and usage trends"> | <img src="docs/images/account-security.png" width="205" alt="Password, authenticator, and code in account details"> | <img src="docs/images/version-update.png" width="205" alt="Current version, check for updates button, and result"> |

## Remote

<p align="center"><img src="docs/images/remote-pairing.png" width="205" alt="Pair a phone over Tailscale or the local Wi-Fi"></p>

On your PC, open **Remote** and choose trusted local Wi-Fi (unencrypted HTTP), a private Tailscale network, or a [self-hosted cloud relay](tools/nx-relay/README.md) for access across networks, including campus networks. The QR card shows the time remaining and a refresh button. Scan the code or copy just the URL into your phone browser. Match the codes on both devices and approve the connection on your PC.

From your phone browser, check quotas, switch accounts, and adjust continuation settings without installing a mobile app. After a restart or update, reopen the same URL in the paired browser.

Under **Windows**, switch between displays or control a single window. The display area, separate touchpad, and bottom toolbar adapt to portrait and landscape. When a window opens a system file picker, you can use it on your phone. Selecting a file or canceling returns you to the original window with the same zoom and control mode. About two seconds after the PC keyboard and mouse go idle, the phone shows that the PC is idle; tap **Resume control** to take control again. [User guide (Chinese)](USAGE.md#远程连接)

## Data and source

Manage account passwords and generate 2FA codes in account details. To move your data to another PC, create an encrypted, password-protected backup under **Settings → Accounts and data → Import and export**. The top-right icon in account details imports or exports just that account's sign-in credentials.

Download the source package, run `setup.cmd` to install dependencies, then run `build.cmd`. [Releases](https://github.com/LUMIAO9527/ChatGPTnx/releases/latest) · [Changelog](CHANGELOG.md) · [License](LICENSE)
