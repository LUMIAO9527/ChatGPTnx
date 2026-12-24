use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use nx_vault::base64;

use crate::mobile_http::Mode;
#[cfg(windows)]
pub(crate) fn interactive_desktop() -> bool {
    use std::ffi::c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> *mut c_void;
        fn GetUserObjectInformationW(
            handle: *mut c_void,
            index: i32,
            data: *mut c_void,
            len: u32,
            needed: *mut u32,
        ) -> i32;
        fn CloseDesktop(handle: *mut c_void) -> i32;
    }
    let mut name = [0u16; 64];
    // SAFETY: the returned handle is closed here, and the query writes only to
    // the supplied output buffers.
    unsafe {
        let desktop = OpenInputDesktop(0, 0, 0x0001);
        if desktop.is_null() {
            return false;
        }
        let mut len = 0;
        let ok = GetUserObjectInformationW(
            desktop,
            2,
            name.as_mut_ptr().cast(),
            std::mem::size_of_val(&name) as u32,
            &mut len,
        );
        CloseDesktop(desktop);
        ok != 0
            && String::from_utf16_lossy(name.split(|unit| *unit == 0).next().unwrap_or_default())
                .eq_ignore_ascii_case("Default")
    }
}

#[cfg(not(windows))]
pub(crate) fn interactive_desktop() -> bool {
    true
}

pub struct Listener {
    socket: TcpListener,
    network: Ipv4Addr,
    mask: u32,
    pub mode: Mode,
    pub origin: String,
}
impl Listener {
    pub fn bind(
        mode: Mode,
        address: SocketAddrV4,
        network: Ipv4Addr,
        prefix: u32,
        external: &str,
    ) -> io::Result<Self> {
        let valid = match mode {
            Mode::Wifi => address.port() == 8767 && prefix > 0 && !address.ip().is_loopback(),
            Mode::Private => true,
            Mode::Proxy => {
                address == SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)
                    && network == Ipv4Addr::LOCALHOST
                    && prefix == 32
                    && external.strip_prefix("https://").is_some_and(|host| {
                        !host.contains(['/', '@', '?', '#']) && host.ends_with(":10000")
                    })
            }
            Mode::Relay => false,
        };
        if !valid || prefix > 32 || address.ip().is_unspecified() || address.ip().is_multicast() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        if mode != Mode::Private && u32::from(*address.ip()) & mask != u32::from(network) & mask {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let socket = TcpListener::bind(address)?;
        let origin = if mode == Mode::Proxy
            || (mode == Mode::Private
                && external.starts_with("http://")
                && !external[7..].contains(['/', '@', '?', '#', '\r', '\n']))
        {
            external.into()
        } else {
            format!("http://{}", socket.local_addr()?)
        };
        Ok(Self {
            socket,
            network,
            mask,
            mode,
            origin,
        })
    }
    pub(crate) fn direct_network(&self) -> Option<(Ipv4Addr, u32, u32)> {
        let SocketAddr::V4(addr) = self.addr().ok()? else {
            return None;
        };
        matches!(self.mode, Mode::Wifi | Mode::Private).then_some((
            *addr.ip(),
            u32::from(self.network) & self.mask,
            self.mask,
        ))
    }
    pub fn addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }
    pub fn set_nonblocking(&self, value: bool) -> io::Result<()> {
        self.socket.set_nonblocking(value)
    }
    pub fn accept(&self) -> io::Result<(TcpStream, Ipv4Addr)> {
        let (stream, peer) = self.socket.accept()?;
        let SocketAddr::V4(peer) = peer else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        if u32::from(*peer.ip()) & self.mask != u32::from(self.network) & self.mask {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        stream.set_read_timeout(Some(Duration::from_millis(250)))?;
        stream.set_write_timeout(Some(Duration::from_secs(4)))?;
        Ok((stream, *peer.ip()))
    }
}

pub fn accept_key(key: &str) -> String {
    base64::encode(&sha1(
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    ))
}

pub struct Frame {
    pub opcode: u8,
    pub body: Vec<u8>,
}

pub struct Frames {
    buffered: Vec<u8>,
    masked: bool,
    limit: usize,
    fragments: Option<Frame>,
}
impl Frames {
    pub fn new(masked: bool, limit: usize) -> Self {
        Self {
            buffered: Vec::new(),
            masked,
            limit,
            fragments: None,
        }
    }

