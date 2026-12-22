//! Bounded local IPC with the existing packaged desktop. No server launch.
use super::*;
use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    time::{Duration, Instant},
};
type Handle = *mut c_void;
#[repr(C)]
struct Overlapped {
    internal: usize,
    high: usize,
    offset: u64,
    event: Handle,
}
#[link(name = "kernel32")]
extern "system" {
    fn GetNamedPipeServerProcessId(h: Handle, pid: *mut u32) -> i32;
    fn ProcessIdToSessionId(pid: u32, id: *mut u32) -> i32;
    fn CreateEventW(attrs: Handle, manual: i32, state: i32, name: *const u16) -> Handle;
    fn WriteFile(h: Handle, data: *const u8, len: u32, n: *mut u32, op: *mut Overlapped) -> i32;
    fn ReadFile(h: Handle, data: Handle, len: u32, n: *mut u32, op: Handle) -> i32;
    fn GetOverlappedResult(h: Handle, op: *mut Overlapped, n: *mut u32, wait: i32) -> i32;
    fn CancelIoEx(h: Handle, op: *mut Overlapped) -> i32;
    fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
}

fn process(pid: u32) -> Option<(PathBuf, i64)> {
    let (path, start) = local_process(pid)?;
    let apps = PathBuf::from(
        std::env::var("ProgramW6432")
            .or_else(|_| std::env::var("ProgramFiles"))
            .ok()?
            .to_ascii_lowercase(),
    )
    .join("windowsapps");
    let package = path
        .strip_prefix(apps)
        .ok()?
        .components()
        .next()?
        .as_os_str()
        .to_str()?;
    (package.starts_with("openai.codex_") && package.ends_with("__2p2nqsd0c76g0"))
        .then_some((path, start))
}

fn local_process(pid: u32) -> Option<(PathBuf, i64)> {
    // SAFETY: each native out pointer is live for the call. OwnedHandle closes once.
    unsafe {
        let (mut local, mut remote) = (0, 0);
        if ProcessIdToSessionId(std::process::id(), &mut local) == 0
            || ProcessIdToSessionId(pid, &mut remote) == 0
            || remote != local
        {
            return None;
        }
        let handle = crate::maintenance::PlatformProcess::open(pid).ok()?;
        let (path, start) = handle.identity().ok()?;
        if handle.exited(Duration::ZERO).ok()? {
            return None;
        }
        let path = PathBuf::from(path.to_str()?.to_ascii_lowercase());
        Some((path, start / 10_000 - 11_644_473_600_000))
    }
}

pub(super) fn shadow_process(
    pid: u32,
    started: i64,
) -> Option<(nx_continuation::machine::Host, i64)> {
    use nx_continuation::machine::Host;
    let (image, birth) = local_process(pid)?;
    if birth >= started.checked_mul(1000)? || !image.ends_with("codex.exe") {
        return None;
    }
    if desktop_runtime(pid, started) {
        return Some((Host::ChatGptDesktop, birth));
    }
    if image
        .components()
        .any(|part| part.as_os_str() == "windowsapps")
    {
        return None;
    }
    let mut child = pid;
    let mut child_birth = birth;
    for _ in 0..24 {
        let parent = crate::ports::win_desktop::parent_pid(child)?;
        let (path, created) = local_process(parent)?;
        if created >= child_birth
            || path
                .components()
                .any(|part| part.as_os_str().to_string_lossy().contains("orca"))
            || path.ends_with("chatgpt.exe")
        {
            return None;
        }
        if path.ends_with("explorer.exe") {
            return Some((Host::CodexCli, birth));
        }
        child = parent;
        child_birth = created;
    }
    None
}
pub(crate) fn desktop_runtime(pid: u32, started: i64) -> bool {
    let Some((path, born)) = process(pid) else {
        return false;
    };
    let Some((parent, created)) = crate::ports::win_desktop::parent_pid(pid).and_then(process)
    else {
        return false;
    };
    path.ends_with("codex.exe")
        && born / 1000 <= started
        && created <= born
        && parent.ends_with("chatgpt.exe")
        && parent.parent().is_some_and(|app| path.starts_with(app))
}

pub(super) struct Pipe(File, i64);

// Only a live packaged desktop in our session can be stopped by this handoff.
// Orphaned history entries from a previous application lifetime are not active work.
pub(crate) fn desktop_since() -> Option<i64> {
    let mut oldest = i64::MAX;
    for row in crate::ports::win_desktop::desktop_processes().ok()? {
        let (path, born) = process(row.pid)?;
        if !path.ends_with("chatgpt.exe") {
            return None;
        }
        oldest = oldest.min(born / 1000);
    }
    (oldest != i64::MAX).then_some(oldest)
}

