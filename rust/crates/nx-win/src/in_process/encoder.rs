use super::*;
use crate::VideoEncoder;
use nx_proto::{Frame, MAX_FRAME, Proof};

const MAJOR: Guid = guid(0x48eba18ef8c94687bf110a74c9f96a8f);
const SUBTYPE: Guid = guid(0xf7e34c9a42e84714b74bcb29d72c35e5);
const SIZE: Guid = guid(0x1652c33dd6b24012b83472030849a37d);
const RATE: Guid = guid(0xc459a2e83d2c4e44b132fee5156c7bb0);
const INTERLACE: Guid = guid(0xe2724bb8e6764806b4b2a8d6efb44ccd);
const BITRATE: Guid = guid(0x20332624fb0d4d9ebd0dcbf6786c102e);
const LEVEL: Guid = guid(0x96f6657411c540158666bff516436da7);
const PROFILE: Guid = guid(0xad76a80b2d5c4e0bb37564e520137036);
const FORCE_IDR: Guid = guid(0x398c1b988353475a9ef28f265d260345);
const LOW_LATENCY: Guid = guid(0x9c27891aed7a40e188e8b22727a024ee);

#[link(name = "mfplat")]
unsafe extern "system" {
    fn MFStartup(version: u32, flags: u32) -> Hr;
    fn MFShutdown() -> Hr;
    fn MFCreateMediaType(out: *mut Raw) -> Hr;
    fn MFCreateSample(out: *mut Raw) -> Hr;
    fn MFCreateMemoryBuffer(size: u32, out: *mut Raw) -> Hr;
    fn MFCreateAlignedMemoryBuffer(size: u32, alignment: u32, out: *mut Raw) -> Hr;
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoCreateInstance(
        class: *const Guid,
        outer: Raw,
        context: u32,
        iid: *const Guid,
        out: *mut Raw,
    ) -> Hr;
}

struct Foundation;
impl Foundation {
    fn open() -> io::Result<Self> {
        // SAFETY: Media Foundation startup takes only scalar arguments.
        check(unsafe { MFStartup(0x0002_0070, 1) }, "MFStartup")?;
        Ok(Self)
    }
}
impl Drop for Foundation {
    fn drop(&mut self) {
        // SAFETY: balances a successful startup after the transform is released.
        unsafe { MFShutdown() };
    }
}

#[repr(C)]
struct Variant {
    kind: u16,
    reserved: [u16; 3],
    value: [usize; 2],
}

fn codec_value(codec: &Com, name: Guid, kind: u16, value: usize) -> io::Result<()> {
    let value = Variant {
        kind,
        reserved: [0; 3],
        value: [value, 0],
    };
    // SAFETY: ICodecAPI slot nine is SetValue; the scalar VARIANT stays live
    // for the call and owns no indirect allocation.
    check(
        unsafe { com!(codec.raw(), 9, (*const Guid, *const Variant) -> Hr, &name, &value) },
        "ICodecAPI::SetValue",
    )
}

fn media_type(
    width: usize,
    height: usize,
    bitrate: u32,
    output: bool,
    level: Option<u32>,
) -> io::Result<Com> {
    let mut media = null_mut();
    let fourcc = if output { *b"H264" } else { *b"NV12" };
    let subtype = Guid(
        u32::from_le_bytes(fourcc),
        0,
        0x0010,
        [0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71],
    );
    let video = Guid(
        u32::from_le_bytes(*b"vids"),
        subtype.1,
        subtype.2,
        subtype.3,
    );
    // SAFETY: MFCreateMediaType initializes the correctly typed interface
    // pointer, and methods use IMFAttributes::SetGUID/SetUINT64/SetUINT32.
    unsafe {
        check(MFCreateMediaType(&mut media), "MFCreateMediaType")?;
        let media = Com::take(media)?;
        for (key, value) in [(MAJOR, video), (SUBTYPE, subtype)] {
            check(
                com!(media.raw(), 24, (*const Guid, *const Guid) -> Hr, &key, &value),
                "SetGUID",
            )?;
        }
        for (key, value) in [
            (SIZE, (width as u64) << 32 | height as u64),
            (RATE, (30u64 << 32) | 1),
        ] {
            check(
                com!(media.raw(), 22, (*const Guid, u64) -> Hr, &key, value),
                "SetUINT64",
            )?;
        }
        check(
            com!(media.raw(), 21, (*const Guid, u32) -> Hr, &INTERLACE, 2),
            "set progressive video",
        )?;
        if output {
            check(
                com!(media.raw(), 21, (*const Guid, u32) -> Hr, &BITRATE, bitrate),
                "set bitrate",
            )?;
            check(
                com!(media.raw(), 21, (*const Guid, u32) -> Hr, &PROFILE, 66),
                "set baseline profile",
            )?;
        }
        if output {
            if let Some(level) = level {
                check(
                    com!(media.raw(), 21, (*const Guid, u32) -> Hr, &LEVEL, level),
                    "set H.264 level",
                )?;
            }
        }
        Ok(media)
    }
}

