//! Process and handshake primitives for maintenance helpers.
use crate::updater::{document, err, integer, random_token, safe, text, valid_hex, write_doc};
use nx_vault::{json::Json, sha256};
#[cfg(windows)]
use std::fs;
use std::io::Result;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

pub const READY_TIMEOUT: Duration = Duration::from_secs(15);
pub const POLL: Duration = Duration::from_millis(50);

pub(crate) fn clean_batch(batch: &Path, remove_base: bool) -> Result<()> {
    use crate::uninstaller::{SystemFiles, UninstallFiles};

    let batch = safe(batch)?;
    let base = batch.parent().ok_or_else(|| err("missing batch parent"))?;
    #[cfg(windows)]
    if safe(&std::env::current_exe()?)? == batch.join("helper.exe") {
        // Windows keeps the running image mapped until this process exits.
        for entry in fs::read_dir(&batch)? {
            let path = entry?.path();
            if path != batch.join("helper.exe") {
                fs::remove_file(safe(&path)?)?;
            }
        }
        return clean_running_helper(&batch, remove_base);
    }
    SystemFiles.remove_tree(&batch)?;
    if remove_base {
        SystemFiles.remove_empty(base)?;
    }
    Ok(())
}

#[cfg(windows)]
fn clean_running_helper(batch: &Path, remove_base: bool) -> Result<()> {
    use std::os::windows::process::CommandExt;

    let system_root = std::env::var_os("SystemRoot").ok_or_else(|| err("missing SystemRoot"))?;
    let powershell =
        PathBuf::from(system_root).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    // Use literal paths from the environment and remove only the helper and empty directories.
    Command::new(powershell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"
            $ErrorActionPreference = 'Stop'
            $batch = $env:NX_MAINTENANCE_BATCH
            $base = [IO.Path]::GetDirectoryName($batch)
            $worker = Get-Process -Id ([int]$env:NX_MAINTENANCE_PID) -ErrorAction SilentlyContinue
            if ($worker -and -not $worker.WaitForExit(45000)) { exit 1 }
            foreach ($path in @($base, $batch)) {
                if ([IO.File]::GetAttributes($path) -band [IO.FileAttributes]::ReparsePoint) { exit 1 }
            }
            [IO.File]::Delete([IO.Path]::Combine($batch, 'helper.exe'))
            [IO.Directory]::Delete($batch)
            if ($env:NX_MAINTENANCE_REMOVE_BASE -eq '1') {
                try { [IO.Directory]::Delete($base) } catch [IO.IOException] {}
            }
            "#,
        ])
        .env("NX_MAINTENANCE_BATCH", batch)
        .env("NX_MAINTENANCE_PID", std::process::id().to_string())
        .env("NX_MAINTENANCE_REMOVE_BASE", if remove_base { "1" } else { "0" })
        .current_dir(batch.parent().and_then(Path::parent).unwrap())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .spawn()?;
    Ok(())
}

#[derive(Debug)]
pub struct Parent {
    pub pid: u32,
    pub created: i64,
}
impl Parent {
    pub fn current() -> Result<Self> {
        let pid = std::process::id();
        let (_, created) = PlatformProcess::open(pid)?.identity()?;
        Ok(Self { pid, created })
    }

    pub fn encode(&self) -> Json {
        Json::object([
            ("pid", Json::Int(self.pid.into())),
            ("created", Json::Int(self.created)),
        ])
    }

    pub fn decode(value: &Json) -> Result<Self> {
        let pid = u32::try_from(integer(value, "pid")?).map_err(|_| err("invalid parent PID"))?;
        let created = integer(value, "created")?;
        if pid == 0 || created <= 0 {
            return Err(err("invalid parent identity"));
        }
        Ok(Self { pid, created })
    }

    pub fn verify(&self, expected: &Path) -> Result<PlatformProcess> {
        let process = PlatformProcess::open(self.pid)?;
        let (image, created) = process.identity()?;
        let files = crate::lifecycle::SystemFileIdentity;
        use crate::lifecycle::FileIdentitySource;
        let expected_id = files
            .file_id(&safe(expected)?)
            .ok_or_else(|| err("missing image identity"))?;
        if created != self.created || files.file_id(&safe(&image)?) != Some(expected_id) {
            return Err(err("parent identity mismatch"));
        }
        Ok(process)
    }
}

