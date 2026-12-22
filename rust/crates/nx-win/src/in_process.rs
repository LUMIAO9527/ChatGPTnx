//! In-process Windows Graphics Capture. All COM objects stay on their creating thread.

use crate::{CaptureSource, Desktop, WindowId};
use std::{
    ffi::c_void,
    io,
    ptr::{null, null_mut, NonNull},
};

type Raw = *mut c_void;
type Hr = i32;

#[derive(Clone, Copy)]
#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const fn guid(value: u128) -> Guid {
    Guid(
        (value >> 96) as u32,
        (value >> 80) as u16,
        (value >> 64) as u16,
        (value as u64).to_be_bytes(),
    )
}

// The caller must select the slot and function signature for the exact ABI interface.
macro_rules! com {
    ($object:expr, $slot:expr, ($($ty:ty),*) -> $out:ty $(, $arg:expr)*) => {{
        let object: Raw = $object;
        let table = *object.cast::<*const Raw>();
        let method: unsafe extern "system" fn(Raw, $($ty),*) -> $out =
            std::mem::transmute(*table.add($slot));
        method(object, $($arg),*)
    }};
}

struct Com(NonNull<c_void>);
impl Com {
    fn take(pointer: Raw) -> io::Result<Self> {
        NonNull::new(pointer)
            .map(Self)
            .ok_or_else(|| io::Error::other("missing COM result"))
    }
    fn raw(&self) -> Raw {
        self.0.as_ptr()
    }
    fn query(&self, iid: Guid) -> io::Result<Self> {
        let mut result = null_mut();
        // SAFETY: IUnknown::QueryInterface occupies slot zero on every COM interface.
        let status =
            unsafe { com!(self.raw(), 0, (*const Guid, *mut Raw) -> Hr, &iid, &mut result) };
        check(status, "QueryInterface")?;
        Self::take(result)
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: each Com owns exactly one reference to a live interface.
        unsafe { com!(self.raw(), 2, () -> u32) };
    }
}

fn check(status: Hr, operation: &str) -> io::Result<()> {
    if status < 0 {
        Err(io::Error::other(format!(
            "{operation} failed (0x{:08x})",
            status as u32
        )))
    } else {
        Ok(())
    }
}

struct Closable(Com);
impl Drop for Closable {
    fn drop(&mut self) {
        if let Ok(interface) = self.0.query(guid(0x30d5a8297fa440269383dcd78f629d4a)) {
            // SAFETY: slot six is IClosable::Close on the queried interface.
            unsafe { com!(interface.raw(), 6, () -> Hr) };
        }
    }
}

struct Apartment;
impl Apartment {
    fn open() -> io::Result<Self> {
        // SAFETY: initializing this thread as an MTA has no pointer arguments.
        check(unsafe { RoInitialize(1) }, "RoInitialize")?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: balances one successful RoInitialize on this same thread.
        unsafe { RoUninitialize() };
    }
}

#[link(name = "runtimeobject")]
unsafe extern "system" {
    fn RoInitialize(kind: u32) -> Hr;
    fn RoUninitialize();
    fn RoGetActivationFactory(class: Raw, iid: *const Guid, result: *mut Raw) -> Hr;
    fn WindowsCreateString(data: *const u16, len: u32, result: *mut Raw) -> Hr;
    fn WindowsDeleteString(string: Raw) -> Hr;
}

#[link(name = "d3d11")]
unsafe extern "system" {
    fn D3D11CreateDevice(
        adapter: Raw,
        driver: u32,
        software: Raw,
        flags: u32,
        levels: *const u32,
        count: u32,
        sdk: u32,
        device: *mut Raw,
        level: *mut u32,
        context: *mut Raw,
    ) -> Hr;
    fn CreateDirect3D11DeviceFromDXGIDevice(device: Raw, inspectable: *mut Raw) -> Hr;
}

