use std::io::{self, Read};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nx_desktop::mobile_http::{handle, Desktop, Direct, Mobile, Mode, Request, Response};
use nx_desktop::mobile_ws::{send, Frames, Listener};
use nx_desktop::remote_input::{Event, Held, InputController, InputGuard};
use nx_desktop::remote_media::RemoteMedia;
use nx_desktop::remote_media_channel::{CapturePipeline, MediaBackend, MediaChannels};
use nx_media::Tier;
use nx_proto::{Frame, Input, Message, Proof};
use nx_vault::json::Json;
use nx_win::{
    CaptureSource, SyntheticEncoder, SyntheticSource, VideoEncoder, WindowEntry, WindowId,
};

const TARGET: WindowId = WindowId {
    hwnd: 10,
    pid: 20,
    created_filetime: 30,
};
const ORIGIN: &str = "http://127.0.0.1:8767";

#[derive(Clone, Default)]
struct Recorded(Arc<Mutex<Vec<Event>>>);
impl InputController for Recorded {
    fn execute(&mut self, _target: WindowId, event: &Event) -> io::Result<()> {
        self.0.lock().unwrap().push(event.clone());
        Ok(())
    }
    fn release(&mut self, held: Held) -> io::Result<()> {
        self.0.lock().unwrap().push(Event::Up(held));
        Ok(())
    }
}

struct Backend;
impl MediaBackend for Backend {
    fn windows(&self) -> io::Result<Vec<WindowEntry>> {
        Ok(vec![WindowEntry {
            id: TARGET,
            title: "fixture".into(),
        }])
    }
    fn open(&self, target: WindowId) -> io::Result<Box<dyn CapturePipeline>> {
        assert_eq!(target, TARGET);
        Ok(Box::new(Backend))
    }
}
impl CapturePipeline for Backend {
    fn jpeg(&mut self, proof: Proof, now: u64, _: Tier) -> io::Result<(Frame, [i64; 2])> {
        let mut frame = fixture_frame(proof, now, true);
        #[cfg(windows)]
        {
            let surface = nx_win::in_process::Surface {
                width: 16,
                height: 16,
                sample_us: now,
                bgra: vec![64; 16 * 16 * 4],
            };
            frame.payload = nx_win::in_process::JpegEncoder::new()?.encode(&surface, 16)?;
        }
        #[cfg(not(windows))]
        {
            frame.payload = vec![0xff, 0xd8, 0xff, 0xc0, 0, 8, 8, 0, 16, 0, 16, 0, 0xff, 0xd9];
        }
        Ok((frame, [16, 16]))
    }

    fn frame(&mut self, proof: Proof, now: u64, idr: bool, _: Tier) -> io::Result<Frame> {
        let surface = SyntheticSource.capture(proof.target_rev, proof.seq)?;
        SyntheticEncoder.encode(surface, proof, now, idr)
    }
}
impl Desktop for Backend {
    fn snapshot(&mut self) -> Json {
        Json::Null
    }
    fn switch(&mut self, _: &str) -> Json {
        Json::Null
    }
    fn set_resume(&mut self, _: bool) -> Option<bool> {
        None
    }
}

