use std::fs::{self, File, FileTimes};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

#[cfg(windows)]
const READ: u32 = 0x8000_0000;
#[cfg(windows)]
const WRITE: u32 = 0x4000_0000;
#[cfg(not(windows))]
const READ: u32 = 0;
const DELETE: u32 = 0x0001_0000;
#[cfg(windows)]
const FILE_SHARE_READ: u32 = 1;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

pub(super) fn absolute(path: &Path) -> io::Result<PathBuf> {
    if path.components().any(|part| part == Component::ParentDir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "parent path component",
        ));
    }
    std::path::absolute(path)
}

pub(super) struct Pinned {
    pub(super) file: File,
    _parents: Ancestors,
}

struct Ancestors(Vec<File>);

impl Drop for Ancestors {
    fn drop(&mut self) {
        // Close the nearest parent first, including after a partial open.
        while self.0.pop().is_some() {}
    }
}

#[cfg(windows)]
fn retry_busy<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    const BACKOFF_MS: [u64; 6] = [10, 20, 40, 80, 160, 160];
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_DIR_NOT_EMPTY: i32 = 145;

    for delay in BACKOFF_MS {
        match operation() {
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_DIR_NOT_EMPTY)
                ) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(delay));
            }
            result => return result,
        }
    }
    operation()
}

#[cfg(windows)]
fn open_no_follow(path: &Path, access: u32) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    let open = || {
        fs::OpenOptions::new()
            .access_mode(access)
            // Keep checked directories stable during path-based operations.
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    };
    if access & DELETE != 0 {
        retry_busy(open)
    } else {
        open()
    }
}

#[cfg(not(windows))]
fn open_no_follow(path: &Path, _: u32) -> io::Result<File> {
    let path = nx_vault::atomic::assert_safe_path(path).map_err(io::Error::other)?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x20_800); // O_NOFOLLOW | O_NONBLOCK
    }
    options.open(path)
}

fn open(path: &Path, access: u32) -> io::Result<File> {
    let file = open_no_follow(path, access)?;
    check_handle(&file)?;
    Ok(file)
}

fn check_handle(file: &File) -> io::Result<()> {
    nx_vault::atomic::checked_metadata(file)
        .map(|_| ())
        .map_err(|error| match error {
            nx_vault::Error::Io(error) => error,
            error => io::Error::new(io::ErrorKind::InvalidData, error),
        })
}

impl Pinned {
    fn open(path: &Path, access: u32) -> io::Result<Self> {
        let path = absolute(path)?;
        let ancestors: Vec<_> = path.ancestors().skip(1).collect();
        let mut parents = Ancestors(Vec::with_capacity(ancestors.len()));
        for ancestor in ancestors.into_iter().rev() {
            // A bare Windows drive prefix (C:) is not the volume root.
            if !ancestor.has_root() {
                continue;
            }
            // GENERIC_READ requests FILE_LIST_DIRECTORY, so Windows enforces
            // the omitted write and delete sharing on directory opens as well.
            let handle = open(ancestor, READ)?;
            if !handle.metadata()?.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            parents.0.push(handle);
        }
        let file = open(&path, access)?;
        Ok(Self {
            file,
            _parents: parents,
        })
    }

    pub(super) fn read(path: &Path) -> io::Result<Self> {
        Self::open(path, READ)
    }

    pub(super) fn directory(path: &Path) -> io::Result<Self> {
        let handle = Self::open(path, READ)?;
        if !handle.file.metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(handle)
    }

    pub(super) fn canonical_path(&self, path: &Path) -> io::Result<PathBuf> {
        #[cfg(windows)]
        {
            let _ = path;
            windows::final_path(&self.file)
        }
        #[cfg(not(windows))]
        fs::canonicalize(path)
    }
}