pub fn layout(batch: &Path, worker: &Path) -> Result<PathBuf> {
    let batch = safe(batch)?;
    if safe(worker)? != batch.join("helper.exe") {
        return Err(err("unexpected maintenance helper path"));
    }
    let token = batch
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if !crate::updater::valid_token(token) {
        return Err(err("invalid batch directory"));
    }
    Ok(batch)
}

pub fn load_plan(batch: &Path, digest: &str) -> Result<Json> {
    if !valid_hex(digest, 64) {
        return Err(err("invalid plan digest"));
    }
    let bytes = crate::updater::read(&batch.join("plan.json"), crate::updater::METADATA_LIMIT)?;
    if sha256::digest_hex(&bytes) != digest {
        return Err(err("plan digest mismatch"));
    }
    Json::parse_bytes(&bytes).map_err(|e| err(e.to_string()))
}

pub fn handoff<F>(batch: &Path, flag: &str, plan: &Json, quit: F) -> Result<()>
where
    F: FnOnce() -> Result<()>,
{
    let raw = plan.to_compact().map_err(|e| err(e.to_string()))?;
    crate::updater::write(&batch.join("plan.json"), raw.as_bytes())?;
    let mut child = Command::new(batch.join("helper.exe"))
        .arg(flag)
        .arg(batch)
        .arg("--plan-digest")
        .arg(sha256::digest_hex(raw.as_bytes()))
        .current_dir(batch)
        .spawn()?;
    let result = (|| {
        let deadline = Instant::now() + READY_TIMEOUT;
        let token = text(plan, "token")?;
        while Instant::now() < deadline && child.try_wait()?.is_none() {
            if document(&batch.join("prepared.json")).is_ok_and(|ready| {
                ready.str_at("token") == Some(&token)
                    && integer(&ready, "pid").ok() == Some(child.id().into())
            }) {
                // The worker also waits for this exact parent to exit before mutation.
                write_doc(
                    &batch.join("commit.json"),
                    &Json::object([("token", Json::from(token))]),
                )?;
                return quit();
            }
            std::thread::sleep(POLL);
        }
        Err(err("maintenance helper preparation timed out"))
    })();
    if result.is_err() {
        stop(&mut child)?;
        // The parent remains alive, so an already-written commit cannot be acted on.
        let _ = std::fs::remove_file(batch.join("commit.json"));
    }
    result
}