fn request(mobile: &mut Mobile, method: &str, path: &str, headers: &str, body: &str) -> Response {
    let content = if method == "POST" {
        format!(
            "Origin: {ORIGIN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        )
    } else {
        String::new()
    };
    let raw =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:8767\r\n{headers}{content}\r\n{body}");
    let request = Request::read(&mut raw.as_bytes()).unwrap();
    handle(
        mobile,
        &mut Backend,
        &request,
        Direct {
            mode: Mode::Wifi,
            origin: ORIGIN,
            peer: "127.0.0.1",
        },
        100,
    )
}

fn pair(mobile: &mut Mobile) -> (String, String) {
    let ticket = mobile.issue(Mode::Wifi, ORIGIN, None, 100).unwrap();
    let response = request(
        mobile,
        "POST",
        "/v2/pair",
        "",
        &format!(r#"{{"ticket":"{ticket}"}}"#),
    );
    assert_eq!(response.code, 202);
    let proof = Json::parse_bytes(&response.body).unwrap();
    assert!(mobile.decide(proof.str_at("id").unwrap(), true, true, 100));
    let response = request(mobile, "POST", "/v2/pair", "", &proof.to_compact().unwrap());
    assert_eq!(response.code, 200);
    let mut wire = Vec::new();
    response.write(&mut wire, Mode::Wifi).unwrap();
    let wire = String::from_utf8(wire).unwrap();
    let cookie = wire
        .lines()
        .find_map(|line| line.strip_prefix("Set-Cookie: "))
        .unwrap();
    let headers = format!("Cookie: {}\r\n", cookie.split(';').next().unwrap());
    let response = request(mobile, "GET", "/v2/session", &headers, "");
    let session = Json::parse_bytes(&response.body).unwrap();
    (headers, session.str_at("csrf").unwrap().into())
}

struct Channel(TcpStream, Frames);
impl Channel {
    fn open(mobile: &mut Mobile, path: &str, cookie: &str, hello: &str) -> Self {
        let headers = format!("{cookie}Origin: {ORIGIN}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n");
        let response = request(mobile, "GET", path, &headers, "");
        assert_eq!(response.code, 101);
        let listener = Listener::bind(
            Mode::Private,
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            Ipv4Addr::LOCALHOST,
            32,
            "",
        )
        .unwrap();
        let mut client = TcpStream::connect(listener.addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (server, _) = listener.accept().unwrap();
        std::thread::spawn(move || response.serve(server, Mode::Wifi));
        let mut result = Vec::new();
        while !result.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            client.read_exact(&mut byte).unwrap();
            result.push(byte[0]);
        }
        assert!(result.starts_with(b"HTTP/1.1 101"));
        let mut channel = Self(client, Frames::new(false, 8192));
        channel.send(hello);
        channel
    }

    fn send(&mut self, message: &str) {
        send(&mut self.0, 1, message.as_bytes(), true).unwrap();
    }

    fn packet(&mut self) -> nx_desktop::mobile_ws::Frame {
        self.1
            .recv(&mut self.0, Instant::now() + Duration::from_secs(2))
            .unwrap()
    }

    fn frame(&mut self) -> Frame {
        let packet = self.packet();
        assert_eq!(packet.opcode, 2);
        let Message::Frame(frame) = Message::decode(&packet.body).unwrap() else {
            panic!("media frame expected")
        };
        frame
    }

    fn ack(&mut self, proof: Proof) {
        self.send(&format!(
            r#"{{"epoch":{},"targetRev":{},"frameSeq":{}}}"#,
            proof.session_epoch, proof.target_rev, proof.seq
        ));
        assert_eq!(self.packet().body, br#"{"type":"ack"}"#);
    }

    fn input(&mut self, proof: Proof, seq: u64, fields: &str) {
        self.send(&format!(
            r#"{{"epoch":{},"targetRev":{},"frameSeq":{},"lease":{},"seq":{seq},{fields}}}"#,
            proof.session_epoch, proof.target_rev, proof.seq, proof.session_epoch
        ));
        assert_eq!(self.packet().body, br#"{"type":"ack"}"#);
    }
}

#[test]
fn paired_websockets_share_only_fresh_frames_and_release_on_disconnect() {
    let events = Recorded::default();
    let mut mobile = Mobile::new([4; 32]);
    mobile.enabled = true;
    mobile.set_media(MediaChannels::new(Backend, events.clone()));
    let (cookie, csrf) = pair(&mut mobile);
    let mut control = Channel::open(
        &mut mobile,
        "/v2/control",
        &cookie,
        &format!(r#"{{"csrf":"{csrf}"}}"#),
    );
    let list = Json::parse_bytes(&control.packet().body).unwrap();
    assert_eq!(list.bool_at("supported"), Some(true));
    let mut frames = Channel::open(
        &mut mobile,
        "/v2/frames",
        &cookie,
        &format!(r#"{{"csrf":"{csrf}","windowId":"a-14-1e","video":"nx-proto"}}"#),
    );
    let first = frames.frame();
    assert!(first.is_keyframe);
    frames.ack(first.proof);
    let second = frames.frame();
    assert!(!second.is_keyframe);
    frames.ack(second.proof);
    for (index, fields) in [
        r#""type":"move","x":10,"y":20"#,
        r#""type":"mouse_down","button":0"#,
        r#""type":"drag","button":0,"x":20,"y":30"#,
        r#""type":"wheel","delta":120"#,
        r#""type":"key_down","key":65"#,
    ]
    .into_iter()
    .enumerate()
    {
        control.input(second.proof, index as u64 + 1, fields);
    }
    send(&mut frames.0, 8, &1000u16.to_be_bytes(), true).unwrap();
    loop {
        if frames.packet().opcode == 8 {
            break;
        }
    }
    let reports = events.0.lock().unwrap().clone();
    assert_eq!(
        reports,
        vec![
            Event::Move { x: 10, y: 20 },
            Event::Down(Held::Mouse(0)),
            Event::Move { x: 20, y: 30 },
            Event::Wheel(120),
            Event::Down(Held::Key(65)),
            Event::Up(Held::Key(65)),
            Event::Up(Held::Mouse(0)),
        ]
    );
    control.send(r#"{"type":"text","text":"discard"}"#);
    assert_eq!(control.packet().body, br#"{"type":"rejected"}"#);
    assert_eq!(*events.0.lock().unwrap(), reports);
}

fn fixture_frame(proof: Proof, time: u64, idr: bool) -> Frame {
    SyntheticEncoder.encode([0; 16], proof, time, idr).unwrap()
}
fn command(proof: Proof, id: u64) -> Input {
    Input {
        request_id: id,
        lease_id: proof.session_epoch,
        proof,
    }
}
fn present(media: &mut RemoteMedia, proof: Proof, time: u64) {
    assert!(media.submit(fixture_frame(proof, time, true), time));
    assert_eq!(media.next_frame(time).unwrap().proof, proof);
    assert!(media.presented(proof));
}

#[test]
fn target_change_and_overflow_require_idr_and_block_old_proofs() {
    let events = Recorded::default();
    let mut media = RemoteMedia::new(InputGuard::new(events.clone()));
    let old = media.attach(TARGET, 0).unwrap();
    present(&mut media, old, 0);
    media
        .input(command(old, 1), Event::Down(Held::Key(65)), 0, false)
        .unwrap();
    let new = media.attach(WindowId { hwnd: 11, ..TARGET }, 1).unwrap();
    assert!(new.session_epoch > old.session_epoch);
    assert_eq!(
        *events.0.lock().unwrap(),
        vec![Event::Down(Held::Key(65)), Event::Up(Held::Key(65))]
    );
    assert!(!media.submit(fixture_frame(old, 1, true), 1));
    assert!(media
        .input(command(old, 2), Event::Text("stale".into()), 1, false)
        .is_err());
    assert!(media.submit(fixture_frame(new, 1, false), 1));
    assert!(media.next_frame(1).is_none());
    let idr = Proof { seq: 2, ..new };
    present(&mut media, idr, 2);
    for seq in 3..100 {
        assert!(media.submit(fixture_frame(Proof { seq, ..new }, 3, false), 3));
    }
    assert!(media.next_frame(3).is_none());
    assert!(media.request_idr(3));
    present(&mut media, Proof { seq: 100, ..new }, 4);
}

#[test]
fn pause_releases_every_held_input_and_retires_media() {
    let events = Recorded::default();
    let mut media = RemoteMedia::new(InputGuard::new(events.clone()));
    let proof = media.attach(TARGET, 0).unwrap();
    present(&mut media, proof, 0);
    for (id, held) in [(1, Held::Key(17)), (2, Held::Mouse(0))] {
        media
            .input(command(proof, id), Event::Down(held), 0, false)
            .unwrap();
    }
    assert!(media
        .input(command(proof, 3), Event::Text("blocked".into()), 0, true)
        .is_err());
    assert!(media
        .input(command(proof, 4), Event::Text("blocked".into()), 0, false)
        .is_err());
    assert!(!media.submit(fixture_frame(Proof { seq: 2, ..proof }, 1, true), 1));
    assert!(media.next_frame(1).is_none());
    assert_eq!(
        *events.0.lock().unwrap(),
        vec![
            Event::Down(Held::Key(17)),
            Event::Down(Held::Mouse(0)),
            Event::Up(Held::Key(17)),
            Event::Up(Held::Mouse(0)),
        ]
    );
}

#[test]
#[cfg(windows)]
fn system_capture_probe_returns_capability_or_explicit_error() {
    let thread = std::thread::spawn(nx_win::in_process::probe);
    match thread.join().unwrap() {
        Ok(()) => eprintln!("WGC activation factory, D3D11 device and H.264 MFT are available"),
        Err(error) => {
            assert!(!error.to_string().is_empty());
            eprintln!("Native capability error: {error}");
        }
    }
}
#[test]
fn lock_pause_stop_and_identity_change_retire_live_control() {
    use std::sync::atomic::{AtomicBool, Ordering};

    for reason in ["lock", "pause", "stop", "identity", "revoke", "expire"] {
        let events = Recorded::default();
        let paused = Arc::new(AtomicBool::new(false));
        let unlocked = Arc::new(AtomicBool::new(true));
        let gate = unlocked.clone();
        let mut mobile = Mobile::new([4; 32]);
        mobile.enabled = true;
        mobile.set_media(MediaChannels::with_gates(
            Backend,
            events.clone(),
            paused.clone(),
            move || gate.load(Ordering::Acquire),
        ));
        mobile.observe("alpha", 100);
        let (cookie, csrf) = pair(&mut mobile);
        let mut control = Channel::open(
            &mut mobile,
            "/v2/control",
            &cookie,
            &format!(r#"{{"csrf":"{csrf}"}}"#),
        );
        assert_eq!(control.packet().opcode, 1);
        let mut frames = Channel::open(
            &mut mobile,
            "/v2/frames",
            &cookie,
            &format!(r#"{{"csrf":"{csrf}","windowId":"a-14-1e","video":"nx-proto"}}"#),
        );
        let original = frames.frame();
        frames.ack(original.proof);
        control.input(original.proof, 1, r#""type":"key_down","key":65"#);
        control.input(original.proof, 2, r#""type":"mouse_down","button":1"#);
        // Drain the frame already sent before changing authority.
        let pending = frames.frame();
        assert!(pending.proof.seq > original.proof.seq);

        match reason {
            "lock" => unlocked.store(false, Ordering::Release),
            "pause" => paused.store(true, Ordering::Release),
            "identity" => mobile.observe("beta", 100),
            "expire" => mobile.observe("alpha", 1_000_000),
            "stop" => mobile.revoke_control(),
            "revoke" => {
                let devices = mobile.devices(100);
                let Json::Array(devices) = devices else {
                    panic!("device list expected")
                };
                assert!(mobile.revoke(devices[0].str_at("id").unwrap()));
            }
            _ => unreachable!(),
        }
        assert_eq!(frames.packet().opcode, 8, "{reason}");
        assert_eq!(
            *events.0.lock().unwrap(),
            [
                Event::Down(Held::Key(65)),
                Event::Down(Held::Mouse(1)),
                Event::Up(Held::Key(65)),
                Event::Up(Held::Mouse(1)),
            ],
            "{reason}"
        );
    }
}
fn phone_metadata(raw: &[u8]) -> Json {
    let length = u32::from_be_bytes(raw[..4].try_into().unwrap()) as usize;
    let image = &raw[4 + length..];
    assert!(image.starts_with(&[0xff, 0xd8]));
    assert!(image.ends_with(&[0xff, 0xd9]));
    let meta = Json::parse_bytes(&raw[4..4 + length]).unwrap();
    assert_eq!(meta.str_at("frameBinding"), Some("protection-v1"));
    assert_eq!(meta.get("size"), Some(&Json::parse("[16,16]").unwrap()));
    meta
}

#[test]
fn phone_channels_use_jpeg_envelopes_and_bound_json_receipts() {
    let events = Recorded::default();
    let mut mobile = Mobile::new([4; 32]);
    mobile.enabled = true;
    mobile.set_media(MediaChannels::new(Backend, events.clone()));
    let (cookie, csrf) = pair(&mut mobile);
    let mut control = Channel::open(
        &mut mobile,
        "/v2/control",
        &cookie,
        &format!(r#"{{"csrf":"{csrf}"}}"#),
    );
    let list = Json::parse_bytes(&control.packet().body).unwrap();
    assert_eq!(list.bool_at("supported"), Some(true));
    control.send(r#"{"type":"windows"}"#);
    assert_eq!(control.packet().body, list.to_bytes().unwrap());
    let mut frames = Channel::open(
        &mut mobile,
        "/v2/frames",
        &cookie,
        &format!(r#"{{"csrf":"{csrf}","windowId":"a-14-1e","frameBinding":"protection-v1"}}"#),
    );
    let packet = frames.packet();
    assert_eq!(packet.opcode, 2);
    let meta = phone_metadata(&packet.body);
    let epoch = meta.int_at("epoch").unwrap();
    let id = meta.int_at("frameId").unwrap();
    let binding = format!(
        r#""windowId":"a-14-1e","epoch":{epoch},"generation":{epoch},"protection":{epoch},"frameId":{id}"#
    );
    control.send(&format!(r#"{{"type":"acquire",{binding}}}"#));
    let acquired = Json::parse_bytes(&control.packet().body).unwrap();
    assert_eq!(acquired.str_at("type"), Some("acquired"));
    assert_eq!(acquired.str_at("inputAck"), Some("lease-v1"));
    let lease = acquired.str_at("leaseId").unwrap();
    frames.send(&format!(r#"{{"ack":{id}}}"#));
    let packet = frames.packet();
    assert_eq!(packet.opcode, 2, "frame ACKs do not emit JSON");
    assert!(phone_metadata(&packet.body).int_at("frameId").unwrap() > id);
    control.send(&format!(r#"{{"type":"mouse_down","button":"left","gestureId":"drag","leaseId":"{lease}","seq":1,"x":0.5,"y":0.25,{binding}}}"#));
    let ack = Json::parse_bytes(&control.packet().body).unwrap();
    assert_eq!(ack.str_at("type"), Some("ack"));
    assert_eq!(ack.str_at("gestureId"), Some("drag"));
    assert_eq!(ack.int_at("seq"), Some(1));
    control.send(&format!(
        r#"{{"type":"mouse_up","gestureId":"drag","leaseId":"{lease}"}}"#
    ));
    let ack = Json::parse_bytes(&control.packet().body).unwrap();
    assert_eq!(ack.str_at("type"), Some("ack"));
    assert_eq!(
        *events.0.lock().unwrap(),
        [
            Event::Move { x: 32768, y: 16384 },
            Event::Down(Held::Mouse(0)),
            Event::Up(Held::Mouse(0))
        ]
    );
}

#[test]
fn in_process_sender_waits_for_presentation_and_recovers_after_overflow() {
    let mut media = RemoteMedia::new(InputGuard::new(Recorded::default()));
    let first = media.attach(TARGET, 0).unwrap();
    assert!(media.submit(fixture_frame(first, 0, true), 0));
    assert_eq!(media.next_frame(0).unwrap().proof, first);
    for seq in 2..=5 {
        assert!(media.submit(fixture_frame(Proof { seq, ..first }, 1, false), 1));
    }
    assert!(media.next_frame(1).is_none());
    assert!(media.presented(first));
    assert!(media.next_frame(1).is_none());
    assert!(media.request_idr(1));
    let recovered = Proof { seq: 6, ..first };
    present(&mut media, recovered, 2);
}

#[test]
fn lifecycle_revoke_releases_held_input_and_retires_epoch() {
    let events = Recorded::default();
    let mut media = RemoteMedia::new(InputGuard::new(events.clone()));
    let first = media.attach(TARGET, 0).unwrap();
    present(&mut media, first, 0);
    media
        .input(command(first, 1), Event::Down(Held::Key(17)), 0, false)
        .unwrap();
    media.revoke();
    media.revoke();
    assert_eq!(
        *events.0.lock().unwrap(),
        [Event::Down(Held::Key(17)), Event::Up(Held::Key(17))]
    );
    let next = media.attach(TARGET, 1).unwrap();
    assert!(next.session_epoch > first.session_epoch);
    present(&mut media, next, 1);
    assert!(media
        .input(command(first, 2), Event::Text("stale".into()), 1, false)
        .is_err());
    media
        .input(command(next, 1), Event::Text("current".into()), 1, false)
        .unwrap();
}

#[cfg(windows)]
#[test]
fn relay_client_delivers_encrypted_phone_media_on_the_attached_channel() {
    use nx_desktop::relay_client::{encode, Client, Counters, Rejected, Slot, Wire};

    #[derive(Default)]
    struct Carrier {
        incoming: Option<Json>,
        outgoing: Vec<Json>,
    }
    impl Wire for Carrier {
        fn send(&mut self, record: &Json) -> io::Result<()> {
            self.outgoing.push(record.clone());
            Ok(())
        }
        fn recv(&mut self) -> io::Result<Option<Json>> {
            Ok(self.incoming.take())
        }
    }
    #[derive(Default)]
    struct Memory(u64);
    impl Counters for Memory {
        fn advance(&mut self, _: &str, seq: u64) -> Result<(), Rejected> {
            if seq <= self.0 {
                return Err(Rejected);
            }
            self.0 = seq;
            Ok(())
        }
    }
    fn op(values: Vec<Json>) -> Json {
        Json::Array(values)
    }

    const RELAY: &str = "https://relay.example.invalid";
    let host = encode(&[11; 16]);
    let name = encode(&[31; 16]);
    let slots = || Slot::new(RELAY, &host, &name, [42; 32], [53; 32]).unwrap();
    let phone = slots();
    let mut mobile = Mobile::new([4; 32]);
    mobile.enabled = true;
    mobile.set_media(MediaChannels::new(Backend, Recorded::default()));
    let mut carrier = Carrier {
        incoming: Some(op(vec![Json::from("ready"), Json::from(encode(&[9; 16]))])),
        ..Carrier::default()
    };
    let mut client = Client::new(RELAY.into(), host.clone(), Memory::default());
    client
        .authenticate(&mut carrier, &encode(&[22; 32]))
        .unwrap();
    client.unlocked(true, &mut mobile);
    client.bind(slots(), 120).unwrap();
    let mut exchange = |record, mobile: &mut Mobile| {
        carrier.incoming = Some(record);
        client
            .service_one(&mut carrier, mobile, &mut Backend, 100)
            .unwrap();
        std::mem::take(&mut carrier.outgoing)
    };
    let http = |seq: u8, path: &str, cookie: &str, payload: Json| {
        let boxed = phone
            .seal_request(
                &format!("/{path}"),
                seq.into(),
                [seq; 16],
                &op(vec![payload, Json::Null, Json::Null]),
            )
            .unwrap();
        op(vec![
            Json::from("http"),
            Json::Int(seq.into()),
            Json::from(name.as_str()),
            Json::from(path),
            Json::from(cookie),
            Json::from(boxed),
            Json::from("fixture"),
        ])
    };
    let ticket = mobile
        .issue(Mode::Relay, RELAY, Some(name.clone()), 100)
        .unwrap();
    let first = exchange(
        http(
            1,
            "v2/pair",
            "",
            Json::object([("ticket", Json::from(ticket))]),
        ),
        &mut mobile,
    );
    let first = first.last().unwrap().as_array().unwrap();
    let proof = phone
        .open_response("/v2/pair", 1, [1; 16], 202, first[3].as_str().unwrap())
        .unwrap();
    assert!(mobile.decide(proof.str_at("id").unwrap(), true, true, 100));
    let paired = exchange(http(2, "v2/pair", "", proof), &mut mobile);
    let cookie = paired[0].as_array().unwrap()[4].as_str().unwrap();
    let session = exchange(
        http(
            3,
            "v2/session",
            cookie,
            Json::object([] as [(&str, Json); 0]),
        ),
        &mut mobile,
    );
    let session = phone
        .open_response(
            "/v2/session",
            3,
            [3; 16],
            200,
            session[0].as_array().unwrap()[3].as_str().unwrap(),
        )
        .unwrap();
    let csrf = session.str_at("csrf").unwrap();
    let opening = |id, path, attachment| {
        op(vec![
            Json::from("open"),
            Json::Int(id),
            Json::from(name.as_str()),
            Json::from(path),
            Json::from(cookie),
            attachment,
        ])
    };
    let command = |id, context: &str, seq, value| {
        op(vec![
            Json::from("data"),
            Json::Int(id),
            Json::from(phone.seal_channel_command(context, seq, &value).unwrap()),
        ])
    };
    let control = exchange(opening(4, "v2/control", Json::Null), &mut mobile);
    let context = format!(
        "/v2/control|{}",
        control[0].as_array().unwrap()[2].as_str().unwrap()
    );
    let hello = Json::object([("csrf", Json::from(csrf))]);
    let list = exchange(command(4, &context, 0, hello), &mut mobile);
    let boxed = list[0].as_array().unwrap()[2].as_str().unwrap();
    assert_eq!(
        Json::parse_bytes(&phone.open_channel_payload(&context, 0, boxed).unwrap())
            .unwrap()
            .bool_at("supported"),
        Some(true)
    );
    let attached = exchange(
        opening(5, "v2/frames", Json::from(encode(&[8; 32]))),
        &mut mobile,
    );
    let attached = attached[0].as_array().unwrap();
    assert_eq!(attached[0].as_str(), Some("attach-frame"));
    let context = format!("/v2/frames|{}", attached[3].as_str().unwrap());
    let hello = Json::object([
        ("csrf", Json::from(csrf)),
        ("windowId", Json::from("a-14-1e")),
        ("video", Json::from("annexb-v1")),
        ("codec", Json::from("avc1.42401F")),
    ]);
    let mut records = exchange(command(5, &context, 0, hello), &mut mobile);
    let deadline = Instant::now() + Duration::from_secs(2);
    while records.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        records = exchange(op(vec![Json::from("bound")]), &mut mobile);
    }
    let record = records[0].as_array().unwrap();
    assert_eq!(record[0].as_str(), Some("frame-data"));
    assert_eq!(record[1].as_i64(), Some(5));
    let boxed = record[2].as_str().unwrap();
    let raw = phone.open_channel_payload(&context, 0, boxed).unwrap();
    assert!(phone.open_channel_payload(&context, 1, boxed).is_err());
    let meta = phone_metadata(&raw);
    let mut next = exchange(
        command(
            5,
            &context,
            1,
            Json::object([("ack", meta.get("frameId").unwrap().clone())]),
        ),
        &mut mobile,
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while next.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        next = exchange(op(vec![Json::from("bound")]), &mut mobile);
    }
    let record = next[0].as_array().unwrap();
    assert_eq!(record[0].as_str(), Some("frame-data"));
    let raw = phone
        .open_channel_payload(&context, 1, record[2].as_str().unwrap())
        .unwrap();
    let fallback = phone_metadata(&raw);
    assert!(fallback.int_at("frameId").unwrap() > meta.int_at("frameId").unwrap());
    mobile.revoke_control();
    let closed = exchange(op(vec![Json::from("bound")]), &mut mobile);
    assert!(closed
        .iter()
        .any(|record| record.as_array().unwrap() == [Json::from("close"), Json::Int(5)]));
}
#[test]
fn failed_cleanup_blocks_input_and_retries_before_reacquiring() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Flaky(Arc<AtomicUsize>);
    impl InputController for Flaky {
        fn execute(&mut self, _: WindowId, _: &Event) -> io::Result<()> {
            Ok(())
        }

        fn release(&mut self, _: Held) -> io::Result<()> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(())
        }
    }
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut input = InputGuard::new(Flaky(attempts.clone()));
    input.execute(TARGET, Event::Down(Held::Key(17))).unwrap();
    assert!(input.release_all().is_err());
    assert!(input
        .execute(TARGET, Event::Text("blocked".into()))
        .is_err());
    input
        .acquire(WindowId { hwnd: 11, ..TARGET }, false)
        .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}
#[test]
fn ack_timeout_resumes_phone_frames_and_rejects_old_control() {
    let events = Recorded::default();
    let mut mobile = Mobile::new([4; 32]);
    mobile.enabled = true;
    mobile.set_media(MediaChannels::new(Backend, events.clone()));
    let (cookie, csrf) = pair(&mut mobile);
    let mut control = Channel::open(
        &mut mobile,
        "/v2/control",
        &cookie,
        &format!(r#"{{"csrf":"{csrf}"}}"#),
    );
    control.packet();
    let mut frames = Channel::open(
        &mut mobile,
        "/v2/frames",
        &cookie,
        &format!(r#"{{"csrf":"{csrf}","windowId":"a-14-1e"}}"#),
    );
    let packet = frames.packet();
    let meta = phone_metadata(&packet.body);
    let id = meta.int_at("frameId").unwrap();
    let epoch = meta.int_at("epoch").unwrap();
    let binding = format!(
        r#""windowId":"a-14-1e","epoch":{epoch},"generation":{epoch},"protection":{epoch},"frameId":{id}"#
    );
    control.send(&format!(r#"{{"type":"acquire",{binding}}}"#));
    let receipt = Json::parse_bytes(&control.packet().body).unwrap();
    let lease = receipt.str_at("leaseId").unwrap();
    let recovered = frames.packet();
    assert_eq!(recovered.opcode, 2, "phone media resumes on the same carrier");
    let recovered = phone_metadata(&recovered.body);
    assert_eq!(recovered.int_at("epoch"), Some(epoch));
    assert!(recovered.int_at("frameId").unwrap() > id);
    control.send(&format!(
        r#"{{"type":"text","value":"stale","leaseId":"{lease}","seq":1,{binding}}}"#
    ));
    assert_eq!(control.packet().body, br#"{"type":"rejected"}"#);
    assert!(events.0.lock().unwrap().is_empty());
}

#[test]
fn in_process_target_switch_retires_old_pending_proof_and_requires_idr() {
    let events = Recorded::default();
    let mut media = RemoteMedia::new(InputGuard::new(events.clone()));
    let first = media.attach(TARGET, 0).unwrap();
    present(&mut media, first, 0);
    media
        .input(command(first, 1), Event::Down(Held::Key(17)), 0, false)
        .unwrap();
    let outstanding = Proof { seq: 2, ..first };
    assert!(media.submit(fixture_frame(outstanding, 1, false), 1));
    assert_eq!(media.next_frame(1).unwrap().proof, outstanding);
    let next = media
        .switch_target(WindowId { hwnd: 11, ..TARGET }, 2)
        .unwrap();
    assert_eq!(next.session_epoch, first.session_epoch + 1);
    assert_eq!(next.target_rev, first.target_rev + 1);
    assert!(!media.presented(outstanding));
    assert!(!media.submit(fixture_frame(outstanding, 2, true), 2));
    assert!(media.submit(fixture_frame(next, 2, false), 2));
    assert!(media.next_frame(2).is_none());
    let idr = Proof { seq: 2, ..next };
    present(&mut media, idr, 2);
    media
        .input(command(idr, 2), Event::Text("fresh".into()), 2, false)
        .unwrap();
    assert_eq!(
        *events.0.lock().unwrap(),
        [
            Event::Down(Held::Key(17)),
            Event::Up(Held::Key(17)),
            Event::Text("fresh".into())
        ]
    );
}

#[test]
fn nx_proto_reattach_publishes_rotated_epoch_and_first_idr() {
    let events = Recorded::default();
    let mut mobile = Mobile::new([4; 32]);
    mobile.enabled = true;
    mobile.set_media(MediaChannels::new(Backend, events.clone()));
    let (cookie, csrf) = pair(&mut mobile);
    let mut control = Channel::open(
        &mut mobile,
        "/v2/control",
        &cookie,
        &format!(r#"{{"csrf":"{csrf}"}}"#),
    );
    control.packet();
    let mut frames = Channel::open(
        &mut mobile,
        "/v2/frames",
        &cookie,
        &format!(r#"{{"csrf":"{csrf}","windowId":"a-14-1e","video":"nx-proto"}}"#),
    );
    let first = frames.frame();
    frames.ack(first.proof);
    control.input(first.proof, 1, r#""type":"key_down","key":17"#);
    let outstanding = frames.frame();
    frames.send(r#"{"type":"attach","windowId":"a-14-1e"}"#);
    let reply = Json::parse_bytes(&frames.packet().body).unwrap();
    let fresh = frames.frame();
    assert_eq!(fresh.proof.session_epoch, first.proof.session_epoch + 1);
    assert_eq!(fresh.proof.target_rev, first.proof.target_rev + 1);
    assert_eq!(
        reply.int_at("epoch"),
        Some(fresh.proof.session_epoch as i64)
    );
    assert_eq!(
        reply.int_at("targetRev"),
        Some(fresh.proof.target_rev as i64)
    );
    assert!(fresh.is_keyframe);
    let stale = outstanding.proof;
    frames.send(&format!(
        r#"{{"epoch":{},"targetRev":{},"frameSeq":{}}}"#,
        stale.session_epoch, stale.target_rev, stale.seq
    ));
    assert_eq!(frames.packet().body, br#"{"type":"rejected"}"#);
    frames.ack(fresh.proof);
    control.send(&format!(
        r#"{{"epoch":{},"targetRev":{},"frameSeq":{},"lease":{},"seq":2,"type":"text","text":"stale"}}"#,
        first.proof.session_epoch, first.proof.target_rev, first.proof.seq, first.proof.session_epoch
    ));
    assert_eq!(control.packet().body, br#"{"type":"rejected"}"#);
    control.input(fresh.proof, 1, r#""type":"text","text":"fresh""#);
    assert_eq!(
        *events.0.lock().unwrap(),
        [
            Event::Down(Held::Key(17)),
            Event::Up(Held::Key(17)),
            Event::Text("fresh".into())
        ]
    );
}
