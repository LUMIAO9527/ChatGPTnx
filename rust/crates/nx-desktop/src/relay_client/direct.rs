//! Transfer the existing pairing to a DTLS channel authenticated by the encrypted SDP exchange.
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
    media_channel: Option<ChannelId>,
    until: Instant,
    inbox: std::collections::VecDeque<Json>,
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
                media_channel: None,
                inbox: Default::default(),
                until: now + Duration::from_secs(8),
            },
            answer,
        ))
    }
    fn allowed(&self, peer: SocketAddr) -> bool {
        matches!(peer,SocketAddr::V4(p) if u32::from(*p.ip()) & self.network.2 == self.network.1)
    }
    pub fn poll(&mut self) -> bool {
        if Instant::now() >= self.until {
            return false;
        }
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
                Ok(Output::Event(Event::ChannelOpen(id, label))) if label == "nx-control-v2" => {
                    if self.channel.is_some() {
                        return false;
                    }
                    self.channel = Some(id);
                }
                Ok(Output::Event(Event::ChannelOpen(id, label))) if label == "nx-media-v1" => {
                    self.media_channel = Some(id);
                }
                Ok(Output::Event(Event::ChannelClose(id))) if self.media_channel == Some(id) => {
                    self.media_channel = None;
                }
                Ok(Output::Event(Event::ChannelClose(_))) | Err(_) => return false,
                Ok(Output::Event(Event::ChannelData(data))) => {
                    if Some(data.id) != self.channel
                        || data.data.len() > 8192
                        || self.inbox.len() >= 64
                    {
                        return false;
                    }
                    let Ok(message) = Json::parse_bytes(&data.data) else {
                        return false;
                    };
                    if message.str_at("op") == Some("beat") {
                        self.until = Instant::now() + Duration::from_secs(11);
                    } else {
                        self.inbox.push_back(message)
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
    fn write(&mut self, bytes: &[u8]) -> Result<(), ()> {
        let mut ch = self.rtc.channel(self.channel.ok_or(())?).ok_or(())?;
        if ch.buffered_amount() > 1024 * 1024 || !matches!(ch.write(true, bytes), Ok(true)) {
            return Err(());
        }
        Ok(())
    }
    fn reply(&mut self, value: Json) -> Result<(), ()> {
        self.write(&value.to_bytes().map_err(|_| ())?)
    }
    fn frame(
        &mut self,
        id: u32,
        data: &[u8],
        commit: &crate::remote_media_channel::MediaCommit<'_>,
    ) -> std::io::Result<()> {
        if data.is_empty() || data.len() > 524288 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let parts = data.chunks(14000);
        let n = parts.len();
        let budget = if self.media_channel.is_some() {
            256 * 1024 + 1024
        } else {
            768 * 1024
        };
        let mut channel = self
            .media_channel
            .or(self.channel)
            .and_then(|id| self.rtc.channel(id))
            .ok_or(std::io::ErrorKind::WouldBlock)?;
        if channel.buffered_amount().saturating_add(data.len() + n * 7) > budget {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        let packets: Vec<_> = parts
            .enumerate()
            .map(|(i, part)| {
                let mut packet = vec![0, i as u8, n as u8];
                packet.extend_from_slice(&id.to_be_bytes());
                packet.extend_from_slice(part);
                packet
            })
            .collect();
        commit.submit(|| {
            for packet in packets {
                if !matches!(channel.write(true, &packet), Ok(true)) {
                    return Err(std::io::ErrorKind::BrokenPipe.into());
                }
            }
            Ok(())
        })
    }
}
use super::{control_list, Desktop, Json, Mobile, RelayChannel};
use crate::remote_media_channel::Connection;

pub(crate) struct Session {
    peer: Peer,
    standby: Option<Peer>,
    retiring: Option<Instant>,
    control: RelayChannel,
    origin: String,
    host: String,
    frames: Option<(u32, Connection)>,
    last: u32,
}
impl<C: super::Counters> super::Client<C> {
    pub(crate) fn promote(&mut self) -> Option<Session> {
        let (owner, peer) = self.direct.as_mut()?;
        if !peer.poll()
            || !self.channels.get(owner).is_some_and(|c| {
                c.control && c.auth.live() && c.connection.is_some() && Instant::now() < c.deadline
            })
        {
            self.direct = None;
            return None;
        }
        let request = peer.inbox.pop_front()?;
        let (id, mut peer) = self.direct.take()?;
        let control = self.channels.get(&id)?;
        if request.str_at("op") != Some("take") || !control.auth.verify(&request) {
            return None;
        }
        // No replay of outstanding input. An existing frame socket is retired
        // and reopened on the ordered data channel with a new frame proof.
        let slot = control.slot.clone();
        peer.write(br#"{"op":"ready"}"#).ok()?;
        let control = self.channels.remove(&id)?;
        self.channels.retain(|_, c| c.control || c.slot != slot);
        self.transferred = Some(id);
        Some(Session {
            origin: self.origin.clone(),
            host: self.host.clone(),
            peer,
            standby: None,
            retiring: None,
            control,
            frames: None,
            last: 0,
        })
    }
}
impl Session {
    #[cfg(windows)]
    pub(crate) fn has_pending_fragments(&self) -> bool {
        self.frames
            .as_ref()
            .is_some_and(|(_, connection)| connection.has_pending_fragments())
    }

    pub(crate) fn revoke(&mut self) {
        let _ = self.peer.write(br#"{"type":"revoked"}"#);
        self.peer.poll();
    }

    pub(crate) fn matches_reconnect(&self, origin: &str, host: &str) -> bool {
        self.origin == origin && self.host == host && self.control.auth.live()
    }

    pub(crate) fn poll(
        &mut self,
        mobile: &mut Mobile,
        desktop: &mut impl Desktop,
        now: u64,
        routes: Routes,
    ) -> Result<(), ()> {
        if !self.control.auth.live() {
            self.revoke();
            return Err(());
        }
        if let Some(mut backup) = self.standby.take() {
            if routes.contains(&Some(backup.network)) && backup.poll() {
                if let Some(take) = backup.inbox.pop_front() {
                    if take.str_at("op") == Some("take") && self.control.auth.verify(&take) {
                        // Never replay gestures or queued input across a route change.
                        backup.inbox.clear();
                        if backup.write(br#"{"op":"switched"}"#).is_ok() {
                            self.frames = None;
                            self.peer = backup;
                            self.retiring = None;
                        }
                    }
                } else {
                    self.standby = Some(backup)
                }
            }
        }
        if self.retiring.is_some()
            || !routes.contains(&Some(self.peer.network))
            || !self.peer.poll()
        {
            self.frames = None;
            let backup = self
                .standby
                .as_mut()
                .filter(|b| b.channel.is_some())
                .ok_or(())?;
            if let Some(start) = self.retiring {
                if start.elapsed() > Duration::from_secs(2) {
                    return Err(());
                }
            } else {
                backup.write(br#"{"op":"switch"}"#)?;
                self.retiring = Some(Instant::now());
            }
            return Ok(());
        }
        while let Some(msg) = self.peer.inbox.pop_front() {
            if !self.control.auth.live() {
                return Err(());
            }
            let id = msg
                .int_at("id")
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or_default();
            let body = msg.get("body");
            match msg.str_at("op") {
                Some("standby") if id > 0 => {
                    let lane = match msg.str_at("lane") {
                        Some("private") => 1,
                        Some("wifi") => 0,
                        _ => return Err(()),
                    };
                    let mut sdp = String::new();
                    self.standby = routes[lane]
                        .filter(|n| *n != self.peer.network)
                        .and_then(|n| Peer::answer(n, msg.str_at("sdp")?))
                        .map(|(peer, answer)| {
                            sdp = answer;
                            peer
                        });
                    self.peer.reply(Json::object([
                        ("op", Json::from("standby")),
                        ("id", Json::Int(id as i64)),
                        ("sdp", Json::from(sdp)),
                    ]))?;
                }
                Some("request") if id > 0 => {
                    let res = crate::mobile_http::direct_request(
                        mobile,
                        desktop,
                        &self.control.auth,
                        &self.control.slot,
                        &msg,
                        now,
                    );
                    self.peer.reply(Json::object([
                        ("op", Json::from("result")),
                        ("id", Json::Int(id as i64)),
                        ("code", Json::Int(res.code.into())),
                        ("body", Json::parse_bytes(&res.body).unwrap_or(Json::Null)),
                    ]))?;
                }
                Some("bye") => return Err(()),
                Some("control") => {
                    let data = body.ok_or(())?;
                    let reply = if data.str_at("type") == Some("windows") {
                        let mut list = control_list(mobile, desktop, now);
                        crate::mobile_http::add_windows(&mut list, mobile.media().as_ref());
                        Some(list)
                    } else {
                        self.control
                            .connection
                            .as_ref()
                            .ok_or(())?
                            .reply(data)
                            .unwrap_or_else(|_| {
                                Some(Json::object([("type", Json::from("rejected"))]))
                            })
                    };
                    if let Some(value) = reply {
                        self.peer.reply(value)?
                    }
                }
                Some("open") if id > self.last => {
                    self.last = id;
                    self.frames = None;
                    let data = body.ok_or(())?;
                    let Some(auth) =
                        mobile.direct_frames(&self.control.auth, &self.control.slot, now)
                    else {
                        self.closed(id)?;
                        continue;
                    };
                    if !auth.verify(data) {
                        return Err(());
                    }
                    let Ok(Some(frames)) = auth.connect(mobile.media().as_ref(), false) else {
                        self.closed(id)?;
                        continue;
                    };
                    if frames
                        .attach_phone(
                            data,
                            crate::remote_media_channel::annex_offered(data),
                            data.str_at("paintOrder") == Some("control-v1"),
                        )
                        .is_err()
                    {
                        self.closed(id)?;
                        continue;
                    }
                    self.frames = Some((id, frames));
                }
                Some("close") if id == self.last => {
                    self.frames = None;
                }
                Some("frames") if id == self.last => {
                    if let Some((_, frames)) = &self.frames {
                        if frames.reply(body.ok_or(())?).is_err() {
                            self.closed(id)?;
                        }
                    }
                }
                Some("frames" | "close") if id < self.last => (),
                _ => return Err(()),
            }
        }
        if let Some((id, frames)) = &self.frames {
            let id = *id;
            let mut queued = None;
            if frames
                .deliver(|data, permit| {
                    queued = Some((data.to_vec(), permit));
                    Ok(())
                })
                .is_err()
            {
                return self.closed(id);
            }
            if let Some((data, permit)) = queued {
                if let Err(error) = permit.write_fenced(|commit| self.peer.frame(id, &data, commit))
                {
                    if !matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) {
                        return self.closed(id);
                    }
                }
            }
        }
        Ok(())
    }
    fn closed(&mut self, id: u32) -> Result<(), ()> {
        self.frames = None;
        self.peer.reply(Json::object([
            ("op", Json::from("closed")),
            ("id", Json::Int(id as i64)),
        ]))
    }
}