pub(super) fn independent_cli(pid: u32, started: i64) -> bool {
    let Ok(handle) = crate::maintenance::PlatformProcess::open(pid) else {
        return false;
    };
    let Ok((path, start)) = handle.identity() else {
        return false;
    };
    let Some(image) = path.to_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    image.ends_with("\\codex.exe")
        && !image.contains("\\windowsapps\\")
        && start / 10_000_000 - 11_644_473_600 <= started
        && matches!(handle.exited(Duration::ZERO), Ok(false))
}
impl Pipe {
    pub(super) fn connect(commit: i64) -> Option<Self> {
        let (pipe, catalog) = Self::discover(commit)?;
        compatible(&catalog).then_some(pipe)
    }

    pub(super) fn discover(commit: i64) -> Option<(Self, Json)> {
        let mut paths = std::fs::read_dir(r"\\.\pipe\")
            .ok()?
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .and_then(|s| s.strip_prefix("codex-app-tools-"))
                    .is_some_and(valid_thread_id)
            });
        let path = paths.next()?.path();
        if paths.next().is_some() {
            return None;
        }
        // FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(0x4011_0000)
            .open(path)
            .ok()?;
        let mut pid = 0;
        if unsafe { GetNamedPipeServerProcessId(file.as_raw_handle(), &mut pid) } == 0 {
            return None;
        }
        let (path, born) = process(pid)?;
        if born < commit || !(path.ends_with("chatgpt.exe") || path.ends_with("codex.exe")) {
            return None;
        }
        let mut pipe = Self(file, 0);
        let catalog = pipe.request(
            "tools/list",
            Json::object([("threadStartKind", Json::from("all"))]),
        )?;
        Some((pipe, catalog))
    }

    fn transfer(&self, mut data: &mut [u8], write: bool, until: Instant) -> Option<()> {
        let h = self.0.as_raw_handle();
        while !data.is_empty() {
            let ms = until.checked_duration_since(Instant::now())?.as_millis() as u32;
            // SAFETY: neither data nor op is released before completion, including
            // cancellation; the event and pipe remain owned throughout the wait.
            let n = unsafe {
                let event = CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null());
                if event.is_null() {
                    return None;
                }
                let _event = OwnedHandle::from_raw_handle(event);
                let mut op = Overlapped {
                    internal: 0,
                    high: 0,
                    offset: 0,
                    event,
                };
                let mut n = 0;
                let ok = if write {
                    WriteFile(h, data.as_ptr(), data.len() as u32, &mut n, &mut op)
                } else {
                    ReadFile(
                        h,
                        data.as_mut_ptr().cast(),
                        data.len() as u32,
                        &mut n,
                        std::ptr::addr_of_mut!(op).cast(),
                    )
                };
                if ok == 0 {
                    if std::io::Error::last_os_error().raw_os_error() != Some(997) {
                        return None;
                    }
                    if WaitForSingleObject(event, ms) != 0 {
                        CancelIoEx(h, &mut op);
                        GetOverlappedResult(h, &mut op, &mut n, 1);
                        return None;
                    }
                }
                if GetOverlappedResult(h, &mut op, &mut n, 0) == 0 || n == 0 {
                    return None;
                }
                n as usize
            };
            data = data.get_mut(n..)?;
        }
        Some(())
    }
}
impl Bridge for Pipe {
    fn request(&mut self, method: &str, params: Json) -> Option<Json> {
        const MAX: usize = 8 * 1024 * 1024;
        self.1 += 1;
        let body = Json::object([
            ("id", Json::Int(self.1)),
            ("jsonrpc", Json::from("2.0")),
            ("method", Json::from(method)),
            ("params", params),
        ])
        .to_bytes()
        .ok()?;
        if body.len() > MAX {
            return None;
        }
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend(body);
        let deadline = Instant::now() + Duration::from_secs(5);
        self.transfer(&mut frame, true, deadline)?;
        let mut header = [0; 4];
        self.transfer(&mut header, false, deadline)?;
        let len = u32::from_le_bytes(header) as usize;
        if !(1..=MAX).contains(&len) {
            return None;
        }
        let mut reply = vec![0; len];
        self.transfer(&mut reply, false, deadline)?;
        let doc = Json::parse_bytes(&reply).ok()?;
        if doc.int_at("id") != Some(self.1)
            || doc.str_at("jsonrpc") != Some("2.0")
            || doc.contains_key("error")
        {
            return None;
        }
        doc.get("result").cloned()
    }
}
