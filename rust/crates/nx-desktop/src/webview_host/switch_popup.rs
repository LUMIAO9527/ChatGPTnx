//! The status window has its own message loop so it can paint while the
//! credential transaction waits for ChatGPT to exit or open its new window.
use super::{
    com::{wide, Ptr},
    window,
};
use crate::{
    service::{SwitchNotice, SwitchNoticeSink},
    shell::{self, Rect, Size},
};
use std::{
    cell::Cell,
    collections::VecDeque,
    ptr::{null, null_mut},
    sync::{mpsc, Arc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const CLASS: &str = "ChatGPTnxSwitchStatus";
const NO_ACTIVATE: u32 = 0x0010;
const SHOW: u32 = 0x0040;
const TOPMOST: Ptr = -1isize as Ptr;
const MIN_SWITCH: Duration = Duration::from_millis(350);
const MIN_RESULT: Duration = Duration::from_millis(1150);
const RESULT: Duration = Duration::from_secs(3);

#[repr(C)]
struct Class {
    style: u32,
    procedure: extern "system" fn(Ptr, u32, usize, isize) -> isize,
    class_extra: i32,
    window_extra: i32,
    instance: Ptr,
    icon: Ptr,
    cursor: Ptr,
    background: Ptr,
    menu: *const u16,
    name: *const u16,
}

#[repr(C)]
struct PaintData {
    dc: Ptr,
    erase: i32,
    rect: [i32; 4],
    restore: i32,
    update: i32,
    reserved: [u8; 32],
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassW(class: *const Class) -> u16;
    fn UnregisterClassW(class: *const u16, instance: Ptr) -> i32;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Ptr,
        menu: Ptr,
        instance: Ptr,
        param: Ptr,
    ) -> Ptr;
    fn DestroyWindow(hwnd: Ptr) -> i32;
    fn DefWindowProcW(hwnd: Ptr, message: u32, w: usize, l: isize) -> isize;
    fn SetWindowPos(hwnd: Ptr, after: Ptr, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
    fn ShowWindow(hwnd: Ptr, action: i32) -> i32;
    fn SetWindowRgn(hwnd: Ptr, region: Ptr, redraw: i32) -> i32;
    fn SetWindowTextW(hwnd: Ptr, text: *const u16) -> i32;
    fn InvalidateRect(hwnd: Ptr, rect: Ptr, erase: i32) -> i32;
    fn BeginPaint(hwnd: Ptr, paint: *mut PaintData) -> Ptr;
    fn EndPaint(hwnd: Ptr, paint: *const PaintData) -> i32;
    fn GetClientRect(hwnd: Ptr, rect: *mut i32) -> i32;
    fn DrawTextW(dc: Ptr, text: *const u16, count: i32, rect: *mut i32, mode: u32) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateRoundRectRgn(left: i32, top: i32, right: i32, bottom: i32, w: i32, h: i32) -> Ptr;
    fn CreateSolidBrush(color: u32) -> Ptr;
    fn CreatePen(style: i32, width: i32, color: u32) -> Ptr;
    fn CreateFontW(
        height: i32,
        width: i32,
        escape: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strike: u32,
        charset: u32,
        precision: u32,
        clipping: u32,
        quality: u32,
        family: u32,
        name: *const u16,
    ) -> Ptr;
    fn SelectObject(dc: Ptr, object: Ptr) -> Ptr;
    fn DeleteObject(object: Ptr) -> i32;
    fn RoundRect(dc: Ptr, left: i32, top: i32, right: i32, bottom: i32, w: i32, h: i32) -> i32;
    fn Ellipse(dc: Ptr, left: i32, top: i32, right: i32, bottom: i32) -> i32;
    fn SetBkMode(dc: Ptr, mode: i32) -> i32;
    fn SetTextColor(dc: Ptr, color: u32) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Ptr;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        key: Ptr,
        subkey: *const u16,
        name: *const u16,
        flags: u32,
        kind: *mut u32,
        value: Ptr,
        size: *mut u32,
    ) -> i32;
}

fn system_dark() -> bool {
    let mut light = 1u32;
    let mut size = 4;
    let result = unsafe {
        RegGetValueW(
            -2147483647isize as Ptr,
            wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize").as_ptr(),
            wide("AppsUseLightTheme").as_ptr(),
            0x10,
            null_mut(),
            (&mut light as *mut u32).cast(),
            &mut size,
        )
    };
    result == 0 && light == 0
}

#[derive(Clone, Copy)]
struct Content {
    notice: SwitchNotice,
    dark: bool,
}

thread_local! {
    static CONTENT: Cell<Option<Content>> = const { Cell::new(None) };
}

extern "system" fn procedure(hwnd: Ptr, message: u32, w: usize, l: isize) -> isize {
    match message {
        0x0021 => 3,  // WM_MOUSEACTIVATE / MA_NOACTIVATE
        0x0084 => -1, // WM_NCHITTEST / HTTRANSPARENT
        0x0014 => 1,  // WM_ERASEBKGND, all pixels are painted together below
        0x000f => {
            let mut data: PaintData = unsafe { std::mem::zeroed() };
            let dc = unsafe { BeginPaint(hwnd, &mut data) };
            if let Some(content) = CONTENT.get() {
                paint(hwnd, dc, content);
            }
            unsafe { EndPaint(hwnd, &data) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, message, w, l) },
    }
}

fn color(rgb: u32) -> u32 {
    ((rgb & 0xff0000) >> 16) | (rgb & 0x00ff00) | ((rgb & 0x0000ff) << 16)
}

fn corner(dpi: u32) -> i32 {
    shell::scale_for_dpi(24, dpi)
}

fn paint(hwnd: Ptr, dc: Ptr, content: Content) {
    let mut rect = [0; 4];
    if dc.is_null() || unsafe { GetClientRect(hwnd, rect.as_mut_ptr()) } == 0 {
        return;
    }
    let dpi = shell::window_dpi(hwnd as isize);
    let px = |n| shell::scale_for_dpi(n, dpi);
    let (background, stroke, text) = if content.dark {
        (0x252a33, 0x555d69, 0xf3f5f8)
    } else {
        (0xf9fafc, 0xbcc7d4, 0x182333)
    };
    let accent = match content.notice.tone() {
        "success" => 0x269474,
        "warning" => 0xd07831,
        _ => 0x578ce9,
    };
    // SAFETY: the paint DC is live. Restore selected objects before freeing them.
    unsafe {
        let brush = CreateSolidBrush(color(background));
        let pen = CreatePen(0, px(1), color(stroke));
        let old_brush = SelectObject(dc, brush);
        let old_pen = SelectObject(dc, pen);
        RoundRect(dc, 0, 0, rect[2], rect[3], corner(dpi), corner(dpi));

        let dot = CreateSolidBrush(color(accent));
        let dot_pen = CreatePen(0, 1, color(accent));
        SelectObject(dc, dot);
        SelectObject(dc, dot_pen);
        let center = rect[3] / 2;
        Ellipse(dc, px(18), center - px(5), px(28), center + px(5));
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        for object in [brush, pen, dot, dot_pen] {
            DeleteObject(object);
        }

        let font = CreateFontW(
            -px(16),
            0,
            0,
            0,
            500,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            wide("Microsoft YaHei UI").as_ptr(),
        );
        let old_font = SelectObject(dc, font);
        SetBkMode(dc, 1);
        SetTextColor(dc, color(text));
        let mut label = [px(39), 0, rect[2] - px(14), rect[3]];
        DrawTextW(
            dc,
            wide(content.notice.text()).as_ptr(),
            -1,
            label.as_mut_ptr(),
            0x8824,
        );
        SelectObject(dc, old_font);
        DeleteObject(font);
    }
}

enum Command {
    Show(Content),
    Stop,
}

pub(super) struct Popup {
    tx: mpsc::Sender<Command>,
    worker: Option<JoinHandle<()>>,
}

impl Popup {
    pub(super) fn start(tray: isize) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("nx-switch-status".into())
            .spawn(move || run(tray, rx))
            .ok()?;
        Some(Self {
            tx,
            worker: Some(worker),
        })
    }

    pub(super) fn sink(&self) -> SwitchNoticeSink {
        let tx = self.tx.clone();
        Arc::new(move |notice, appearance| {
            let dark = match appearance {
                "dark" => true,
                "light" => false,
                _ => system_dark(),
            };
            let _ = tx.send(Command::Show(Content { notice, dark }));
        })
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn anchor(tray: isize) -> Option<Rect> {
    shell::win32::tray_icon_rect(tray, 1).or_else(|| {
        let point = shell::win32::cursor_pos()?;
        Some(Rect::new(
            point.x - 1,
            point.y - 1,
            point.x + 1,
            point.y + 1,
        ))
    })
}

fn show(hwnd: Ptr, anchor: Rect, content: Content) {
    let Some((monitor, work)) = shell::monitor_for_rect(anchor) else {
        return;
    };
    // Move the hidden/new popup to the anchor monitor before reading its DPI.
    let current_monitor = shell::monitor_for_rect(window_rect(hwnd)).map(|(monitor, _)| monitor);
    if current_monitor != Some(monitor) {
        unsafe { SetWindowPos(hwnd, null_mut(), work.left, work.top, 0, 0, NO_ACTIVATE | 5) };
    }
    let dpi = shell::window_dpi(hwnd as isize);
    let px = |n| shell::scale_for_dpi(n, dpi);
    let size = Size {
        width: px(298).min(work.width() - px(16)),
        height: px(52),
    };
    let at = shell::popup_position(anchor, work, monitor, size, px(10), px(8));
    let radius = corner(dpi);
    CONTENT.set(Some(content));
    unsafe {
        let region = CreateRoundRectRgn(0, 0, size.width + 1, size.height + 1, radius, radius);
        if !region.is_null() && SetWindowRgn(hwnd, region, 0) == 0 {
            DeleteObject(region);
        }
        SetWindowTextW(hwnd, wide(content.notice.text()).as_ptr());
        SetWindowPos(
            hwnd,
            TOPMOST,
            at.x,
            at.y,
            size.width,
            size.height,
            NO_ACTIVATE | SHOW,
        );
        InvalidateRect(hwnd, null_mut(), 0);
    }
}

fn window_rect(hwnd: Ptr) -> Rect {
    #[link(name = "user32")]
    extern "system" {
        fn GetWindowRect(hwnd: Ptr, rect: *mut [i32; 4]) -> i32;
    }
    let mut bounds = [0; 4];
    unsafe { GetWindowRect(hwnd, &mut bounds) };
    Rect::new(bounds[0], bounds[1], bounds[2], bounds[3])
}

fn run(tray: isize, rx: mpsc::Receiver<Command>) {
    let name = wide(CLASS);
    let instance = unsafe { GetModuleHandleW(null()) };
    let class = Class {
        style: 0,
        procedure,
        class_extra: 0,
        window_extra: 0,
        instance,
        icon: null_mut(),
        cursor: null_mut(),
        background: null_mut(),
        menu: null(),
        name: name.as_ptr(),
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return;
    }
    let hwnd = unsafe {
        // TOPMOST | TRANSPARENT | TOOLWINDOW | NOACTIVATE
        CreateWindowExW(
            0x080000a8,
            name.as_ptr(),
            name.as_ptr(),
            0x80000000,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            instance,
            null_mut(),
        )
    };
    if !hwnd.is_null() {
        display(hwnd, tray, rx);
        unsafe { DestroyWindow(hwnd) };
    }
    unsafe { UnregisterClassW(name.as_ptr(), instance) };
}

fn display(hwnd: Ptr, tray: isize, rx: mpsc::Receiver<Command>) {
    let mut queue = VecDeque::new();
    let mut next = Instant::now();
    let mut hide = None;
    let mut position = None;
    while window::messages() {
        match rx.recv_timeout(Duration::from_millis(15)) {
            Ok(Command::Show(content)) => {
                if content.notice.begins() {
                    queue.clear();
                    next = Instant::now();
                    position = anchor(tray);
                }
                queue.push_back(content);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            _ => break,
        }
        let now = Instant::now();
        if now >= next {
            if let Some(content) = queue.pop_front() {
                let at = position.or_else(|| anchor(tray));
                if let Some(at) = at {
                    show(hwnd, at, content);
                }
                let switching = content.notice.in_progress();
                next = now + if switching { MIN_SWITCH } else { MIN_RESULT };
                hide = (!switching).then_some(now + RESULT);
            }
        }
        if hide.is_some_and(|end| now >= end) {
            unsafe { ShowWindow(hwnd, 0) };
            hide = None;
            position = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> Ptr;
        fn GetForegroundWindow() -> Ptr;
        fn GetWindowLongW(hwnd: Ptr, index: i32) -> i32;
        fn IsWindowVisible(hwnd: Ptr) -> i32;
        fn GetWindowThreadProcessId(hwnd: Ptr, process: *mut u32) -> u32;
        fn GetDC(hwnd: Ptr) -> Ptr;
        fn ReleaseDC(hwnd: Ptr, dc: Ptr) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateCompatibleDC(dc: Ptr) -> Ptr;
        fn CreateCompatibleBitmap(dc: Ptr, w: i32, h: i32) -> Ptr;
        fn DeleteDC(dc: Ptr) -> i32;
        fn BitBlt(
            dst: Ptr,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            src: Ptr,
            sx: i32,
            sy: i32,
            rop: u32,
        ) -> i32;
        fn GetDIBits(
            dc: Ptr,
            bitmap: Ptr,
            start: u32,
            lines: u32,
            data: Ptr,
            info: Ptr,
            colors: u32,
        ) -> i32;
    }

    fn screenshot(hwnd: Ptr, rect: Rect, expected: u32, path: &Path) {
        let (width, height) = (rect.width(), rect.height());
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let mut info = [0i32; 10];
        info[0] = 40;
        info[1] = width;
        info[2] = -height;
        info[3] = (32 << 16) | 1; // planes=1, depth=32
        unsafe {
            // Capture the popup's own rendered surface so the check exercises
            // the real Win32 paint output without depending on desktop
            // composition being active (for example on a locked console).
            let screen = GetDC(hwnd);
            assert!(!screen.is_null());
            let image = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, width, height);
            let original = SelectObject(image, bitmap);
            assert_ne!(
                BitBlt(image, 0, 0, width, height, screen, 0, 0, 0x40cc0020),
                0
            );
            SelectObject(image, original);
            assert_eq!(
                GetDIBits(
                    image,
                    bitmap,
                    0,
                    height as u32,
                    pixels.as_mut_ptr().cast(),
                    info.as_mut_ptr().cast(),
                    0
                ),
                height
            );
            DeleteObject(bitmap);
            DeleteDC(image);
            ReleaseDC(hwnd, screen);
        }
        let sample = ((height / 2 * width + 10) * 4) as usize;
        assert_eq!(
            &pixels[sample..sample + 3],
            &expected.to_le_bytes()[..3],
            "painted background"
        );
        let mut bmp = Vec::from(b"BM");
        bmp.extend_from_slice(&((54 + pixels.len()) as u32).to_le_bytes());
        bmp.extend_from_slice(&[0; 4]);
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend(info.into_iter().flat_map(i32::to_le_bytes));
        bmp.extend(pixels);
        std::fs::write(path, bmp).unwrap();
    }

    #[test]
    #[ignore = "opens a real status window in the interactive Windows session"]
    fn native_switch_status_light_dark() {
        use crate::account_switch::SwitchStage;
        let path =
            std::env::var_os("NX_SWITCH_STATUS_EVIDENCE").expect("set the evidence directory");
        let path = Path::new(&path);
        shell::set_process_dpi_awareness();
        let foreground = unsafe { GetForegroundWindow() };
        let popup = Popup::start(0).unwrap();
        let send = popup.sink();
        for (begin, theme, color) in [
            (SwitchNotice::Switching, "light", 0xf9fafc),
            (SwitchNotice::Relaying, "dark", 0x252a33),
        ] {
            for notice in [
                begin,
                SwitchNotice::Stage(SwitchStage::CheckingTarget),
                SwitchNotice::Stage(SwitchStage::StoppingDesktop),
                SwitchNotice::Stage(SwitchStage::SavingCredential),
                SwitchNotice::Stage(SwitchStage::ReplacingCredential),
                SwitchNotice::Stage(SwitchStage::VerifyingCredential),
                SwitchNotice::Stage(SwitchStage::RestartingDesktop),
                SwitchNotice::Switched,
            ] {
                send(notice, theme);
                let deadline = Instant::now() + Duration::from_secs(2);
                let hwnd = loop {
                    let hwnd =
                        unsafe { FindWindowW(wide(CLASS).as_ptr(), wide(notice.text()).as_ptr()) };
                    if !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) } != 0 {
                        break hwnd;
                    }
                    assert!(Instant::now() < deadline, "status did not show: {notice:?}");
                    thread::sleep(Duration::from_millis(25));
                };
                let mut pid = 0;
                unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
                assert_eq!(pid, std::process::id());
                assert_ne!(unsafe { GetWindowLongW(hwnd, -20) } & 0x08000000, 0);
                assert_eq!(unsafe { GetForegroundWindow() }, foreground);
                if notice == SwitchNotice::Stage(SwitchStage::ReplacingCredential) {
                    thread::sleep(Duration::from_millis(100));
                    screenshot(
                        hwnd,
                        window_rect(hwnd),
                        color,
                        &path.join(format!("switch-status-{theme}.bmp")),
                    );
                }
            }
        }
        let deadline = Instant::now() + RESULT + Duration::from_secs(1);
        loop {
            let hwnd = unsafe { FindWindowW(wide(CLASS).as_ptr(), null()) };
            if unsafe { IsWindowVisible(hwnd) } == 0 {
                break;
            }
            assert!(Instant::now() < deadline, "status did not hide");
            thread::sleep(Duration::from_millis(25));
        }
    }
}
