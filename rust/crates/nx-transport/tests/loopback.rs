use nx_proto::{Capabilities, Frame, Message, Proof, Stage, VERSION};
use nx_transport::Sender;
use std::{
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    time::{Duration, Instant},
};

const CAPS: Capabilities = Capabilities {
    major: VERSION,
    minor: 0,
    codecs: 3,
    max_frame: 1024,
};
fn pair() -> (Sender, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client.set_nodelay(true).unwrap();
    (
        Sender::new(
            listener.accept().unwrap().0,
            CAPS,
            7,
            50,
            Duration::from_secs(3),
        )
        .unwrap(),
        client,
    )
}
fn receive(c: &mut TcpStream) -> Message {
    let mut h = [0; 8];
    c.read_exact(&mut h).unwrap();
    let n = u32::from_be_bytes(h[4..].try_into().unwrap()) as usize;
    assert!(n <= 4096);
    let mut data = h.to_vec();
    data.resize(n + 8, 0);
    c.read_exact(&mut data[8..]).unwrap();
    Message::decode(&data).unwrap()
}
fn send(c: &mut TcpStream, s: &mut Sender, m: Message, now: u64) {
    c.write_all(&m.encode().unwrap()).unwrap();
    let start = Instant::now();
    loop {
        if let Some(event) = s.poll(now).unwrap() {
            assert_eq!(event, m);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        std::thread::yield_now();
    }
}
fn frame(target_rev: u64, seq: u64, t: u64, key: bool) -> Frame {
    Frame {
        proof: Proof {
            session_epoch: if target_rev == 1 { 7 } else { 8 },
            target_rev,
            seq,
        },
        sample_qpc_us: t,
        config_rev: 1,
        is_keyframe: key,
        payload: vec![seq as u8; 16],
    }
}
#[test]
fn loopback() {
    let (mut s, mut c) = pair();
    let peer = Capabilities {
        codecs: 1,
        max_frame: 16,
        ..CAPS
    };
    send(&mut c, &mut s, Message::Hello(peer), 0);
    assert_eq!(receive(&mut c), Message::Capabilities(peer));
    assert_eq!(s.switch().unwrap(), 1);
    s.poll(0).unwrap();
    assert_eq!(
        receive(&mut c),
        Message::TargetSwitch {
            epoch: 7,
            target_rev: 1
        }
    );
    let first = frame(1, 1, 0, true);
    let mut big = first.clone();
    big.payload.push(0);
    assert!(s.frame(big, 0).is_err());
    s.frame(first.clone(), 0).unwrap();
    s.poll(0).unwrap();
    // Reader stalls with frame 1 outstanding. Frame 2 expires before credit returns.
    s.frame(frame(1, 2, 1, false), 1).unwrap();
    s.poll(1).unwrap();
    assert_eq!(receive(&mut c), Message::Frame(first.clone()));
    send(
        &mut c,
        &mut s,
        Message::Ack {
            proof: first.proof,
            stage: Stage::Presented,
        },
        100,
    );
    assert!(s.needs_idr());
    send(&mut c, &mut s, Message::Heartbeat(7), 100);
    assert_eq!(receive(&mut c), Message::Heartbeat(7));
    let fresh = frame(1, 3, 101, true);
    s.frame(fresh.clone(), 101).unwrap();
    s.poll(101).unwrap();
    assert_eq!(receive(&mut c), Message::Frame(fresh));
    s.frame(frame(1, 4, 102, true), 102).unwrap();
    assert_eq!(s.switch().unwrap(), 2);
    s.poll(102).unwrap();
    assert_eq!(
        receive(&mut c),
        Message::TargetSwitch {
            epoch: 7,
            target_rev: 2
        }
    );
    assert!(s.frame(frame(1, 5, 103, true), 103).is_err());
    s.frame(frame(2, 1, 103, false), 103).unwrap();
    s.poll(103).unwrap();
    assert!(s.needs_idr());
    let idr = frame(2, 2, 104, true);
    s.frame(idr.clone(), 104).unwrap();
    s.poll(104).unwrap();
    assert_eq!(receive(&mut c), Message::Frame(idr));
    s.frame(frame(2, 3, 105, false), 105).unwrap();
    send(&mut c, &mut s, Message::Revoke(8), 105);
    assert_eq!(c.read(&mut [0]).unwrap(), 0);
    assert_eq!(s.poll(106).unwrap_err().kind(), ErrorKind::NotConnected);
}
#[test]
fn reject_large_control_before_body_and_disconnect() {
    {
        let (mut s, mut c) = pair();
        c.write_all(&[VERSION, 1, 0, 0, 0, 0, 16, 1]).unwrap();
        loop {
            if let Err(e) = s.poll(0) {
                assert_eq!(e.kind(), ErrorKind::InvalidData);
                break;
            }
        }
        assert_eq!(c.read(&mut [0]).unwrap(), 0);
    }
    let (mut s, c) = pair();
    drop(c);
    loop {
        if let Err(e) = s.poll(0) {
            assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
            break;
        }
    }
}
#[test]
fn timeout_even_with_partial_header() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client.write_all(&[VERSION]).unwrap();
    let mut s = Sender::new(
        listener.accept().unwrap().0,
        CAPS,
        7,
        50,
        Duration::from_millis(20),
    )
    .unwrap();
    s.poll(0).unwrap();
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(s.poll(1).unwrap_err().kind(), ErrorKind::TimedOut);
}
