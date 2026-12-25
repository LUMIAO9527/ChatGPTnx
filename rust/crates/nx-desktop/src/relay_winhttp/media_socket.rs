use super::*;
use crate::remote_media_channel::MediaCommit;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub(super) const ASYNC: u32 = 0x1000_0000;
const CONTEXT_VALUE: u32 = 45;
const CONNECTED_TO_SERVER: u32 = 0x8;
const SENDING_REQUEST: u32 = 0x10;
const HANDLE_CLOSING: u32 = 0x0000_0800;
const HEADERS_AVAILABLE: u32 = 0x0002_0000;
const READ_COMPLETE: u32 = 0x0008_0000;
const WRITE_COMPLETE: u32 = 0x0010_0000;
const REQUEST_ERROR: u32 = 0x0020_0000;
const SENDREQUEST_COMPLETE: u32 = 0x0040_0000;
const IO_PENDING: u32 = 997;
const TIMEOUT: Duration = Duration::from_secs(4);
const CANCEL_POLL: Duration = Duration::from_millis(10);

type Callback = extern "system" fn(Raw, usize, u32, Raw, u32);

#[link(name = "winhttp")]
unsafe extern "system" {
    fn WinHttpSetStatusCallback(
        handle: Raw,
        callback: Callback,
        flags: u32,
        reserved: usize,
    ) -> usize;
}

#[repr(C)]
struct AsyncResult {
    result: usize,
    error: u32,
}

#[repr(C)]
struct SocketError {
    result: AsyncResult,
    operation: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct ReadStatus {
    len: u32,
    kind: u32,
}

struct UpgradeEvents {
    tx: mpsc::SyncSender<io::Result<u32>>,
    headers: Vec<u16>,
    connected: AtomicBool,
}

struct SocketEvents {
    written: mpsc::SyncSender<io::Result<()>>,
    received: mpsc::SyncSender<io::Result<ReadStatus>>,
    outgoing: Mutex<Option<Vec<u8>>>,
    incoming: Mutex<Box<[u8; 8192]>>,
}

extern "system" fn upgrade_status(_: Raw, context: usize, status: u32, info: Raw, len: u32) {
    let ptr = context as *const UpgradeEvents;
    if ptr.is_null() {
        return;
    }
    // SAFETY: WinHTTP keeps the installed context reference until HANDLE_CLOSING.
    unsafe {
        if status == HANDLE_CLOSING {
            drop(Arc::from_raw(ptr));
        } else if matches!(status, CONNECTED_TO_SERVER | SENDING_REQUEST) {
            (*ptr).connected.store(true, Ordering::Release);
        } else if status == REQUEST_ERROR
            && !info.is_null()
            && len as usize >= std::mem::size_of::<AsyncResult>()
        {
            let error = (*info.cast::<AsyncResult>()).error;
            let _ = (*ptr)
                .tx
                .try_send(Err(io::Error::from_raw_os_error(error as i32)));
        } else if matches!(status, SENDREQUEST_COMPLETE | HEADERS_AVAILABLE) {
            (*ptr).connected.store(true, Ordering::Release);
            let _ = (*ptr).tx.try_send(Ok(status));
        }
    }
}

extern "system" fn socket_status(_: Raw, context: usize, status: u32, info: Raw, len: u32) {
    let ptr = context as *const SocketEvents;
    if ptr.is_null() {
        return;
    }
    // SAFETY: the context and its I/O buffers outlive all callbacks. WinHTTP
    // supplies the indicated status structure only for the duration of this call.
    unsafe {
        if status == HANDLE_CLOSING {
            drop(Arc::from_raw(ptr));
        } else if status == WRITE_COMPLETE {
            let _ = (*ptr).written.try_send(Ok(()));
        } else if status == READ_COMPLETE
            && !info.is_null()
            && len as usize >= std::mem::size_of::<ReadStatus>()
        {
            let _ = (*ptr).received.try_send(Ok(*info.cast::<ReadStatus>()));
        } else if status == REQUEST_ERROR
            && !info.is_null()
            && len as usize >= std::mem::size_of::<SocketError>()
        {
            let error = &*info.cast::<SocketError>();
            let result = io::Error::from_raw_os_error(error.result.error as i32);
            if error.operation == 0 {
                let _ = (*ptr).written.try_send(Err(result));
            } else {
                let _ = (*ptr).received.try_send(Err(result));
            }
        }
    }
}

fn register<T>(
    handle: &Handle,
    events: Arc<T>,
    callback: Callback,
    mask: u32,
) -> io::Result<usize> {
    // SAFETY: the handle has no pending operations. This Arc reference is
    // transferred to its HANDLE_CLOSING callback once the context is installed.
    unsafe {
        if WinHttpSetStatusCallback(handle.0, callback, mask | HANDLE_CLOSING | REQUEST_ERROR, 0)
            == usize::MAX
        {
            return Err(io::Error::last_os_error());
        }
        let raw = Arc::into_raw(events);
        let mut context = raw as usize;
        let result = check(WinHttpSetOption(
            handle.0,
            CONTEXT_VALUE,
            (&mut context as *mut usize).cast(),
            std::mem::size_of::<usize>() as u32,
        ));
        if result.is_err() {
            drop(Arc::from_raw(raw));
        }
        result.map(|()| context)
    }
}

fn expect_upgrade(
    rx: &mpsc::Receiver<io::Result<u32>>,
    status: u32,
    deadline: impl Fn() -> Instant,
) -> io::Result<()> {
    loop {
        let remaining = deadline().saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match rx.recv_timeout(remaining.min(CANCEL_POLL)) {
            Ok(Ok(actual)) if actual == status => return Ok(()),
            Ok(Ok(_)) => return Err(io::ErrorKind::InvalidData.into()),
            Ok(Err(error)) => return Err(error),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::ErrorKind::BrokenPipe.into())
            }
        }
    }
}

