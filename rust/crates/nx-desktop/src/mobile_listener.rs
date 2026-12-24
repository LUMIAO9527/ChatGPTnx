use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use crate::mobile_http::{Mode, Request, Response};
use crate::mobile_ws::Listener;

pub struct ListenerTask {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
    requests: mpsc::Receiver<Incoming>,
    pub(crate) address: SocketAddr,
    pub origin: String,
    pub mode: Mode,
    pub(crate) network: Option<(std::net::Ipv4Addr, u32, u32)>,
}

pub(crate) struct Incoming {
    pub request: Request,
    pub peer: String,
    pub deadline: std::time::Instant,
    pub reply: mpsc::SyncSender<Response>,
}

impl ListenerTask {
    pub fn start(listener: Listener) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        let (send, requests) = mpsc::sync_channel(4);
        let stop = Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        let address = listener.addr()?;
        let origin = listener.origin.clone();
        let mode = listener.mode;
        let network = listener.direct_network();
        let thread = thread::Builder::new()
            .name("nx-mobile-listener".into())
            .spawn(move || {
                let active = Arc::new(AtomicUsize::new(0));
                while !running.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, peer)) if active.load(Ordering::Acquire) < 16 => {
                            let send = send.clone();
                            let active = active.clone();
                            active.fetch_add(1, Ordering::AcqRel);
                            let worker = Connection(active);
                            let _ = thread::Builder::new()
                                .name("nx-mobile-request".into())
                                .spawn(move || {
                                    let _worker = worker;
                                    let _ = receive(stream, peer.to_string(), mode, &send);
                                });
                        }
                        Ok((mut stream, _)) => {
                            let _ = Response::error(503).write(&mut stream, mode);
                        }
                        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => continue,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20))
                        }
                        Err(_) => break,
                    }
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
            requests,
            address,
            network,
            origin,
            mode,
        })
    }

    pub(crate) fn receive(&self) -> Option<Incoming> {
        self.requests.try_recv().ok()
    }

    pub(crate) fn release_socket(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Drop for ListenerTask {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

struct Connection(Arc<AtomicUsize>);
impl Drop for Connection {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn receive(
    mut stream: TcpStream,
    peer: String,
    mode: Mode,
    send: &mpsc::SyncSender<Incoming>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(4)))?;
    let request = match Request::read(&mut stream) {
        Ok(request) => request,
        Err(code) => return Response::error(code).write(&mut stream, mode),
    };
    let (reply, response) = mpsc::sync_channel(1);
    if send
        .try_send(Incoming {
            request,
            peer,
            reply,
            deadline: std::time::Instant::now() + Duration::from_secs(4),
        })
        .is_err()
    {
        return Response::error(503).write(&mut stream, mode);
    }
    match response.recv_timeout(Duration::from_secs(4)) {
        Ok(response) => response.serve(stream, mode),
        Err(_) => Response::error(503).write(&mut stream, mode),
    }
}
