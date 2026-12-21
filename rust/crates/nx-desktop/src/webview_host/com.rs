//! Minimal WebView2 COM ABI. Slots and IIDs follow Microsoft.Web.WebView2
//! 1.0.3856.49 WebView2.h. All interfaces and callbacks stay on the UI STA.
use super::WebViewError;
use std::{cell::Cell, ffi::c_void, marker::PhantomData, ptr::null_mut, rc::Rc};
pub(super) type Ptr = *mut c_void;
pub(super) type Result<T> = std::result::Result<T, WebViewError>;
pub(super) fn error(detail: &str) -> WebViewError {
    WebViewError::new("webview2_host", detail)
}
pub(super) fn check(hr: i32) -> Result<()> {
    if hr < 0 {
        Err(error(&format!("WebView2 HRESULT {hr:#010x}")))
    } else {
        Ok(())
    }
}
pub(super) fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}
#[link(name = "ole32")]
extern "system" {
    fn CoTaskMemFree(p: Ptr);
    fn CoInitializeEx(p: Ptr, mode: u32) -> i32;
    fn CoUninitialize();
}
pub(super) struct Apartment(PhantomData<Rc<()>>);
impl Apartment {
    pub fn new() -> Result<Self> {
        // SAFETY: balanced by Drop on this same thread.
        check(unsafe { CoInitializeEx(null_mut(), 2) })?;
        Ok(Self(PhantomData))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

// SAFETY: callers supply a live interface, its exact vtable slot and ABI
// from the SDK. No interface is cast to a newer version without QI.
macro_rules! invoke{
 ($p:expr,$index:expr,$ret:ty $(,$ty:ty => $arg:expr)* $(,)?)=>{{
 let object:Ptr=$p;
 let f:unsafe extern "system" fn(Ptr,$($ty),*)->$ret=unsafe{std::mem::transmute(*(*(object as *const *const Ptr)).add($index))};
 unsafe{f(object,$($arg),*)}
 }}
}
pub(super) use invoke;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub(super) struct Guid(u32, u16, u16, [u8; 8]);
pub(super) const fn iid(n: u128) -> Guid {
    Guid(
        (n >> 96) as u32,
        (n >> 80) as u16,
        (n >> 64) as u16,
        (n as u64).to_be_bytes(),
    )
}

pub(super) struct Com(pub Ptr);
impl Com {
    pub fn owned(p: Ptr) -> Result<Self> {
        if p.is_null() {
            Err(error("Null COM interface"))
        } else {
            Ok(Self(p))
        }
    }
    pub fn retain(p: Ptr) -> Result<Self> {
        let v = Self::owned(p)?;
        invoke!(p, 1, u32);
        Ok(v)
    }
    pub fn query(&self, id: Guid) -> Result<Self> {
        let mut p = null_mut();
        check(invoke!(self.0,0,i32,*const Guid=>&id,*mut Ptr=>&mut p))?;
        Self::owned(p)
    }
    pub fn object(&self, slot: usize) -> Result<Self> {
        object(self.0, slot)
    }
    pub fn flag(&self, slot: usize, v: i32) -> Result<()> {
        set(self.0, slot, v)
    }
    pub fn listen(
        &self,
        slot: usize,
        id: u128,
        action: impl Fn(Ptr) -> Result<()> + 'static,
    ) -> Result<()> {
        let cb = Handler::event(id, action);
        let mut token = 0i64;
        check(invoke!(self.0,slot,i32,Ptr=>cb.0,*mut i64=>&mut token))
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        invoke!(self.0, 2, u32);
    }
}
pub(super) fn set(p: Ptr, slot: usize, v: i32) -> Result<()> {
    check(invoke!(p,slot,i32,i32=>v))
}
pub(super) fn object(p: Ptr, slot: usize) -> Result<Com> {
    let mut out = null_mut();
    check(invoke!(p,slot,i32,*mut Ptr=>&mut out))?;
    Com::owned(out)
}
pub(super) fn string(p: Ptr, slot: usize) -> Result<String> {
    let mut buf: *mut u16 = null_mut();
    check(invoke!(p,slot,i32,*mut *mut u16=>&mut buf))?;
    if buf.is_null() {
        return Err(error("Empty COM string"));
    }
    // SAFETY: successful LPWSTR getters return a terminated CoTaskMem allocation.
    unsafe {
        let mut n = 0;
        while *buf.add(n) != 0 {
            n += 1
        }
        let value = String::from_utf16(std::slice::from_raw_parts(buf, n));
        CoTaskMemFree(buf.cast());
        value.map_err(|_| error("Invalid UTF-16"))
    }
}
#[repr(C)]
struct Vtable<T> {
    query: extern "system" fn(*mut Handler, *const Guid, *mut Ptr) -> i32,
    add: extern "system" fn(*mut Handler) -> u32,
    release: extern "system" fn(*mut Handler) -> u32,
    invoke: T,
}
#[repr(C)]
pub(super) struct Handler {
    table: *const c_void,
    refs: Cell<u32>,
    id: Guid,
    callback: Box<dyn Fn(i32, Ptr) -> Result<()>>,
}
impl Handler {
    extern "system" fn query(this: *mut Handler, id: *const Guid, out: *mut Ptr) -> i32 {
        if id.is_null() || out.is_null() {
            return 0x80004003u32 as i32;
        }
        unsafe {
            *out = null_mut();
            if *id != iid(0x00000000_0000_0000_c000_000000000046) && *id != (*this).id {
                return 0x80004002u32 as i32;
            }
            *out = this.cast();
            Self::add(this);
            0
        }
    }
    extern "system" fn add(this: *mut Handler) -> u32 {
        let refs = unsafe { &(*this).refs };
        let n = refs.get() + 1;
        refs.set(n);
        n
    }
    extern "system" fn release(this: *mut Handler) -> u32 {
        let refs = unsafe { &(*this).refs };
        let n = refs.get() - 1;
        refs.set(n);
        if n == 0 {
            unsafe { drop(Box::from_raw(this)) }
        }
        n
    }
    extern "system" fn complete(this: *mut Handler, hr: i32, p: Ptr) -> i32 {
        let cb = unsafe { &(*this).callback };
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(hr, p))) {
            Ok(Ok(())) => 0,
            _ => 0x80004005u32 as i32,
        }
    }
    extern "system" fn handle(this: *mut Handler, _sender: Ptr, args: Ptr) -> i32 {
        if args.is_null() {
            return 0x80004003u32 as i32;
        }
        Self::complete(this, 0, args)
    }
    pub fn completion(id: u128, cb: impl Fn(i32, Ptr) -> Result<()> + 'static) -> Com {
        static TABLE: Vtable<extern "system" fn(*mut Handler, i32, Ptr) -> i32> = Vtable {
            query: Handler::query,
            add: Handler::add,
            release: Handler::release,
            invoke: Handler::complete,
        };
        Self::make((&TABLE as *const Vtable<_>).cast(), id, cb)
    }
    fn event(id: u128, cb: impl Fn(Ptr) -> Result<()> + 'static) -> Com {
        static TABLE: Vtable<extern "system" fn(*mut Handler, Ptr, Ptr) -> i32> = Vtable {
            query: Handler::query,
            add: Handler::add,
            release: Handler::release,
            invoke: Handler::handle,
        };
        Self::make((&TABLE as *const Vtable<_>).cast(), id, move |_, p| cb(p))
    }
    fn make(table: *const c_void, id: u128, cb: impl Fn(i32, Ptr) -> Result<()> + 'static) -> Com {
        Com(Box::into_raw(Box::new(Self {
            table,
            refs: Cell::new(1),
            id: iid(id),
            callback: Box::new(cb),
        }))
        .cast())
    }
}