#[repr(C)]
#[derive(Default)]
struct StreamInfo {
    flags: u32,
    size: u32,
    alignment: u32,
}

#[repr(C)]
struct Output {
    stream: u32,
    sample: Raw,
    status: u32,
    events: Raw,
}

struct Transform {
    mft: Com,
    codec: Com,
    info: StreamInfo,
    _foundation: Foundation,
}

impl Transform {
    fn open(width: usize, height: usize, bitrate: u32, level: Option<u32>) -> io::Result<Self> {
        let foundation = Foundation::open()?;
        let mut transform = null_mut();
        let class = guid(0x6ca50344051a4ded9779a43305165e35);
        let iid = guid(0xbf94c1215b054e6f8000ba598961414d);
        // SAFETY: local COM activation returns the requested IMFTransform into writable storage.
        check(
            unsafe { CoCreateInstance(&class, null_mut(), 1, &iid, &mut transform) },
            "activate H.264 MFT",
        )?;
        let mft = Com::take(transform)?;
        let codec = mft.query(guid(0x901db4c731ce41a285dc8fa0bf41b8da))?;
        codec_value(&codec, LOW_LATENCY, 11, 0xffff)?;
        let output = media_type(width, height, bitrate, true, level)?;
        let input = media_type(width, height, bitrate, false, None)?;
        let mut info = StreamInfo::default();
        // SAFETY: IMFTransform slots below match the SDK vtable. Media types and
        // stream info remain valid for each call.
        unsafe {
            check(
                com!(mft.raw(), 16, (u32, Raw, u32) -> Hr, 0, output.raw(), 0),
                "SetOutputType H.264",
            )?;
            check(
                com!(mft.raw(), 15, (u32, Raw, u32) -> Hr, 0, input.raw(), 0),
                "SetInputType NV12",
            )?;
            check(
                com!(mft.raw(), 7, (u32, *mut StreamInfo) -> Hr, 0, &mut info),
                "GetOutputStreamInfo",
            )?;
            for kind in [0x1000_0000, 0x1000_0003] {
                check(
                    com!(mft.raw(), 23, (u32, usize) -> Hr, kind, 0),
                    "start MFT",
                )?;
            }
        }
        Ok(Self {
            mft,
            codec,
            info,
            _foundation: foundation,
        })
    }

    fn encode(&mut self, pixels: &[u8], sample_us: u64) -> io::Result<(u64, Vec<u8>)> {
        let input = sample()?;
        let mut buffer = null_mut();
        let mut data = null_mut();
        let mut capacity = 0;
        let ticks =
            i64::try_from(sample_us.saturating_mul(10)).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: all interfaces are owned here. Lock returns a writable buffer
        // of the declared capacity, bounded before copying and unlocked once.
        unsafe {
            check(
                MFCreateMemoryBuffer(pixels.len() as u32, &mut buffer),
                "MFCreateMemoryBuffer",
            )?;
            let buffer = Com::take(buffer)?;
            check(
                com!(buffer.raw(), 3, (*mut Raw, *mut u32, *mut u32) -> Hr,
                &mut data, &mut capacity, null_mut()),
                "lock NV12 buffer",
            )?;
            let valid = !data.is_null() && capacity as usize >= pixels.len();
            if valid {
                std::ptr::copy_nonoverlapping(pixels.as_ptr(), data.cast(), pixels.len());
            }
            check(com!(buffer.raw(), 4, () -> Hr), "unlock NV12 buffer")?;
            if !valid {
                return Err(io::ErrorKind::InvalidData.into());
            }
            check(
                com!(buffer.raw(), 6, (u32) -> Hr, pixels.len() as u32),
                "set buffer length",
            )?;
            check(
                com!(input.raw(), 42, (Raw) -> Hr, buffer.raw()),
                "add input buffer",
            )?;
            check(com!(input.raw(), 36, (i64) -> Hr, ticks), "set sample time")?;
            check(
                com!(input.raw(), 38, (i64) -> Hr, 10_000_000 / 30),
                "set sample duration",
            )?;
            check(
                com!(self.mft.raw(), 24, (u32, Raw, u32) -> Hr, 0, input.raw(), 0),
                "ProcessInput",
            )?;
        }
        self.output()
    }

