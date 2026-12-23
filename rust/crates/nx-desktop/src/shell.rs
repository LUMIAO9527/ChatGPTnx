//! Native shell primitives: tray icon, window geometry, autostart registry,
//! hotkeys, focus guard and close/quit veto rules.
//!
//! Pure policy lives in plain structs so unit tests exercise DPI math,
//! multi-monitor placement, the 150 ms focus-hide race and failure handling
//! without a live Explorer, registry hive or foreground window. The Windows
//! implementations live at the bottom behind the same small traits.

use crate::ports::{Clock, SystemClock};
use crate::{
    panel_focus::{BlurLease, BlurLeases, BlurReason},
    service::FocusGuard,
};
use std::fmt;
use std::path::Path;

pub const FOCUS_HIDE_DELAY_MS: u64 = 150;
pub const POPUP_GAP: i32 = 8;
pub const POPUP_MARGIN: i32 = 8;

pub const PANEL_HOME_SIZE: Size = Size {
    width: 312,
    height: 458,
};
pub const PANEL_WORKSPACE_SIZE: Size = Size {
    width: 312,
    height: 458,
};
pub const PANEL_MIN_SIZE: Size = Size {
    width: 300,
    height: 96,
};

pub const WS_EX_TOOLWINDOW_EXT: u32 = 0x0000_0080;
pub const WS_EX_APPWINDOW_EXT: u32 = 0x0004_0000;
pub const GWL_EXSTYLE: i32 = -20;

pub const WM_APP: u32 = 0x8000;
pub const WM_TRAYCALLBACK: u32 = WM_APP + 1;
pub const WM_STOP: u32 = WM_APP + 2;
pub const WM_TRAY_SHOW: u32 = WM_APP + 3;
pub const WM_HOTKEY: u32 = 0x0312;

pub const NIM_ADD: u32 = 0x0;
pub const NIM_MODIFY: u32 = 0x1;
pub const NIM_DELETE: u32 = 0x2;
pub const NIM_SET_VERSION: u32 = 0x4;
pub const NIF_MESSAGE: u32 = 0x01;
pub const NIF_ICON: u32 = 0x02;
pub const NIF_TIP: u32 = 0x04;
pub const NIF_INFO: u32 = 0x10;
pub const NIF_SHOWTIP: u32 = 0x80;
pub const TRAY_VERSION: u32 = 4;
pub const TRAY_ICON_ID: u32 = 1;
pub const TRAY_WINDOW_CLASS: &str = "ChatGPTnxTrayWnd";
pub const ICON_RETRY_MS: u32 = 2_000;

pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_CONTEXTMENU: u32 = 0x007B;
pub const NIN_BALLOONHIDE: u32 = 0x0403;
pub const NIN_BALLOONTIMEOUT: u32 = 0x0404;
pub const NIN_BALLOONUSERCLICK: u32 = 0x0405;

pub const AUTOSTART_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const AUTOSTART_VALUE: &str = "ChatGPTnx";

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_NOREPEAT: u32 = 0x4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }

    pub const fn contains(self, point: Point) -> bool {
        point.x >= self.left && point.x < self.right && point.y >= self.top && point.y < self.bottom
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelView {
    Home,
    Workspace,
}

impl PanelView {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "home" => Some(Self::Home),
            "workspace" => Some(Self::Workspace),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Workspace => "workspace",
        }
    }

    pub const fn logical_size(self) -> Size {
        match self {
            Self::Home => PANEL_HOME_SIZE,
            Self::Workspace => PANEL_WORKSPACE_SIZE,
        }
    }
}

fn round_ties_even(value: f64) -> i32 {
    value.round_ties_even() as i32
}

/// Convert logical pixels to physical pixels using the same ties-to-even
/// rounding as the existing Python shell.
pub fn scale_for_dpi(value: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { 96 } else { dpi };
    round_ties_even(f64::from(value) * f64::from(dpi) / 96.0)
}

pub fn physical_size(view: PanelView, dpi: u32) -> Size {
    let logical = view.logical_size();
    Size {
        width: scale_for_dpi(logical.width, dpi),
        height: scale_for_dpi(logical.height, dpi),
    }
}

pub fn physical_min_size(dpi: u32) -> Size {
    Size {
        width: scale_for_dpi(PANEL_MIN_SIZE.width, dpi),
        height: scale_for_dpi(PANEL_MIN_SIZE.height, dpi),
    }
}

/// Place the panel next to the tray icon on its monitor's work area. All
/// coordinates are physical pixels. The 8 px gap separates the panel from the
/// taskbar and the 8 px margin keeps it inside the monitor work area.
pub fn popup_position(
    icon: Rect,
    work: Rect,
    monitor: Rect,
    size: Size,
    gap: i32,
    margin: i32,
) -> Point {
    let (il, it, ir, ib) = (icon.left, icon.top, icon.right, icon.bottom);
    let (ml, mt, mr, mb) = (monitor.left, monitor.top, monitor.right, monitor.bottom);
    let (wl, wt, wr, wb) = (work.left, work.top, work.right, work.bottom);
    let edge = if wb < mb {
        "bottom"
    } else if wt > mt {
        "top"
    } else if wl > ml {
        "left"
    } else if wr < mr {
        "right"
    } else {
        let cx = f64::from(il + ir) / 2.0;
        let cy = f64::from(it + ib) / 2.0;
        let candidates = [
            ("left", (cx - f64::from(ml)).abs()),
            ("right", (f64::from(mr) - cx).abs()),
            ("top", (cy - f64::from(mt)).abs()),
            ("bottom", (f64::from(mb) - cy).abs()),
        ];
        let mut best = candidates[0];
        for candidate in &candidates[1..] {
            if candidate.1 < best.1 {
                best = *candidate;
            }
        }
        best.0
    };
    let (x, y) = match edge {
        "bottom" => (
            round_ties_even(f64::from(il + ir - size.width) / 2.0),
            it - gap - size.height,
        ),
        "top" => (
            round_ties_even(f64::from(il + ir - size.width) / 2.0),
            ib + gap,
        ),
        "left" => (
            ir + gap,
            round_ties_even(f64::from(it + ib - size.height) / 2.0),
        ),
        _ => (
            il - gap - size.width,
            round_ties_even(f64::from(it + ib - size.height) / 2.0),
        ),
    };
    let x = x.min(wr - size.width - margin).max(wl + margin);
    let y = y.min(wb - size.height - margin).max(wt + margin);
    Point { x, y }
}

