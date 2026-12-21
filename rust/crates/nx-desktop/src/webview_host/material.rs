//! Keep the WebView alpha and Windows backdrop in sync. Only the background
//! is transparent; foreground controls and glyphs retain full opacity.
use super::com::{iid, wide, Com, Ptr};
use std::{mem::size_of, ptr::null_mut};

#[repr(C)]
struct Contrast {
    size: u32,
    flags: u32,
    scheme: *mut u16,
}
#[repr(C)]
struct Accent {
    state: u32,
    flags: u32,
    color: u32,
    animation: u32,
}
#[repr(C)]
struct Attribute {
    key: u32,
    data: *mut Accent,
    len: usize,
}

#[link(name = "user32")]
extern "system" {
    fn SystemParametersInfoW(action: u32, size: u32, data: *mut Contrast, flags: u32) -> i32;
    fn SetWindowRgn(hwnd: Ptr, region: Ptr, redraw: i32) -> i32;
}
#[link(name = "gdi32")]
extern "system" {
    fn CreateRoundRectRgn(x: i32, y: i32, right: i32, bottom: i32, w: i32, h: i32) -> Ptr;
    fn DeleteObject(region: Ptr) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Ptr;
    fn GetProcAddress(
        module: Ptr,
        name: *const std::ffi::c_char,
    ) -> Option<unsafe extern "system" fn() -> isize>;
    fn GetSystemPowerStatus(status: *mut [u8; 12]) -> i32;
}
#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        root: Ptr,
        path: *const u16,
        name: *const u16,
        flags: u32,
        kind: *mut u32,
        value: Ptr,
        len: *mut u32,
    ) -> i32;
}
#[link(name = "dwmapi")]
extern "system" {
    fn DwmIsCompositionEnabled(enabled: *mut i32) -> i32;
    fn DwmExtendFrameIntoClientArea(hwnd: Ptr, margins: *const [i32; 4]) -> i32;
}

fn allowed() -> bool {
    let mut high = Contrast {
        size: size_of::<Contrast>() as u32,
        flags: 0,
        scheme: null_mut(),
    };
    let mut enabled = 0;
    let mut power = [0; 12];
    let mut value = 0u32;
    let mut bytes = 4;
    // SAFETY: All buffers match the lengths passed to Windows, and the strings
    // remain live until the read completes. No policy or preference is changed.
    unsafe {
        if SystemParametersInfoW(0x42, high.size, &mut high, 0) == 0
            || high.flags & 1 != 0
            || DwmIsCompositionEnabled(&mut enabled) < 0
            || enabled == 0
            || GetSystemPowerStatus(&mut power) == 0
            || power[3] != 0
        {
            return false;
        }
        let result = RegGetValueW(
            -2147483647isize as Ptr,
            wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize").as_ptr(),
            wide("EnableTransparency").as_ptr(),
            16,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut bytes,
        );
        result == 2 || (result == 0 && value != 0)
    }
}
fn accent(hwnd: Ptr, on: bool) -> bool {
    // SAFETY: user32 is loaded for the lifetime of the window. Resolve the
    // optional composition entry point dynamically for older Windows versions.
    unsafe {
        let module = GetModuleHandleW(wide("user32.dll").as_ptr());
        if module.is_null() {
            return false;
        }
        let Some(p) = GetProcAddress(module, c"SetWindowCompositionAttribute".as_ptr()) else {
            return false;
        };
        let set: unsafe extern "system" fn(Ptr, *mut Attribute) -> i32 = std::mem::transmute(p);
        let mut policy = Accent {
            state: if on { 3 } else { 0 },
            flags: 0,
            color: 0,
            animation: 0,
        };
        let mut attr = Attribute {
            key: 19,
            data: &mut policy,
            len: size_of::<Accent>(),
        };
        set(hwnd, &mut attr) != 0
    }
}
pub(super) fn apply(
    hwnd: Ptr,
    controller: &Com,
    w: i32,
    h: i32,
    dark: bool,
    glass: bool,
) -> &'static str {
    let dpi = crate::shell::window_dpi(hwnd as isize);
    let radius = ((16 * dpi + 48) / 96).max(1) as i32;
    // SAFETY: SetWindowRgn transfers ownership only on success.
    let clipped = unsafe {
        let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, radius * 2, radius * 2);
        if region.is_null() {
            false
        } else if SetWindowRgn(hwnd, region, 1) == 0 {
            DeleteObject(region);
            false
        } else {
            true
        }
    };
    if !clipped {
        // A failed resize must not leave a smaller previous view clipping the new one.
        unsafe {
            SetWindowRgn(hwnd, null_mut(), 1);
        }
    }
    // ICoreWebView2Controller2::put_DefaultBackgroundColor, packed ARGB bytes.
    let ctl = controller.query(iid(0xc979903e_d4ca_4228_92eb_47ee3fa96eab));
    if glass
        && clipped
        && allowed()
        && ctl.as_ref().is_ok_and(|c| c.flag(27, 0).is_ok())
        && unsafe { DwmExtendFrameIntoClientArea(hwnd, &[-1; 4]) } >= 0
        && accent(hwnd, true)
    {
        return "blur";
    }
    accent(hwnd, false);
    unsafe {
        DwmExtendFrameIntoClientArea(hwnd, &[0; 4]);
    }
    if let Ok(c) = ctl {
        let _ = c.flag(
            27,
            if dark {
                i32::from_le_bytes([255, 29, 29, 29])
            } else {
                -1
            },
        );
    }
    "solid"
}
