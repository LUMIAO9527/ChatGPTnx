use super::{CurlError, Route};
use curl::easy::Easy;
use curl::multi::{Multi, WaitFd};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(25);
const MAX_CONNECT_HEAD: usize = 8192;
// curl-sys does not expose CURLINFO_ACTIVESOCKET (CURLINFO_SOCKET + 44).
const ACTIVE_SOCKET: curl_sys::CURLINFO = 0x500000 + 44;

/// Establishes the external CONNECT before the origin client starts TLS.
/// A one-use loopback listener lets WinHTTP or system curl use that stream
/// while keeping the original HTTPS or WSS hostname for TLS validation.
pub struct ConnectTunnel {
    route: Route,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ConnectTunnel {
    pub fn prepare(
        route: &Route,
        host: &str,
        port: u16,
        budget: Duration,
    ) -> Result<Option<Self>, (io::Error, bool)> {
        Self::prepare_cancellable(route, host, port, budget, || false)
    }

    pub fn prepare_cancellable(
        route: &Route,
        host: &str,
        port: u16,
        budget: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<Self>, (io::Error, bool)> {
        let Some(proxy) = route.endpoint.as_deref() else {
            return Ok(None);
        };
        match Self::open(
            route,
            proxy,
            host,
            port,
            budget,
            Duration::from_secs(2),
            cancelled,
        ) {
            // Leave integrated proxy authentication to WinHTTP for named proxies.
            Err(CurlError::ProxyResponse(407)) if route.curl_proxy().is_none() => Ok(None),
            result => result.map(Some).map_err(|error| {
                let kind = match error {
                    CurlError::Connect => io::ErrorKind::NotConnected,
                    CurlError::ConnectTimeout | CurlError::Timeout => io::ErrorKind::TimedOut,
                    CurlError::Protocol => io::ErrorKind::InvalidInput,
                    CurlError::Cancelled => io::ErrorKind::Interrupted,
                    _ => io::ErrorKind::PermissionDenied,
                };
                (kind.into(), error.can_fallback())
            }),
        }
    }

    pub(super) fn open(
        route: &Route,
        proxy: &str,
        host: &str,
        port: u16,
        budget: Duration,
        connect_limit: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<Self, CurlError> {
        let started = Instant::now();
        let authority = format!("{host}:{port}");
        let remote = connect(
            proxy,
            &authority,
            (budget / 2).min(connect_limit),
            cancelled,
        )?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| CurlError::Other)?;
        listener
            .set_nonblocking(true)
            .map_err(|_| CurlError::Other)?;
        let endpoint = format!(
            "http://{}",
            listener.local_addr().map_err(|_| CurlError::Other)?
        );
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = thread::Builder::new()
            .name("nx-proxy-tunnel".into())
            .spawn(move || {
                if let Ok(local) = accept(&listener, &authority, started + budget, &worker_stop) {
                    drop(listener);
                    let _ = forward(local, remote, &worker_stop);
                }
            })
            .map_err(|_| CurlError::Other)?;
        Ok(Self {
            route: Route {
                mode: route.mode,
                endpoint: Some(endpoint),
            },
            stop,
            worker: Some(worker),
        })
    }

    pub fn route(&self) -> &Route {
        &self.route
    }
}

impl Drop for ConnectTunnel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn connect(
    proxy: &str,
    authority: &str,
    budget: Duration,
    cancelled: impl Fn() -> bool,
) -> Result<Easy, CurlError> {
    if cancelled() {
        return Err(CurlError::Cancelled);
    }
    if budget.is_zero() {
        return Err(CurlError::Timeout);
    }
    let mut remote = Easy::new();
    let scheme = proxy.split_once("://").map_or("http", |(scheme, _)| scheme);
    // The URL selects the destination for CONNECT. The TLS exchange with
    // that destination starts afterwards on WinHTTP's original hostname.
    remote
        .url(&format!("http://{authority}/"))
        .and_then(|()| remote.proxy(proxy))
        .and_then(|()| remote.proxy_port(super::proxy_default_port(scheme)))
        .and_then(|()| remote.noproxy(""))
        .and_then(|()| remote.http_proxy_tunnel(true))
        .and_then(|()| remote.connect_only(true))
        .and_then(|()| remote.connect_timeout(budget))
        .and_then(|()| remote.timeout(budget))
        .and_then(|()| remote.progress(true))
        .map_err(|_| CurlError::Protocol)?;
    let result = {
        let mut transfer = remote.transfer();
        transfer
            .progress_function(|_, _, _, _| !cancelled())
            .map_err(|_| CurlError::Other)?;
        transfer.perform()
    };
    if let Err(error) = result {
        let connect_code = remote.http_connectcode().unwrap_or_default();
        if connect_code >= 300 {
            return Err(CurlError::ProxyResponse(connect_code as u16));
        }
        return Err(match error.code() {
            curl_sys::CURLE_OPERATION_TIMEDOUT if connect_code == 0 => CurlError::ConnectTimeout,
            curl_sys::CURLE_OPERATION_TIMEDOUT => CurlError::Timeout,
            curl_sys::CURLE_COULDNT_RESOLVE_PROXY | curl_sys::CURLE_COULDNT_CONNECT
                if connect_code == 0 =>
            {
                CurlError::Connect
            }
            curl_sys::CURLE_PEER_FAILED_VERIFICATION => CurlError::Certificate,
            curl_sys::CURLE_ABORTED_BY_CALLBACK => CurlError::Cancelled,
            _ => CurlError::Other,
        });
    }
    remote.progress(false).map_err(|_| CurlError::Other)?;
    Ok(remote)
}

fn accept(
    listener: &TcpListener,
    authority: &str,
    deadline: Instant,
    stop: &AtomicBool,
) -> io::Result<TcpStream> {
    let cancelled = || stop.load(Ordering::Acquire) || Instant::now() >= deadline;
    let mut local = loop {
        if cancelled() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match listener.accept() {
            Ok((local, _)) => break local,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL),
            Err(error) => return Err(error),
        }
    };
    local.set_nonblocking(false)?;
    local.set_read_timeout(Some(POLL))?;
    local.set_write_timeout(Some(POLL))?;
    local.set_nodelay(true)?;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if cancelled() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if head.len() >= MAX_CONNECT_HEAD {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut byte = [0];
        match local.read(&mut byte) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(_) => head.push(byte[0]),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                ()
            }
            Err(error) => return Err(error),
        }
    }
    let first = head.split(|&byte| byte == b'\n').next().unwrap_or_default();
    let expected = format!("CONNECT {authority} ");
    if !matches!(
        first.strip_prefix(expected.as_bytes()),
        Some(b"HTTP/1.1\r" | b"HTTP/1.0\r")
    ) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    local.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
    local.set_nonblocking(true)?;
    Ok(local)
}