fn factory(class: &str, iid: Guid) -> io::Result<Com> {
    let class: Vec<u16> = class.encode_utf16().collect();
    let mut name = null_mut();
    let mut result = null_mut();
    // SAFETY: the input UTF-16 buffer covers len code units, name is owned after
    // success and is always deleted before returning, and result has pointer storage.
    unsafe {
        check(
            WindowsCreateString(class.as_ptr(), class.len() as u32, &mut name),
            "WindowsCreateString",
        )?;
        let status = RoGetActivationFactory(name, &iid, &mut result);
        WindowsDeleteString(name);
        check(status, "RoGetActivationFactory")?;
    }
    Com::take(result)
}

fn device() -> io::Result<(Com, Com)> {
    let (mut device, mut context) = (null_mut(), null_mut());
    // SAFETY: default adapter and feature level list, two writable COM out pointers.
    check(
        unsafe {
            D3D11CreateDevice(
                null_mut(),
                1,
                null_mut(),
                0x20,
                null(),
                0,
                7,
                &mut device,
                null_mut(),
                &mut context,
            )
        },
        "D3D11CreateDevice (hardware)",
    )?;
    Ok((Com::take(device)?, Com::take(context)?))
}

fn pool_factory() -> io::Result<Com> {
    factory(
        "Windows.Graphics.Capture.Direct3D11CaptureFramePool",
        guid(0x589b103f6bbc5df5a99102e28b3b66d5),
    )
}

fn item_factory() -> io::Result<Com> {
    factory(
        "Windows.Graphics.Capture.GraphicsCaptureItem",
        guid(0x3628e81b3cac4c60b7f423ce0e0c3356),
    )
}

pub fn probe() -> io::Result<()> {
    let _apartment = Apartment::open()?;
    let _device = device()?;
    let _factory = pool_factory()?;
    let _item = item_factory()?;
    MftEncoder::probe()
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(C)]
struct Size {
    width: i32,
    height: i32,
}

#[repr(C)]
#[derive(Default, PartialEq, Eq)]
struct TextureDesc {
    width: u32,
    height: u32,
    mips: u32,
    array_size: u32,
    format: u32,
    sample_count: u32,
    sample_quality: u32,
    usage: u32,
    bind: u32,
    cpu_access: u32,
    misc: u32,
}
#[repr(C)]
struct Mapped {
    data: Raw,
    row_pitch: u32,
    depth_pitch: u32,
}

pub struct Surface {
    pub width: usize,
    pub height: usize,
    pub sample_us: u64,
    pub bgra: Vec<u8>,
}

// Sample at pixel centres. Nearest-neighbour scaling drops strokes on
// desktop text, in particular when reducing a HiDPI window by about 2x.
fn scaled_pixels(surface: &Surface, width: usize, height: usize) -> Vec<u8> {
    if (width, height) == (surface.width, surface.height) {
        return surface.bgra.clone();
    }
    let axis = |i: usize, source: usize, destination: usize| {
        let pos = ((2 * i + 1) * source * 128 / destination).saturating_sub(128);
        let index = (pos >> 8).min(source - 1);
        (index, (index + 1).min(source - 1), (pos & 255) as u32)
    };
    let columns = (0..width)
        .map(|x| axis(x, surface.width, width))
        .collect::<Vec<_>>();
    let mut pixels = vec![255; width * height * 4];
    for y in 0..height {
        let (top, bottom, fy) = axis(y, surface.height, height);
        let row = |j: usize| &surface.bgra[j * surface.width * 4..(j + 1) * surface.width * 4];
        let (upper, lower) = (row(top), row(bottom));
        for (x, &(left, right, fx)) in columns.iter().enumerate() {
            for ch in 0..3 {
                let sample = |r: &[u8]| {
                    u32::from(r[left * 4 + ch]) * (256 - fx) + u32::from(r[right * 4 + ch]) * fx
                };
                pixels[(y * width + x) * 4 + ch] =
                    ((sample(upper) * (256 - fy) + sample(lower) * fy + 32768) >> 16) as u8;
            }
        }
    }
    pixels
}
#[test]
fn reduction_keeps_single_pixel_strokes() {
    let surface = Surface {
        width: 2,
        height: 2,
        sample_us: 0,
        bgra: vec![
            0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255,
        ],
    };
    assert_eq!(scaled_pixels(&surface, 1, 1), [128, 128, 128, 255]);
}
pub struct WgcSource {
    _session: Closable,
    pool: Closable,
    staging: Option<(TextureDesc, Com)>,
    context: Com,
    device: Com,
    target: WindowId,
    size: Size,
    _apartment: Apartment,
}