pub(super) fn write_new(path: &Path, bytes: &[u8], times: Option<FileTimes>) -> io::Result<()> {
    let _parent = ensure_directory(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options.open(path)?;
    check_handle(&file)?;
    file.write_all(bytes)?;
    if let Some(times) = times {
        file.set_times(times)?;
    }
    file.sync_all()
}

pub(super) fn ensure_directory(path: &Path) -> io::Result<Pinned> {
    match Pinned::directory(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
            let _parent = ensure_directory(parent)?;
            match fs::create_dir(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            Pinned::directory(path)
        }
        result => result,
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::ffi::{c_void, OsStr};
    use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFinalPathNameByHandleW(
            handle: *mut c_void,
            path: *mut u16,
            size: u32,
            flags: u32,
        ) -> u32;
        fn SetFileInformationByHandle(
            handle: *mut c_void,
            class: i32,
            info: *const c_void,
            size: u32,
        ) -> i32;
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtSetInformationFile(
            file: *mut c_void,
            status: *mut IoStatusBlock,
            information: *const c_void,
            length: u32,
            class: u32,
        ) -> i32;
        fn RtlNtStatusToDosError(status: i32) -> u32;
    }

    #[repr(C)]
    struct IoStatusBlock {
        status_or_pointer: usize,
        information: usize,
    }

    pub(super) fn final_path(file: &File) -> io::Result<PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        let mut name = vec![0u16; 260];
        loop {
            // The live handle identifies the opened object. The buffer is writable.
            let length = unsafe {
                GetFinalPathNameByHandleW(
                    file.as_raw_handle(),
                    name.as_mut_ptr(),
                    name.len() as u32,
                    0,
                )
            } as usize;
            if length == 0 {
                return Err(io::Error::last_os_error());
            }
            if length < name.len() {
                return Ok(std::ffi::OsString::from_wide(&name[..length]).into());
            }
            name.resize(length + 1, 0);
        }
    }

    fn set(file: &File, class: i32, data: *const c_void, size: u32) -> io::Result<()> {
        // The supplied buffer is initialized and live for this synchronous call.
        if unsafe { SetFileInformationByHandle(file.as_raw_handle(), class, data, size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn rename_in_place(file: &File, name: &OsStr) -> io::Result<()> {
        const FILE_RENAME_INFORMATION: u32 = 10;
        #[repr(C)]
        struct RenameInfo {
            replace: u32,
            root: *mut c_void,
            length: u32,
            first: u16,
        }
        let name: Vec<u16> = name.encode_wide().collect();
        let offset = std::mem::offset_of!(RenameInfo, first);
        let size = (offset + (name.len() + 1) * 2).max(std::mem::size_of::<RenameInfo>());
        let mut storage = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let info = storage.as_mut_ptr().cast::<RenameInfo>();
        // Storage is aligned and zeroed, so ReplaceIfExists stays false and
        // RootDirectory stays null for a simple name in the current directory.
        // FileNameLength excludes the trailing zero, which remains in the buffer.
        unsafe {
            (*info).length = (name.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                std::ptr::addr_of_mut!((*info).first),
                name.len(),
            );
        }
        let mut result = IoStatusBlock {
            status_or_pointer: 0,
            information: 0,
        };
        // The handles and buffers remain live for this synchronous native call.
        // A simple name avoids reopening the parent for write access.
        let status = unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut result,
                info.cast(),
                size as u32,
                FILE_RENAME_INFORMATION,
            )
        };
        if status < 0 {
            // SAFETY: the status is the value returned by NtSetInformationFile.
            return Err(io::Error::from_raw_os_error(
                unsafe { RtlNtStatusToDosError(status) } as i32,
            ));
        }
        Ok(())
    }

    pub(super) fn delete(file: &File) -> io::Result<()> {
        const FILE_DISPOSITION_INFO_EX: i32 = 21;
        const FILE_DISPOSITION_DELETE: u32 = 1;
        const FILE_DISPOSITION_POSIX_SEMANTICS: u32 = 2;
        let flags = FILE_DISPOSITION_DELETE | FILE_DISPOSITION_POSIX_SEMANTICS;
        // Unlink at the close of our delete handle even if a reader that
        // shares delete still has the child open.
        match set(
            file,
            FILE_DISPOSITION_INFO_EX,
            (&flags as *const u32).cast(),
            4,
        ) {
            // Older filesystems may only support the original disposition.
            Err(error) if matches!(error.raw_os_error(), Some(1 | 50 | 87)) => {}
            result => return result,
        }
        let delete = 1u8; // FILE_DISPOSITION_INFO.DeleteFile (BOOLEAN).
        set(file, 4, (&delete as *const u8).cast(), 1)
    }
}

pub(super) fn publish(source: &Path, target: &Path, directory: bool) -> io::Result<()> {
    let source = absolute(source)?;
    let target = absolute(target)?;
    let parent = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
    #[cfg(windows)]
    if source.parent() != Some(parent) {
        if directory {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let _parent = Pinned::directory(parent)?;
        return publish_file(&source, &target);
    }
    #[cfg(not(windows))]
    let _parent = Pinned::directory(parent)?;
    let handle = Pinned::open(&source, READ | DELETE)?;
    if handle.file.metadata()?.is_dir() != directory {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unexpected staging entry type",
        ));
    }
    #[cfg(windows)]
    {
        let name = target.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        retry_busy(|| windows::rename_in_place(&handle.file, name))
    }
    #[cfg(not(windows))]
    {
        let _handle = handle;
        if fs::symlink_metadata(&target).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(source, target)
    }
}