pub fn await_commit(batch: &Path, token: &str, parent: &PlatformProcess) -> Result<()> {
    let claim = safe(&batch.join("claim"))?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(claim)?;
    write_doc(
        &batch.join("prepared.json"),
        &Json::object([
            ("token", Json::from(token)),
            ("pid", Json::Int(std::process::id().into())),
        ]),
    )?;
    let deadline = Instant::now() + READY_TIMEOUT;
    while Instant::now() < deadline {
        match document(&batch.join("commit.json")) {
            Ok(commit) if commit.str_at("token") == Some(token) => return Ok(()),
            Ok(_) => return Err(err("maintenance commit mismatch")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if parent.exited(Duration::ZERO)? {
            return Err(err("maintenance cancelled"));
        }
        std::thread::sleep(POLL);
    }
    Err(err("maintenance commit timed out"))
}

pub fn stop(child: &mut Child) -> Result<()> {
    if child.try_wait()?.is_none() {
        if let Err(error) = child.kill() {
            if child.try_wait()?.is_none() {
                return Err(error);
            }
        }
        child.wait()?;
    }
    Ok(())
}

#[cfg(windows)]
#[derive(Debug)]
pub struct PlatformProcess(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
mod process {
    use super::*;
    use std::{
        ffi::{c_void, OsString},
        os::windows::{
            ffi::OsStringExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
    };
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    struct TokenStatistics {
        token_id: [u32; 2],
        authentication_id: [u32; 2],
        expiration_time: i64,
        token_type: u32,
        impersonation_level: u32,
        dynamic_charged: u32,
        dynamic_available: u32,
        group_count: u32,
        privilege_count: u32,
        modified_id: [u32; 2],
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn GetTokenInformation(
            token: *mut c_void,
            class: i32,
            data: *mut c_void,
            size: u32,
            returned: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetProcessTimes(
            handle: *mut c_void,
            created: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn QueryFullProcessImageNameW(
            handle: *mut c_void,
            flags: u32,
            name: *mut u16,
            length: *mut u32,
        ) -> i32;
        fn WaitForSingleObject(handle: *mut c_void, timeout: u32) -> u32;
    }
    impl PlatformProcess {
        pub fn open(pid: u32) -> Result<Self> {
            // SAFETY: OpenProcess takes scalar arguments and returns an owned handle on success.
            let handle = unsafe { OpenProcess(0x101000, 0, pid) };
            if handle.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle) }))
        }
        pub(crate) fn lifetime(&self) -> Result<(i64, Option<i64>)> {
            // GetProcessTimes leaves the exit output undefined for a running process.
            let exited = self.exited(Duration::ZERO)?;
            let mut times = [const { FileTime { low: 0, high: 0 } }; 4];
            let [created, exit, kernel, user] = &mut times;
            // SAFETY: the handle is owned and all four output pointers are writable.
            if unsafe { GetProcessTimes(self.0.as_raw_handle(), created, exit, kernel, user) } == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            let decode = |time: &FileTime| (i64::from(time.high) << 32) | i64::from(time.low);
            Ok((decode(created), exited.then(|| decode(exit))))
        }
        pub fn identity(&self) -> Result<(PathBuf, i64)> {
            let (created, _) = self.lifetime()?;
            let mut buf = vec![0; 32768];
            let mut length = buf.len() as u32;
            // SAFETY: The handle permits queries and length initially describes the
            // writable UTF-16 buffer capacity in code units.
            if unsafe {
                QueryFullProcessImageNameW(self.0.as_raw_handle(), 0, buf.as_mut_ptr(), &mut length)
            } == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            let path = OsString::from_wide(&buf[..length as usize]);
            Ok((PathBuf::from(path), created))
        }
        pub(crate) fn logon_id(&self) -> Result<[u32; 2]> {
            let mut raw = std::ptr::null_mut();
            // SAFETY: the process handle is live and `raw` is writable; the token is owned on success.
            if unsafe { OpenProcessToken(self.0.as_raw_handle(), 0x0008, &mut raw) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let _token = unsafe { OwnedHandle::from_raw_handle(raw) };
            let mut stats = std::mem::MaybeUninit::<TokenStatistics>::uninit();
            let mut returned = 0;
            let size = std::mem::size_of::<TokenStatistics>() as u32;
            // SAFETY: class 10 is TokenStatistics and the output has its native layout.
            if unsafe {
                GetTokenInformation(raw, 10, stats.as_mut_ptr().cast(), size, &mut returned)
            } == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            if returned != size {
                return Err(std::io::Error::other("unexpected token statistics size"));
            }
            Ok(unsafe { stats.assume_init() }.authentication_id)
        }
        pub fn exited(&self, timeout: Duration) -> Result<bool> {
            // SAFETY: The owned process handle has SYNCHRONIZE access and stays open during the wait.
            match unsafe {
                WaitForSingleObject(
                    self.0.as_raw_handle(),
                    timeout.as_millis().min(u32::MAX as u128 - 1) as u32,
                )
            } {
                0 => Ok(true),
                258 => Ok(false),
                _ => Err(std::io::Error::last_os_error()),
            }
        }
    }
}

#[cfg(not(windows))]
pub struct PlatformProcess;
#[cfg(not(windows))]
impl PlatformProcess {
    pub fn open(_: u32) -> Result<Self> {
        Err(err("Windows process identity unavailable"))
    }
    pub fn identity(&self) -> Result<(PathBuf, i64)> {
        Err(err("Windows process identity unavailable"))
    }
    pub fn exited(&self, _: Duration) -> Result<bool> {
        Err(err("Windows process wait unavailable"))
    }
}

pub fn helper_batch(base: &Path, old: &[u8]) -> Result<(PathBuf, String)> {
    let token = random_token()?;
    let batch = crate::updater::fresh_batch(base, &token)?;
    crate::updater::write(&batch.join("helper.exe"), old)?;
    Ok((batch, token))
}