pub(super) fn perform_upgrade(
    request: &Handle,
    headers: Vec<u16>,
    flags: u32,
    budget: Duration,
    connect_budget: Duration,
) -> Result<(), UpgradeError> {
    let (tx, rx) = mpsc::sync_channel(1);
    let events = Arc::new(UpgradeEvents {
        tx,
        headers,
        connected: AtomicBool::new(false),
    });
    let context = register(
        request,
        events.clone(),
        upgrade_status,
        CONNECTED_TO_SERVER | SENDING_REQUEST | SENDREQUEST_COMPLETE | HEADERS_AVAILABLE,
    )?;
    let started = Instant::now();
    let deadline = started + budget;
    let connect_deadline = started + connect_budget;
    let asynchronous = flags & ASYNC != 0;
    let connected = || events.connected.load(Ordering::Acquire);
    let initiated = |result| match check(result) {
        Err(error) if asynchronous && error.raw_os_error() == Some(IO_PENDING as i32) => Ok(()),
        result => result,
    };
    // SAFETY: the callback context owns the request headers through handle
    // close. Async receive begins after send completion.
    unsafe {
        let sent = initiated(WinHttpSendRequest(
            request.0,
            events.headers.as_ptr(),
            (events.headers.len() - 1) as u32,
            null_mut(),
            0,
            0,
            context,
        ))
        .and_then(|()| {
            if !asynchronous {
                return Ok(());
            }
            expect_upgrade(&rx, SENDREQUEST_COMPLETE, || {
                if connected() {
                    deadline
                } else {
                    connect_deadline
                }
            })
        });
        sent.map_err(|error| UpgradeError {
            connect_failed: !connected()
                && (error.kind() == io::ErrorKind::TimedOut
                    || error
                        .raw_os_error()
                        .is_some_and(|code| code == 12002 || proxy::connect_failed(code as u32))),
            error,
        })?;
        initiated(WinHttpReceiveResponse(request.0, null_mut()))?;
    }
    if asynchronous {
        expect_upgrade(&rx, HEADERS_AVAILABLE, || deadline)?;
    }
    Ok(())
}

