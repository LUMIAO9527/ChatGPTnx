<div align="right">

[简体中文](README.md) · **English**

</div>

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/nx-mark-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/nx-mark-light.png">
  <img src="docs/images/nx-mark.png" width="76" alt="ChatGPTnx">
</picture>

<h1>ChatGPTnx</h1>

<p><strong>Track quotas, switch accounts, resume tasks from the system tray, and control your PC from a phone.</strong></p>

<p>
  <a href="https://github.com/luirai/ChatGPTnx/releases/latest/download/ChatGPTnx.exe"><b>Download ChatGPTnx.exe</b></a>
  &nbsp;·&nbsp;
  <a href="https://github.com/luirai/ChatGPTnx/releases/latest">Release Notes &amp; Offline Demo</a>
  &nbsp;·&nbsp;
  <a href="USAGE.md">User Guide (Chinese)</a>
  &nbsp;·&nbsp;
  <a href="CHANGELOG.md">Changelog</a>
</p>

<p>If version 2.3.2 or earlier rejects the release URL, quit from the system tray and replace only ChatGPTnx.exe in the original folder. Keep all other files.</p>

<p>
  <img src="docs/images/badges/platform.svg" alt="Supported operating systems" height="20">
  &nbsp;
  <img src="docs/images/badges/version.svg" alt="Current release" height="20">
</p>

<br>

<img src="docs/images/home-dark.png" width="236" alt="Dark frosted-glass home panel showing active account, 5h and weekly quotas, and next handoff">
&nbsp;&nbsp;&nbsp;
<img src="docs/images/home-light.png" width="236" alt="Light frosted-glass home panel showing real-time quotas across accounts">

</div>

<br>

## Video Introduction

Chinese narration and subtitles.

https://github.com/user-attachments/assets/e1d24f80-0716-4bba-a024-7058e5c0b2e0

## What’s new in 2.4.5

The update page now shows the available version and release notes together, and lets you track or cancel downloads. You can also open the GitHub project from the offline demo.

## What’s new in 2.4.4

Mobile remote control has a simpler interface and remembers your quality preference, while the desktop app redesigns the quota overview and add-account flow. Outbound connections support system and environment proxies, manual refresh rechecks accounts paused after HTTP 403, and Settings can export a redacted diagnostic report in one click.

## What’s new in 2.4.3

The desktop settings pages now share a consistent layout and appearance across frosted and solid themes. The redesigned mobile interface has a standalone launch screen, reuses pairing on the same device, and stays connected and in sync with the desktop during repeated window switches. HD streaming splits large frames, refreshes zoomed regions at device pixel density, and sharpens still images with PNG. You can also upload files securely to the desktop and customize key combinations and quick phrases.

## What’s new in 2.4.2

Unified light and dark styling across desktop and mobile, redesigned remote connection and private network settings, and improved back navigation. Accounts default to a 30-day expiry and accept otpauth:// links, card portal links, and Base32 keys for 2FA. Codex CLI sign-in checks availability on the first screen and deduplicates prompts. This update also improves self-updates and focus handling, adds a native file picker for vault backups, and switches accounts immediately at 0% quota with better attribution for resumed tasks.

## What’s new in 2.4.1

Fixed display and copying of 2FA codes in account details and on the sign-in-again page.

## What’s new in 2.4.0

The Windows app now runs on Rust. This release restores progress text and smooth frosted window corners, and improves identification of interrupted tasks in Orca and the desktop app after account changes. To upgrade from 2.3.2 or earlier, quit the app from the tray and replace only ChatGPTnx.exe in its original folder.

## Key Capabilities

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>Real-Time Multi-Account Quotas &amp; Relay</h3>
      <p>Monitor 5-hour and weekly remaining quotas with reset countdowns directly from the system tray. Pin the next account, enable automatic handoff when limits are reached, schedule recovery switches, warm up standby timers, and track cross-platform token usage.</p>
    </td>
    <td width="50%" valign="top">
      <h3>Isolated Sign-In Without Interrupting Work</h3>
      <p>Add new accounts or sign back in to existing ones inside a dedicated window that captures credentials and refreshes quotas while your active session keeps running. Choose to switch immediately or stay on your current account.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>Resume Tasks After Switching Accounts</h3>
      <p>After verifying the new account, ChatGPTnx can resume tasks in supported desktop and command-line sessions. In a collaboration window, it sends a prompt only when it can identify a single eligible idle conversation.</p>
    </td>
    <td width="50%" valign="top">
      <h3>Control Your PC from a Phone Browser</h3>
      <p>Approve pairing on your PC to check quotas, switch accounts, and control a window or an entire display from your phone. The touchpad and shortcuts work in portrait and landscape. Local mouse and keyboard input takes priority.</p>
    </td>
  </tr>
  <tr>
    <td colspan="2" valign="top">
      <h3>Local DPAPI Encryption &amp; Portable Backups</h3>
      <p>Credentials, saved passwords, TOTP 2FA secrets, and paired device keys are encrypted locally using DPAPI. Generate live 6-digit 2FA codes, import authenticator QR codes, export single-account credentials, or migrate with password-protected <code>.nxbackup</code> archives.</p>
    </td>
  </tr>
