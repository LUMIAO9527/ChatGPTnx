//! ABI 2 combines WGC dequeue, D3D11 conversion and MFT output in one call.
use super::*;
use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::Path, rc::Rc};
type Handle = *mut c_void;
#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryExW(path: *const u16, file: Handle, flags: u32) -> Handle;
    fn FreeLibrary(module: Handle) -> i32;
    fn GetProcAddress(module: Handle, name: *const u8) -> Handle;
}
type Query = unsafe extern "C" fn() -> i32;
type Open = unsafe extern "C" fn(isize) -> Handle;
type Close = unsafe extern "C" fn(Handle);
type Init = unsafe extern "C" fn(Handle, i32, i32, *mut i32, *mut i32) -> Handle;
type Read = unsafe extern "C" fn(Handle, Handle, *mut u8, i32, i32, *mut i64, i32, *mut i32) -> i32;
type Fence = unsafe extern "C" fn(Handle, i64) -> i32;
type Ticks = unsafe extern "C" fn(Handle) -> i64;

pub struct Backend {
    capability: Query,
    open: Open,
    close: Close,
    init: Init,
    finish: Close,
    read: Read,
    fence: Option<Fence>,
    ticks: Ticks,
}
fn export(module: Handle, name: &[u8]) -> Option<Handle> {
    debug_assert!(name.last() == Some(&0));
    // SAFETY: caller supplies a resident module and a NUL-terminated export name.
    let ptr = unsafe { GetProcAddress(module, name.as_ptr()) };
    (!ptr.is_null()).then_some(ptr)
}
impl Backend {
    /// Load once per sidecar. Keep the module resident for asynchronous MFT callbacks.
    /// # Safety
    /// The absolute path must identify the trusted x64 nx_capture build with ABI 2.
    pub unsafe fn load(path: &Path) -> io::Result<Rc<Self>> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if !path.is_absolute() || wide.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        wide.push(0);
        // SAFETY: terminated trusted path, reserved argument null, System32 dependencies only.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0x800) };
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        struct Loading(Handle);
        impl Drop for Loading {
            fn drop(&mut self) {
                // SAFETY: this guard owns one load reference until all exports resolve.
                unsafe {
                    FreeLibrary(self.0);
                }
            }
        }
        let guard = Loading(module);
        macro_rules! symbol {
            ($name:literal,$ty:ty) => {{
                let ptr = export(module, concat!($name, "\0").as_bytes())
                    .ok_or_else(io::Error::last_os_error)?;
                // SAFETY: each export type matches the trusted helper's x64 C ABI.
                unsafe { std::mem::transmute::<Handle, $ty>(ptr) }
            }};
        }
        macro_rules! extension {
            ($name:literal,$ty:ty) => {{
                export(module, concat!($name, "\0").as_bytes())
                    // SAFETY: each optional export type matches the trusted helper's x64 C ABI.
                    .map(|ptr| unsafe { std::mem::transmute::<Handle, $ty>(ptr) })
            }};
        }
        let version = symbol!("abi_version", Query);
        // SAFETY: no arguments, module remains loaded.
        if unsafe { version() } != 2 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let api = Rc::new(Self {
            capability: symbol!("capability", Query),
            open: symbol!("open", Open),
            close: symbol!("close", Close),
            init: symbol!("h264_open", Init),
            finish: symbol!("h264_close", Close),
            read: symbol!("h264_read_wss", Read),
            fence: extension!("capture_set_fence", Fence),
            ticks: symbol!("h264_last_ticks", Ticks),
        });
        std::mem::forget(guard);
        Ok(api)
    }
    pub fn supported(&self) -> bool {
        // SAFETY: capability owns its own WinRT initialization and accepts no pointers.
        unsafe { (self.capability)() != 0 }
    }
    pub fn open(
        self: &Rc<Self>,
        id: WindowId,
        epoch: u64,
        rev: u64,
        size: (i32, i32),
    ) -> io::Result<WgcSource> {
        let check = || -> io::Result<()> {
            if !Desktop.enumerate()?.iter().any(|w| w.id == id) {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok(())
        };
        check()?;
        let source = self.start(id.hwnd, epoch, rev, size)?;
        check()?;
        Ok(source)
    }
    fn start(
        self: &Rc<Self>,
        hwnd: isize,
        epoch: u64,
        rev: u64,
        (w, h): (i32, i32),
    ) -> io::Result<WgcSource> {
        if hwnd == 0
            || epoch == 0
            || rev == 0
            || ![w, h]
                .into_iter()
                .all(|n| (16..=4096).contains(&n) && n % 2 == 0)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if !self.supported() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        // SAFETY: User32 validates HWND. Rc confines both native objects to this thread.
        let capture = unsafe { (self.open)(hwnd) };
        if capture.is_null() {
            return Err(io::Error::other("WGC/D3D11 unavailable"));
        }
        let mut rect = [0; 4];
        let mut hr = 0;
        // SAFETY: live capture, bounded even dimensions, writable RECT and HRESULT.
        let codec = unsafe { (self.init)(capture, w, h, rect.as_mut_ptr(), &mut hr) };
        if codec.is_null() {
            // SAFETY: no codec escaped, this thread owns the capture.
            unsafe { (self.close)(capture) }
            return Err(io::Error::other(format!("MFT unavailable ({hr:#x})")));
        }
        Ok(WgcSource(Rc::new(Session {
            api: self.clone(),
            capture,
            codec,
            epoch,
            rev,
            rect,
        })))
    }
}
struct Session {
    api: Rc<Backend>,
    capture: Handle,
    codec: Handle,
    epoch: u64,
    rev: u64,
    rect: [i32; 4],
}
impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: last owner on the creating thread, release codec before device.
        unsafe {
            (self.api.finish)(self.codec);
            (self.api.close)(self.capture)
        }
    }
}
pub struct WgcSource(Rc<Session>);
impl WgcSource {
    /// Request a fresh surface from a sparse source without repeating stale pixels.
    pub fn refresh(&mut self) -> io::Result<()> {
        let fence = self.0.api.fence.ok_or(io::ErrorKind::Unsupported)?;
        let ticks = (monotonic_qpc_us() * 10) as i64;
        // SAFETY: capture is live and thread-local. ABI expects QPC in 100 ns units.
        if unsafe { fence(self.0.capture, ticks) } != 0 {
            return Err(io::Error::other("WGC refresh failed"));
        }
        Ok(())
    }
    pub fn content_rect(&self) -> [i32; 4] {
        self.0.rect
    }
}
/// A single-use read ticket. The native helper retains all GPU resources.
pub struct D3d11Surface(Rc<Session>, u64);
pub struct MftEncoder;
impl CaptureSource for WgcSource {
    type Surface = D3d11Surface;
    fn capture(&mut self, target_rev: u64, seq: u64) -> io::Result<D3d11Surface> {
        if self.0.rev != target_rev {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(D3d11Surface(self.0.clone(), seq))
    }
}
fn independent(bytes: &[u8]) -> bool {
    let mut seen = 0;
    for n in bytes.windows(4).filter(|w| w[..3] == [0, 0, 1]) {
        match n[3] & 31 {
            7 => seen |= 1,
            8 => seen |= 2,
            5 => return seen == 3,
            _ => {}
        }
    }
    false
}
impl VideoEncoder<D3d11Surface> for MftEncoder {
    fn encode(
        &mut self,
        D3d11Surface(s, seq): D3d11Surface,
        proof: Proof,
        _sample_us: u64,
        force_idr: bool,
    ) -> io::Result<Frame> {
        if (s.epoch, s.rev, seq) != (proof.session_epoch, proof.target_rev, proof.seq) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut payload = vec![0; nx_proto::MAX_FRAME];
        let (mut elapsed, mut idle) = (0, 0);
        // SAFETY: matching live handles, exclusive synchronous output buffers, no repeat.
        let n = unsafe {
            (s.api.read)(
                s.capture,
                s.codec,
                payload.as_mut_ptr(),
                payload.len() as i32,
                force_idr.into(),
                &mut elapsed,
                0,
                &mut idle,
            )
        };
        if n == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if n < 0 || n as usize > payload.len() {
            return Err(io::Error::other(format!("capture/encode failed ({n:#x})")));
        }
        payload.truncate(n as usize);
        // SAFETY: codec still held by the ticket. WGC SystemRelativeTime uses 100 ns.
        let ticks = unsafe { (s.api.ticks)(s.codec) };
        if ticks <= 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Frame {
            proof,
            sample_qpc_us: ticks as u64 / 10,
            config_rev: 1,
            is_keyframe: independent(&payload),
            payload,
        })
    }
}
#[test]
fn optional_abi_extension_absent_is_none() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Handle;
    }
    let name: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
    // SAFETY: static NUL-terminated UTF-16 name and kernel32 is always loaded.
    let module = unsafe { GetModuleHandleW(name.as_ptr()) };
    assert!(!module.is_null());
    assert!(export(module, b"capture_set_fence\0").is_none());
    assert!(export(module, b"GetTickCount\0").is_some());
}