pub fn place_at_tray(
    icon: Option<Rect>,
    cursor: Point,
    work: Rect,
    monitor: Rect,
    view: PanelView,
    dpi: u32,
) -> Rect {
    let size = physical_size(view, dpi);
    let anchor = icon.unwrap_or(Rect::new(
        cursor.x - 8,
        cursor.y - 8,
        cursor.x + 8,
        cursor.y + 8,
    ));
    let point = popup_position(anchor, work, monitor, size, POPUP_GAP, POPUP_MARGIN);
    Rect::new(
        point.x,
        point.y,
        point.x + size.width,
        point.y + size.height,
    )
}

/// Tool window extension style: never show a taskbar button or Alt+Tab entry.
pub fn tool_window_ex_style(existing: u32) -> u32 {
    (existing | WS_EX_TOOLWINDOW_EXT) & !WS_EX_APPWINDOW_EXT
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    Light,
    Dark,
}

impl Appearance {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMaterial {
    Glass,
    Solid,
}

impl WindowMaterial {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "glass" => Some(Self::Glass),
            "solid" => Some(Self::Solid),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Glass => "glass",
            Self::Solid => "solid",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeAppearance {
    pub appearance: Appearance,
    pub material: WindowMaterial,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppearanceError {
    InvalidAppearance,
    InvalidMaterial,
}

impl fmt::Display for AppearanceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidAppearance => "appearance must be light or dark",
            Self::InvalidMaterial => "material must be glass or solid",
        })
    }
}

impl std::error::Error for AppearanceError {}

pub fn validate_appearance(
    appearance: &str,
    material: &str,
) -> Result<NativeAppearance, AppearanceError> {
    let appearance = Appearance::parse(appearance).ok_or(AppearanceError::InvalidAppearance)?;
    let material = WindowMaterial::parse(material).ok_or(AppearanceError::InvalidMaterial)?;
    Ok(NativeAppearance {
        appearance,
        material,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryError {
    pub code: Option<u32>,
    pub message: String,
}

impl RegistryError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
        }
    }

    pub fn with_code(code: u32) -> Self {
        Self {
            code: Some(code),
            message: format!("Windows registry error {code}"),
        }
    }
}

impl fmt::Display for RegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RegistryError {}

/// Injectable HKCU access so tests never touch the real Run key.
pub trait RegistryPort {
    fn set_string(&mut self, key: &str, value_name: &str, value: &str)
        -> Result<(), RegistryError>;
    fn delete_value(&mut self, key: &str, value_name: &str) -> Result<(), RegistryError>;
    fn remove_install_registration(&mut self, _executable: &Path) -> Result<(), RegistryError> {
        self.delete_value(AUTOSTART_KEY, AUTOSTART_VALUE)
    }
}

