//! Atomic file replacement with safe-path checks and retry on transient
//! Windows sharing violations. Failed writes keep the original bytes intact.
use crate::error::{Error, Result};
use crate::win32;
use std::fs::{self, FileTimes, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const RETRY_DELAYS_MS: [u64; 6] = [0, 10, 20, 40, 80, 160];

/// Reject links, junctions/reparse points and multiply-linked credential files.
pub fn assert_safe_path(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let ancestors: Vec<&Path> = absolute.ancestors().collect();
    for item in ancestors.into_iter().rev() {
        let metadata = match fs::symlink_metadata(item) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(Error::Io(error)),
        };
        if metadata.file_type().is_symlink() {
            return Err(Error::credential(
                "Credential path contains a link or reparse point",
            ));
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(Error::credential(
                    "Credential path contains a link or reparse point",
                ));
            }
        }
        if item == absolute.as_path() && metadata.is_file() {
            let links = win32::hard_link_count(item)?;
            if links > 1 {
                return Err(Error::credential("Credential path has multiple hard links"));
            }
        }
    }
    Ok(absolute)
}

fn system_time(nanoseconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(nanoseconds)
}

struct TempGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Write `data` to a fresh sibling temp file, fsync it, optionally verify it,
/// then atomically replace `path`. The temp file is always cleaned up.
pub fn atomic_replace_with<F>(
    path: &Path,
    data: &[u8],
    private: bool,
    preserve_times_ns: Option<(u64, u64)>,
    verify: F,
) -> Result<()>
where
    F: FnOnce(&Path) -> Result<()>,
{
    let path = assert_safe_path(path)?;
    let parent_existed = path.parent().is_some_and(Path::exists);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        // Harden a newly created directory immediately. An existing directory
        // is only hardened after a successful replacement so a failed write
        // never leaves modified ACLs behind.
        if private && !parent_existed {
            win32::secure_path(parent)?;
        }
    }
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("file");
    let temp = path.with_file_name(format!(".{file_name}.{}.tmp", win32::random_hex(16)));
    let mut guard = TempGuard {
        path: temp.clone(),
        armed: false,
    };
    {
        let mut stream = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        // Arm the delete guard only after the temp file exists, and harden it
        // before writing sensitive bytes. Any later failure removes only this
        // temp file and leaves the target's ACL untouched.
        guard.armed = true;
        if private {
            win32::secure_path(&temp)?;
        }
        stream.write_all(data)?;
        stream.flush()?;
        stream.sync_all()?;
    }
    verify(&temp)?;
    if let Some((accessed, modified)) = preserve_times_ns {
        let stream = OpenOptions::new().write(true).open(&temp)?;
        stream.set_times(
            FileTimes::new()
                .set_accessed(system_time(accessed))
                .set_modified(system_time(modified)),
        )?;
    }
    let mut last_error = None;
    for (attempt, delay_ms) in RETRY_DELAYS_MS.iter().enumerate() {
        if *delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(*delay_ms));
        }
        assert_safe_path(&path)?;
        match fs::rename(&temp, &path) {
            Ok(()) => {
                guard.armed = false;
                if private && parent_existed {
                    if let Some(parent) = path.parent() {
                        win32::secure_path(parent)?;
                    }
                }
                return Ok(());
            }
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                last_error = Some(error);
                if attempt + 1 == RETRY_DELAYS_MS.len() {
                    break;
                }
            }
            Err(error) => return Err(Error::Io(error)),
        }
    }
    Err(Error::Io(last_error.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "atomic replacement failed",
        )
    })))
}

pub fn atomic_replace(path: &Path, data: &[u8], private: bool) -> Result<()> {
    atomic_replace_with(path, data, private, None, |_| Ok(()))
}

/// Exclusive cross-process lock for a metadata/ledger lock file.
pub fn exclusive_file_lock(path: &Path) -> Result<win32::FileLock> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let path = assert_safe_path(path)?;
    win32::FileLock::acquire(&path)
}

/// Copy invalid metadata bytes into `recovery/` preserving the exact bytes.
/// Keeps the five most recent recovery copies for the same document stem.
pub fn preserve_recovery(path: &Path, raw: &[u8], stem: &str) -> Result<PathBuf> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let folder = parent.join("recovery");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    let recovery = folder.join(format!("{stem}-{stamp}.bad"));
    atomic_replace(&recovery, raw, false)?;
    if let Ok(entries) = fs::read_dir(&folder) {
        let prefix = format!("{stem}-");
        let mut matching: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|candidate| {
                candidate
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".bad"))
            })
            .collect();
        matching.sort();
        if matching.len() > 5 {
            for old in &matching[..matching.len() - 5] {
                let _ = fs::remove_file(old);
            }
        }
    }
    Ok(recovery)
}
