//! Win32 messages are collected first. WebView and service calls happen
//! outside the window procedure so nested COM message loops cannot reenter them.
use super::com::*;
use crate::panel_focus::{BlurLeases, BlurReason};
use crate::shell::{
    self, FocusGuardController, GuardObservation, HideReason, PanelView, TrayController,
    Win32TrayPort,
};
use std::{
    cell::{Cell, RefCell},
    ptr::null_mut,
    time::{Duration, Instant},
};
#[repr(C)]
struct Class {
    style: u32,
    proc: extern "system" fn(Ptr, u32, usize, isize) -> isize,
    cls: i32,
    wnd: i32,
    instance: Ptr,
    icon: Ptr,
    cursor: Ptr,
    background: Ptr,
    menu: *const u16,
    name: *const u16,
}
#[repr(C)]
pub(super) struct Bounds(pub i32, pub i32, pub i32, pub i32);
#[repr(C)]
struct Msg {
    hwnd: Ptr,
    msg: u32,
    w: usize,
    l: isize,
    time: u32,
    x: i32,
    y: i32,
    private: u32,
}
#[link(name = "user32")]
extern "system" {
    fn CreatePopupMenu() -> Ptr;
    fn AppendMenuW(menu: Ptr, flags: u32, id: usize, label: *const u16) -> i32;
    fn TrackPopupMenu(
        menu: Ptr,
        flags: u32,
        x: i32,
        y: i32,
        reserved: i32,
        owner: Ptr,
        rect: Ptr,
    ) -> i32;
    fn DestroyMenu(menu: Ptr) -> i32;
    fn PostMessageW(hwnd: Ptr, msg: u32, w: usize, l: isize) -> i32;
    fn PostQuitMessage(exit_code: i32);
    fn RegisterClassW(c: *const Class) -> u16;
    fn UnregisterClassW(name: *const u16, module: Ptr) -> i32;
    fn RegisterWindowMessageW(name: *const u16) -> u32;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Ptr,
        menu: Ptr,
        instance: Ptr,
        param: Ptr,
    ) -> Ptr;
    fn DestroyWindow(h: Ptr) -> i32;
    fn DefWindowProcW(h: Ptr, m: u32, w: usize, l: isize) -> isize;
    fn PeekMessageW(msg: *mut Msg, h: Ptr, first: u32, last: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn SetWindowPos(h: Ptr, after: Ptr, x: i32, y: i32, w: i32, height: i32, flags: u32) -> i32;
    fn ShowWindow(h: Ptr, action: i32) -> i32;
    fn SetForegroundWindow(h: Ptr) -> i32;
    fn IsWindowVisible(h: Ptr) -> i32;
    fn MsgWaitForMultipleObjectsEx(
        count: u32,
        handles: *const Ptr,
        timeout: u32,
        mask: u32,
        flags: u32,
    ) -> u32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Ptr;
}
thread_local! {
 static ACTION:Cell<u32>=const{Cell::new(0)};
 static RESTART:Cell<u32>=const{Cell::new(0)};
 static PANEL_BLUR:RefCell<BlurLeases>=RefCell::new(BlurLeases::default());
 static BLUR_REVISION:Cell<u64>=const{Cell::new(0)};
 static POWER:Cell<Option<bool>>=const{Cell::new(None)};
 static PANEL_OPENED:Cell<bool>=const{Cell::new(false)};
}

