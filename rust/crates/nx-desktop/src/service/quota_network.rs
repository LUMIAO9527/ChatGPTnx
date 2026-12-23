//! Windows network notifications are consumed on the desktop thread. The OS
//! callback can run concurrently and only sets a flag.
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

type Handle = *mut c_void;
type Callback = extern "system" fn(Handle, Handle, u32);
type Connectivity = unsafe extern "system" fn(*mut ConnectivityHint) -> u32;
type FarProc = Option<unsafe extern "system" fn() -> isize>;

#[repr(C)]
#[derive(Default)]
struct ConnectivityHint {
    level: u32,
    cost: u32,
    approaching_limit: u8,
    over_limit: u8,
    roaming: u8,
}

#[link(name = "iphlpapi")]
extern "system" {
    fn NotifyIpInterfaceChange(
        family: u16,
        callback: Callback,
        context: Handle,
        initial: u8,
        out: *mut Handle,
    ) -> u32;
    fn NotifyRouteChange2(
        family: u16,
        callback: Callback,
        context: Handle,
        initial: u8,
        out: *mut Handle,
    ) -> u32;
    fn CancelMibChangeNotify2(handle: Handle) -> u32;
    fn GetBestInterface(destination: u32, index: *mut u32) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(module: *const u16) -> Handle;
    fn GetProcAddress(module: Handle, function: *const std::os::raw::c_char) -> FarProc;
}

static CHANGED: AtomicBool = AtomicBool::new(false);

extern "system" fn changed(_: Handle, _: Handle, _: u32) {
    CHANGED.store(true, Ordering::Release);
}

pub(crate) fn take_network_change() -> bool {
    CHANGED.swap(false, Ordering::AcqRel)
}

pub(crate) struct NetworkChanges([Handle; 2]);

impl NetworkChanges {
    pub(crate) fn register() -> Self {
        let mut handles = [null_mut(); 2];
        // SAFETY: both callbacks use process-lifetime state and ignore the row pointer.
        unsafe {
            NotifyIpInterfaceChange(0, changed, null_mut(), 0, &mut handles[0]);
            NotifyRouteChange2(0, changed, null_mut(), 0, &mut handles[1]);
        }
        Self(handles)
    }
}

impl Drop for NetworkChanges {
    fn drop(&mut self) {
        for &handle in &self.0 {
            if !handle.is_null() {
                // SAFETY: this owner unregisters on the desktop thread, outside the callback.
                unsafe {
                    CancelMibChangeNotify2(handle);
                }
            }
        }
    }
}

pub(crate) fn quota_network_online() -> bool {
    static API: OnceLock<Option<Connectivity>> = OnceLock::new();
    let api = API.get_or_init(|| {
        let module: Vec<u16> = "iphlpapi.dll".encode_utf16().chain([0]).collect();
        // SAFETY: IP Helper is already linked; the resolved export has the declared ABI.
        unsafe {
            let module = GetModuleHandleW(module.as_ptr());
            if module.is_null() {
                return None;
            }
            GetProcAddress(module, c"GetNetworkConnectivityHint".as_ptr()).map(|proc| {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, Connectivity>(proc)
            })
        }
    });
    if let Some(api) = api {
        let mut hint = ConnectivityHint::default();
        if unsafe { api(&mut hint) } == 0 {
            return matches!(hint.level, 3 | 4);
        }
    }
    // Older Windows builds lack the connectivity hint. This only consults the routing table.
    unsafe { GetBestInterface(u32::from_ne_bytes([1, 1, 1, 1]), &mut 0) == 0 }
}