    fn output(&self) -> io::Result<(u64, Vec<u8>)> {
        let caller = if self.info.flags & 0x100 == 0 {
            let sample = sample()?;
            let mut buffer = null_mut();
            let size = self.info.size.max(256 * 1024).min(MAX_FRAME as u32);
            // SAFETY: the transform supplied alignment; sample/buffer are valid interfaces.
            unsafe {
                check(
                    MFCreateAlignedMemoryBuffer(
                        size,
                        self.info.alignment.saturating_sub(1),
                        &mut buffer,
                    ),
                    "create output buffer",
                )?;
                let buffer = Com::take(buffer)?;
                check(
                    com!(sample.raw(), 42, (Raw) -> Hr, buffer.raw()),
                    "add output buffer",
                )?;
            }
            Some(sample)
        } else {
            None
        };
        let initial = caller.as_ref().map_or(null_mut(), Com::raw);
        let mut output = Output {
            stream: 0,
            sample: initial,
            status: 0,
            events: null_mut(),
        };
        let mut status = 0;
        // SAFETY: output provides a one-entry MFT_OUTPUT_DATA_BUFFER and status storage.
        let result = unsafe {
            com!(self.mft.raw(), 25, (u32, u32, *mut Output, *mut u32) -> Hr, 0, 1, &mut output, &mut status)
        };
        let _events = Com::take(output.events).ok();
        let sample = if output.sample == initial {
            caller
        } else {
            Com::take(output.sample).ok()
        };
        if result as u32 == 0xc00d6d72 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        check(result, "ProcessOutput")?;
        let sample = sample.ok_or(io::ErrorKind::InvalidData)?;
        let (mut buffer, mut data) = (null_mut(), null_mut());
        let (mut time, mut len) = (0, 0);
        // SAFETY: IMFSample and IMFMediaBuffer are owned for the operations.
        // Lock supplies len readable bytes and we copy them before unlocking.
        unsafe {
            check(
                com!(sample.raw(), 35, (*mut i64) -> Hr, &mut time),
                "read output sample time",
            )?;
            check(
                com!(sample.raw(), 41, (*mut Raw) -> Hr, &mut buffer),
                "contiguous output buffer",
            )?;
            let buffer = Com::take(buffer)?;
            check(
                com!(buffer.raw(), 3, (*mut Raw, *mut u32, *mut u32) -> Hr,
                &mut data, null_mut(), &mut len),
                "lock H.264 buffer",
            )?;
            let bytes = (!data.is_null() && len > 0 && len as usize <= MAX_FRAME)
                .then(|| std::slice::from_raw_parts(data.cast::<u8>(), len as usize).to_vec());
            check(com!(buffer.raw(), 4, () -> Hr), "unlock H.264 buffer")?;
            let sample_us = u64::try_from(time / 10).map_err(|_| io::ErrorKind::InvalidData)?;
            Ok((sample_us, bytes.ok_or(io::ErrorKind::InvalidData)?))
        }
    }
}

fn sample() -> io::Result<Com> {
    let mut sample = null_mut();
    // SAFETY: writable out pointer for an owned IMFSample.
    check(unsafe { MFCreateSample(&mut sample) }, "MFCreateSample")?;
    Com::take(sample)
}

