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
    fn release(&mut self, held: Held) {
        self.0.lock().unwrap().push(Event::Up(held));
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
        &format!(r#"{{"csrf":"{csrf}","windowId":"a-14-1e"}}"#),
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

    for reason in ["lock", "pause", "stop", "identity", "revoke"] {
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
            &format!(r#"{{"csrf":"{csrf}","windowId":"a-14-1e"}}"#),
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