struct Buffer {
    bytes: Box<[u8]>,
    written: usize,
    filled: usize,
}

impl Buffer {
    fn new() -> Self {
        Self {
            bytes: vec![0; 16 * 1024].into_boxed_slice(),
            written: 0,
            filled: 0,
        }
    }

    fn empty(&self) -> bool {
        self.written == self.filled
    }

    fn pump(
        &mut self,
        read: impl FnOnce(&mut [u8]) -> io::Result<usize>,
        write: impl FnOnce(&[u8]) -> io::Result<usize>,
    ) -> io::Result<Option<bool>> {
        let mut progress = false;
        if self.empty() {
            match read(&mut self.bytes) {
                Ok(0) => return Ok(None),
                Ok(size) => {
                    self.written = 0;
                    self.filled = size;
                    progress = true;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(Some(false)),
                Err(error) => return Err(error),
            }
        }
        match write(&self.bytes[self.written..self.filled]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(size) => {
                self.written += size;
                progress = true;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => (),
            Err(error) => return Err(error),
        }
        Ok(Some(progress))
    }
}

fn curl_io(error: curl::Error) -> io::Error {
    if error.is_again() {
        io::ErrorKind::WouldBlock.into()
    } else {
        io::ErrorKind::ConnectionAborted.into()
    }
}

fn forward(mut local: TcpStream, mut remote: Easy, stop: &AtomicBool) -> io::Result<()> {
    let mut upstream = curl_sys::CURL_SOCKET_BAD;
    // SAFETY: the active curl handle owns this socket; the output is a
    // writable curl_socket_t and is only used for readiness notifications.
    let result = unsafe { curl_sys::curl_easy_getinfo(remote.raw(), ACTIVE_SOCKET, &mut upstream) };
    if result != curl_sys::CURLE_OK || upstream == curl_sys::CURL_SOCKET_BAD {
        return Err(io::ErrorKind::NotConnected.into());
    }
    let poll = Multi::new();
    let mut sockets = [WaitFd::new(), WaitFd::new()];
    sockets[0].set_fd(local.as_raw_socket() as curl_sys::curl_socket_t);
    sockets[1].set_fd(upstream);
    let mut outgoing = Buffer::new();
    let mut incoming = Buffer::new();
    while !stop.load(Ordering::Acquire) {
        let Some(sent) = outgoing.pump(
            |buf| local.read(buf),
            |buf| remote.send(buf).map_err(curl_io),
        )?
        else {
            break;
        };
        let Some(received) = incoming.pump(
            |buf| remote.recv(buf).map_err(curl_io),
            |buf| local.write(buf),
        )?
        else {
            break;
        };
        if !sent && !received {
            sockets[0]
                .poll_on_read(outgoing.empty())
                .poll_on_write(!incoming.empty());
            sockets[1]
                .poll_on_read(incoming.empty())
                .poll_on_write(!outgoing.empty());
            poll.wait(&mut sockets, POLL)
                .map_err(|_| io::ErrorKind::ConnectionAborted)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accept_proxy(proxy: TcpListener) -> TcpStream {
        let timeout = Duration::from_secs(3);
        let deadline = Instant::now() + timeout;
        proxy.set_nonblocking(true).unwrap();
        loop {
            match proxy.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(timeout)).unwrap();
                    return stream;
                }
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::sleep(POLL);
                }
                Err(error) => panic!("expected a connection to the proxy fixture: {error}"),
            }
        }
    }

