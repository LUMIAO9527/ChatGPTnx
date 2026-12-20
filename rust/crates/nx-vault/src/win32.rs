//! Direct Win32 calls for DPAPI, private DACLs, exclusive locks and CSPRNG.
//! No PowerShell or child process is involved.
use crate::error::{Error, Result};
use std::path::Path;

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU64, Ordering};

    const ENTROPY: &[u8] = b"ChatGPTnx credentials v1";
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 1;
    const TOKEN_QUERY: u32 = 8;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 4;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
    const GENERIC_READ_WRITE: u32 = 0xC000_0000;
    const OPEN_ALWAYS: u32 = 4;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 2;

    #[repr(C)]
    struct DataBlob {
        size: u32,
        data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            description: *const u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            description: *mut *mut u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            creation: u32,
            flags: u32,
            template: *mut c_void,
        ) -> *mut c_void;
        fn GetFileInformationByHandle(
            handle: *mut c_void,
            information: *mut ByHandleFileInformation,
        ) -> i32;
    }

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    struct ByHandleFileInformation {
        attributes: u32,
        creation: FileTime,
        access: FileTime,
        write: FileTime,
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn GetTokenInformation(
            token: *mut c_void,
            class: i32,
            info: *mut c_void,
            length: u32,
            returned: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *mut c_void, text: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl: *const u16,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            descriptor: *mut c_void,
            present: *mut i32,
            dacl: *mut *mut c_void,
            defaulted: *mut i32,
        ) -> i32;
        fn SetNamedSecurityInfoW(
            name: *mut u16,
            object_type: u32,
            security_info: u32,
            owner: *mut c_void,
            group: *mut c_void,
            dacl: *mut c_void,
            sacl: *mut c_void,
        ) -> u32;
    }

    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, length: u32, flags: u32)
            -> i32;
    }

    fn blob(data: &[u8]) -> Result<DataBlob> {
        let size = u32::try_from(data.len())
            .map_err(|_| Error::credential("Credential data is too large"))?;
        Ok(DataBlob {
            size,
            data: data.as_ptr().cast_mut(),
        })
    }

    fn dpapi(data: &[u8], decrypt: bool) -> Result<Vec<u8>> {
        let source = blob(data)?;
        let entropy = blob(ENTROPY)?;
        let mut output = DataBlob {
            size: 0,
            data: null_mut(),
        };
        // SAFETY: source and entropy point to live slices for the call; output
        // is a stack DataBlob initialized by CryptProtectData/CryptUnprotectData.
        let ok = unsafe {
            if decrypt {
                CryptUnprotectData(
                    &source,
                    null_mut(),
                    &entropy,
                    null_mut(),
                    null_mut(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptProtectData(
                    &source,
                    null(),
                    &entropy,
                    null_mut(),
                    null_mut(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            }
        };
        if ok == 0 {
            return Err(Error::credential(if decrypt {
                "Cannot decrypt credential for this Windows user"
            } else {
                "Cannot encrypt credential for this Windows user"
            }));
        }
        // SAFETY: DPAPI returned `size` bytes at `data` allocated with LocalAlloc.
        let bytes = unsafe {
            let result = if output.data.is_null() || output.size == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(output.data, output.size as usize).to_vec()
            };
            LocalFree(output.data.cast());
            result
        };
        Ok(bytes)
    }

    pub fn dpapi_protect(data: &[u8]) -> Result<Vec<u8>> {
        dpapi(data, false)
    }

    pub fn dpapi_unprotect(data: &[u8]) -> Result<Vec<u8>> {
        dpapi(data, true)
    }

    struct TokenHandle(*mut c_void);
    impl Drop for TokenHandle {
        fn drop(&mut self) {
            // SAFETY: this guard owns the handle opened by OpenProcessToken.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn current_sid() -> Result<String> {
        let mut token = null_mut();
        // SAFETY: GetCurrentProcess returns a pseudo-handle; token is local storage.
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if opened == 0 || token.is_null() {
            return Err(Error::credential("Cannot identify current Windows user"));
        }
        let guard = TokenHandle(token);
        let mut needed = 0u32;
        // SAFETY: null probe with zero length is the documented sizing call.
        unsafe {
            GetTokenInformation(guard.0, 1, null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return Err(Error::credential("Cannot identify current Windows user"));
        }
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
        // SAFETY: buffer is aligned and sized to `needed`; the API writes one token user.
        let ok = unsafe {
            GetTokenInformation(guard.0, 1, buffer.as_mut_ptr().cast(), needed, &mut needed)
        };
        if ok == 0 {
            return Err(Error::credential("Cannot identify current Windows user"));
        }
        // SAFETY: TOKEN_USER begins with one PSID pointer written by the API.
        let sid = unsafe { *(buffer.as_ptr().cast::<*mut c_void>()) };
        let mut text = null_mut();
        // SAFETY: sid is owned by the token buffer and out is local storage.
        let converted = unsafe { ConvertSidToStringSidW(sid, &mut text) };
        if converted == 0 || text.is_null() {
            return Err(Error::credential("Cannot identify current Windows user"));
        }
        let mut length = 0usize;
        // SAFETY: ConvertSidToStringSidW returns a NUL-terminated UTF-16 string.
        unsafe {
            while *text.add(length) != 0 {
                length += 1;
            }
            let result = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
            LocalFree(text.cast());
            Ok(result)
        }
    }

    pub fn secure_path(path: &Path) -> Result<()> {
        let sid = current_sid()?;
        let directory = path.is_dir();
        let inherit = if directory { "OICI" } else { "" };
        let sddl = format!("D:P(A;{inherit};FA;;;{sid})(A;{inherit};FA;;;SY)(A;{inherit};FA;;;BA)");
        let sddl_wide = wide(&sddl);
        let mut descriptor = null_mut();
        // SAFETY: sddl is NUL-terminated and descriptor is local storage.
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_wide.as_ptr(),
                1,
                &mut descriptor,
                null_mut(),
            )
        };
        if converted == 0 || descriptor.is_null() {
            return Err(Error::credential(
                "Cannot prepare private credential permissions",
            ));
        }
        let mut present = 0i32;
        let mut defaulted = 0i32;
        let mut dacl = null_mut();
        // SAFETY: descriptor is valid until the LocalFree below; outputs are locals.
        let read = unsafe {
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
        };
        if read == 0 {
            // SAFETY: descriptor is owned by this function.
            unsafe {
                LocalFree(descriptor);
            }
            return Err(Error::credential(
                "Cannot prepare private credential permissions",
            ));
        }
        let mut path_wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        path_wide.push(0);
        // SAFETY: path_wide is NUL-terminated; descriptor owns the DACL passed in.
        let status = unsafe {
            SetNamedSecurityInfoW(
                path_wide.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                dacl,
                null_mut(),
            )
        };
        // SAFETY: descriptor is owned by this function and freed once.
        unsafe {
            LocalFree(descriptor);
        }
        if status != 0 {
            return Err(Error::credential("Cannot restrict credential permissions"));
        }
        Ok(())
    }

    /// Exclusive, share-none handle used for the credential store and the
    /// continuation ledger. Closing the handle releases the lock.
    pub struct FileLock {
        handle: *mut c_void,
    }

    impl FileLock {
        pub fn acquire(path: &Path) -> Result<Self> {
            let mut wide_path: Vec<u16> = path.as_os_str().encode_wide().collect();
            wide_path.push(0);
            // SAFETY: wide_path is NUL-terminated; share mode 0 denies other
            // openers until this handle is closed.
            let handle = unsafe {
                CreateFileW(
                    wide_path.as_ptr(),
                    GENERIC_READ_WRITE,
                    0,
                    null_mut(),
                    OPEN_ALWAYS,
                    FILE_ATTRIBUTE_NORMAL,
                    null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err(Error::credential(
                    "Credential store is busy; retry after the current operation finishes",
                ));
            }
            Ok(Self { handle })
        }
    }

    impl Drop for FileLock {
        fn drop(&mut self) {
            // SAFETY: the lock owns exactly this handle for its whole lifetime.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    pub fn random_bytes(buffer: &mut [u8]) -> Result<()> {
        if buffer.is_empty() {
            return Ok(());
        }
        for chunk in buffer.chunks_mut(1 << 20) {
            let length = u32::try_from(chunk.len())
                .map_err(|_| Error::credential("Random request is too large"))?;
            // SAFETY: chunk is writable for `length` bytes; null algorithm with
            // the system preferred RNG flag is the documented usage.
            let status = unsafe {
                BCryptGenRandom(
                    null_mut(),
                    chunk.as_mut_ptr(),
                    length,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            if status != 0 {
                return Err(Error::credential("Cannot generate random bytes"));
            }
        }
        Ok(())
    }

    pub fn hard_link_count(path: &Path) -> Result<u32> {
        let mut wide_path: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide_path.push(0);
        // SAFETY: wide_path is NUL-terminated; read attributes only with full sharing.
        let handle =
            unsafe { CreateFileW(wide_path.as_ptr(), 0x80, 7, null_mut(), 3, 0x80, null_mut()) };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        // SAFETY: fully zeroed POD structure matching BY_HANDLE_FILE_INFORMATION.
        let mut information: ByHandleFileInformation = unsafe { std::mem::zeroed() };
        // SAFETY: handle is live and information points to writable storage.
        let ok = unsafe { GetFileInformationByHandle(handle, &mut information) };
        // SAFETY: this function owns the handle.
        unsafe {
            CloseHandle(handle);
        }
        if ok == 0 {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        Ok(information.links)
    }

    static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);

    pub fn fallback_seed(buffer: &mut [u8]) {
        let mut seed = [0u8; 32];
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let counter = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
        seed[..16].copy_from_slice(&now.to_le_bytes());
        seed[16..20].copy_from_slice(&std::process::id().to_le_bytes());
        seed[20..28].copy_from_slice(&counter.to_le_bytes());
        let mut offset = 0;
        let mut block = 0u64;
        while offset < buffer.len() {
            let mut hasher = crate::sha256::Sha256::new();
            hasher.update(&seed);
            hasher.update(&block.to_le_bytes());
            let digest = hasher.finalize();
            let take = (buffer.len() - offset).min(digest.len());
            buffer[offset..offset + take].copy_from_slice(&digest[..take]);
            offset += take;
            block += 1;
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub fn dpapi_protect(_data: &[u8]) -> Result<Vec<u8>> {
        Err(Error::Unsupported(
            "Windows credential protection is required",
        ))
    }

    pub fn dpapi_unprotect(_data: &[u8]) -> Result<Vec<u8>> {
        Err(Error::Unsupported(
            "Windows credential protection is required",
        ))
    }

    pub fn secure_path(_path: &Path) -> Result<()> {
        Ok(())
    }

    pub struct FileLock;
    impl FileLock {
        pub fn acquire(_path: &Path) -> Result<Self> {
            Ok(Self)
        }
    }

    pub fn random_bytes(buffer: &mut [u8]) -> Result<()> {
        fallback_seed(buffer);
        Ok(())
    }

    pub fn hard_link_count(_path: &Path) -> Result<u32> {
        Ok(1)
    }

    static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);

    pub fn fallback_seed(buffer: &mut [u8]) {
        let mut seed = [0u8; 32];
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let counter = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
        seed[..16].copy_from_slice(&now.to_le_bytes());
        seed[16..20].copy_from_slice(&std::process::id().to_le_bytes());
        seed[20..28].copy_from_slice(&counter.to_le_bytes());
        let mut offset = 0;
        let mut block = 0u64;
        while offset < buffer.len() {
            let mut hasher = crate::sha256::Sha256::new();
            hasher.update(&seed);
            hasher.update(&block.to_le_bytes());
            let digest = hasher.finalize();
            let take = (buffer.len() - offset).min(digest.len());
            buffer[offset..offset + take].copy_from_slice(&digest[..take]);
            offset += take;
            block += 1;
        }
    }
}

pub use platform::*;

pub fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    if random_bytes(&mut buffer).is_err() {
        fallback_seed(&mut buffer);
    }
    crate::sha256::hex(&buffer)
}
