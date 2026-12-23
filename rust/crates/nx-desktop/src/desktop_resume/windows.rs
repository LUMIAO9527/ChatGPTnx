//! Bounded local IPC with the existing packaged desktop. No server launch.
use super::*;
use std::{
    ffi::{c_void, OsString},
    fs::{File, OpenOptions},
    os::windows::{
        ffi::OsStringExt,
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
    fn GetSystemWindowsDirectoryW(path: *mut u16, size: u32) -> u32;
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
    let handle = local_process_handle(pid)?;
    let (path, start) = handle.identity().ok()?;
    if handle.exited(Duration::ZERO).ok()? {
        return None;
    }
    let path = PathBuf::from(path.to_str()?.to_ascii_lowercase());
    Some((path, start / 10_000 - 11_644_473_600_000))
}

fn local_process_handle(pid: u32) -> Option<crate::maintenance::PlatformProcess> {
    let process = crate::maintenance::PlatformProcess::open(pid).ok()?;
    // SAFETY: each native out pointer is live for the call.
    unsafe {
        let (mut local, mut remote) = (0, 0);
        if ProcessIdToSessionId(std::process::id(), &mut local) == 0
            || ProcessIdToSessionId(pid, &mut remote) == 0
            || remote != local
        {
            return None;
        }
    }
    Some(process)
}

#[derive(Debug, PartialEq, Eq)]
struct CliProcess {
    image: PathBuf,
    birth: i64,
    logon: [u32; 2],
}

fn cli_process(pid: u32) -> Option<CliProcess> {
    let handle = local_process_handle(pid)?;
    cli_identity(&handle)
}

fn cli_identity(handle: &crate::maintenance::PlatformProcess) -> Option<CliProcess> {
    let (image, birth) = handle.identity().ok()?;
    let image = image.canonicalize().ok()?;
    let logon = handle.logon_id().ok()?;
    (!handle.exited(Duration::ZERO).ok()?).then_some(CliProcess {
        image,
        birth,
        logon,
    })
}

fn windows_directory() -> Option<PathBuf> {
    let mut path = [0u16; 32768];
    // SAFETY: the buffer is writable UTF-16 storage for the supplied capacity.
    let size = unsafe { GetSystemWindowsDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    if size == 0 || size >= path.len() {
        return None;
    }
    PathBuf::from(OsString::from_wide(&path[..size]))
        .canonicalize()
        .ok()
}

fn same_image(path: &Path, expected: &Path) -> bool {
    path.as_os_str().eq_ignore_ascii_case(expected.as_os_str())
}

fn standalone_cli_tree(
    process: &CliProcess,
    local_logon: [u32; 2],
    windows: &Path,
    parents: impl Iterator<Item = CliProcess>,
) -> bool {
    if process.logon != local_logon {
        return false;
    }
    let explorer = windows.join("explorer.exe");
    let system = windows.join("System32");
    let cmd = system.join("cmd.exe");
    let powershell = system.join(r"WindowsPowerShell\v1.0\powershell.exe");
    let console = system.join("conhost.exe");
    let mut child_birth = process.birth;
    let mut shell_seen = false;
    for parent in parents.take(24) {
        if parent.birth >= child_birth || parent.logon != local_logon {
            return false;
        }
        if same_image(&parent.image, &explorer) {
            return shell_seen;
        }
        if same_image(&parent.image, &cmd) || same_image(&parent.image, &powershell) {
            shell_seen = true;
        } else if !shell_seen || !same_image(&parent.image, &console) {
            return false;
        }
        child_birth = parent.birth;
    }
    false
}

#[cfg(test)]
#[test]
fn standalone_cli_requires_known_shell_images_and_one_logon() {
    let windows = Path::new(r"C:\Windows");
    let row = |image: &str, birth, logon| CliProcess {
        image: image.into(),
        birth,
        logon,
    };
    let logon = [1, 2];
    let cli = row(r"C:\tools\codex.exe", 300, logon);
    let shell = || row(r"C:\Windows\System32\cmd.exe", 200, logon);
    let explorer = || row(r"C:\Windows\explorer.exe", 100, logon);
    let check =
        |parents: Vec<CliProcess>| standalone_cli_tree(&cli, logon, windows, parents.into_iter());
    assert!(check(vec![shell(), explorer()]));
    assert!(!check(vec![explorer()]));
    assert!(!check(vec![shell()]));
    assert!(!check(vec![
        shell(),
        row(r"C:\Orca\Orca.exe", 150, logon),
        explorer()
    ]));
    assert!(!check(vec![
        shell(),
        row(r"C:\tools\explorer.exe", 100, logon)
    ]));
    assert!(!check(vec![
        row(r"C:\orca\cmd.exe", 200, logon),
        explorer()
    ]));
    assert!(!check(vec![
        row(r"C:\Windows\System32\cmd.exe", 200, [1, 3]),
        explorer()
    ]));
    assert!(!check(vec![
        row(r"C:\Windows\System32\cmd.exe", 301, logon),
        explorer()
    ]));
    assert!(!standalone_cli_tree(
        &cli,
        [2, 1],
        windows,
        [shell(), explorer()].into_iter()
    ));
}

pub(super) fn shadow_process(
    pid: u32,
    started: i64,
) -> Option<crate::continuation_shadow::ProcessOwner> {
    use crate::continuation_shadow::ProcessOwner;
    let (image, birth) = local_process(pid)?;
    if birth >= started.checked_mul(1000)? || !image.ends_with("codex.exe") {
        return None;
    }
    if desktop_runtime(pid, started) {
        return Some(ProcessOwner::Desktop { birth });
    }
    let (process, cli_birth) = standalone_cli(pid, started)?;
    if cli_birth != birth {
        return None;
    }
    Some(ProcessOwner::Cli {
        birth,
        image: process.image,
    })
}

fn standalone_cli(pid: u32, started: i64) -> Option<(CliProcess, i64)> {
    let pinned = pin_standalone_cli(pid)?;
    let birth = pinned.identity.birth / 10_000 - 11_644_473_600_000;
    (birth < started.checked_mul(1000)?).then_some((pinned.identity, birth))
}

#[derive(Debug)]
pub(crate) struct PinnedCli {
    handle: crate::maintenance::PlatformProcess,
    identity: CliProcess,
}

impl PinnedCli {
    pub(crate) fn image(&self) -> &Path {
        &self.identity.image
    }

    pub(crate) fn lifetime_ns(&self) -> Option<(u64, Option<u64>)> {
        let unix_ns = |stamp: i64| {
            u64::try_from(stamp.checked_sub(116_444_736_000_000_000)?)
                .ok()?
                .checked_mul(100)
        };
        let (birth, exit) = self.handle.lifetime().ok()?;
        if birth != self.identity.birth {
            return None;
        }
        Some((
            unix_ns(birth)?,
            match exit {
                Some(exit) => Some(unix_ns(exit)?),
                None => None,
            },
        ))
    }
}

pub(crate) fn pin_standalone_cli(pid: u32) -> Option<PinnedCli> {
    let handle = local_process_handle(pid)?;
    let process = cli_identity(&handle)?;
    if !process.image.file_name()?.eq_ignore_ascii_case("codex.exe")
        || process
            .image
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case("windowsapps"))
    {
        return None;
    }
    let logon = local_process_handle(std::process::id())?.logon_id().ok()?;
    let mut child = pid;
    let parents = std::iter::from_fn(|| {
        child = crate::ports::win_desktop::parent_pid(child)?;
        cli_process(child)
    });
    if !standalone_cli_tree(&process, logon, &windows_directory()?, parents) {
        return None;
    }
    Some(PinnedCli {
        handle,
        identity: process,
    })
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

pub(super) struct Pipe(File, i64, u32, i64);

pub(super) fn bridge_writer(pid: u32, started: i64, commit: i64, generation: &str) -> bool {
    let Some((_, birth)) = process(pid) else {
        return false;
    };
    if birth < commit || !desktop_runtime(pid, started) {
        return false;
    }
    if generation == format!("{pid}:{birth}") {
        return true;
    }
    crate::ports::win_desktop::parent_pid(pid).is_some_and(|parent| {
        process(parent).is_some_and(|(image, birth)| {
            image.ends_with("chatgpt.exe") && generation == format!("{parent}:{birth}")
        })
    })
}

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
    standalone_cli(pid, started).is_some()
}
impl Pipe {
    pub(super) fn generation(&self) -> String {
        format!("{}:{}", self.2, self.3)
    }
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
        let mut pipe = Self(file, 0, pid, born);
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
