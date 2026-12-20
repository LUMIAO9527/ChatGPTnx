use super::*;
use nx_proto::MAX_CONTROL;
use nx_win::{monotonic_qpc_us, SyntheticEncoder, SyntheticSource};
use std::{
    ffi::c_void,
    fs::File,
    io::Write,
    os::windows::io::{AsRawHandle, FromRawHandle, RawHandle},
    ptr, thread,
    time::{Duration, Instant},
};

#[repr(C)]
struct Attributes {
    size: u32,
    descriptor: *mut c_void,
    inherit: i32,
}
#[link(name = "advapi32")]
extern "system" {
    fn GetTokenInformation(
        token: RawHandle,
        class: u32,
        info: *mut c_void,
        size: u32,
        used: *mut u32,
    ) -> i32;
    fn InitializeAcl(acl: *mut c_void, size: u32, revision: u32) -> i32;
    fn AddAccessAllowedAce(acl: *mut c_void, revision: u32, mask: u32, sid: *mut c_void) -> i32;
    fn InitializeSecurityDescriptor(sd: *mut c_void, revision: u32) -> i32;
    fn SetSecurityDescriptorDacl(
        sd: *mut c_void,
        present: i32,
        acl: *mut c_void,
        defaulted: i32,
    ) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn CreateNamedPipeW(
        name: *const u16,
        access: u32,
        mode: u32,
        count: u32,
        out_size: u32,
        in_size: u32,
        timeout: u32,
        attrs: *const Attributes,
    ) -> RawHandle;
    fn ConnectNamedPipe(pipe: RawHandle, overlapped: *mut c_void) -> i32;
    fn GetNamedPipeClientSessionId(pipe: RawHandle, session: *mut u32) -> i32;
    fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    fn ReadFile(
        handle: RawHandle,
        buf: *mut u8,
        size: u32,
        read: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn GetFileType(handle: RawHandle) -> u32;
}
#[link(name = "bcrypt")]
extern "system" {
    fn BCryptGenRandom(provider: RawHandle, bytes: *mut u8, len: u32, flags: u32) -> i32;
}
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn create(name: &str) -> io::Result<File> {
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    // Aligned storage for TOKEN_USER including SID, ACL including ACE, absolute SD.
    let mut user = [0u64; 64];
    let mut acl = [0u64; 64];
    let mut sd = [0u64; 8];
    let mut used = 0;
    // SAFETY: current process token pseudo-handle, TokenUser class. Buffers outlive
    // creation, lengths in bytes. TOKEN_USER starts with the returned SID pointer.
    unsafe {
        check(GetTokenInformation(
            (-4isize) as RawHandle,
            1,
            user.as_mut_ptr().cast(),
            512,
            &mut used,
        ))?;
        let used = used as usize;
        let header = 2 * std::mem::size_of::<usize>(); // SID_AND_ATTRIBUTES with padding
        if !(header + 8..=std::mem::size_of_val(&user)).contains(&used) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let sid = *user.as_ptr().cast::<*mut c_void>();
        let offset = (sid as usize).wrapping_sub(user.as_ptr() as usize);
        if !(header..=used - 8).contains(&offset) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SID header includes a byte count of 32-bit subauthorities.
        let count = *user.as_ptr().cast::<u8>().add(offset + 1) as usize;
        if offset + 8 + count * 4 > used {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let acl = acl.as_mut_ptr().cast();
        let sd = sd.as_mut_ptr().cast();
        check(InitializeAcl(acl, 512, 2))?;
        check(AddAccessAllowedAce(acl, 2, 0xc0000000, sid))?; // GENERIC_READ | GENERIC_WRITE
        check(InitializeSecurityDescriptor(sd, 1))?;
        check(SetSecurityDescriptorDacl(sd, 1, acl, 0))?;
        let attrs = Attributes {
            size: std::mem::size_of::<Attributes>() as u32,
            descriptor: sd,
            inherit: 0,
        };
        // First instance, duplex, byte stream, NOWAIT, reject remote clients.
        let handle = CreateNamedPipeW(wide.as_ptr(), 0x80003, 0x9, 1, 65536, 8192, 0, &attrs);
        if handle as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(handle))
    }
}

pub struct Server {
    name: String,
    nonce: [u8; 32],
    file: File,
    timeout: Duration,
}
impl Server {
    pub fn bind(timeout: Duration) -> io::Result<Self> {
        let mut bytes = [0; 48];
        // SAFETY: system-preferred RNG requires null provider, writable output.
        if unsafe { BCryptGenRandom(ptr::null_mut(), bytes.as_mut_ptr(), 48, 2) } != 0 {
            return Err(io::Error::other("system RNG failed"));
        }
        let id = u128::from_le_bytes(bytes[..16].try_into().unwrap());
        let name = format!(r"\\.\pipe\nx-remote-{id:032x}");
        let file = create(&name)?;
        Ok(Self {
            name,
            nonce: bytes[16..].try_into().unwrap(),
            file,
            timeout,
        })
    }
    pub fn endpoint(&self) -> (&str, [u8; 32]) {
        (&self.name, self.nonce)
    }
    /// Only send bootstrap data through a private inherited pipe.
    pub fn bootstrap(&self) -> io::Result<()> {
        let stdout = io::stdout();
        // SAFETY: stdout remains live throughout handle inspection.
        if unsafe { GetFileType(stdout.as_raw_handle()) } != 3 {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let mut out = stdout.lock();
        writeln!(out, "{}", self.name)?;
        out.write_all(&self.nonce)?;
        out.flush()
    }
    pub fn serve(mut self, state: &mut Lifecycle) -> io::Result<()> {
        if state.caps.is_some() || state.closed {
            state.close();
            return Err(invalid());
        }
        let result = self.run(state);
        state.close();
        result
    }
    fn run(&mut self, state: &mut Lifecycle) -> io::Result<()> {
        let mut deadline = Instant::now() + self.timeout;
        let handle = self.file.as_raw_handle();
        loop {
            live(deadline)?;
            // SAFETY: synchronous nonblocking pipe, no OVERLAPPED needed.
            if unsafe { ConnectNamedPipe(handle, ptr::null_mut()) } != 0 {
                break;
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(535) => break,   // ERROR_PIPE_CONNECTED
                Some(536) => pause(), // ERROR_PIPE_LISTENING
                _ => return Err(err),
            }
        }
        let (mut local, mut peer) = (0, 0);
        // SAFETY: valid process id, connected pipe and writable DWORD outputs.
        unsafe {
            check(ProcessIdToSessionId(std::process::id(), &mut local))?;
            check(GetNamedPipeClientSessionId(handle, &mut peer))?;
        }
        if local != peer {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let mut nonce = [0; 32];
        receive(&mut self.file, &mut nonce, deadline)?;
        // Always consume all 32 differences, including after a mismatch.
        let mut mismatch = 0u8;
        for (a, b) in nonce.into_iter().zip(self.nonce) {
            mismatch |= std::hint::black_box(a ^ b);
        }
        if mismatch != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let (mut src, mut enc) = (SyntheticSource, SyntheticEncoder);
        loop {
            let mut packet = [0; 8 + MAX_CONTROL];
            receive(&mut self.file, &mut packet[..8], deadline)?;
            let size = u32::from_be_bytes(packet[4..8].try_into().unwrap()) as usize;
            if size > MAX_CONTROL || packet[1] == 5 {
                return Err(invalid());
            }
            receive(&mut self.file, &mut packet[8..8 + size], deadline)?;
            let msg = Message::decode(&packet[..8 + size]).map_err(|_| invalid())?;
            live(deadline)?;
            let refresh = matches!(msg, Message::Heartbeat(_) | Message::AuthEpoch(_));
            let Some(reply) = state.handle(msg, monotonic_qpc_us(), &mut src, &mut enc)? else {
                return Ok(());
            };
            if refresh {
                deadline = Instant::now() + self.timeout
            }
            let bytes = reply.encode().map_err(|_| invalid())?;
            let mut remaining = &bytes[..];
            while !remaining.is_empty() {
                live(deadline)?;
                match self.file.write(remaining)? {
                    0 => pause(),
                    n => remaining = &remaining[n..],
                }
            }
        }
    }
}
fn live(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(ErrorKind::TimedOut.into());
    }
    Ok(())
}
fn pause() {
    thread::sleep(Duration::from_millis(2))
}
fn receive(file: &mut File, mut buf: &mut [u8], deadline: Instant) -> io::Result<()> {
    while !buf.is_empty() {
        live(deadline)?;
        // File::read folds ERROR_NO_DATA into EOF on Windows.
        let mut n = 0;
        // SAFETY: bounded writable slice, synchronous handle and valid count output.
        let ok = unsafe {
            ReadFile(
                file.as_raw_handle(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut n,
                ptr::null_mut(),
            )
        };
        match check(ok).map(|_| n as usize) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => buf = &mut buf[n..],
            Err(e) if e.raw_os_error() == Some(232) => pause(), // ERROR_NO_DATA
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