impl WgcSource {
    pub fn open(target: WindowId) -> io::Result<Self> {
        verify_window(target)?;
        let apartment = Apartment::open()?;
        let (device, context) = device()?;
        let dxgi = device.query(guid(0x54ec77fa137744e68c3288fd5f44c84c))?;
        let mut winrt = null_mut();
        // SAFETY: dxgi owns an IDXGIDevice and winrt is a valid out pointer.
        check(
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(dxgi.raw(), &mut winrt) },
            "CreateDirect3D11DeviceFromDXGIDevice",
        )?;
        let winrt = Com::take(winrt)?;
        let interop = item_factory()?;
        let iid = guid(0x79c3f95b31f74ec2a464632ef5d30760);
        let mut item = null_mut();
        let mut size = Size::default();
        let mut pool = null_mut();
        let mut session = null_mut();
        let factory = pool_factory()?;
        // SAFETY: these slots are CreateForWindow on IGraphicsCaptureItemInterop,
        // get_Size on IGraphicsCaptureItem, and CreateFreeThreaded on
        // IDirect3D11CaptureFramePoolStatics2. Output storage matches the SDK ABI.
        let (item, pool) = unsafe {
            check(
                com!(interop.raw(), 3, (isize, *const Guid, *mut Raw) -> Hr, target.hwnd, &iid, &mut item),
                "CreateForWindow",
            )?;
            let item = Com::take(item)?;
            check(
                com!(item.raw(), 7, (*mut Size) -> Hr, &mut size),
                "GraphicsCaptureItem.Size",
            )?;
            if !(16..=3840).contains(&size.width) || !(16..=2160).contains(&size.height) {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "unsupported capture bounds",
                ));
            }
            check(
                com!(factory.raw(), 6, (Raw, i32, i32, Size, *mut Raw) -> Hr,
                winrt.raw(), 87, 2, size, &mut pool),
                "CreateFreeThreaded",
            )?;
            (item, Closable(Com::take(pool)?))
        };
        // SAFETY: the pool and item hold the requested WinRT interfaces.
        let session = unsafe {
            check(
                com!(pool.0.raw(), 10, (Raw, *mut Raw) -> Hr, item.raw(), &mut session),
                "CreateCaptureSession",
            )?;
            let session = Closable(Com::take(session)?);
            check(com!(session.0.raw(), 6, () -> Hr), "StartCapture")?;
            session
        };
        Ok(Self {
            _session: session,
            pool,
            staging: None,
            context,
            device,
            target,
            size,
            _apartment: apartment,
        })
    }
}

pub fn verify_window(target: WindowId) -> io::Result<()> {
    if Desktop::entry(target.hwnd).is_some_and(|entry| entry.id == target) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "capture window disappeared",
        ))
    }
}

impl CaptureSource for WgcSource {
    type Surface = Surface;