    pub fn recv(&mut self, stream: &mut TcpStream, deadline: Instant) -> io::Result<Frame> {
        while Instant::now() < deadline {
            if let Some((frame, fin)) = self.parse()? {
                if frame.opcode >= 8 {
                    return Ok(frame);
                }
                if frame.opcode != 0 {
                    if self.fragments.is_some() {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    if fin {
                        return Ok(frame);
                    }
                    self.fragments = Some(frame);
                } else {
                    let Some(message) = self.fragments.as_mut() else {
                        return Err(io::ErrorKind::InvalidData.into());
                    };
                    if message.body.len() + frame.body.len() > self.limit {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    message.body.extend(frame.body);
                    if fin {
                        return Ok(self.fragments.take().unwrap());
                    }
                }
                continue;
            }
            let mut bytes = [0; 2048];
            let timeout = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(250));
            if timeout.is_zero() {
                break;
            }
            stream.set_read_timeout(Some(timeout))?;
            match stream.read(&mut bytes) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(count) => self.buffered.extend_from_slice(&bytes[..count]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    }

    fn parse(&mut self) -> io::Result<Option<(Frame, bool)>> {
        let data = &self.buffered;
        if data.len() < 2 {
            return Ok(None);
        }
        let fin = data[0] & 0x80 != 0;
        let opcode = data[0] & 15;
        let len_code = data[1] & 127;
        if data[0] & 0x70 != 0
            || (data[1] & 128 != 0) != self.masked
            || !matches!(opcode, 0 | 1 | 2 | 8 | 9 | 10)
            || (opcode >= 8 && (!fin || len_code > 125))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let (length, mut offset) = match len_code {
            126 if data.len() >= 4 => (u64::from(u16::from_be_bytes([data[2], data[3]])), 4),
            127 if data.len() >= 10 => (u64::from_be_bytes(data[2..10].try_into().unwrap()), 10),
            126 | 127 => return Ok(None),
            length => (u64::from(length), 2),
        };
        if length > self.limit as u64
            || (len_code == 126 && length < 126)
            || (len_code == 127 && length <= 65535)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mask = if self.masked {
            let Some(bytes) = data.get(offset..offset + 4) else {
                return Ok(None);
            };
            offset += 4;
            Some(bytes)
        } else {
            None
        };
        let end = offset + length as usize;
        let Some(payload) = data.get(offset..end) else {
            return Ok(None);
        };
        let mut body = payload.to_vec();
        if let Some(mask) = mask {
            for (i, byte) in body.iter_mut().enumerate() {
                *byte ^= mask[i % 4];
            }
        }
        if opcode == 8
            && (body.len() == 1
                || body
                    .get(2..)
                    .is_some_and(|text| std::str::from_utf8(text).is_err()))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.buffered.drain(..end);
        Ok(Some((Frame { opcode, body }, fin)))
    }
}

pub fn send(stream: &mut impl Write, opcode: u8, body: &[u8], mask: bool) -> io::Result<()> {
    stream.write_all(&encode_frame(opcode, body, mask)?)
}

pub(crate) fn encode_frame(opcode: u8, body: &[u8], mask: bool) -> io::Result<Vec<u8>> {
    let mut frame = vec![0x80 | opcode];
    let flag = if mask { 0x80 } else { 0 };
    match body.len() {
        size @ 0..=125 => frame.push(flag | size as u8),
        size @ 126..=65535 => {
            frame.push(flag | 126);
            frame.extend((size as u16).to_be_bytes());
        }
        size => {
            frame.push(flag | 127);
            frame.extend((size as u64).to_be_bytes());
        }
    }
    if mask {
        let key = crate::relay_client::entropy::<4>().map_err(|_| io::ErrorKind::Other)?;
        frame.extend(key);
        frame.extend(body.iter().enumerate().map(|(i, byte)| byte ^ key[i % 4]));
    } else {
        frame.extend_from_slice(body);
    }
    Ok(frame)
}

pub(crate) fn send_media(
    stream: &mut TcpStream,
    payload: &[u8],
    commit: &crate::remote_media_channel::MediaCommit<'_>,
) -> io::Result<()> {
    let frame = encode_frame(2, payload, false)?;
    stream.set_nonblocking(true)?;
    let deadline = Instant::now() + Duration::from_millis(50);
    let mut offset = 0;
    let result = loop {
        match commit.submit(|| match stream.write(&frame[offset..])? {
            0 => Err(io::ErrorKind::WriteZero.into()),
            written => Ok(written),
        }) {
            Ok(written) => {
                offset += written;
                if offset == frame.len() {
                    break Ok(());
                }
            }
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => break Err(error),
        }
    };
    let restore = stream.set_nonblocking(false);
    if offset != 0 && result.is_err() {
        // A partially written WebSocket record cannot be resumed by the next binding.
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    result.and(restore)
}
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;
    let bit_length = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_length.to_be_bytes());
    let (blocks, _) = padded.as_chunks::<64>();
    for block in blocks {
        let mut w = [0u32; 80];
        let (words, _) = block.as_chunks::<4>();
        for (index, chunk) in words.iter().enumerate() {
            w[index] = u32::from_be_bytes(*chunk);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let mut a = h0;
        let mut b = h1;
        let mut c = h2;
        let mut d = h3;
        let mut e = h4;
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (index, word) in [h0, h1, h2, h3, h4].iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}