#[test]
fn annex_b_requires_parameter_sets_and_idr() {
    assert!(!independent(&[0, 0, 1, 0x65]));
    assert!(independent(&[
        0, 0, 0, 1, 0x67, 0, 0, 1, 0x68, 0, 0, 1, 0x65
    ]));
}

#[test]
fn probe() {
    #[link(name = "user32")]
    extern "system" {
        fn CreateWindowExW(
            ex: u32,
            class: *const u16,
            name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            parent: isize,
            menu: isize,
            instance: isize,
            param: Handle,
        ) -> isize;
        fn DestroyWindow(hwnd: isize) -> i32;
    }
    let Some(path) = std::env::var_os("NX_CAPTURE_DLL") else {
        eprintln!("NX_CAPTURE_DLL unset, skipping native probe");
        return;
    };
    // SAFETY: test operator supplies the trusted local build via NX_CAPTURE_DLL.
    let api = unsafe { Backend::load(Path::new(&path)) }.expect("invalid helper build");
    eprintln!("WGC supported: {}", api.supported());
    let class: Vec<_> = "STATIC\0".encode_utf16().collect();
    // SAFETY: built-in class, no parent, off-screen non-activating tool window owned by the test thread.
    let hwnd = unsafe {
        CreateWindowExW(
            0x08000080,
            class.as_ptr(),
            std::ptr::null(),
            0x90000000,
            -30000,
            -30000,
            320,
            240,
            0,
            0,
            0,
            std::ptr::null_mut(),
        )
    };
    if hwnd == 0 {
        eprintln!("no desktop: {}", io::Error::last_os_error());
        return;
    }
    match api.start(hwnd, 1, 1, (640, 480)) {
        Ok(mut source) => {
            eprintln!("WGC/D3D11 and H.264 hardware MFT opened");
            let proof = Proof {
                session_epoch: 1,
                target_rev: 1,
                seq: 1,
            };
            for _ in 0..20 {
                let ticket = source.capture(1, 1).unwrap();
                match MftEncoder.encode(ticket, proof, 0, true) {
                    Ok(f) => {
                        eprintln!(
                            "encoded {} bytes, independent={}",
                            f.payload.len(),
                            f.is_keyframe
                        );
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10))
                    }
                    Err(e) => {
                        eprintln!("encode unavailable: {e}");
                        break;
                    }
                }
            }
        }
        Err(e) => eprintln!("off-screen window probe unavailable: {e}"),
    }
    // SAFETY: native session dropped, window belongs to this thread.
    assert_ne!(unsafe { DestroyWindow(hwnd) }, 0);
}
