use super::Service;
use crate::mobile_http::{dispatch_with_slot, Dispatch, Mobile, Mode};
use crate::relay_client::{encode, Slot};
use crate::relay_winhttp::RelayTask;
use crate::remote_input::{Event, Held, InputController};
use crate::remote_media_channel::{CapturePipeline, MediaBackend, MediaChannels, ViewportCapture};
use nx_media::Tier;
use nx_proto::{Frame, Proof};
use nx_vault::json::Json;
use nx_win::{WindowEntry, WindowId};
use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};

const ORIGIN: &str = "https://relay.example.invalid";
const TARGET: WindowId = WindowId {
    hwnd: 1,
    pid: 2,
    created_filetime: 3,
};
const FRAME_BYTES: usize = 1536 * 1024;
const FRAME_DEADLINE: Duration = Duration::from_secs(1);
const SETUP_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone)]
struct Capture(Arc<AtomicBool>);

impl MediaBackend for Capture {
    fn windows(&self) -> io::Result<Vec<WindowEntry>> {
        Ok(vec![WindowEntry {
            id: TARGET,
            title: "frame fixture".into(),
        }])
    }

    fn open(&self, _: WindowId) -> io::Result<Box<dyn CapturePipeline>> {
        Ok(Box::new(self.clone()))
    }
}

impl CapturePipeline for Capture {
    fn frame(&mut self, _: Proof, _: u64, _: bool, _: Tier) -> io::Result<Frame> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn viewport_frame(&mut self, request: ViewportCapture) -> io::Result<Frame> {
        let size = if request.proof.seq == 1 {
            64
        } else if self.0.load(Ordering::Acquire) {
            FRAME_BYTES
        } else {
            return Err(io::ErrorKind::WouldBlock.into());
        };
        let meta = br#"{"media_epoch":1}"#;
        let mut payload = (meta.len() as u32).to_be_bytes().to_vec();
        payload.extend_from_slice(meta);
        payload.resize(size, 0x71);
        Ok(Frame {
            proof: request.proof,
            sample_qpc_us: request.now,
            config_rev: 1,
            is_keyframe: true,
            payload,
        })
    }
}

struct Input(mpsc::Sender<Event>);

impl InputController for Input {
    fn execute(&mut self, _: WindowId, event: &Event) -> io::Result<()> {
        self.0.send(event.clone()).map_err(io::Error::other)
    }

    fn release(&mut self, _: Held) -> io::Result<()> {
        Ok(())
    }
}

fn paired_route(
    service: &mut Service,
    mobile: &mut Mobile,
    slot: &Slot,
    now: u64,
) -> (String, String) {
    let ticket = mobile
        .issue(Mode::Relay, ORIGIN, Some(slot.name().into()), now)
        .unwrap();
    let mut request = |mobile: &mut Mobile, path: &str, data: &Json, secret: Option<&str>| {
        dispatch_with_slot(
            mobile,
            service,
            Dispatch {
                mode: Mode::Relay,
                origin: ORIGIN,
                path,
                post: path == "/v2/pair",
                data,
                secret,
                csrf: None,
                peer: slot.name(),
                ua: "fixture",
            },
            now,
            Some(slot),
        )
    };
    let pending = request(
        mobile,
        "/v2/pair",
        &Json::object([("ticket", ticket.into())]),
        None,
    );
    assert_eq!(pending.code, 202);
    let pending = Json::parse_bytes(&pending.body).unwrap();
    assert!(mobile.decide(pending.str_at("id").unwrap(), true, true, now));
    let paired = request(mobile, "/v2/pair", &pending, None);
    assert_eq!(paired.code, 200);
    let secret = paired.secret.unwrap();
    let session = request(
        mobile,
        "/v2/session",
        &Json::object([] as [(&str, Json); 0]),
        Some(&secret),
    );
    let csrf = Json::parse_bytes(&session.body)
        .unwrap()
        .str_at("csrf")
        .unwrap()
        .to_owned();
    (slot.test_cookie(&secret), csrf)
}

fn command(slot: &Slot, id: i64, context: &str, seq: u64, body: &Json) -> Json {
    Json::Array(vec![
        "data".into(),
        Json::Int(id),
        slot.seal_channel_command(context, seq, body)
            .unwrap()
            .into(),
    ])
}