    #[test]
    fn http_proxy_connect_timeout_permits_one_direct_attempt() {
        use super::super::{curl, send, take_mode, Mode};
        use std::io::{BufRead, BufReader};

        for response in [
            None,
            Some("HTTP/1.1 200 Connection Established\r\n\r\n"),
            Some("HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n"),
        ] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let route =
                Route::test_proxy(&format!("http://u:p@{}", listener.local_addr().unwrap()));
            let (release, hold) = std::sync::mpsc::channel();
            let budget = Duration::from_secs(2);
            thread::scope(|scope| {
                let peer = scope.spawn(move || {
                    let mut peer = accept_proxy(listener);
                    let mut reader = BufReader::new(&mut peer);
                    let mut head = String::new();
                    while !head.ends_with("\r\n\r\n") {
                        assert!(reader.read_line(&mut head).unwrap() > 0);
                    }
                    assert!(head.starts_with("CONNECT relay.invalid:443 "));
                    if let Some(response) = response {
                        peer.write_all(response.as_bytes()).unwrap();
                    }
                    hold.recv_timeout(Duration::from_secs(4)).unwrap();
                });
                let mut attempts = Vec::new();
                let result = send(route, budget, |route, budget| {
                    attempts.push(route.mode);
                    if route.mode == Mode::Fallback {
                        return Err((CurlError::Timeout, true));
                    }
                    curl(
                        route,
                        "GET",
                        "https://relay.invalid/",
                        &[],
                        &[],
                        1024,
                        budget,
                        || false,
                        &mut || {},
                    )
                    .map_err(|error| (error, error.can_fallback()))
                });
                release.send(()).unwrap();
                peer.join().unwrap();
                assert!(result.is_err());
                if response.is_none() {
                    assert_eq!(attempts, [Mode::Env, Mode::Fallback]);
                    assert_eq!(take_mode(), Some(Mode::Fallback));
                } else {
                    assert_eq!(attempts, [Mode::Env]);
                    assert_eq!(take_mode(), Some(Mode::Env));
                }
            });
        }
    }

    #[test]
    fn socks5_hostname_tunnel_forwards_binary_bytes_in_both_directions() {
        let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let route = Route::test_proxy(&format!("socks5h://{}", proxy.local_addr().unwrap()));
        thread::scope(|scope| {
            let peer = scope.spawn(move || {
                let mut tunnel = accept_proxy(proxy);
                let mut auth = [0; 2];
                tunnel.read_exact(&mut auth).unwrap();
                assert_eq!(auth[0], 5);
                let mut methods = vec![0; auth[1].into()];
                tunnel.read_exact(&mut methods).unwrap();
                assert!(methods.contains(&0));
                tunnel.write_all(&[5, 0]).unwrap();
                let mut connect = [0; 5];
                tunnel.read_exact(&mut connect).unwrap();
                assert_eq!(connect[..4], [5, 1, 0, 3]);
                let mut destination = vec![0; usize::from(connect[4]) + 2];
                tunnel.read_exact(&mut destination).unwrap();
                assert_eq!(destination, b"relay.test\x01\xbb");
                tunnel.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).unwrap();
                let mut payload = [0; 4];
                tunnel.read_exact(&mut payload).unwrap();
                assert_eq!(payload, [0, 255, 7, 13]);
                tunnel.write_all(&[255, 0, 5, 10]).unwrap();
            });
            let tunnel = ConnectTunnel::prepare(&route, "relay.test", 443, Duration::from_secs(4))
                .unwrap()
                .unwrap();
            let endpoint = tunnel
                .route()
                .endpoint
                .as_deref()
                .unwrap()
                .strip_prefix("http://")
                .unwrap();
            let mut local = TcpStream::connect(endpoint).unwrap();
            local
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            local
                .write_all(b"CONNECT relay.test:443 HTTP/1.1\r\nHost: relay.test:443\r\n\r\n")
                .unwrap();
            let expected = b"HTTP/1.1 200 Connection Established\r\n\r\n";
            let mut head = vec![0; expected.len()];
            local.read_exact(&mut head).unwrap();
            assert_eq!(&head, expected);
            local.write_all(&[0, 255, 7, 13]).unwrap();
            let mut payload = [0; 4];
            local.read_exact(&mut payload).unwrap();
            assert_eq!(payload, [255, 0, 5, 10]);
            peer.join().unwrap();
        });
    }

    #[test]
    fn an_http_proxy_denial_is_not_a_route_failure() {
        let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let route = Route::test_proxy(&format!(
            "http://fixture:fixture@{}",
            proxy.local_addr().unwrap()
        ));
        thread::scope(|scope| {
            scope.spawn(move || {
                use std::io::{BufRead, BufReader};
                let mut stream = accept_proxy(proxy);
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut request).unwrap() > 0);
                }
                assert!(request.starts_with("CONNECT relay.test:443 "));
                assert!(request.contains("Proxy-Authorization: Basic "));
                stream
                    .write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
            });
            let Err((error, retry)) =
                ConnectTunnel::prepare(&route, "relay.test", 443, Duration::from_secs(3))
            else {
                panic!("proxy denial accepted");
            };
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(!retry);
        });
    }
}
