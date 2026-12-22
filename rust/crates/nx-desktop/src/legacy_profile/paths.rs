use std::fs::{self, File, FileTimes};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

#[cfg(windows)]
const READ: u32 = 0x8000_0000;
#[cfg(not(windows))]
const READ: u32 = 0;
const DELETE: u32 = 0x0001_0000;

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
    _parents: Vec<File>,
}

#[cfg(windows)]
fn open_no_follow(path: &Path, access: u32) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .access_mode(access)
        .share_mode(3) // Deny delete/rename while the handle is held.
        .custom_flags(0x0220_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
        .open(path)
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
        let mut parents = Vec::with_capacity(ancestors.len());
        for ancestor in ancestors.into_iter().rev() {
            // A bare Windows drive prefix (C:) is not the volume root.
            if !ancestor.has_root() {
                continue;
            }
            // GENERIC_READ requests FILE_LIST_DIRECTORY, so Windows enforces
            // the omitted FILE_SHARE_DELETE on directory opens as well.
            let handle = open(ancestor, READ)?;
            if !handle.metadata()?.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            parents.push(handle);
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
        options.share_mode(0).custom_flags(0x0020_0000); // OPEN_REPARSE_POINT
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
    use std::ffi::c_void;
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

    pub(super) fn rename(file: &File, target: &Path) -> io::Result<()> {
        #[repr(C)]
        struct RenameInfo {
            replace: u32,
            root: *mut c_void,
            length: u32,
            first: u16,
        }
        // Win32 accepts an absolute DOS path in FileName with a null RootDirectory.
        let name: Vec<u16> = target.as_os_str().encode_wide().collect();
        let offset = std::mem::offset_of!(RenameInfo, first);
        let size = (offset + (name.len() + 1) * 2).max(std::mem::size_of::<RenameInfo>());
        let mut storage = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let info = storage.as_mut_ptr().cast::<RenameInfo>();
        // Storage is aligned and zeroed, including ReplaceIfExists and RootDirectory.
        // FileNameLength excludes the trailing zero, which remains in the buffer.
        unsafe {
            (*info).length = (name.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                std::ptr::addr_of_mut!((*info).first),
                name.len(),
            );
        }
        set(file, 3, info.cast(), size as u32)
    }

    pub(super) fn delete(file: &File) -> io::Result<()> {
        let delete = 1u8; // FILE_DISPOSITION_INFO.DeleteFile (BOOLEAN).
        set(file, 4, (&delete as *const u8).cast(), 1)
    }
}

pub(super) fn publish(source: &Path, target: &Path, directory: bool) -> io::Result<()> {
    let target = absolute(target)?;
    let _parent = Pinned::directory(target.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let handle = Pinned::open(source, READ | DELETE)?;
    if handle.file.metadata()?.is_dir() != directory {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unexpected staging entry type",
        ));
    }
    #[cfg(windows)]
    return windows::rename(&handle.file, &target);
    #[cfg(not(windows))]
    {
        let _handle = handle;
        if fs::symlink_metadata(&target).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(source, target)
    }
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
            return windows::delete(file);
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
        }
    }
    #[cfg(windows)]
    return windows::delete(file);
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

    fn delete_open(path: &Path) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(7)
            .custom_flags(0x0200_0000) // BACKUP_SEMANTICS
            .open(path)
    }

    #[test]
    fn pinned_directory_denies_delete_access_for_itself_and_its_parent() {
        let root = fixture_root();
        let directory = root.join("parent/staged");
        fs::create_dir_all(&directory).unwrap();
        let pinned = Pinned::directory(&directory).unwrap();
        for path in [&directory, &root.join("parent")] {
            assert_eq!(delete_open(path).unwrap_err().raw_os_error(), Some(32));
        }
        drop(pinned);
        for path in [&directory, &root.join("parent")] {
            assert!(delete_open(path).is_ok());
        }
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
