use nx_proto::*;
const C: Capabilities = Capabilities {
    major: VERSION,
    minor: 2,
    codecs: 3,
    max_frame: 100,
};
const P: Proof = Proof {
    session_epoch: 1,
    target_rev: 2,
    seq: 3,
};
fn frame() -> Message {
    Message::Frame(Frame {
        proof: P,
        sample_qpc_us: 4,
        config_rev: 5,
        is_keyframe: true,
        payload: vec![0xab, 0xcd],
    })
}
#[test]
fn golden_frame() {
    let bytes = [
        2, 5, 0, 0, 0, 0, 0, 39, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0,
        0, 3, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 5, 1, 0xab, 0xcd,
    ];
    assert_eq!(frame().encode().unwrap(), bytes);
    assert_eq!(Message::decode(&bytes), Ok(frame()));
}
#[test]
fn roundtrip_and_all_truncations() {
    use Message::*;
    let mut messages = vec![
        Hello(C),
        Capabilities(C),
        AuthEpoch(1),
        TargetSwitch {
            epoch: 2,
            target_rev: 3,
        },
        frame(),
        Input(nx_proto::Input {
            request_id: 8,
            lease_id: 7,
            proof: P,
        }),
        Revoke(2),
        Heartbeat(9),
    ];
    for stage in [
        Stage::Received,
        Stage::Decoded,
        Stage::Presented,
        Stage::InputExecuted,
    ] {
        messages.push(Ack { proof: P, stage })
    }
    for msg in messages {
        let bytes = msg.encode().unwrap();
        for n in 0..bytes.len() {
            assert_eq!(Message::decode(&bytes[..n]), Err(Error::Truncated))
        }
        assert_eq!(Message::decode(&bytes), Ok(msg));
    }
}
#[test]
fn reject_extensions_and_version() {
    for (idx, error) in [
        (0, Error::Version),
        (1, Error::Unknown),
        (2, Error::Unknown),
        (3, Error::Unknown),
        (44, Error::Unknown),
    ] {
        let mut b = frame().encode().unwrap();
        b[idx] = 128;
        assert_eq!(Message::decode(&b), Err(error))
    }
    let mut b = Message::Heartbeat(1).encode().unwrap();
    b.push(1);
    b[7] += 1;
    assert_eq!(Message::decode(&b), Err(Error::Unknown))
}
#[test]
fn caps_checked_before_body() {
    for (kind, size) in [(5, MAX_FRAME + 38), (1, MAX_CONTROL + 1)] {
        let mut b = vec![VERSION, kind, 0, 0];
        b.extend((size as u32).to_be_bytes());
        assert_eq!(Message::decode(&b), Err(Error::TooLarge))
    }
    let Message::Frame(mut f) = frame() else {
        unreachable!()
    };
    f.payload = vec![0; MAX_FRAME + 1];
    assert_eq!(Message::Frame(f).encode(), Err(Error::TooLarge))
}
#[test]
fn negotiate_intersection() {
    let peer = Capabilities {
        minor: 1,
        codecs: 6,
        max_frame: 80,
        ..C
    };
    assert_eq!(C.negotiate(peer), Ok(Capabilities { codecs: 2, ..peer }));
    assert_eq!(
        C.negotiate(Capabilities { major: 1, ..C }),
        Err(Error::Version)
    );
    assert_eq!(
        C.negotiate(Capabilities { codecs: 4, ..C }),
        Err(Error::Incompatible)
    );
}