#[cfg(windows)]
fn publish_temp(source: &Path, target: &Path) -> PathBuf {
    let id = nx_vault::sha256::digest_hex(source.as_os_str().as_encoded_bytes());
    target.with_file_name(format!(".chatgptnx-legacy-import-{id}.tmp"))
}

#[cfg(windows)]
fn publish_file(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;

    let mut source_handle = Pinned::read(source)?;
    let metadata = source_handle.file.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let temp = publish_temp(source, target);
    // The pending source remains until the whole transaction is complete.
    // Recover its destination-side temp file before retrying or skipping it.
    match Pinned::open(&temp, READ | DELETE) {
        Ok(previous) if previous.file.metadata()?.is_file() => {
            retry_busy(|| windows::delete(&previous.file))?
        }
        Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    match fs::symlink_metadata(target) {
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut output = fs::OpenOptions::new()
        .create_new(true)
        .access_mode(WRITE | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&temp)?;
    let result = (|| {
        check_handle(&output)?;
        crate::vault_store::secure_private_path(&temp).map_err(io::Error::other)?;
        io::copy(&mut source_handle.file, &mut output)?;
        output.set_times(FileTimes::new().set_modified(metadata.modified()?))?;
        output.sync_all()?;
        let name = target.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        retry_busy(|| match windows::rename_in_place(&output, name) {
            Err(_) if fs::symlink_metadata(target).is_ok() => {
                Err(io::ErrorKind::AlreadyExists.into())
            }
            result => result,
        })
    })();
    if result.is_err() {
        retry_busy(|| windows::delete(&output))?;
    }
    result
}

pub(super) fn remove_tree(path: &Path) -> io::Result<()> {
    let handle = Pinned::open(path, READ | DELETE)?;
    remove_open(path, &handle.file)
}

fn remove_open(path: &Path, file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            // Unlink the opened reparse point without visiting its target.
            return retry_busy(|| windows::delete(file));
        }
    }
    let directory = metadata.is_dir();
    if directory {
        for entry in fs::read_dir(path)? {
            let child = entry?.path();
            #[cfg(windows)]
            let handle = open_no_follow(&child, READ | DELETE)?;
            #[cfg(not(windows))]
            let handle = match open_no_follow(&child, DELETE) {
                Ok(handle) => handle,
                Err(_) if fs::symlink_metadata(&child)?.is_symlink() => {
                    fs::remove_file(child)?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            remove_open(&child, &handle)?;
            drop(handle);
        }
    }
    #[cfg(windows)]
    return retry_busy(|| windows::delete(file));
    #[cfg(not(windows))]
    if directory {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn fixture_root() -> PathBuf {
        PathBuf::from(std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target")
                .into_os_string()
        }))
        .join("tmp")
        .join(format!("nx-pinned-{}", nx_vault::random_hex(16)))
    }

    fn open_directory_for_access(path: &Path, access: u32) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .access_mode(access)
            .share_mode(7)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    #[test]
    fn pinned_directory_denies_delete_access_for_itself_and_its_parent() {
        let root = fixture_root();
        let directory = root.join("parent/staged");
        fs::create_dir_all(&directory).unwrap();
        let pinned = Pinned::directory(&directory).unwrap();
        for path in [&directory, &root.join("parent")] {
            assert_eq!(
                open_directory_for_access(path, DELETE)
                    .unwrap_err()
                    .raw_os_error(),
                Some(32)
            );
        }
        drop(pinned);
        for path in [&directory, &root.join("parent")] {
            assert!(open_directory_for_access(path, DELETE).is_ok());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pinned_directory_denies_write_access_for_itself_and_its_parent() {
        let root = fixture_root();
        let parent = root.join("parent");
        let directory = parent.join("staged");
        fs::create_dir_all(&directory).unwrap();
        let pinned = Pinned::directory(&directory).unwrap();
        for path in [&directory, &parent] {
            assert!(open_directory_for_access(path, READ).is_ok());
            assert_eq!(
                open_directory_for_access(path, WRITE)
                    .unwrap_err()
                    .raw_os_error(),
                Some(32)
            );
        }
        drop(pinned);
        for path in [&directory, &parent] {
            let writer = open_directory_for_access(path, WRITE).unwrap();
            assert_eq!(
                Pinned::directory(&directory)
                    .err()
                    .and_then(|error| error.raw_os_error()),
                Some(32)
            );
            drop(writer);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resumed_publish_cleans_destination_temp_and_keeps_existing_target() {
        let root = fixture_root();
        let source = root.join("pending/profile.json");
        let target = root.join("destination/profile.json");
        let temp = publish_temp(&absolute(&source).unwrap(), &absolute(&target).unwrap());
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&source, b"original").unwrap();
        fs::write(&temp, b"interrupted write").unwrap();
        fs::write(&target, b"new profile").unwrap();
        let error = publish(&source, &target, false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(!temp.exists());
        assert_eq!(fs::read(&target).unwrap(), b"new profile");
        assert_eq!(fs::read(&source).unwrap(), b"original");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rename_retries_while_a_reader_holds_a_staged_child() {
        let root = fixture_root();
        let staged = root.join("staged");
        let pending = root.join("pending");
        fs::create_dir_all(&staged).unwrap();
        let child = staged.join("profile.json");
        fs::write(&child, b"profile").unwrap();
        let reader = File::open(&child).unwrap();

        let handle = Pinned::open(&staged, READ | DELETE).unwrap();
        let name = pending.file_name().unwrap();
        let error = windows::rename_in_place(&handle.file, name).unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(5 | 32)));
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(35));
            drop(reader);
        });
        retry_busy(|| windows::rename_in_place(&handle.file, name)).unwrap();
        release.join().unwrap();
        drop(handle);
        assert_eq!(fs::read(pending.join("profile.json")).unwrap(), b"profile");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleanup_unlinks_child_before_a_delete_sharing_reader_closes() {
        let root = fixture_root();
        let staged = root.join("staged");
        fs::create_dir_all(&staged).unwrap();
        let child = staged.join("profile.json");
        fs::write(&child, b"profile").unwrap();
        let mut reader = File::open(&child).unwrap();

        remove_tree(&staged).unwrap();
        assert!(!staged.exists());
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut reader, &mut bytes).unwrap();
        assert_eq!(bytes, b"profile");
        drop(reader);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pinned_read_prevents_replacing_file_or_parent() {
        let root = fixture_root();
        fs::create_dir_all(root.join("original")).unwrap();
        let path = root.join("original/profile.json");
        fs::write(&path, b"original").unwrap();
        let pinned = Pinned::read(&path).unwrap();
        assert!(fs::rename(&path, root.join("replacement.json")).is_err());
        assert!(fs::rename(root.join("original"), root.join("replacement")).is_err());
        assert_eq!(pinned.file.metadata().unwrap().len(), 8);
        drop(pinned);
        fs::rename(root.join("original"), root.join("replacement")).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