</table>

---

## Interface Gallery

> The desktop interface and offline demo are presented in Chinese.

| Confirm Account Handoff | Review Continuation History | Compare All Quotas |
| :---: | :---: | :---: |
| <img src="docs/images/handoff-confirm.png" width="210" alt="Confirm active and next accounts before handoff"> | <img src="docs/images/continue-history.png" width="210" alt="Task continuation results, timestamps, and retry actions"> | <img src="docs/images/quota-overview.png" width="210" alt="Quotas and reset times across all accounts"> |

| Usage Trends &amp; Analytics | Passwords &amp; 2FA Vault | In-App Updates |
| :---: | :---: | :---: |
| <img src="docs/images/personal-usage.png" width="210" alt="Date ranges, token totals, and usage trends"> | <img src="docs/images/account-security.png" width="210" alt="Saved password, authenticator, and live 2FA code"> | <img src="docs/images/version-update.png" width="210" alt="Current version, update check, and release notes"> |

---

## Remote Connection & Screen Control

<div align="center">
  <img src="docs/images/remote-pairing.png" width="220" alt="ChatGPTnx Remote panel with cloud relay, private network, and Wi-Fi pairing">
</div>

<br>

Open **Remote** on your PC and choose a route. Scan the QR code or open the copied URL in your phone browser. Compare the codes on both screens and approve the connection on your PC. After a restart or update, use the same URL with the original browser and its pairing data intact.

| Route | Best For | Transport &amp; Security |
| :--- | :--- | :--- |
| **Cloud Relay (Self-Hosted)** | Access across public, campus, or cellular networks | HTTPS with end-to-end encrypted payloads ([setup guide](tools/nx-relay/README.md)) |
| **Private network** | Both devices on the same supported virtual private network | Cloud pairing supports encrypted direct connections. Use manual HTTP endpoints only on trusted networks. |
| **Wi-Fi** | Low-latency access on a trusted LAN | Plaintext local HTTP (port 8767), intended for trusted local networks only |

- **Single-Window & Full-Display Control**: Switch between individual application windows or full monitors in the **window list** on your phone.
- **System File Picker Following**: During single-window control, system file pickers opened by the target window appear automatically on your phone; confirming or canceling returns smoothly to the original window with your zoom and control mode intact.
- **Desktop-First Input**: Moving your PC mouse or typing immediately yields control back to the desktop. After roughly two seconds of desktop idle time, the phone offers **Resume control**. See the [Remote section in the User Guide](USAGE.md#远程连接).

---

## Resume Tasks After Switching Accounts

Enable **Automatic handoff** and **Task continuation** under **Settings → Handoff and continuation**:

- **Desktop and command line** The desktop app uses its built-in continuation action or sends your configured prompt. Supported command-line sessions use the default credentials file and resume from local history with the native resume command.
- **Collaboration windows** Use system credentials and disable automatic account selection and server sharing. After a quota limit triggers a manual or automatic switch, ChatGPTnx verifies the new account and sends one prompt if it can identify a single eligible idle conversation. It skips orchestration tasks and external bot sessions.

---

## Quick Start

### Requirements

| Component | Requirement |
| :--- | :--- |
| Operating System | Windows 10 / 11 (64-bit) |
| Desktop client | A supported desktop app with at least one signed-in account |
| Runtimes | WebView2 Runtime |

### Setup

1. **Launch**: Run `ChatGPTnx.exe` and select a program folder. Open NX anytime from the system tray.
2. **Add Accounts**: Click **Add account** to sign in and refresh quotas in an isolated window, then select **Done** or **Switch to this account**.
3. **Configure Relay**: Click **Next account** on the home panel for manual handoff, or turn on **Automatic handoff** and **Task continuation** in Settings.
4. **Stay Updated**: Check for and install releases under **Settings → About → Version update** while preserving accounts, usage history, and settings.

---

## Security & Building from Source

- **Local Protection**: Login credentials, passwords, 2FA secrets, and paired device sessions are protected locally with DPAPI. Create password-encrypted `.nxbackup` archives under **Settings → Accounts and data → Import and export**, or import/export a single account's credentials from its detail header.
- **Build from Source**:

```cmd
cd rust
cargo build --locked --release -p nx-desktop
```

[Single-file build instructions](rust/README.md)

<div align="center">

[Latest Release](https://github.com/luirai/ChatGPTnx/releases/latest) · [User Guide (Chinese)](USAGE.md) · [Self-Hosted Relay](tools/nx-relay/README.md) · [Changelog](CHANGELOG.md) · [Offline Demo](ChatGPTnx-v2.4.5.html) · [MIT License](LICENSE)

</div>
