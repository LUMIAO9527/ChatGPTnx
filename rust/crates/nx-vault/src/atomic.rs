//! Atomic file replacement with safe-path checks and retry on transient
//! Windows sharing violations. Failed writes keep the original bytes intact.
use crate::error::{Error, Result};
use crate::win32;
use std::fs::{self, File, FileTimes, Metadata, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const RETRY_DELAYS_MS: [u64; 6] = [0, 10, 20, 40, 80, 160];

/// Validate the object that was opened, before using the same handle for I/O.
pub fn checked_metadata(file: &File) -> Result<Metadata> {
    let metadata = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(Error::credential(
                "Credential path contains a link or reparse point",
            ));
        }
        if metadata.is_file() && win32::hard_link_count(file)? > 1 {
            return Err(Error::credential("Credential path has multiple hard links"));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.is_file() && metadata.nlink() > 1 {
            return Err(Error::credential("Credential path has multiple hard links"));
        }
    }
    if !metadata.is_dir() && !metadata.is_file() {
        return Err(Error::credential("Unsupported file type"));
    }
    Ok(metadata)
}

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
            use std::os::windows::fs::OpenOptionsExt;
            if item.has_root() {
                let file = OpenOptions::new()
                    .access_mode(0)
                    .share_mode(7)
                    .custom_flags(0x0220_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
                    .open(item)?;
                checked_metadata(&file)?;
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
/// then atomically replace `path`. The temp file is always cleaned up. If the
/// rename commits but tightening an existing parent directory's ACL then
/// fails, [`Error::CommittedAcl`] is returned and the new bytes stay live.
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
    atomic_replace_with_parent_hardener(
        path,
        data,
        private,
        preserve_times_ns,
        verify,
        win32::secure_path,
    )
}

fn committed_acl_error(error: Error) -> Error {
    match error {
        Error::CommittedAcl(message) => Error::CommittedAcl(message),
        Error::Credential(message) | Error::Invalid(message) | Error::Unsupported(message) => {
            Error::CommittedAcl(message)
        }
        Error::Io(_) | Error::Json(_) => {
            Error::CommittedAcl("Cannot restrict credential permissions")
        }
    }
}

fn atomic_replace_with_parent_hardener<F, H>(
    path: &Path,
    data: &[u8],
    private: bool,
    preserve_times_ns: Option<(u64, u64)>,
    verify: F,
    harden_parent: H,
) -> Result<()>
where
    F: FnOnce(&Path) -> Result<()>,
    H: FnOnce(&Path) -> Result<()>,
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
                        if let Err(error) = harden_parent(parent) {
                            return Err(committed_acl_error(error));
                        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "nx-vault-atomic-{name}-{}-{counter}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn committed_replace_reports_parent_acl_failure_without_losing_write() {
        let temp = TempDir::new("post-commit-acl");
        let folder = temp.path().join("private");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("document.json");
        atomic_replace(&path, b"original", false).unwrap();

        let error = atomic_replace_with_parent_hardener(
            &path,
            b"replacement",
            true,
            None,
            |_| Ok(()),
            |parent| {
                assert_eq!(parent, assert_safe_path(&folder).unwrap().as_path());
                Err(Error::credential("synthetic parent ACL denial"))
            },
        )
        .expect_err("post-commit parent ACL denial must be reported");

        assert!(matches!(error, Error::CommittedAcl(_)));
        assert!(error.is_committed());
        assert!(error.to_string().contains("Write committed"));
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        let entries: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("document.json")]);
    }
}
