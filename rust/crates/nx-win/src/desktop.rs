use super::*;
use std::{ffi::c_void, sync::OnceLock};
#[link(name = "kernel32")]
extern "system" {
    fn QueryPerformanceCounter(value: *mut i64) -> i32;
    fn QueryPerformanceFrequency(value: *mut i64) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn GetProcessTimes(
        process: *mut c_void,
        created: *mut u64,
        exit: *mut u64,
        kernel: *mut u64,
        user: *mut u64,
    ) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}
#[link(name = "user32")]
extern "system" {
    fn EnumWindows(callback: unsafe extern "system" fn(isize, isize) -> i32, data: isize) -> i32;
    fn GetShellWindow() -> isize;
    fn GetAncestor(hwnd: isize, flags: u32) -> isize;
    fn GetDesktopWindow() -> isize;
    fn IsWindowVisible(hwnd: isize) -> i32;
    fn GetWindowLongW(hwnd: isize, index: i32) -> i32;
    fn GetWindowTextW(hwnd: isize, text: *mut u16, count: i32) -> i32;
    fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
}
pub fn monotonic_qpc_us() -> u64 {
    static HZ: OnceLock<i64> = OnceLock::new();
    let hz = *HZ.get_or_init(|| {
        let mut hz = 0;
        // SAFETY: writable LARGE_INTEGER storage.
        assert!(unsafe { QueryPerformanceFrequency(&mut hz) } != 0 && hz > 0);
        hz
    });
    let mut ticks = 0;
    // SAFETY: writable LARGE_INTEGER storage.
    assert_ne!(unsafe { QueryPerformanceCounter(&mut ticks) }, 0);
    (ticks as i128 * 1_000_000 / hz as i128) as u64
}
pub struct Desktop;
impl Desktop {
    pub(crate) fn identity(hwnd: isize) -> io::Result<WindowId> {
        let mut pid = 0;
        // SAFETY: User32 validates the handle and writes to this PID slot.
        if hwnd == 0
            || unsafe { GetAncestor(hwnd, 2) } != hwnd
            || unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0
        {
            return Err(io::ErrorKind::NotFound.into());
        }
        // SAFETY: all FILETIME outputs have eight bytes, and the handle is closed once.
        unsafe {
            let process = OpenProcess(0x1000, 0, pid);
            if process.is_null() {
                return Err(io::Error::last_os_error());
            }
            let (mut created, mut exit, mut kernel, mut user) = (0, 0, 0, 0);
            let ok = GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user);
            let error = (ok == 0).then(io::Error::last_os_error);
            if CloseHandle(process) == 0 {
                return Err(io::Error::last_os_error());
            }
            if let Some(error) = error {
                return Err(error);
            }
            let mut current = 0;
            if GetWindowThreadProcessId(hwnd, &mut current) == 0 || current != pid {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok(WindowId {
                hwnd,
                pid,
                created_filetime: created,
            })
        }
    }

    #[cfg(test)]
    pub(crate) fn entry(hwnd: isize) -> Option<WindowEntry> {
        let mut entries = Vec::<WindowEntry>::new();
        // SAFETY: restrict lookup to one top-level HWND and pass the same
        // writable storage used by the synchronous enumeration callback.
        unsafe {
            if hwnd != 0 && GetAncestor(hwnd, 2) == hwnd {
                visit(hwnd, &mut entries as *mut _ as isize);
            }
        }
        entries.pop()
    }
}
impl WindowCatalog for Desktop {
    fn enumerate(&self) -> io::Result<Vec<WindowEntry>> {
        let mut entries = Vec::<WindowEntry>::new();
        // SAFETY: synchronous callback borrows entries only during enumeration.
        if unsafe { EnumWindows(visit, &mut entries as *mut _ as isize) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(entries)
    }
}
unsafe extern "system" fn visit(hwnd: isize, data: isize) -> i32 {
    // SAFETY: HWND is checked by User32. All outputs are local buffers of the
    // requested sizes. The process handle is owned until the single CloseHandle.
    unsafe {
        const GWL_EXSTYLE: i32 = -20;
        const WS_EX_TOOLWINDOW: i32 = 0x80;
        if hwnd == GetShellWindow()
            || hwnd == GetDesktopWindow()
            || IsWindowVisible(hwnd) == 0
            || GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW != 0
        {
            return 1;
        }
        let mut buf = [0; 1024];
        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if n <= 0 {
            return 1;
        }
        let title = String::from_utf16_lossy(&buf[..n as usize]);
        if title.trim().is_empty() {
            return 1;
        }
        if let Ok(id) = Desktop::identity(hwnd) {
            // EnumWindows passes the original exclusive Vec pointer back unchanged.
            (*(data as *mut Vec<WindowEntry>)).push(WindowEntry { id, title });
        }
    }
    1
}
#[test]
fn clock_and_catalog() {
    let start = monotonic_qpc_us();
    for entry in Desktop.enumerate().unwrap() {
        assert!(!entry.title.trim().is_empty());
        assert_ne!(entry.id.pid, 0);
        assert_ne!(entry.id.created_filetime, 0)
    }
    assert!(monotonic_qpc_us() >= start);
}