fn pending(result: u32) -> io::Result<()> {
    if matches!(result, 0 | IO_PENDING) {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

pub(super) struct MediaWss {
    pub(super) socket: MediaSocket,
    _connection: Handle,
    _session: UpgradeSession,
}

impl MediaWss {
    pub(super) fn connect(origin: &str) -> io::Result<Self> {
        let (host, port) = authority(origin).ok_or(io::ErrorKind::InvalidInput)?;
        Self::connect_at(host, port, SECURE)
    }

    fn connect_at(host: &str, port: u16, flags: u32) -> io::Result<Self> {
        let (request, connection, session) =
            websocket_request_at(host, port, "/_relay/frames", ASYNC, flags)?;
        // SAFETY: the upgraded request was validated and the socket gets its own context.
        let socket = Handle::new(unsafe { WinHttpWebSocketCompleteUpgrade(request.0, 0) })?;
        let (written, send_done) = mpsc::sync_channel(1);
        let (received, read_done) = mpsc::sync_channel(1);
        let events = Arc::new(SocketEvents {
            written,
            received,
            outgoing: Mutex::new(None),
            incoming: Mutex::new(Box::new([0; 8192])),
        });
        register(
            &socket,
            events.clone(),
            socket_status,
            READ_COMPLETE | WRITE_COMPLETE,
        )?;
        Ok(Self {
            socket: MediaSocket {
                handle: Mutex::new(Some(socket)),
                events,
                send_done: Mutex::new(send_done),
                read_done: Mutex::new(read_done),
            },
            _connection: connection,
            _session: session,
        })
    }
}

pub(super) struct MediaSocket {
    handle: Mutex<Option<Handle>>,
    events: Arc<SocketEvents>,
    send_done: Mutex<mpsc::Receiver<io::Result<()>>>,
    read_done: Mutex<mpsc::Receiver<io::Result<ReadStatus>>>,
}

// SAFETY: submissions on this async handle and taking ownership for close are
// serialized by `handle`. Each direction has one operation in flight and its
// buffers remain owned by the callback context until WinHTTP stops using them.
unsafe impl Sync for MediaSocket {}

impl MediaSocket {
    fn submit(&self, operation: impl FnOnce(Raw) -> u32) -> io::Result<()> {
        let handle = self.handle.lock().map_err(|_| io::ErrorKind::BrokenPipe)?;
        pending(operation(
            handle.as_ref().ok_or(io::ErrorKind::BrokenPipe)?.0,
        ))
    }

    pub(super) fn abort(&self) {
        let handle = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(handle);
    }

    fn completion<T>(
        &self,
        rx: &mpsc::Receiver<io::Result<T>>,
        deadline: Option<Instant>,
        live: impl Fn() -> bool,
    ) -> io::Result<T> {
        loop {
            if !live()
                || self
                    .handle
                    .lock()
                    .map_err(|_| io::ErrorKind::BrokenPipe)?
                    .is_none()
            {
                self.abort();
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            match rx.recv_timeout(CANCEL_POLL) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout)
                    if deadline.is_none_or(|end| Instant::now() < end) =>
                {
                    ()
                }
                Err(_) => {
                    self.abort();
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
        }
    }

    pub(super) fn send_binary(
        &self,
        bytes: &[u8],
        commit: Option<&MediaCommit<'_>>,
        live: impl Fn() -> bool,
    ) -> io::Result<()> {
        if bytes.len() > 262_144 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let done = self
            .send_done
            .lock()
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        let mut buffer = self
            .events
            .outgoing
            .lock()
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        if buffer.is_some() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let raw = buffer.insert(bytes.to_vec());
        // SAFETY: no other writer can replace this buffer until completion. On
        // cancellation it stays in the callback context until HANDLE_CLOSING.
        let post = || {
            self.submit(|handle| unsafe {
                WinHttpWebSocketSend(
                    handle,
                    BINARY_MESSAGE,
                    raw.as_ptr().cast(),
                    raw.len() as u32,
                )
            })
        };
        let pending = match commit {
            Some(commit) => commit.submit(post),
            None => post(),
        };
        if let Err(error) = pending {
            *buffer = None;
            return Err(error);
        }
        drop(buffer);
        self.completion(&done, Some(Instant::now() + TIMEOUT), || {
            live() && commit.is_none_or(|commit| commit.check().is_ok())
        })?;
        self.events
            .outgoing
            .lock()
            .map_err(|_| io::ErrorKind::BrokenPipe)?
            .take();
        Ok(())
    }

    pub(super) fn receive_binary(
        &self,
        pending: &mut Vec<u8>,
        live: impl Fn() -> bool,
    ) -> io::Result<Option<Vec<u8>>> {
        let done = self
            .read_done
            .lock()
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        loop {
            let mut buffer = self
                .events
                .incoming
                .lock()
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
            // SAFETY: the fixed allocation cannot be reused or read before the
            // completion callback. Async receive takes null synchronous outputs.
            self.submit(|handle| unsafe {
                WinHttpWebSocketReceive(
                    handle,
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    null_mut(),
                    null_mut(),
                )
            })?;
            drop(buffer);
            let status = self.completion(&done, None, &live)?;
            if status.kind == CLOSE_BUFFER {
                return Ok(None);
            }
            let len = status.len as usize;
            let buffer = self
                .events
                .incoming
                .lock()
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
            if !matches!(status.kind, BINARY_MESSAGE | BINARY_FRAGMENT)
                || len > buffer.len()
                || pending.len() + len > LIMIT
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            pending.extend_from_slice(&buffer[..len]);
            if status.kind == BINARY_MESSAGE {
                return Ok(Some(std::mem::take(pending)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn async_media_socket_roundtrip_and_abort_use_native_callbacks() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::scope(|scope| {
            let peer = scope.spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut accept = None;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" { break; }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("sec-websocket-key") {
                            accept = Some(crate::mobile_ws::accept_key(value.trim()));
                        }
                    }
                }
                write!(stream, "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {}\r\nSec-WebSocket-Protocol: nx.relay.v1\r\n\r\n", accept.unwrap()).unwrap();
                let mut frames = crate::mobile_ws::Frames::new(true, 65536);
                for value in [0x41, 0x42] {
                    let msg = frames.recv(&mut stream, Instant::now() + TIMEOUT).unwrap();
                    assert_eq!(msg.body, vec![value; 48 * 1024]);
                    crate::mobile_ws::send(&mut stream, 2, &[value], false).unwrap();
                }
                use std::io::Read;
                match stream.read(&mut [0u8]) {
                    Ok(0) => (),
                    Err(error) if error.kind() == io::ErrorKind::ConnectionReset => (),
                    other => panic!("media socket remained open after abort: {other:?}"),
                }
            });
            let media = MediaWss::connect_at("127.0.0.1", port, 0).unwrap();
            for value in [0x41, 0x42] {
                media
                    .socket
                    .send_binary(&vec![value; 48 * 1024], None, || true)
                    .unwrap();
                assert_eq!(
                    media
                        .socket
                        .receive_binary(&mut Vec::new(), || true)
                        .unwrap(),
                    Some(vec![value])
                );
            }
            std::thread::scope(|scope| {
                let (polling, started) = mpsc::sync_channel(1);
                let socket = &media.socket;
                let reader = scope.spawn(move || {
                    socket.receive_binary(&mut Vec::new(), || {
                        let _ = polling.try_send(());
                        true
                    })
                });
                started.recv_timeout(TIMEOUT).unwrap();
                socket.abort();
                assert!(reader.join().unwrap().is_err());
            });
            let callback_context = Arc::downgrade(&media.socket.events);
            drop(media);
            peer.join().unwrap();
            let deadline = Instant::now() + TIMEOUT;
            while callback_context.strong_count() != 0 && Instant::now() < deadline {
                std::thread::sleep(CANCEL_POLL);
            }
            assert_eq!(
                callback_context.strong_count(),
                0,
                "handle closing retained the I/O buffers"
            );
        });
    }
}
