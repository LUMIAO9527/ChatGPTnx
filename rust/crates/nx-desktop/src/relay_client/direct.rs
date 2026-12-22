//! An optional, receive-only video path for a paired relay viewer.
//! No STUN server or remote candidates: only answer same-network ICE checks.
use std::{
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    time::{Duration, Instant},
};
use str0m::{
    change::SdpOffer,
    channel::ChannelId,
    net::{Protocol, Receive},
    Candidate, Event, Input, Output, Rtc,
};
type Network = (Ipv4Addr, u32, u32);
pub(super) type Routes = [Option<Network>; 2];

pub(super) struct Peer {
    rtc: Rtc,
    socket: UdpSocket,
    network: Network,
    channel: Option<ChannelId>,
    until: Instant,
}
impl Peer {
    pub fn answer(network: Network, sdp: &str) -> Option<(Self, String)> {
        if sdp.len() > 4096
            || sdp.lines().filter(|l| l.starts_with("m=")).count() != 1
            || !sdp.contains("m=application ")
            || sdp.contains("a=candidate:")
        {
            return None;
        }
        let offer = SdpOffer::from_sdp_string(sdp).ok()?;
        let socket = UdpSocket::bind((network.0, 0)).ok()?;
        socket.set_nonblocking(true).ok()?;
        let now = Instant::now();
        let mut rtc = Rtc::builder().set_ice_lite(true).build(now);
        rtc.add_local_candidate(Candidate::host(socket.local_addr().ok()?, "udp").ok()?)?;
        let answer = rtc.sdp_api().accept_offer(offer).ok()?.to_sdp_string();
        Some((
            Self {
                rtc,
                socket,
                network,
                channel: None,
                until: now + Duration::from_secs(8),
            },
            answer,
        ))
    }
    fn allowed(&self, peer: SocketAddr) -> bool {
        matches!(peer,SocketAddr::V4(p) if u32::from(*p.ip()) & self.network.2 == self.network.1)
    }
    pub fn poll(&mut self) -> bool {
        let mut buf = [0; 2048];
        let Ok(destination) = self.socket.local_addr() else {
            return false;
        };
        for _ in 0..256 {
            match self.rtc.poll_output() {
                Ok(Output::Transmit(t)) => {
                    if !self.allowed(t.destination) {
                        return false;
                    }
                    let _ = self.socket.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(Event::ChannelOpen(id, label))) if label == "nx-video" => {
                    self.channel = Some(id);
                }
                Ok(Output::Event(Event::ChannelClose(_))) | Err(_) => return false,
                Ok(Output::Event(Event::ChannelData(data))) => {
                    if Some(data.id) == self.channel && data.data == b"alive" {
                        self.until = Instant::now() + Duration::from_secs(3);
                    }
                }
                Ok(Output::Timeout(t)) => {
                    let now = Instant::now();
                    if now >= self.until {
                        return false;
                    }
                    let input = match self.socket.recv_from(&mut buf) {
                        Ok((n, source)) => {
                            if !self.allowed(source) {
                                continue;
                            }
                            let Ok(contents) = (&buf[..n]).try_into() else {
                                continue;
                            };
                            Input::Receive(
                                now,
                                Receive {
                                    proto: Protocol::Udp,
                                    source,
                                    destination,
                                    contents,
                                },
                            )
                        }
                        Err(_) if now >= t => Input::Timeout(now),
                        Err(_) => break,
                    };
                    if self.rtc.handle_input(input).is_err() {
                        return false;
                    }
                }
                _ => {}
            }
        }
        true
    }
    pub fn send(&mut self, context: &str, tx: u64, payload: &str) -> bool {
        let Some(mut ch) = self.channel.and_then(|id| self.rtc.channel(id)) else {
            return false;
        };
        if payload.len() > 384000 || ch.buffered_amount() > 128000 {
            return false;
        }
        let chunks = payload.as_bytes().chunks(14000);
        let count = chunks.len();
        for (i, part) in chunks.enumerate() {
            let mut buf = format!("{context} {tx} {i} {count} ").into_bytes();
            buf.extend_from_slice(part);
            if !matches!(ch.write(true, &buf), Ok(true)) {
                return false;
            }
        }
        true
    }
}

#[test]
#[ignore = "requires a live browser offer on stdin"]
fn browser_direct_probe() {
    use std::io::BufRead;
    let line = std::io::stdin().lock().lines().next().unwrap().unwrap();
    let ip: Ipv4Addr = std::env::var("NX_TEST_IP").unwrap().parse().unwrap();
    let (mut peer, answer) =
        Peer::answer((ip, u32::from(ip), u32::MAX), &line.replace('|', "\r\n")).unwrap();
    println!("\nANSWER {}", answer.replace("\r\n", "|"));
    let end = Instant::now() + Duration::from_secs(9);
    let mut sent = false;
    while Instant::now() < end && peer.poll() {
        if !sent {
            sent = peer.send("probe", 7, &"a".repeat(70000));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(sent);
}
