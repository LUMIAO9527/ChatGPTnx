use super::PortError;
use std::{
    ffi::{c_void, OsString},
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    ptr::null_mut,
};
#[repr(C)]
struct Dialog {
    size: u32,
    owner: *mut c_void,
    instance: usize,
    filter: *const u16,
    custom: usize,
    max_custom: u32,
    index: u32,
    file: *mut u16,
    max_file: u32,
    title: usize,
    max_title: u32,
    dir: usize,
    caption: usize,
    flags: u32,
    offset: u16,
    ext: u16,
    default_ext: *const u16,
    data: usize,
    hook: usize,
    template: usize,
    reserved: usize,
    reserved_dw: u32,
    flags_ex: u32,
}
#[repr(C)]
struct Browse {
    owner: *mut c_void,
    root: usize,
    display: *mut u16,
    title: usize,
    flags: u32,
    callback: usize,
    param: usize,
    image: i32,
}
#[link(name = "comdlg32")]
extern "system" {
    fn GetOpenFileNameW(d: *mut Dialog) -> i32;
    fn GetSaveFileNameW(d: *mut Dialog) -> i32;
    fn CommDlgExtendedError() -> u32;
}
#[link(name = "shell32")]
extern "system" {
    fn SHBrowseForFolderW(b: *mut Browse) -> *mut c_void;
    fn SHGetPathFromIDListW(id: *mut c_void, path: *mut u16) -> i32;
}
#[link(name = "ole32")]
extern "system" {
    fn CoTaskMemFree(p: *mut c_void);
}
pub fn choose(kind: &str, name: &str) -> Result<Vec<PathBuf>, PortError> {
    let mut buf = vec![0u16; 65535];
    let path = |s: &[u16]| PathBuf::from(OsString::from_wide(s));
    if kind == "folder" {
        let mut b = Browse {
            owner: null_mut(),
            root: 0,
            display: buf.as_mut_ptr(),
            title: 0,
            flags: 0x51,
            callback: 0,
            param: 0,
            image: 0,
        };
        // The shell owns the modal loop. The returned item ID is caller-owned.
        unsafe {
            let id = SHBrowseForFolderW(&mut b);
            if id.is_null() {
                return Ok(vec![]);
            }
            let valid = SHGetPathFromIDListW(id, buf.as_mut_ptr());
            CoTaskMemFree(id);
            if valid == 0 {
                return Err(PortError::Unavailable);
            }
        }
        return Ok(vec![path(
            buf.split(|c| *c == 0).next().unwrap_or_default(),
        )]);
    }
    let save = !name.is_empty();
    let ext = match kind {
        "login" => "txt",
        "backup" => "nxbackup",
        _ => "json",
    };
    let filter: Vec<_> = format!("{ext}\0*.{ext}\0\0").encode_utf16().collect();
    let extension: Vec<_> = format!("{ext}\0").encode_utf16().collect();
    for (slot, c) in buf.iter_mut().take(255).zip(name.encode_utf16()) {
        *slot = c
    }
    // OPENFILENAMEW contains only integers and nullable raw pointers.
    let mut dlg: Dialog = unsafe { std::mem::zeroed() };
    dlg.size = std::mem::size_of::<Dialog>() as u32;
    dlg.filter = filter.as_ptr();
    dlg.file = buf.as_mut_ptr();
    dlg.max_file = buf.len() as u32;
    dlg.default_ext = extension.as_ptr();
    dlg.flags = 0x8080c
        | if save {
            2
        } else {
            0x1000 | if kind == "bulk" { 0x200 } else { 0 }
        };
    let selected = unsafe {
        if save {
            GetSaveFileNameW(&mut dlg)
        } else {
            GetOpenFileNameW(&mut dlg)
        }
    };
    if selected == 0 {
        return if unsafe { CommDlgExtendedError() } == 0 {
            Ok(vec![])
        } else {
            Err(PortError::Unavailable)
        };
    }
    let mut parts = buf
        .split(|c| *c == 0)
        .take_while(|s| !s.is_empty())
        .map(path);
    let base = parts.next().ok_or(PortError::Unavailable)?;
    let children: Vec<_> = parts.map(|n| base.join(n)).collect();
    Ok(if children.is_empty() {
        vec![base]
    } else {
        children
    })
}
