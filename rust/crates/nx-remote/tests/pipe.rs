#![cfg(windows)]
use nx_proto::{Frame as Sample, Input as Request, Message, Message::*, Stage};
use nx_remote::{pipe::Server, Lifecycle, SYNTHETIC};
use std::{
    fs::{File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    thread,
    time::Duration,
};

type Worker = thread::JoinHandle<io::Result<()>>;
fn connect(bad: bool, ms: u64) -> (File, Worker) {
    let server = Server::bind(Duration::from_millis(ms)).unwrap();
    let (name, mut nonce) = server.endpoint();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(name)
        .unwrap();
    let worker = thread::spawn(move || {
        let mut state = Lifecycle::default();
        let result = server.serve(&mut state);
        assert!(!state.active());
        result
    });
    if bad {
        nonce[0] ^= 1
    }
    file.write_all(&nonce).unwrap();
    (file, worker)
}
fn send(f: &mut File, m: Message) {
    f.write_all(&m.encode().unwrap()).unwrap()
}
fn exchange(f: &mut File, m: Message) -> Message {
    send(f, m);
    let mut buf = [0; 512];
    f.read_exact(&mut buf[..8]).unwrap();
    let n = u32::from_be_bytes(buf[4..8].try_into().unwrap()) as usize;
    f.read_exact(&mut buf[8..8 + n]).unwrap();
    Message::decode(&buf[..8 + n]).unwrap()
}
fn frame(m: Message) -> Sample {
    let Frame(sample) = m else { panic!() };
    sample
}
fn switch(f: &mut File, target_rev: u64) -> Sample {
    let sample = frame(exchange(
        f,
        TargetSwitch {
            epoch: 42 + target_rev.saturating_sub(2),
            target_rev,
        },
    ));
    assert!(sample.is_keyframe);
    assert_eq!(sample.proof.session_epoch, 41 + target_rev);
    assert_eq!(sample.proof.target_rev, target_rev);
    sample
}
fn start(ms: u64) -> (File, Worker, Sample) {
    let (mut f, w) = connect(false, ms);
    assert_eq!(exchange(&mut f, Hello(SYNTHETIC)), Capabilities(SYNTHETIC));
    assert_eq!(exchange(&mut f, AuthEpoch(42)), AuthEpoch(42));
    let sample = switch(&mut f, 1);
    (f, w, sample)
}
#[test]
fn nonce_and_length_rejection() {
    let (_f, w) = connect(true, 3000);
    assert_eq!(
        w.join().unwrap().unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    let (mut f, w) = connect(false, 3000);
    f.write_all(&[2, 1, 0, 0, 255, 255, 255, 255]).unwrap();
    assert_eq!(
        w.join().unwrap().unwrap_err().kind(),
        ErrorKind::InvalidData
    );
}
#[test]
fn pacing_switch_input_and_revoke() {
    let (mut f, w, first) = start(3000);
    let next = frame(exchange(
        &mut f,
        Ack {
            proof: first.proof,
            stage: Stage::Presented,
        },
    ));
    assert!(!next.is_keyframe);
    assert_eq!(next.proof.seq, 2);
    let request = Request {
        proof: next.proof,
        lease_id: 42,
        request_id: 8,
    };
    for stage in [Stage::InputExecuted, Stage::Received] {
        assert_eq!(
            exchange(&mut f, Input(request)),
            Ack {
                proof: request.proof,
                stage
            }
        );
    }
    let fresh = switch(&mut f, 2);
    assert_ne!(fresh.payload, first.payload);
    assert_eq!(
        exchange(
            &mut f,
            Input(Request {
                request_id: 9,
                ..request
            })
        ),
        Ack {
            proof: request.proof,
            stage: Stage::Received
        }
    );
    for (request_id, stage) in [(1, Stage::InputExecuted), (1, Stage::Received)] {
        assert_eq!(
            exchange(
                &mut f,
                Input(Request {
                    proof: fresh.proof,
                    lease_id: fresh.proof.session_epoch,
                    request_id,
                })
            ),
            Ack {
                proof: fresh.proof,
                stage
            }
        );
    }
    assert_eq!(exchange(&mut f, Heartbeat(43)), Heartbeat(43));
    send(&mut f, Revoke(43));
    w.join().unwrap().unwrap();
}
#[test]
fn disconnect_with_outstanding_frame() {
    let (f, w, _) = start(3000);
    drop(f);
    assert!(matches!(
        w.join().unwrap().unwrap_err().kind(),
        ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof
    ));
}
#[test]
fn half_packet_cannot_hold_lease() {
    let (mut f, w, _) = start(500);
    f.write_all(&[2, 9]).unwrap();
    assert_eq!(w.join().unwrap().unwrap_err().kind(), ErrorKind::TimedOut);
}
#[test]
fn executable_bootstrap_and_clean_exit() {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_nx-remote"))
        .arg("--private-stdio")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut bootstrap = BufReader::new(child.stdout.take().unwrap());
    let mut name = String::new();
    bootstrap.read_line(&mut name).unwrap();
    let mut nonce = [0; 32];
    bootstrap.read_exact(&mut nonce).unwrap();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(name.trim_end())
        .unwrap();
    file.write_all(&nonce).unwrap();
    assert_eq!(
        exchange(&mut file, Hello(SYNTHETIC)),
        Capabilities(SYNTHETIC)
    );
    assert_eq!(exchange(&mut file, AuthEpoch(42)), AuthEpoch(42));
    switch(&mut file, 1);
    drop(file);
    assert!(child.wait().unwrap().success());
}
#[test]
fn old_ack_after_switch_does_not_retire_the_new_idr() {
    let (mut socket, worker, old) = start(3000);
    let fresh = switch(&mut socket, 2);
    assert_eq!(
        exchange(
            &mut socket,
            Ack {
                proof: old.proof,
                stage: Stage::Presented
            }
        ),
        Ack {
            proof: old.proof,
            stage: Stage::Received
        }
    );
    let next = frame(exchange(
        &mut socket,
        Ack {
            proof: fresh.proof,
            stage: Stage::Presented,
        },
    ));
    assert_eq!(next.proof.target_rev, 2);
    assert_eq!(next.proof.seq, 2);
    drop(socket);
    let _ = worker.join().unwrap();
}