    fn capture(&mut self, _target_rev: u64, _seq: u64) -> io::Result<Surface> {
        verify_window(self.target)?;
        let mut frame = null_mut();
        let mut size = Size::default();
        let mut timestamp = 0i64;
        let mut surface = null_mut();
        let mut texture = null_mut();
        // SAFETY: all WinRT interfaces are held alive; slots agree with the SDK
        // frame-pool, frame, and surface interop vtables and outputs are writable.
        let texture = unsafe {
            check(
                com!(self.pool.0.raw(), 7, (*mut Raw) -> Hr, &mut frame),
                "TryGetNextFrame",
            )?;
            if frame.is_null() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let mut frame = Closable(Com::take(frame)?);
            // The pool has two buffers. Prefer the newest complete frame
            // after a slow ACK, without looping against a live producer.
            let mut newer = null_mut();
            check(
                com!(self.pool.0.raw(), 7, (*mut Raw) -> Hr, &mut newer),
                "TryGetNextFrame",
            )?;
            if !newer.is_null() {
                frame = Closable(Com::take(newer)?);
            }
            check(
                com!(frame.0.raw(), 8, (*mut Size) -> Hr, &mut size),
                "capture content size",
            )?;
            if size != self.size {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "capture bounds changed",
                ));
            }
            check(
                com!(frame.0.raw(), 7, (*mut i64) -> Hr, &mut timestamp),
                "capture timestamp",
            )?;
            check(
                com!(frame.0.raw(), 6, (*mut Raw) -> Hr, &mut surface),
                "capture surface",
            )?;
            let access = Com::take(surface)?.query(guid(0xa9b3d0123df24ee3b8d18695f457d3c1))?;
            let iid = guid(0x6f15aaf2d2084e899ab4489535d34f9c);
            check(
                com!(access.raw(), 3, (*const Guid, *mut Raw) -> Hr, &iid, &mut texture),
                "capture texture",
            )?;
            let texture = Com::take(texture)?;
            // Keep the pool frame checked out until CopyResource has been queued.
            (texture, frame)
        };
        let mut desc = TextureDesc::default();
        let mut resource = null_mut();
        let mut mapped = Mapped {
            data: null_mut(),
            row_pitch: 0,
            depth_pitch: 0,
        };
        // SAFETY: GetDesc is the first ID3D11Texture2D method after
        // ID3D11Resource; CreateTexture2D, CopyResource and Map use these exact ABI types.
        let staging = unsafe {
            com!(texture.0.raw(), 10, (*mut TextureDesc) -> (), &mut desc);
            if desc.width != size.width as u32
                || desc.height != size.height as u32
                || desc.format != 87
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected capture texture",
                ));
            }
            desc.usage = 3; // D3D11_USAGE_STAGING
            desc.bind = 0;
            desc.misc = 0;
            desc.cpu_access = 0x20000; // D3D11_CPU_ACCESS_READ
                                       // Map is synchronous and every successful map is unmapped
                                       // before returning. Only reuse an exact match on this device.
            if self.staging.as_ref().is_none_or(|(key, _)| key != &desc) {
                check(
                    com!(self.device.raw(), 5, (*const TextureDesc, Raw, *mut Raw) -> Hr,
                    &desc, null_mut(), &mut resource),
                    "CreateTexture2D",
                )?;
                self.staging = Some((desc, Com::take(resource)?));
            }
            let staging = &self.staging.as_ref().unwrap().1;
            com!(self.context.raw(), 47, (Raw, Raw) -> (), staging.raw(), texture.0.raw());
            check(
                com!(self.context.raw(), 14, (Raw, u32, u32, u32, *mut Mapped) -> Hr,
                staging.raw(), 0, 1, 0, &mut mapped),
                "D3D11 Map",
            )?;
            staging
        };
        let (width, height) = (size.width as usize, size.height as usize);
        let pitch = mapped.row_pitch as usize;
        // SAFETY: a successful read map provides height rows with the reported
        // pitch. Copy the visible bytes before unmapping the same subresource.
        let bgra = unsafe {
            let bytes = if mapped.data.is_null() || pitch < width * 4 {
                None
            } else {
                let mut bytes = Vec::with_capacity(width * height * 4);
                for row in 0..height {
                    let start = mapped.data.cast::<u8>().add(row * pitch);
                    bytes.extend_from_slice(std::slice::from_raw_parts(start, width * 4));
                }
                Some(bytes)
            };
            com!(self.context.raw(), 15, (Raw, u32) -> (), staging.raw(), 0);
            bytes
        }
        .ok_or_else(|| io::Error::other("invalid D3D11 row pitch"))?;
        let sample_us = u64::try_from(timestamp / 10).map_err(|_| io::ErrorKind::InvalidData)?;
        Ok(Surface {
            width,
            height,
            sample_us,
            bgra,
        })
    }
}