pub(super) fn quota_environment() -> (Option<bool>, bool) {
    (POWER.take(), PANEL_OPENED.take())
}
const TOGGLE: u32 = 1;
const OPEN: u32 = 2;
const CLOSE: u32 = 4;
const STOP: u32 = 8;
const READD: u32 = 16;
const BLUR: u32 = 32;
const RESTYLE: u32 = 64;
const MENU: u32 = 128;
extern "system" fn procedure(h: Ptr, m: u32, w: usize, l: isize) -> isize {
    let action = match m {
        shell::WM_TRAYCALLBACK => match l as u32 & 0xffff {
            shell::WM_LBUTTONUP => TOGGLE,
            shell::WM_RBUTTONUP | shell::WM_CONTEXTMENU => MENU,
            shell::NIN_BALLOONUSERCLICK => OPEN,
            _ => 0,
        },
        shell::WM_TRAY_SHOW => OPEN,
        shell::WM_STOP => STOP,
        0x10 => CLOSE,
        0x218 => {
            match w {
                4 => POWER.set(Some(false)),
                18 => POWER.set(Some(true)),
                _ => {}
            }
            return unsafe { DefWindowProcW(h, m, w, l) };
        }
        0x1a | 0x31a | 0x31e | 0x2e0 => {
            ACTION.set(ACTION.get() | RESTYLE);
            return unsafe { DefWindowProcW(h, m, w, l) };
        }
        0x06 if w & 0xffff == 0 => PANEL_BLUR.with(|leases| {
            let leases = leases.borrow();
            if leases.suppressed() {
                0
            } else {
                BLUR_REVISION.set(leases.revision());
                BLUR
            }
        }),
        _ if m != 0 && m == RESTART.get() => READD,
        _ => return unsafe { DefWindowProcW(h, m, w, l) },
    };
    ACTION.set(ACTION.get() | action);
    0
}

#[test]
fn blur_leases_gate_native_activation_events() {
    let leases = BlurLeases::default();
    PANEL_BLUR.with(|panel| *panel.borrow_mut() = leases.clone());
    let remote = leases.acquire(BlurReason::Remote);
    let switch = leases.acquire(BlurReason::Switch);
    procedure(null_mut(), 0x06, 0, 0);
    assert_eq!(ACTION.replace(0), 0);
    drop(switch);
    procedure(null_mut(), 0x06, 0, 0);
    assert_eq!(ACTION.replace(0), 0);
    drop(remote);
    procedure(null_mut(), 0x06, 0, 0);
    assert_eq!(ACTION.replace(0), BLUR);
    assert_eq!(BLUR_REVISION.get(), leases.revision());
    PANEL_BLUR.with(|panel| *panel.borrow_mut() = BlurLeases::default());
}
thread_local! {static HOTKEY:std::cell::Cell<Option<i32>>=const{std::cell::Cell::new(None)};}
pub(super) fn take_hotkey() -> Option<i32> {
    HOTKEY.take()
}

pub(super) fn wait_for_desktop(interval: Duration) {
    if !PANEL_BLUR.with(|leases| leases.borrow().holds(BlurReason::Switch)) {
        std::thread::sleep(interval);
        return;
    }
    // Dispatch native painting and WebView callbacks. The controller's inbox
    // is drained by the outer loop after the credential transaction returns.
    let deadline = Instant::now() + interval;
    while Instant::now() < deadline {
        if !messages() {
            unsafe { PostQuitMessage(0) };
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            return;
        }
    }
}

