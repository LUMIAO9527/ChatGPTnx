//! Unicode text only. The calling thread owns a message-only window while
//! publishing data, so EmptyClipboard never sets the owner to NULL.
use super::PortError;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
type Handle = *mut c_void;
const UNICODE: u32 = 13;
#[link(name = "user32")]
unsafe extern "system" {
    fn OpenClipboard(owner: Handle) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(format: u32) -> Handle;
    fn SetClipboardData(format: u32, data: Handle) -> Handle;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Handle,
        menu: Handle,
        instance: Handle,
        param: Handle,
    ) -> Handle;
    fn DestroyWindow(hwnd: Handle) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
    fn GlobalFree(data: Handle) -> Handle;
    fn GlobalSize(data: Handle) -> usize;
    fn GlobalLock(data: Handle) -> Handle;
    fn GlobalUnlock(data: Handle) -> i32;
}

struct Clipboard(Handle);
impl Clipboard {
    fn open(write: bool) -> Result<Self, PortError> {
        let mut window = null_mut();
        // SAFETY: the predefined STATIC class is system-owned. HWND_MESSAGE
        // creates no visible UI and the window lives until CloseClipboard.
        unsafe {
            if write {
                let class: Vec<_> = "STATIC\0".encode_utf16().collect();
                window = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    (-3isize) as Handle,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                );
                if window.is_null() {
                    return Err(PortError::Unavailable);
                }
            }
            if OpenClipboard(window) == 0 {
                if !window.is_null() {
                    DestroyWindow(window);
                }
                return Err(PortError::Unavailable);
            }
        }
        Ok(Self(window))
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: this scope opened the clipboard on the same thread.
        unsafe {
            CloseClipboard();
            if !self.0.is_null() {
                DestroyWindow(self.0);
            }
        }
    }
}
pub(super) fn read() -> Result<String, PortError> {
    let _clipboard = Clipboard::open(false)?;
    // SAFETY: clipboard retains ownership; bound the borrowed UTF-16 slice by
    // GlobalSize and copy its text before unlocking the handle.
    unsafe {
        let handle = GetClipboardData(UNICODE);
        if handle.is_null() {
            return Err(PortError::Unavailable);
        }
        let count = (GlobalSize(handle) / 2).min(8192 * 2 + 1);
        let ptr = GlobalLock(handle).cast::<u16>();
        if ptr.is_null() {
            return Err(PortError::Unavailable);
        }
        let units = std::slice::from_raw_parts(ptr, count);
        let text = units
            .iter()
            .position(|unit| *unit == 0)
            .and_then(|end| String::from_utf16(&units[..end]).ok());
        GlobalUnlock(handle);
        text.ok_or(PortError::Unavailable)
    }
}
pub(super) fn write(text: &str) -> Result<(), PortError> {
    let units: Vec<_> = text.encode_utf16().chain([0]).collect();
    let _clipboard = Clipboard::open(true)?;
    // SAFETY: allocate movable memory for the full terminated string.
    // A successful SetClipboardData transfers ownership to the system.
    unsafe {
        let handle = GlobalAlloc(2, units.len() * 2);
        if handle.is_null() {
            return Err(PortError::Unavailable);
        }
        let dest = GlobalLock(handle).cast::<u16>();
        if dest.is_null() {
            GlobalFree(handle);
            return Err(PortError::Unavailable);
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), dest, units.len());
        GlobalUnlock(handle);
        if EmptyClipboard() == 0 || SetClipboardData(UNICODE, handle).is_null() {
            GlobalFree(handle);
            return Err(PortError::Unavailable);
        }
    }
    Ok(())
}