pub struct MftEncoder {
    transform: Option<Transform>,
    configuration: (usize, usize, u32),
    revision: u32,
    bitrate: u32,
    edge: usize,
    level: Option<u32>,
}
impl Default for MftEncoder {
    fn default() -> Self {
        Self {
            transform: None,
            configuration: (0, 0, 0),
            revision: 0,
            bitrate: 1_200_000,
            edge: 960,
            level: None,
        }
    }
}
impl MftEncoder {
    pub(super) fn probe() -> io::Result<()> {
        let mut transform = Transform::open(320, 240, 400_000, None)?;
        let pixels = vec![128; 320 * 240 * 3 / 2];
        for index in 1..=8 {
            match transform.encode(&pixels, index * 55_556) {
                Ok((_, frame)) if nal_present(&frame, 5) => return Ok(()),
                Ok(_) => return Err(io::Error::other("H.264 MFT did not produce an initial IDR")),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other("H.264 MFT produced no sample"))
    }
    pub fn encoded_size(&self) -> (usize, usize) {
        (self.configuration.0, self.configuration.1)
    }

    pub fn h264_level(&mut self, level: Option<u32>) {
        if self.level != level {
            self.level = level;
            self.transform = None;
        }
    }

    pub fn quality(&mut self, edge: usize, bitrate: u32) {
        self.edge = edge.clamp(16, 1920);
        self.bitrate = bitrate.clamp(200_000, 8_000_000);
    }
    pub fn encode_surface(
        &mut self,
        surface: &Surface,
        proof: Proof,
        force_idr: bool,
    ) -> io::Result<Frame> {
        let largest = surface.width.max(surface.height);
        if surface.width < 16
            || surface.height < 16
            || largest > 3840
            || surface.bgra.len() != surface.width * surface.height * 4
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let edge = self.edge.min(largest);
        let width = ((surface.width * edge / largest) & !1).max(16);
        let height = ((surface.height * edge / largest) & !1).max(16);
        let config = (width, height, self.bitrate);
        let changed = self.transform.is_none() || config != self.configuration;
        let restart = force_idr
            && !changed
            && self
                .transform
                .as_ref()
                .is_some_and(|transform| codec_value(&transform.codec, FORCE_IDR, 19, 1).is_err());
        if changed || restart {
            self.transform = Some(Transform::open(width, height, self.bitrate, self.level)?);
            self.revision = self
                .revision
                .checked_add(1)
                .ok_or(io::ErrorKind::InvalidData)?;
            self.configuration = config;
        }
        let (sample_qpc_us, payload) = self
            .transform
            .as_mut()
            .ok_or(io::ErrorKind::NotConnected)?
            .encode(&nv12(surface, width, height), surface.sample_us)?;
        let is_keyframe = nal_present(&payload, 5);
        Ok(Frame {
            proof,
            sample_qpc_us,
            config_rev: self.revision,
            is_keyframe,
            payload,
        })
    }
}

impl VideoEncoder<Surface> for MftEncoder {
    fn encode(
        &mut self,
        surface: Surface,
        proof: Proof,
        _: u64,
        force_idr: bool,
    ) -> io::Result<Frame> {
        self.encode_surface(&surface, proof, force_idr)
    }
}

fn nal_present(payload: &[u8], nal_type: u8) -> bool {
    payload
        .windows(4)
        .any(|n| n[..3] == [0, 0, 1] && n[3] & 31 == nal_type)
}

fn nv12(surface: &Surface, width: usize, height: usize) -> Vec<u8> {
    let resized;
    let pixels = if (width, height) == (surface.width, surface.height) {
        &surface.bgra
    } else {
        resized = super::scaled_pixels(surface, width, height);
        &resized
    };
    let mut output = vec![0; width * height * 3 / 2];
    let (y_plane, uv_plane) = output.split_at_mut(width * height);
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let offset = (row + x) * 4;
            let b = i32::from(pixels[offset]);
            let g = i32::from(pixels[offset + 1]);
            let r = i32::from(pixels[offset + 2]);
            y_plane[y * width + x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
            if x % 2 == 0 && y % 2 == 0 {
                let pos = y / 2 * width + x;
                uv_plane[pos] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                uv_plane[pos + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
            }
        }
    }
    output
}