pub(super) fn messages() -> bool {
    // SAFETY: MSG is filled by PeekMessageW before use; we dispatch only
    // messages removed from this thread's queue.
    unsafe {
        let mut msg: Msg = std::mem::zeroed();
        for _ in 0..96 {
            if PeekMessageW(&mut msg, null_mut(), 0, 0, 1) == 0 {
                break;
            }
            if msg.msg == 0x312 && msg.hwnd.is_null() {
                HOTKEY.set(Some(msg.w as i32));
                continue;
            }
            if msg.msg == 0x12 {
                return false;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        MsgWaitForMultipleObjectsEx(0, std::ptr::null(), 12, 0x04ff, 4);
    }
    true
}
pub(super) struct Window {
    pub hwnd: Ptr,
    module: Ptr,
    name: Vec<u16>,
    tray: TrayController<Win32TrayPort>,
    retry: Instant,
    fallback_shown: bool,
    pub view: PanelView,
    blur_leases: BlurLeases,
    focus: FocusGuardController,
    pub visible: bool,
    pub restyle: bool,
    edges: super::corners::Edges,
    _network_changes: Option<crate::service::NetworkChanges>,
}
impl Window {
    pub fn new(blur_leases: BlurLeases) -> Result<Self> {
        let name = wide(if cfg!(test) {
            "ChatGPTnxIsolatedTestPanel"
        } else {
            shell::TRAY_WINDOW_CLASS
        });
        ACTION.set(0);
        // SAFETY: class data and terminated names are valid through registration;
        // the owned HWND is destroyed before unregistering its class.
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            let class = Class {
                style: 0,
                proc: procedure,
                cls: 0,
                wnd: 0,
                instance: module,
                icon: shell::win32::window_icon(),
                cursor: null_mut(),
                background: null_mut(),
                menu: std::ptr::null(),
                name: name.as_ptr(),
            };
            if RegisterClassW(&class) == 0 {
                return Err(error("Cannot register panel class"));
            }
            RESTART.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
            let hwnd = CreateWindowExW(
                0x88,
                name.as_ptr(),
                wide("ChatGPTnx").as_ptr(),
                0x80000000,
                0,
                0,
                312,
                458,
                null_mut(),
                null_mut(),
                module,
                null_mut(),
            );
            if hwnd.is_null() {
                UnregisterClassW(name.as_ptr(), module);
                return Err(error("Cannot create panel"));
            }
            let tray = TrayController::new(Win32TrayPort, hwnd as isize, 1, "ChatGPTnx");
            PANEL_BLUR.with(|panel| *panel.borrow_mut() = blur_leases.clone());
            Ok(Self {
                hwnd,
                module,
                name,
                tray,
                retry: Instant::now(),
                fallback_shown: false,
                view: PanelView::Home,
                focus: FocusGuardController::with_blur_leases(blur_leases.clone()),
                blur_leases,
                visible: false,
                restyle: false,
                edges: Default::default(),
                _network_changes: (!cfg!(test)).then(crate::service::NetworkChanges::register),
            })
        }
    }
    pub fn position(&self) -> Bounds {
        let hwnd = self.hwnd as isize;
        let icon = shell::win32::tray_icon_rect(hwnd, 1);
        let cursor = shell::win32::cursor_pos().unwrap_or_default();
        let point = icon.unwrap_or(shell::Rect::new(
            cursor.x,
            cursor.y,
            cursor.x + 1,
            cursor.y + 1,
        ));
        let (monitor, work) = shell::monitor_for_rect(point).unwrap_or((point, point));
        let rect = shell::place_at_tray(
            icon,
            cursor,
            work,
            monitor,
            self.view,
            shell::window_dpi(hwnd),
        );
        unsafe {
            SetWindowPos(
                self.hwnd,
                (-1isize) as Ptr,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                0x10,
            );
        }
        Bounds(0, 0, rect.width(), rect.height())
    }
    pub fn shape(&mut self, w: i32, h: i32, dark: bool, glass: bool) {
        let r = ((16 * shell::window_dpi(self.hwnd as isize) + 48) / 96).max(1) as i32;
        let bgra = match (glass, dark) {
            (true, true) => [255, 237, 226, 59],
            (true, false) => [255, 255, 255, 196],
            (false, true) => [29, 29, 29, 255],
            (false, false) => [255; 4],
        };
        if !self.edges.apply(self.hwnd, w, h, r, bgra) {
            self.edges.reset(self.hwnd);
        }
        self.edges
            .visible(unsafe { IsWindowVisible(self.hwnd) } != 0);
    }
    #[cfg(test)]
    pub fn check_layers(&self, visible: bool) {
        self.edges.check(visible);
    }
    pub fn hide(&mut self) {
        self.focus.hide(HideReason::User);
        self.edges.visible(false);
        self.visible = false;
        unsafe {
            ShowWindow(self.hwnd, 0);
        }
    }

    pub fn show(&mut self) {
        self.focus.show(shell::observation_now_ms());
        self.visible = true;
    }
    fn tray_menu(&self) -> u32 {
        let pinned = [
            BlurReason::AddAccount,
            BlurReason::Credentials,
            BlurReason::Remote,
        ]
        .into_iter()
        .any(|reason| self.blur_leases.holds(reason));
        let Some(point) = shell::win32::cursor_pos() else {
            return OPEN;
        };
        let _blur = self.blur_leases.acquire(BlurReason::NativeDialog);
        // TrackPopupMenu runs a nested message loop, outside the window procedure.
        // Return a command instead of invoking the service reentrantly.
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return OPEN;
            }
            let ok = AppendMenuW(menu, 0, 1, wide("打开 ChatGPTnx").as_ptr()) != 0
                && AppendMenuW(
                    menu,
                    if pinned { 1 } else { 0 },
                    2,
                    wide("退出 ChatGPTnx").as_ptr(),
                ) != 0;
            if !ok {
                DestroyMenu(menu);
                return OPEN;
            }
            SetForegroundWindow(self.hwnd);
            let id = TrackPopupMenu(menu, 0x102, point.x, point.y, 0, self.hwnd, null_mut());
            DestroyMenu(menu);
            PostMessageW(self.hwnd, 0, 0, 0);
            match id {
                1 => OPEN,
                2 if !pinned => STOP,
                _ => 0,
            }
        }
    }
    pub fn notify(&mut self, message: &str) -> bool {
        self.tray.notify(message, "ChatGPTnx")
    }
    pub fn update(&mut self) -> bool {
        if !messages() {
            return false;
        }
        let mut actions = ACTION.replace(0);
        if actions & MENU != 0 && actions & STOP == 0 {
            actions |= self.tray_menu();
        }
        self.restyle |= actions & RESTYLE != 0;
        if actions & STOP != 0 {
            return false;
        }
        if cfg!(test) {
            return true;
        }
        if actions & READD != 0 {
            self.tray.taskbar_created();
        } else if actions & RESTYLE != 0 {
            self.tray.register();
        }
        if !self.tray.registered() && Instant::now() >= self.retry {
            self.tray.register();
            self.retry = Instant::now() + Duration::from_secs(2);
        }
        let toggle = actions & TOGGLE != 0;
        let showing = unsafe { IsWindowVisible(self.hwnd) } != 0;
        let fallback = !self.tray.registered() && !self.fallback_shown;
        self.fallback_shown |= fallback;
        if actions & OPEN != 0 || toggle && !showing || fallback && !showing {
            self.show();
        } else if actions & CLOSE != 0 || toggle {
            self.hide();
        } else if actions & BLUR != 0 || self.focus.pending_hide().is_some() {
            let observation =
                shell::observe_tray(self.hwnd as isize, 1).unwrap_or_else(|| GuardObservation {
                    now_ms: shell::observation_now_ms(),
                    foreground_is_ours: shell::win32::foreground_window() == self.hwnd,
                    ..Default::default()
                });
            if actions & BLUR != 0 && BLUR_REVISION.get() == self.blur_leases.revision() {
                self.focus.arm_blur(&observation);
            }
            if self.focus.confirm_hide(&observation) {
                self.hide();
            }
        }
        true
    }
    pub fn reveal(&self) {
        if self.visible && unsafe { IsWindowVisible(self.hwnd) } == 0 {
            PANEL_OPENED.set(true);
            unsafe {
                ShowWindow(self.hwnd, 5);
                self.edges.visible(true);
                SetForegroundWindow(self.hwnd);
            }
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        PANEL_BLUR.with(|panel| *panel.borrow_mut() = BlurLeases::default());
        if self.tray.registered() {
            self.tray.destroy();
        }
        unsafe {
            self.edges.clear();
            DestroyWindow(self.hwnd);
            UnregisterClassW(self.name.as_ptr(), self.module);
        }
    }
}
