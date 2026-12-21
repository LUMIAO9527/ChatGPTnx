use super::{guid, Com, Guid, Hr, Raw, Surface};
use std::{
    ffi::c_void,
    io,
    ptr::{null, null_mut},
};

#[repr(C)]
struct Startup {
    version: u32,
    callback: Raw,
    suppress_thread: i32,
    suppress_codecs: i32,
}

#[link(name = "gdiplus")]
unsafe extern "system" {
    fn GdiplusStartup(token: *mut usize, input: *const Startup, output: Raw) -> i32;
    fn GdiplusShutdown(token: usize);
    fn GdipCreateBitmapFromScan0(
        width: i32,
        height: i32,
        stride: i32,
        format: i32,
        pixels: *mut u8,
        image: *mut Raw,
    ) -> i32;
    fn GdipSaveImageToStream(image: Raw, stream: Raw, encoder: *const Guid, parameters: Raw)
        -> i32;
    fn GdipDisposeImage(image: Raw) -> i32;
}

#[link(name = "shlwapi")]
unsafe extern "system" {
    fn SHCreateMemStream(initial: *const u8, len: u32) -> Raw;
}

struct Gdi(usize);
impl Drop for Gdi {
    fn drop(&mut self) {
        // SAFETY: the token belongs to a successful startup on this thread.
        unsafe { GdiplusShutdown(self.0) };
    }
}

struct Bitmap(Raw);
impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: owns the bitmap while the source pixels remain alive.
        unsafe { GdipDisposeImage(self.0) };
    }
}

fn check(status: i32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("JPEG encoding failed ({status})")))
    }
}

pub struct JpegEncoder(Gdi);

impl JpegEncoder {
    pub fn new() -> io::Result<Self> {
        let input = Startup {
            version: 1,
            callback: null_mut(),
            suppress_thread: 0,
            suppress_codecs: 0,
        };
        let mut token = 0;
        // SAFETY: startup reads the documented input and writes one token.
        check(unsafe { GdiplusStartup(&mut token, &input, null_mut()) })?;
        Ok(Self(Gdi(token)))
    }

    pub fn encode(&self, surface: &Surface, edge: usize) -> io::Result<Vec<u8>> {
        let _startup = &self.0;
        let largest = surface.width.max(surface.height);
        if surface.width == 0
            || surface.height == 0
            || largest > 16384
            || surface.bgra.len() != surface.width * surface.height * 4
            || !(1..=1280).contains(&edge)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let width = (surface.width * edge.min(largest) / largest).max(1);
        let height = (surface.height * edge.min(largest) / largest).max(1);
        let mut pixels = vec![0; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let source =
                    (y * surface.height / height * surface.width + x * surface.width / width) * 4;
                let output = (y * width + x) * 4;
                pixels[output..output + 4].copy_from_slice(&surface.bgra[source..source + 4]);
            }
        }
        let mut bitmap = null_mut();
        // SAFETY: the bitmap borrows the aligned-by-stride BGRA buffer until it is disposed.
        check(unsafe {
            GdipCreateBitmapFromScan0(
                width as i32,
                height as i32,
                (width * 4) as i32,
                0x22009,
                pixels.as_mut_ptr(),
                &mut bitmap,
            )
        })?;
        let bitmap = Bitmap(bitmap);
        // SAFETY: a null initial source creates an owned, empty IStream.
        let stream = Com::take(unsafe { SHCreateMemStream(null(), 0) })?;
        let jpeg = guid(0x557cf4011a0411d39a730000f81ef32e);
        // SAFETY: bitmap and stream are live and the CLSID selects the installed JPEG encoder.
        check(unsafe { GdipSaveImageToStream(bitmap.0, stream.raw(), &jpeg, null_mut()) })?;
        let mut len = 0u64;
        // SAFETY: IStream::Seek is slot five, with a 64-bit offset and optional new position.
        super::check(
            unsafe { com!(stream.raw(), 5, (i64, u32, *mut u64) -> Hr, 0, 2, &mut len) },
            "JPEG size",
        )?;
        if len > 255 * 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: rewind the same IStream before reading its contents.
        super::check(
            unsafe { com!(stream.raw(), 5, (i64, u32, *mut u64) -> Hr, 0, 0, null_mut()) },
            "JPEG rewind",
        )?;
        let mut data = vec![0; len as usize];
        let mut read = 0;
        // SAFETY: ISequentialStream::Read writes at most the provided buffer length.
        super::check(
            unsafe {
                com!(stream.raw(), 3, (*mut c_void, u32, *mut u32) -> Hr, data.as_mut_ptr().cast(), len as u32, &mut read)
            },
            "JPEG read",
        )?;
        if u64::from(read) != len {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(data)
    }
}