fn open_route(
    service: &mut Service,
    mobile: &mut Mobile,
    link: &mut RelayTask,
    slot: &Slot,
    now: u64,
) -> (String, String) {
    let (cookie, csrf) = paired_route(service, mobile, slot, now);
    link.client
        .ready(&Json::Array(vec!["ready".into(), encode(&[7; 16]).into()]))
        .unwrap();
    link.client
        .bind(
            Slot::new(ORIGIN, &encode(&[1; 16]), slot.name(), [3; 32], [4; 32]).unwrap(),
            120,
        )
        .unwrap();
    link.client.unlocked(true, mobile);
    let mut open = |id, path: &str, attach: Json, token_at, hello: Json| {
        let result = link
            .client
            .record(
                &Json::Array(vec![
                    "open".into(),
                    Json::Int(id),
                    slot.name().into(),
                    path.into(),
                    cookie.as_str().into(),
                    attach,
                ]),
                mobile,
                service,
                now,
            )
            .unwrap();
        let token = result[0]
            .as_array()
            .unwrap()
            .get(token_at)
            .and_then(Json::as_str)
            .unwrap();
        let context = format!("/{path}|{token}");
        let replies = link
            .client
            .record(
                &command(slot, id, &context, 0, &hello),
                mobile,
                service,
                now,
            )
            .unwrap();
        if id == 1 {
            assert_eq!(replies[0].as_array().unwrap()[0].as_str(), Some("data"));
        } else {
            assert!(replies.is_empty());
        }
        context
    };
    let control = open(
        1,
        "v2/control",
        Json::Null,
        2,
        Json::object([("csrf", csrf.as_str().into())]),
    );
    let mut hello = Json::parse(r#"{"windowId":"1-2-3","media_epoch":1,"mediaFragments":"frame-v1","paintOrder":"control-v1","viewport":{"cssWidth":960,"cssHeight":540,"dpr":200,"zoom":100,"preset":"hd","revision":1}}"#).unwrap();
    hello.set("csrf", csrf.into());
    let frames = open(2, "v2/frames", encode(&[8; 32]).into(), 3, hello);
    (control, frames)
}

#[test]
#[ignore = "requires Node.js for the production phone frame reassembler"]
fn background_relay_completes_32_fragments_with_control_between_writes() {
    let script = r#"
        import assert from 'node:assert/strict';
        import { createInterface } from 'node:readline';
        import { pathToFileURL } from 'node:url';
        const { frameFragments } = await import(pathToFileURL(process.argv[1]));
        const receiver = frameFragments(epoch => epoch === 1);
        let count = 0, started, received, complete;
        for await (const line of createInterface({ input: process.stdin })) {
          started ??= performance.now();
          count++;
          const record = Buffer.from(line, 'base64');
          complete = receiver.push(Uint8Array.from(record).buffer);
          received = performance.now();
        }
        assert.equal(count, 32);
        assert.equal(complete?.buffer.byteLength, 1572864);
        assert.ok(received - started < 1000);
        const header = 4 + new DataView(complete.buffer).getUint32(0);
        assert.ok(new Uint8Array(complete.buffer, header).every(byte => byte === 0x71));
        console.log(`${count} fragments reassembled ${complete.buffer.byteLength} bytes`);
    "#;
    let media_module = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../src/ui/remote-mobile/media.js");
    let mut node = Command::new("node")
        .args(["--input-type=module", "--eval", script])
        .arg(media_module)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut fragments = node.stdin.take().unwrap();
    let (host, name) = (encode(&[1; 16]), encode(&[2; 16]));
    let slot = || Slot::new(ORIGIN, &host, &name, [3; 32], [4; 32]).unwrap();
    let phone = slot();
    let (mut link, inbound, receive) = RelayTask::test_link(ORIGIN, &host);
    let large = Arc::new(AtomicBool::new(false));
    let capture = Capture(large.clone());
    let (input, events) = mpsc::channel();
    let (ready, contexts) = mpsc::channel();

    std::thread::scope(|scope| {
        let (stop, stopped) = mpsc::channel::<()>();
        let desktop_slot = slot();
        scope.spawn(move || {
            let mut service = Service::new();
            let mut mobile = Mobile::new([5; 32]);
            mobile.enabled = true;
            mobile.set_media(MediaChannels::new(capture, Input(input)));
            let now = service.mobile_now();
            ready
                .send(open_route(
                    &mut service,
                    &mut mobile,
                    &mut link,
                    &desktop_slot,
                    now,
                ))
                .unwrap();
            service.mobile_enabled = true;
            service.mobile_started = true;
            service.mobile = Some(mobile);
            service.relay_task = Some(link);
            service.run_background_until(|| stopped.try_recv() != Err(mpsc::TryRecvError::Empty));
        });
        let (control, frames) = contexts.recv_timeout(SETUP_TIMEOUT).unwrap();
        let receive_frame = |seq, timeout| {
            let (record, permit) = receive(timeout);
            let record = record.as_array().unwrap();
            assert_eq!(record[0].as_str(), Some("frame-data"));
            let packet = phone
                .open_channel_payload(&frames, seq, record[2].as_str().unwrap())
                .unwrap();
            (packet, permit.unwrap())
        };
        let receive_control = |seq, timeout| {
            let (record, permit) = receive(timeout);
            let record = record.as_array().unwrap();
            assert!(permit.is_none());
            assert_eq!(record[0].as_str(), Some("data"));
            let payload = phone
                .open_channel_payload(&control, seq, record[2].as_str().unwrap())
                .unwrap();
            Json::parse_bytes(&payload).unwrap()
        };
        let (warm, permit) = receive_frame(0, SETUP_TIMEOUT);
        permit.write(|| Ok(())).unwrap();
        let epoch = u64::from_be_bytes(warm[12..20].try_into().unwrap()) as i64;
        let mut input = Json::object([
            ("type", "painted".into()),
            ("media_epoch", Json::Int(1)),
            ("epoch", Json::Int(epoch)),
            ("windowId", "1-2-3".into()),
            ("ack", Json::Int(1)),
        ]);
        inbound
            .send(command(&phone, 1, &control, 1, &input))
            .unwrap();
        input = Json::object([
            ("type", "acquire".into()),
            ("media_epoch", Json::Int(1)),
            ("epoch", Json::Int(epoch)),
            ("generation", Json::Int(epoch)),
            ("protection", Json::Int(epoch)),
            ("frameId", Json::Int(1)),
            ("windowId", "1-2-3".into()),
            ("claim_id", Json::Int(1)),
        ]);
        inbound
            .send(command(&phone, 1, &control, 2, &input))
            .unwrap();
        let acquired = receive_control(1, SETUP_TIMEOUT);
        assert_eq!(acquired.str_at("type"), Some("acquired"));

        large.store(true, Ordering::Release);
        let (first, permit) = receive_frame(1, SETUP_TIMEOUT);
        let started = Instant::now();
        let (release, blocked) = mpsc::channel();
        let (entered, writing) = mpsc::channel();
        let writer = scope.spawn(move || {
            permit.write_fenced(|commit| {
                entered.send(()).unwrap();
                blocked.recv_timeout(FRAME_DEADLINE).unwrap();
                commit.submit(|| Ok(()))
            })
        });
        writing.recv_timeout(FRAME_DEADLINE).unwrap();
        input.set("type", "move".into());
        input.set("leaseId", acquired.get("leaseId").unwrap().clone());
        input.set("seq", Json::Int(1));
        input.set("x", Json::Int(0));
        input.set("y", Json::Int(1));
        inbound
            .send(command(&phone, 1, &control, 3, &input))
            .unwrap();
        let input_ack = receive_control(2, Duration::from_millis(250));
        assert_eq!(input_ack.str_at("type"), Some("ack"));
        assert!(input_ack.get("error").is_none());
        assert!(matches!(events.try_recv(), Ok(Event::Move { .. })));
        release.send(()).unwrap();
        writer.join().unwrap().unwrap();
        writeln!(fragments, "{}", encode(&first)).unwrap();

        for seq in 2..=32 {
            let remaining = FRAME_DEADLINE
                .checked_sub(started.elapsed())
                .expect("frame deadline elapsed");
            let (packet, permit) = receive_frame(seq, remaining);
            permit
                .write(|| Ok(()))
                .expect("fragment expired before carrier submission");
            writeln!(fragments, "{}", encode(&packet)).unwrap();
        }
        assert!(started.elapsed() < FRAME_DEADLINE);
        eprintln!(
            "32 fragments and control acknowledgement took {:?}",
            started.elapsed()
        );
        stop.send(()).unwrap();
    });
    drop(fragments);
    let output = node.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "32 fragments reassembled 1572864 bytes"
    );
}