pub fn autostart_command(executable: &Path) -> String {
    format!("\"{}\"", executable.to_string_lossy())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartResult {
    pub ok: bool,
    pub enabled: bool,
    pub setting_changed: bool,
    pub error: Option<String>,
}

/// Write or delete the Run value first; only a successful registry write
/// updates the in-memory `autostart` setting.
pub fn set_autostart(
    registry: &mut dyn RegistryPort,
    executable: &Path,
    enable: bool,
    setting: &mut bool,
) -> AutostartResult {
    let previous = *setting;
    let result = if enable {
        registry.set_string(
            AUTOSTART_KEY,
            AUTOSTART_VALUE,
            &autostart_command(executable),
        )
    } else {
        registry.delete_value(AUTOSTART_KEY, AUTOSTART_VALUE)
    };
    match result {
        Ok(()) => {
            *setting = enable;
            AutostartResult {
                ok: true,
                enabled: enable,
                setting_changed: previous != enable,
                error: None,
            }
        }
        Err(error) => AutostartResult {
            ok: false,
            enabled: *setting,
            setting_changed: false,
            error: Some(format!("开机自启设置失败：{}", error.message)),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Add,
    Modify,
    Delete,
    SetVersion,
}

impl TrayCommand {
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Add => NIM_ADD,
            Self::Modify => NIM_MODIFY,
            Self::Delete => NIM_DELETE,
            Self::SetVersion => NIM_SET_VERSION,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayIconData {
    pub hwnd: isize,
    pub id: u32,
    pub flags: u32,
    pub callback_message: u32,
    /// Non-null icon handle, or `None` when `NIF_ICON` must not be set.
    pub h_icon: Option<usize>,
    pub tip: String,
    pub info_title: Option<String>,
    pub info: Option<String>,
    pub version: u32,
}

pub trait TrayPort {
    fn notify_icon(&mut self, command: TrayCommand, data: &TrayIconData) -> bool;

    /// Valid non-null icon handle for `NIF_ICON`; `None` clears the flag.
    fn icon_handle(&mut self) -> Option<usize> {
        None
    }
}

/// Keep `NIF_ICON` only when a non-null icon handle is available.
pub fn tray_icon_flags(requested: u32, h_icon: Option<usize>) -> u32 {
    if h_icon.is_some_and(|handle| handle != 0) {
        requested
    } else {
        requested & !NIF_ICON
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCallback {
    None,
    LeftClick,
    RightClick,
    BalloonClick,
}

pub struct TrayController<P: TrayPort> {
    port: P,
    hwnd: isize,
    id: u32,
    tip: String,
    registered: bool,
    version_set: bool,
    retry_pending: bool,
    taskbar_readds: u32,
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

impl<P: TrayPort> TrayController<P> {
    pub fn new(port: P, hwnd: isize, id: u32, title: impl Into<String>) -> Self {
        Self {
            port,
            hwnd,
            id,
            tip: truncate_chars(&title.into(), 127),
            registered: false,
            version_set: false,
            retry_pending: false,
            taskbar_readds: 0,
        }
    }

    pub fn port(&self) -> &P {
        &self.port
    }

    pub fn port_mut(&mut self) -> &mut P {
        &mut self.port
    }

    pub fn registered(&self) -> bool {
        self.registered
    }

    pub fn version_set(&self) -> bool {
        self.version_set
    }

    pub fn retry_pending(&self) -> bool {
        self.retry_pending
    }

    pub fn taskbar_readds(&self) -> u32 {
        self.taskbar_readds
    }

    pub fn tip(&self) -> &str {
        &self.tip
    }

    fn base_data(&self, flags: u32, h_icon: Option<usize>) -> TrayIconData {
        let h_icon = h_icon.filter(|handle| *handle != 0);
        let flags = tray_icon_flags(flags, h_icon);
        TrayIconData {
            hwnd: self.hwnd,
            id: self.id,
            flags,
            callback_message: WM_TRAYCALLBACK,
            h_icon,
            tip: self.tip.clone(),
            info_title: None,
            info: None,
            version: 0,
        }
    }

    /// Register or re-register the icon and set its version. `TaskbarCreated`
    /// calls this again after Explorer restarts.
    pub fn register(&mut self) -> bool {
        let h_icon = self.port.icon_handle().filter(|handle| *handle != 0);
        let flags = if h_icon.is_some() {
            NIF_MESSAGE | NIF_ICON | NIF_TIP
        } else {
            NIF_MESSAGE | NIF_TIP
        };
        let data = self.base_data(flags, h_icon);
        let mut added = self.port.notify_icon(TrayCommand::Add, &data);
        if !added {
            // TaskbarCreated can arrive while the icon still exists; restore
            // its callback and tooltip instead of giving up.
            added = self.port.notify_icon(TrayCommand::Modify, &data);
        }
        if added {
            let mut version = self.base_data(0, None);
            version.version = TRAY_VERSION;
            self.version_set = self.port.notify_icon(TrayCommand::SetVersion, &version);
            self.registered = true;
            self.retry_pending = false;
        } else {
            self.registered = false;
            self.version_set = false;
            self.retry_pending = true;
        }
        added
    }

    pub fn retry_registration(&mut self) -> bool {
        self.register()
    }

    pub fn taskbar_created(&mut self) -> bool {
        self.taskbar_readds = self.taskbar_readds.saturating_add(1);
        self.register()
    }

    pub fn update_tip(&mut self, title: &str) -> bool {
        self.tip = truncate_chars(title, 127);
        if !self.registered {
            return false;
        }
        let data = self.base_data(NIF_TIP | NIF_SHOWTIP, None);
        self.port.notify_icon(TrayCommand::Modify, &data)
    }

    pub fn notify(&mut self, message: &str, title: &str) -> bool {
        if !self.registered {
            return false;
        }
        let mut data = self.base_data(NIF_INFO | NIF_SHOWTIP, None);
        data.info_title = Some(truncate_chars(title, 63));
        data.info = Some(truncate_chars(message, 255));
        let accepted = self.port.notify_icon(TrayCommand::Modify, &data);
        if !accepted {
            data.info_title = None;
            data.info = None;
        }
        accepted
    }

    pub fn destroy(&mut self) -> bool {
        let data = self.base_data(0, None);
        let accepted = self.port.notify_icon(TrayCommand::Delete, &data);
        self.registered = false;
        self.version_set = false;
        self.retry_pending = false;
        accepted
    }

    pub fn handle_callback(&mut self, event: u32) -> TrayCallback {
        match event & 0xFFFF {
            WM_LBUTTONUP => TrayCallback::LeftClick,
            WM_RBUTTONUP | WM_CONTEXTMENU => TrayCallback::RightClick,
            NIN_BALLOONUSERCLICK => TrayCallback::BalloonClick,
            NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT => TrayCallback::None,
            _ => TrayCallback::None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayCandidate {
    pub email: String,
    pub alias: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayMenuAction {
    Relay(Option<String>),
    ToggleAutostart,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuItem {
    pub label: String,
    pub enabled: bool,
    pub checked: bool,
    pub action: TrayMenuAction,
}

pub fn tray_menu(
    candidate: Option<&RelayCandidate>,
    busy: bool,
    autostart: bool,
) -> Vec<TrayMenuItem> {
    let label = match candidate {
        Some(candidate) => {
            let who = candidate
                .alias
                .as_deref()
                .filter(|alias| !alias.is_empty())
                .unwrap_or_else(|| {
                    candidate
                        .email
                        .split('@')
                        .next()
                        .unwrap_or(&candidate.email)
                });
            format!("下一棒 · {who}")
        }
        None => "下一棒".to_owned(),
    };
    vec![
        TrayMenuItem {
            label,
            enabled: candidate.is_some() && !busy,
            checked: false,
            action: TrayMenuAction::Relay(candidate.map(|value| value.email.clone())),
        },
        TrayMenuItem {
            label: "开机自启".to_owned(),
            enabled: true,
            checked: autostart,
            action: TrayMenuAction::ToggleAutostart,
        },
        TrayMenuItem {
            label: "退出 ChatGPTnx".to_owned(),
            enabled: true,
            checked: false,
            action: TrayMenuAction::Quit,
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HideReason {
    User,
    Blur,
    Focus,
    Outside,
    Complete,
    Repair,
}

impl HideReason {
    pub fn is_automatic(self) -> bool {
        matches!(self, Self::Blur | Self::Focus | Self::Outside)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingHide {
    pub token: u64,
    pub revision: i64,
    pub display_generation: u64,
    pub due_ms: u64,
    lease_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuardObservation {
    pub now_ms: u64,
    pub cursor_over_tray: bool,
    pub foreground_is_ours: bool,
}

/// Focus guard state machine. A blur arms a hide 150 ms in the future; the
/// confirmation re-checks the display generation, guard revision, cursor over
/// the tray, foreground ownership, switching/login/setup/dialog and the
/// guarded UI flags before hiding.
pub struct FocusGuardController {
    visible: bool,
    display_generation: u64,
    hide_token: u64,
    guard: FocusGuard,
    blur_leases: BlurLeases,
    view_leases: [Option<BlurLease>; 3],
    pending: Option<PendingHide>,
    last_hide_reason: Option<HideReason>,
    hide_count: u64,
    topmost_requested: bool,
    last_shown_ms: u64,
}

impl Default for FocusGuardController {
    fn default() -> Self {
        Self::new()
    }
}

impl FocusGuardController {
    pub fn new() -> Self {
        Self::with_blur_leases(BlurLeases::default())
    }

    pub fn with_blur_leases(blur_leases: BlurLeases) -> Self {
        Self {
            visible: false,
            display_generation: 0,
            hide_token: 0,
            guard: FocusGuard::default(),
            blur_leases,
            view_leases: Default::default(),
            pending: None,
            last_hide_reason: None,
            hide_count: 0,
            topmost_requested: false,
            last_shown_ms: 0,
        }
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    pub fn display_generation(&self) -> u64 {
        self.display_generation
    }

    pub fn hide_token(&self) -> u64 {
        self.hide_token
    }

    pub fn focus_guard(&self) -> FocusGuard {
        self.guard
    }

    pub fn pending_hide(&self) -> Option<PendingHide> {
        self.pending
    }

    pub fn last_hide_reason(&self) -> Option<HideReason> {
        self.last_hide_reason
    }

    pub fn hide_count(&self) -> u64 {
        self.hide_count
    }

    pub fn topmost_requested(&self) -> bool {
        self.topmost_requested
    }

    pub fn last_shown_ms(&self) -> u64 {
        self.last_shown_ms
    }

    pub fn show(&mut self, now_ms: u64) -> u64 {
        self.visible = true;
        self.last_shown_ms = now_ms;
        self.display_generation = self.display_generation.wrapping_add(1);
        self.hide_token = self.hide_token.wrapping_add(1);
        self.pending = None;
        self.topmost_requested = true;
        self.display_generation
    }

    /// Explicitly hide. Automatic reasons are ignored while protected.
    pub fn hide(&mut self, reason: HideReason) -> bool {
        if !self.visible {
            return false;
        }
        self.visible = false;
        self.display_generation = self.display_generation.wrapping_add(1);
        self.hide_token = self.hide_token.wrapping_add(1);
        self.pending = None;
        self.guard.add_account_open = false;
        self.guard.credentials_expanded = false;
        self.guard.remote_open = false;
        self.view_leases = Default::default();
        self.topmost_requested = false;
        self.last_hide_reason = Some(reason);
        self.hide_count = self.hide_count.saturating_add(1);
        true
    }

    /// Update the guarded UI flags from the desktop bridge. Older revisions
    /// are ignored; newer ones replace all flags and expire a stale pending
    /// hide check through the revision comparison.
    pub fn update_focus_guard(
        &mut self,
        add_account_open: bool,
        credentials_expanded: bool,
        revision: i64,
        remote_open: bool,
    ) -> bool {
        if revision <= self.guard.revision {
            return false;
        }
        self.guard.revision = revision;
        let visible = self.visible;
        self.guard.add_account_open = visible && add_account_open;
        self.guard.credentials_expanded = visible && credentials_expanded;
        self.guard.remote_open = visible && remote_open;
        for (slot, (reason, active)) in self.view_leases.iter_mut().zip([
            (BlurReason::AddAccount, self.guard.add_account_open),
            (BlurReason::Credentials, self.guard.credentials_expanded),
            (BlurReason::Remote, self.guard.remote_open),
        ]) {
            self.blur_leases.sync(slot, reason, active);
        }
        if self.guard.credentials_expanded {
            self.topmost_requested = true;
        }
        true
    }

    pub fn is_protected(&self) -> bool {
        self.blur_leases.suppressed()
    }

    /// Arm the delayed blur hide. Returns false when the panel is hidden or
    /// already protected (switching, login, setup, dialog, add-account,
    /// credentials-expanded or remote-open).
    pub fn arm_blur(&mut self, observation: &GuardObservation) -> bool {
        if !self.visible || self.is_protected() {
            return false;
        }
        self.pending = Some(PendingHide {
            token: self.hide_token,
            revision: self.guard.revision,
            display_generation: self.display_generation,
            due_ms: observation.now_ms.saturating_add(FOCUS_HIDE_DELAY_MS),
            lease_revision: self.blur_leases.revision(),
        });
        true
    }

    /// Confirm a previously armed hide after the 150 ms delay. Any race
    /// (display change, revision change, cursor on tray, foreground returned,
    /// switching/dialog/login/setup protection) cancels the hide.
    pub fn confirm_hide(&mut self, observation: &GuardObservation) -> bool {
        let Some(pending) = self.pending else {
            return false;
        };
        if observation.now_ms < pending.due_ms {
            return false;
        }
        self.pending = None;
        if !self.visible {
            return false;
        }
        if pending.token != self.hide_token
            || pending.revision != self.guard.revision
            || pending.display_generation != self.display_generation
            || pending.lease_revision != self.blur_leases.revision()
        {
            return false;
        }
        if self.is_protected() || observation.cursor_over_tray || observation.foreground_is_ours {
            return false;
        }
        self.hide(HideReason::Outside)
    }

    /// Apply an explicit hide request with the production protection rules.
    pub fn request_hide(&mut self, reason: HideReason) -> bool {
        if reason.is_automatic() && self.is_protected() {
            return false;
        }
        if self.blur_leases.holds(BlurReason::Setup) {
            // Only an explicit close ends the setup panel; it is handled by
            // the close guard, never by a focus/style hide.
            return false;
        }
        self.hide(reason)
    }

    /// Tray default action: click opens, click again hides.
    pub fn toggle(&mut self, observation: &GuardObservation) -> bool {
        if self.visible {
            self.hide(HideReason::User);
            false
        } else {
            self.show(observation.now_ms);
            true
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShellActivity {
    pub setup_active: bool,
    pub setup_transaction: bool,
    pub busy: bool,
    pub login_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    Hide,
    Exit,
    Veto,
}

/// Normal close hides to the tray. During first-run setup a close exits the
/// bootstrap process, but a committing location transaction vetoes it.
pub fn on_window_close(activity: ShellActivity) -> CloseAction {
    if activity.setup_active {
        if activity.setup_transaction {
            CloseAction::Veto
        } else {
            CloseAction::Exit
        }
    } else {
        CloseAction::Hide
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitAction {
    Proceed,
    RefuseBusy,
    RefuseLogin,
    VetoTransaction,
}

/// Quit is refused while a login or foreground operation is active, and while
/// a location transaction is committing.
pub fn on_quit_request(activity: ShellActivity) -> QuitAction {
    if activity.setup_transaction {
        QuitAction::VetoTransaction
    } else if activity.login_active {
        QuitAction::RefuseLogin
    } else if activity.busy {
        QuitAction::RefuseBusy
    } else {
        QuitAction::Proceed
    }
}

/// Cleanup order for a normal quit: stop polling, release hotkeys, delete the
/// tray icon, destroy the window, close remote control, then release the lock.
pub const SHUTDOWN_STEPS: [&str; 6] = [
    "stop_polling",
    "unregister_hotkeys",
    "delete_tray",
    "destroy_window",
    "close_remote",
    "release_lock",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: u32,
    pub virtual_key: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyError {
    Empty,
    EmptyPart,
    UnknownModifier(String),
    DuplicateModifier,
    MissingKey,
    UnsupportedKey(String),
}

impl fmt::Display for HotkeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("shortcut is empty"),
            Self::EmptyPart => formatter.write_str("shortcut contains an empty part"),
            Self::UnknownModifier(value) => write!(formatter, "unknown modifier: {value}"),
            Self::DuplicateModifier => formatter.write_str("duplicate modifier"),
            Self::MissingKey => formatter.write_str("shortcut is missing a key"),
            Self::UnsupportedKey(value) => write!(formatter, "unsupported key: {value}"),
        }
    }
}

impl std::error::Error for HotkeyError {}

pub fn parse_hotkey(shortcut: &str) -> Result<HotkeySpec, HotkeyError> {
    let trimmed = shortcut.trim();
    if trimmed.is_empty() {
        return Err(HotkeyError::Empty);
    }
    let parts: Vec<&str> = trimmed.split('+').collect();
    if parts.iter().any(|part| part.is_empty()) {
        return Err(HotkeyError::EmptyPart);
    }
    let Some((key, modifiers)) = parts.split_last() else {
        return Err(HotkeyError::MissingKey);
    };
    let mut flags = MOD_NOREPEAT;
    for modifier in modifiers {
        let flag = match modifier.to_ascii_lowercase().as_str() {
            "alt" => MOD_ALT,
            "ctrl" | "control" => MOD_CONTROL,
            "shift" => MOD_SHIFT,
            other => return Err(HotkeyError::UnknownModifier(other.to_owned())),
        };
        if flags & flag != 0 {
            return Err(HotkeyError::DuplicateModifier);
        }
        flags |= flag;
    }
    let key = key.trim();
    if key.is_empty() {
        return Err(HotkeyError::MissingKey);
    }
    let mut chars = key.chars();
    let first = chars.next().ok_or(HotkeyError::MissingKey)?;
    let virtual_key = if chars.next().is_none() && first.is_ascii_alphanumeric() {
        u32::from(first.to_ascii_uppercase() as u8)
    } else if let Some(function_number) = key
        .strip_prefix('F')
        .or_else(|| key.strip_prefix('f'))
        .filter(|number| !number.is_empty() && number.chars().all(|digit| digit.is_ascii_digit()))
        .and_then(|number| number.parse::<u32>().ok())
        .filter(|number| (1..=24).contains(number))
    {
        0x70 + (function_number - 1)
    } else {
        return Err(HotkeyError::UnsupportedKey(key.to_owned()));
    };
    Ok(HotkeySpec {
        modifiers: flags,
        virtual_key,
    })
}

pub trait HotkeyPort {
    fn register(&mut self, id: i32, spec: HotkeySpec) -> bool;
    fn unregister(&mut self, id: i32);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyRegistration {
    pub email: String,
    pub shortcut: String,
    pub id: i32,
    pub registered: bool,
}

pub struct HotkeysController<P: HotkeyPort> {
    port: P,
    signature: Vec<(String, String)>,
    bindings: Vec<HotkeyRegistration>,
    active: Vec<(i32, String)>,
}

impl<P: HotkeyPort> HotkeysController<P> {
    pub fn new(port: P) -> Self {
        Self {
            port,
            signature: Vec::new(),
            bindings: Vec::new(),
            active: Vec::new(),
        }
    }

    pub fn port(&self) -> &P {
        &self.port
    }

    pub fn port_mut(&mut self) -> &mut P {
        &mut self.port
    }

    pub fn registrations(&self) -> Vec<HotkeyRegistration> {
        self.bindings.clone()
    }

    pub fn email_for_id(&self, id: i32) -> Option<&str> {
        self.active
            .iter()
            .find(|(candidate, _)| *candidate == id)
            .map(|(_, email)| email.as_str())
    }

    pub fn is_registered(&self, email: &str) -> Option<bool> {
        self.bindings
            .iter()
            .find(|binding| binding.email == email)
            .map(|binding| binding.registered)
    }

    fn release_active(&mut self) {
        for (id, _) in self.active.drain(..) {
            self.port.unregister(id);
        }
    }

    /// Configure account hotkeys. Identical assignments are a no-op; a changed
    /// set unregisters previous ids, registers the new ones and reports every
    /// registration result (including failures).
    pub fn configure(&mut self, assignments: &[(String, String)]) -> Vec<HotkeyRegistration> {
        let signature: Vec<(String, String)> = assignments
            .iter()
            .filter(|(_, shortcut)| !shortcut.is_empty())
            .cloned()
            .collect();
        if signature == self.signature {
            return self.registrations();
        }
        self.release_active();
        self.signature = signature;
        self.bindings.clear();
        for (index, (email, shortcut)) in self.signature.iter().enumerate() {
            let id = i32::try_from(index + 1).unwrap_or(i32::MAX);
            let registered = parse_hotkey(shortcut)
                .map(|spec| self.port.register(id, spec))
                .unwrap_or(false);
            if registered {
                self.active.push((id, email.clone()));
            }
            self.bindings.push(HotkeyRegistration {
                email: email.clone(),
                shortcut: shortcut.clone(),
                id,
                registered,
            });
        }
        self.registrations()
    }

    /// Unregister all active hotkeys and mark the last report inactive.
    pub fn close(&mut self) {
        self.release_active();
        self.signature.clear();
        for binding in &mut self.bindings {
            binding.registered = false;
        }
    }
}

/// Real Win32 registry port. Used only when the desktop shell runs; tests
/// inject a recording registry instead.
#[cfg(windows)]
pub struct Win32Registry;

#[cfg(windows)]
impl RegistryPort for Win32Registry {
    fn set_string(
        &mut self,
        key: &str,
        value_name: &str,
        value: &str,
    ) -> Result<(), RegistryError> {
        win32::registry_set_string(key, value_name, value)
    }

    fn delete_value(&mut self, key: &str, value_name: &str) -> Result<(), RegistryError> {
        win32::registry_delete_value(key, value_name)
    }

    fn remove_install_registration(&mut self, executable: &Path) -> Result<(), RegistryError> {
        win32::remove_install_registration(executable)
    }
}

#[cfg(windows)]
pub struct Win32TrayPort;

#[cfg(windows)]
impl TrayPort for Win32TrayPort {
    fn notify_icon(&mut self, command: TrayCommand, data: &TrayIconData) -> bool {
        win32::notify_icon(command, data)
    }

    fn icon_handle(&mut self) -> Option<usize> {
        win32::application_icon()
    }
}

#[cfg(windows)]
pub struct Win32HotkeyPort;

#[cfg(windows)]
impl HotkeyPort for Win32HotkeyPort {
    fn register(&mut self, id: i32, spec: HotkeySpec) -> bool {
        win32::register_hotkey(id, spec)
    }

    fn unregister(&mut self, id: i32) {
        win32::unregister_hotkey(id);
    }
}

/// Native duplicate-launch signal: asks the tray window to show its panel.
pub struct Win32TraySignal;

impl crate::lifecycle::TraySignalPort for Win32TraySignal {
    fn signal_tray_open(&mut self) -> bool {
        signal_tray_open_win32()
    }
}

pub fn signal_tray_open_win32() -> bool {
    #[cfg(windows)]
    {
        win32::signal_tray_open()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// RegisterWindowMessageW("TaskbarCreated") for re-adding the tray icon after
/// Explorer restarts.
pub fn taskbar_created_message() -> Option<u32> {
    #[cfg(windows)]
    {
        let name = win32::wide_null("TaskbarCreated");
        // SAFETY: `name` is a NUL-terminated UTF-16 string.
        let message = unsafe { win32::RegisterWindowMessageW(name.as_ptr()) };
        (message != 0).then_some(message)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Monotonic millisecond timestamp for focus-guard observations. The offset
/// keeps 0 reserved for an unset observation.
pub fn observation_now_ms() -> u64 {
    SystemClock.monotonic_ms().saturating_add(1)
}

/// Build a focus-guard observation from one captured tray/foreground snapshot.
pub fn tray_observation(
    hwnd: isize,
    rect: Rect,
    cursor: Point,
    foreground: isize,
    now_ms: u64,
) -> GuardObservation {
    GuardObservation {
        now_ms,
        cursor_over_tray: rect.contains(cursor),
        foreground_is_ours: foreground == hwnd && hwnd != 0,
    }
}

/// Read the tray icon rectangle, monitor and work area, DPI and cursor state in
/// one observation. Returns `None` when the live tray icon cannot be located.
#[cfg(windows)]
pub fn observe_tray(hwnd: isize, icon_id: u32) -> Option<GuardObservation> {
    let rect = win32::tray_icon_rect(hwnd, icon_id)?;
    let cursor = win32::cursor_pos()?;
    let foreground = win32::foreground_window();
    Some(tray_observation(
        hwnd,
        rect,
        cursor,
        foreground as isize,
        observation_now_ms(),
    ))
}

/// Live monitor/work-area lookup for a tray icon rectangle.
#[cfg(windows)]
pub fn monitor_for_rect(icon: Rect) -> Option<(Rect, Rect)> {
    win32::monitor_for_rect(icon)
}

/// Apply the tool-window extended style to a live HWND (removes taskbar button).
#[cfg(windows)]
pub fn apply_tool_window_style(hwnd: isize) -> bool {
    win32::apply_tool_window_style(hwnd)
}

/// Real per-window DPI with a 96 DPI fallback.
#[cfg(windows)]
pub fn window_dpi(hwnd: isize) -> u32 {
    win32::window_dpi(hwnd)
}

/// Opt into Per-Monitor V2 DPI awareness before creating any window.
pub fn set_process_dpi_awareness() -> bool {
    #[cfg(windows)]
    {
        // SAFETY: DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 is the documented
        // pseudo-handle (-4); no pointer dereference occurs.
        unsafe { win32::SetProcessDpiAwarenessContext((-4_isize) as *mut std::ffi::c_void) != 0 }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
#[allow(non_snake_case)]
pub(crate) mod win32 {
    use super::{
        tool_window_ex_style, tray_icon_flags, HotkeySpec, Rect, RegistryError, TrayCommand,
        TrayIconData, GWL_EXSTYLE, TRAY_WINDOW_CLASS, WM_TRAY_SHOW,
    };
    use std::ffi::c_void;
    use std::mem::size_of;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct WinPoint {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: WinRect,
        rc_work: WinRect,
        dw_flags: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        hwnd: *mut c_void,
        u_id: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: *mut c_void,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: Guid,
        h_balloon_icon: *mut c_void,
    }

    #[repr(C)]
    struct NotifyIconIdentifier {
        cb_size: u32,
        hwnd: *mut c_void,
        u_id: u32,
        guid_item: Guid,
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn SetProcessDpiAwarenessContext(context: *mut c_void) -> i32;
        fn GetWindowLongPtrW(hwnd: *mut c_void, index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: *mut c_void, index: i32, value: isize) -> isize;
        fn FindWindowW(class_name: *const u16, window_name: *const u16) -> *mut c_void;
        fn PostMessageW(hwnd: *mut c_void, message: u32, wparam: usize, lparam: isize) -> i32;
        pub fn RegisterWindowMessageW(name: *const u16) -> u32;
        fn GetCursorPos(point: *mut WinPoint) -> i32;
        fn GetForegroundWindow() -> *mut c_void;
        fn MonitorFromRect(rect: *const WinRect, flags: u32) -> *mut c_void;
        fn GetMonitorInfoW(monitor: *mut c_void, info: *mut MonitorInfo) -> i32;
        fn GetDpiForWindow(hwnd: *mut c_void) -> u32;
        fn GetDpiForSystem() -> u32;
        fn RegisterHotKey(hwnd: *mut c_void, id: i32, modifiers: u32, key: u32) -> i32;
        fn UnregisterHotKey(hwnd: *mut c_void, id: i32) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
        fn LoadImageW(
            module: *mut c_void,
            name: *const u16,
            kind: u32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> *mut c_void;
        fn LoadIconW(instance: *mut c_void, name: *const u16) -> *mut c_void;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn Shell_NotifyIconW(message: u32, data: *const NotifyIconDataW) -> i32;
        fn Shell_NotifyIconGetRect(
            identifier: *const NotifyIconIdentifier,
            icon_location: *mut WinRect,
        ) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn RegCreateKeyExW(
            key: *mut c_void,
            sub_key: *const u16,
            reserved: u32,
            class: *mut u16,
            options: u32,
            desired_access: u32,
            security: *const c_void,
            result: *mut *mut c_void,
            disposition: *mut u32,
        ) -> i32;
        fn RegOpenKeyExW(
            key: *mut c_void,
            sub_key: *const u16,
            options: u32,
            desired_access: u32,
            result: *mut *mut c_void,
        ) -> i32;
        fn RegSetValueExW(
            key: *mut c_void,
            value_name: *const u16,
            reserved: u32,
            value_type: u32,
            data: *const u8,
            data_size: u32,
        ) -> i32;
        fn RegGetValueW(
            key: *mut c_void,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
        fn RegDeleteKeyW(key: *mut c_void, subkey: *const u16) -> i32;
        fn RegDeleteValueW(key: *mut c_void, value_name: *const u16) -> i32;
        fn RegCloseKey(key: *mut c_void) -> i32;
    }

    struct RegistryKey(*mut c_void);

    impl Drop for RegistryKey {
        fn drop(&mut self) {
            // SAFETY: the handle came from RegCreateKeyExW/RegOpenKeyExW and is
            // closed exactly once by this guard.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    const HKEY_CURRENT_USER: *mut c_void = (-2147483647_isize) as *mut c_void;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_SZ: u32 = 1;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    }

    pub(super) fn wide_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn write_wide(destination: &mut [u16], text: &str) {
        let limit = destination.len().saturating_sub(1);
        for (slot, unit) in destination.iter_mut().take(limit).zip(text.encode_utf16()) {
            *slot = unit;
        }
        if let Some(last) = destination.last_mut() {
            *last = 0;
        }
    }

    pub fn notify_icon(command: TrayCommand, data: &TrayIconData) -> bool {
        // SAFETY: NOTIFYICONDATAW is a POD C struct; zero is a valid initial
        // state before every field used by this command is filled in.
        let mut raw: NotifyIconDataW = unsafe { std::mem::zeroed() };
        raw.cb_size = u32::try_from(size_of::<NotifyIconDataW>()).unwrap_or(0);
        raw.hwnd = data.hwnd as *mut c_void;
        raw.u_id = data.id;
        let h_icon = data.h_icon.filter(|handle| *handle != 0);
        raw.u_flags = tray_icon_flags(data.flags, h_icon);
        raw.h_icon = h_icon.unwrap_or(0) as *mut c_void;
        raw.u_callback_message = data.callback_message;
        write_wide(&mut raw.sz_tip, &data.tip);
        if let Some(title) = &data.info_title {
            write_wide(&mut raw.sz_info_title, title);
        }
        if let Some(info) = &data.info {
            write_wide(&mut raw.sz_info, info);
        }
        raw.u_version = data.version;
        // SAFETY: `raw` is initialized and matches NOTIFYICONDATAW for 64-bit
        // and 32-bit Windows; Shell_NotifyIconW only reads it synchronously.
        unsafe { Shell_NotifyIconW(command.as_u32(), &raw) != 0 }
    }

    // Resource IDs match desktop.rc in build.rs. Shared handles belong to user32.
    pub fn window_icon() -> *mut c_void {
        // SAFETY: NULL selects this process image. Resource 1 is the full NX mark.
        unsafe {
            LoadIconW(
                GetModuleHandleW(std::ptr::null()),
                std::ptr::without_provenance(1),
            )
        }
    }

    pub fn application_icon() -> Option<usize> {
        let key = wide_null(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let name = wide_null("SystemUsesLightTheme");
        let mut light = 0u32;
        let mut len = 4u32;
        // SAFETY: both names are terminated and RRF_RT_REG_DWORD limits the value to four bytes.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                0x10,
                std::ptr::null_mut(),
                (&mut light as *mut u32).cast(),
                &mut len,
            )
        };
        let id = if status == 0 && light != 0 {
            3usize
        } else {
            2usize
        };
        // SAFETY: the process image owns both icon groups. Request the taskbar's small icon size.
        let handle = unsafe {
            let size = GetSystemMetrics(49).max(16); // SM_CXSMICON
            LoadImageW(
                GetModuleHandleW(std::ptr::null()),
                std::ptr::without_provenance(id),
                1,
                size,
                size,
                0x8000,
            )
        };
        let handle = if handle.is_null() {
            window_icon()
        } else {
            handle
        };
        (!handle.is_null()).then_some(handle as usize)
    }

    pub fn tray_icon_rect(hwnd: isize, id: u32) -> Option<Rect> {
        let identifier = NotifyIconIdentifier {
            cb_size: u32::try_from(size_of::<NotifyIconIdentifier>()).ok()?,
            hwnd: hwnd as *mut c_void,
            u_id: id,
            guid_item: Guid::default(),
        };
        let mut rect = WinRect::default();
        // SAFETY: both pointers reference valid stack storage for the duration
        // of the call; a zero HRESULT means the rectangle was filled.
        let result = unsafe { Shell_NotifyIconGetRect(&identifier, &mut rect) };
        if result != 0 {
            return None;
        }
        Some(Rect::new(rect.left, rect.top, rect.right, rect.bottom))
    }

    pub fn cursor_pos() -> Option<super::Point> {
        let mut point = WinPoint::default();
        // SAFETY: `point` is a valid writable POINT buffer.
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return None;
        }
        Some(super::Point {
            x: point.x,
            y: point.y,
        })
    }

    pub fn foreground_window() -> *mut c_void {
        // SAFETY: GetForegroundWindow takes no arguments and returns a borrowed
        // window handle or null; it does not transfer ownership.
        unsafe { GetForegroundWindow() }
    }

    pub fn monitor_for_rect(icon: Rect) -> Option<(Rect, Rect)> {
        let rect = WinRect {
            left: icon.left,
            top: icon.top,
            right: icon.right,
            bottom: icon.bottom,
        };
        // SAFETY: `rect` is a valid RECT and MONITOR_DEFAULTTONEAREST always
        // returns a monitor handle when a point exists on the desktop.
        let monitor = unsafe { MonitorFromRect(&rect, 2) };
        if monitor.is_null() {
            return None;
        }
        // SAFETY: MONITORINFO is a POD struct; zeroing and setting cb_size is
        // the documented initialization for GetMonitorInfoW.
        let mut info: MonitorInfo = unsafe { std::mem::zeroed() };
        info.cb_size = u32::try_from(size_of::<MonitorInfo>()).ok()?;
        // SAFETY: `monitor` is a valid HMONITOR and `info` is a writable buffer.
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
            return None;
        }
        Some((
            Rect::new(
                info.rc_monitor.left,
                info.rc_monitor.top,
                info.rc_monitor.right,
                info.rc_monitor.bottom,
            ),
            Rect::new(
                info.rc_work.left,
                info.rc_work.top,
                info.rc_work.right,
                info.rc_work.bottom,
            ),
        ))
    }

    pub fn apply_tool_window_style(hwnd: isize) -> bool {
        if hwnd == 0 {
            return false;
        }
        // SAFETY: `hwnd` is caller-supplied; GetWindowLongPtrW returns 0 for an
        // invalid handle and the style conversion preserves all other bits.
        unsafe {
            let existing = GetWindowLongPtrW(hwnd as *mut c_void, GWL_EXSTYLE);
            if existing == 0 {
                return false;
            }
            let desired = i64::from(tool_window_ex_style(existing as u32)) as isize;
            SetWindowLongPtrW(hwnd as *mut c_void, GWL_EXSTYLE, desired) != 0
        }
    }

    pub fn window_dpi(hwnd: isize) -> u32 {
        // SAFETY: GetDpiForWindow returns 0 for an invalid HWND; callers fall
        // back to the system DPI rather than treating 0 as valid.
        let dpi = if hwnd == 0 {
            0
        } else {
            unsafe { GetDpiForWindow(hwnd as *mut c_void) }
        };
        if dpi != 0 {
            return dpi;
        }
        // SAFETY: GetDpiForSystem takes no arguments and returns the system DPI.
        let system = unsafe { GetDpiForSystem() };
        if system == 0 {
            96
        } else {
            system
        }
    }

    pub fn register_hotkey(id: i32, spec: HotkeySpec) -> bool {
        // SAFETY: null HWND associates the hotkey with the calling thread; the
        // id and normalized modifiers/key are caller validated.
        unsafe { RegisterHotKey(std::ptr::null_mut(), id, spec.modifiers, spec.virtual_key) != 0 }
    }

    pub fn unregister_hotkey(id: i32) {
        // SAFETY: unregistering a null-HWND thread hotkey id is harmless when
        // the id is no longer registered.
        unsafe {
            let _ = UnregisterHotKey(std::ptr::null_mut(), id);
        }
    }

    pub fn signal_tray_open() -> bool {
        let class = wide_null(TRAY_WINDOW_CLASS);
        // SAFETY: `class` is NUL-terminated and FindWindowW returns a borrowed
        // handle or null.
        let hwnd = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
        if hwnd.is_null() {
            return false;
        }
        // SAFETY: `hwnd` is a borrowed window handle; PostMessageW only queues a
        // message and does not require ownership.
        unsafe { PostMessageW(hwnd, WM_TRAY_SHOW, 0, 0) != 0 }
    }

    pub fn registry_set_string(
        key: &str,
        value_name: &str,
        value: &str,
    ) -> Result<(), RegistryError> {
        let sub_key = wide_null(key);
        let mut handle: *mut c_void = std::ptr::null_mut();
        let mut disposition = 0u32;
        // SAFETY: strings are NUL-terminated; output pointers are valid stack
        // storage; HKEY_CURRENT_USER is the documented predefined handle.
        let result = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                sub_key.as_ptr(),
                0,
                std::ptr::null_mut(),
                0,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut handle,
                &mut disposition,
            )
        };
        if result != 0 {
            return Err(RegistryError::with_code(result.unsigned_abs()));
        }
        let _key = RegistryKey(handle);
        let name = wide_null(value_name);
        let data = wide_null(value);
        let bytes =
            u32::try_from(data.len() * 2).map_err(|_| RegistryError::new("value too long"))?;
        // SAFETY: `_key` is open for writing, `name` is NUL-terminated and
        // `data` is a valid UTF-16 buffer of `bytes` bytes.
        let result = unsafe {
            RegSetValueExW(
                _key.0,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast::<u8>(),
                bytes,
            )
        };
        if result != 0 {
            return Err(RegistryError::with_code(result.unsigned_abs()));
        }
        Ok(())
    }

    pub(crate) fn registry_string(key: &str, name: &str) -> Result<Option<String>, RegistryError> {
        let key = wide_null(key);
        let name = wide_null(name);
        let mut buffer = vec![0u16; 32768];
        let mut bytes = (buffer.len() * 2) as u32;
        // SAFETY: The registry root is predefined, the names are NUL-terminated,
        // and the writable buffer has the byte capacity supplied through bytes.
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                2,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        match result {
            0 => {
                let len = buffer
                    .iter()
                    .position(|ch| *ch == 0)
                    .unwrap_or(buffer.len());
                Ok(Some(String::from_utf16_lossy(&buffer[..len])))
            }
            2 | 3 => Ok(None),
            error => Err(RegistryError::with_code(error as u32)),
        }
    }

    pub fn remove_install_registration(exe: &std::path::Path) -> Result<(), RegistryError> {
        const APP_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\ChatGPTnx";
        let expected = super::autostart_command(exe);
        if registry_string(super::AUTOSTART_KEY, super::AUTOSTART_VALUE)?
            .is_some_and(|value| value.eq_ignore_ascii_case(&expected))
        {
            registry_delete_value(super::AUTOSTART_KEY, super::AUTOSTART_VALUE)?;
        }
        let root = exe.parent().unwrap().to_string_lossy();
        if registry_string(APP_KEY, "InstallLocation")?
            .is_some_and(|value| value.eq_ignore_ascii_case(&root))
        {
            let key = wide_null(APP_KEY);
            // SAFETY: The registry root is predefined and key is NUL-terminated.
            match unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, key.as_ptr()) } {
                0 | 2 | 3 => {}
                error => return Err(RegistryError::with_code(error as u32)),
            }
        }
        Ok(())
    }

    pub fn registry_delete_value(key: &str, value_name: &str) -> Result<(), RegistryError> {
        let sub_key = wide_null(key);
        let mut handle: *mut c_void = std::ptr::null_mut();
        // SAFETY: `sub_key` is NUL-terminated and `handle` is writable storage.
        let result = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                sub_key.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut handle,
            )
        };
        if result == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if result != 0 {
            return Err(RegistryError::with_code(result.unsigned_abs()));
        }
        let _key = RegistryKey(handle);
        let name = wide_null(value_name);
        // SAFETY: `_key` is open for writing and `name` is NUL-terminated.
        let result = unsafe { RegDeleteValueW(_key.0, name.as_ptr()) };
        if result == ERROR_FILE_NOT_FOUND || result == 0 {
            return Ok(());
        }
        Err(RegistryError::with_code(result.unsigned_abs()))
    }
}
