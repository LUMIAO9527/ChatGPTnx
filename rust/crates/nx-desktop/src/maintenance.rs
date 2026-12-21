//! Process and handshake primitives for maintenance helpers.
use crate::updater::{document, err, integer, random_token, safe, text, valid_hex, write_doc};
use nx_vault::{json::Json, sha256};
use std::io::Result;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

pub const READY_TIMEOUT: Duration = Duration::from_secs(15);
pub const POLL: Duration = Duration::from_millis(50);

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
pub struct PlatformProcess(*mut std::ffi::c_void);

#[cfg(windows)]
mod process {
    use super::*;
    use std::{
        ffi::{c_void, OsString},
        os::windows::ffi::OsStringExt,
    };
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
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
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    impl PlatformProcess {
        pub fn open(pid: u32) -> Result<Self> {
            let handle = unsafe { OpenProcess(0x101000, 0, pid) };
            if handle.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self(handle))
        }
        pub fn identity(&self) -> Result<(PathBuf, i64)> {
            let mut times = [const { FileTime { low: 0, high: 0 } }; 4];
            let [created, exit, kernel, user] = &mut times;
            let mut buf = vec![0; 32768];
            let mut length = buf.len() as u32;
            if unsafe { GetProcessTimes(self.0, created, exit, kernel, user) } == 0
                || unsafe { QueryFullProcessImageNameW(self.0, 0, buf.as_mut_ptr(), &mut length) }
                    == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            let path = OsString::from_wide(&buf[..length as usize]);
            Ok((
                PathBuf::from(path),
                (i64::from(created.high) << 32) | i64::from(created.low),
            ))
        }
        pub fn exited(&self, timeout: Duration) -> Result<bool> {
            match unsafe {
                WaitForSingleObject(self.0, timeout.as_millis().min(u32::MAX as u128 - 1) as u32)
            } {
                0 => Ok(true),
                258 => Ok(false),
                _ => Err(std::io::Error::last_os_error()),
            }
        }
    }
    impl Drop for PlatformProcess {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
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