pub mod input;

mod encoder;
pub use encoder::MftEncoder;

mod jpeg;
pub use jpeg::JpegEncoder;

#[cfg(test)]
mod audit_capture {
    use super::*;
    use crate::VideoEncoder;
    use nx_proto::Proof;
    use std::time::{Duration, Instant};

    #[link(name = "user32")]
    unsafe extern "system" {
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
            parameter: Raw,
        ) -> isize;
        fn DestroyWindow(window: isize) -> i32;
        fn UpdateWindow(window: isize) -> i32;
        fn MoveWindow(window: isize, x: i32, y: i32, w: i32, h: i32, repaint: i32) -> i32;
    }

    struct Window(isize);
    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: only the test-owned HWND is destroyed on its creator thread.
            unsafe { DestroyWindow(self.0) };
        }
    }

    #[test]
    #[ignore = "opt-in test on an interactive Windows capture host"]
    fn encodes_an_isolated_wgc_window() {
        let class: Vec<_> = "STATIC\0".encode_utf16().collect();
        let name: Vec<_> = "NX audit capture fixture\0".encode_utf16().collect();
        // SAFETY: create one offscreen, non-activating test window. The built-in
        // class and UTF-16 title outlive CreateWindowExW.
        let hwnd = unsafe {
            CreateWindowExW(
                0x08000000,
                class.as_ptr(),
                name.as_ptr(),
                0x90000000,
                -30000,
                -30000,
                320,
                240,
                0,
                0,
                0,
                null_mut(),
            )
        };
        assert_ne!(hwnd, 0, "{}", io::Error::last_os_error());
        let window = Window(hwnd);
        let target = Desktop::entry(window.0).unwrap().id;
        assert_eq!(target.pid, std::process::id());
        let mut source = WgcSource::open(target).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let surface = loop {
            // SAFETY: repaint only the fixture.
            unsafe { UpdateWindow(window.0) };
            match source.capture(1, 1) {
                Ok(surface) => break surface,
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("isolated WGC capture: {error}"),
            }
        };
        let jpeg = JpegEncoder::new().unwrap().encode(&surface, 320).unwrap();
        assert!(jpeg.starts_with(&[0xff, 0xd8]) && jpeg.ends_with(&[0xff, 0xd9]));
        if let Some(directory) = std::env::var_os("NX_AUDIT_CAPTURE_DIR") {
            std::fs::write(
                std::path::PathBuf::from(directory).join("audit-fixture.jpg"),
                &jpeg,
            )
            .unwrap();
        }
        let (width, height, sampled) = (surface.width, surface.height, surface.sample_us);
        let proof = Proof {
            session_epoch: 1,
            target_rev: 1,
            seq: 1,
        };
        let frame = MftEncoder::default()
            .encode(surface, proof, sampled, true)
            .unwrap();
        assert!(frame.is_keyframe && frame.proof == proof);
        eprintln!(
            "isolated WGC {width}x{height}, JPEG {} bytes, MFT IDR {} bytes",
            jpeg.len(),
            frame.payload.len()
        );
        // SAFETY: resize only the offscreen fixture owned by this thread.
        assert_ne!(
            unsafe { MoveWindow(window.0, -30000, -30000, 480, 320, 1) },
            0
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut reopened = false;
        loop {
            assert!(Instant::now() < deadline, "WGC did not resume after resize");
            // SAFETY: repaint only the fixture.
            unsafe { UpdateWindow(window.0) };
            match source.capture(1, 2) {
                Ok(next) if (next.width, next.height) == (480, 320) => break,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    drop(source);
                    source = WgcSource::open(target).unwrap();
                    reopened = true;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("resize capture: {e}"),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        eprintln!("WGC resumed at 480x320, reopened={reopened}");
    }
}
