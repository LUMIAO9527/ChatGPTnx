use nx_proto::*;
use nx_session::*;
fn frame(seq: u64) -> Frame {
    Frame {
        proof: Proof {
            session_epoch: 4,
            target_rev: 0,
            seq,
        },
        sample_qpc_us: 10,
        config_rev: 1,
        is_keyframe: seq == 1,
        payload: vec![1],
    }
}
fn input() -> Input {
    Input {
        proof: frame(1).proof,
        request_id: 1,
        lease_id: 5,
    }
}
fn live() -> Session {
    let mut s = Session::new(4, 20);
    s.grant(4, 5, 100, 0).unwrap();
    s.record_frame(&frame(1), 10).unwrap();
    s
}
#[test]
fn lease_and_expiration() {
    let mut s = Session::new(4, 20);
    assert_eq!(s.accept_input(input(), 10), Err(Denied::Closed));
    assert!(s.record_frame(&frame(1), 10).is_err());
    let mut s = live();
    assert_eq!(
        s.accept_input(
            Input {
                lease_id: 6,
                ..input()
            },
            10
        ),
        Err(Denied::InvalidLease)
    );
    assert_eq!(s.accept_input(input(), 100), Err(Denied::Closed));
    assert!(!s.display_ready(10));
    assert!(s.grant(4, 5, 200, 100).is_err())
}
#[test]
fn recent_owned_frames_only() {
    let mut s = live();
    assert_eq!(
        s.accept_input(
            Input {
                proof: frame(2).proof,
                ..input()
            },
            10
        ),
        Err(Denied::Stale)
    );
    assert_eq!(s.record_frame(&frame(1), 10), Err(Denied::Replay));
    assert_eq!(s.accept_input(input(), 31), Err(Denied::Stale));
    assert_eq!(s.record_frame(&frame(2), 31), Err(Denied::Stale));
}
#[test]
fn bounded_ledger() {
    let mut s = live();
    for n in 2..=65 {
        s.record_frame(&frame(n), 10).unwrap()
    }
    assert_eq!(s.accept_input(input(), 10), Err(Denied::Stale));
    s.accept_input(
        Input {
            proof: frame(2).proof,
            ..input()
        },
        10,
    )
    .unwrap()
}
#[test]
fn auth_change_and_revoke_invalidate_inflight() {
    for change in [true, false] {
        let mut s = live();
        if change {
            s.auth_changed(9)
        } else {
            s.revoke()
        }
        assert!(!s.display_ready(10));
        assert!(s.accept_input(input(), 10).is_err());
        assert!(s.record_frame(&frame(1), 10).is_err());
        assert!(s.grant(4, 5, 100, 10).is_err());
        s.grant(s.auth_epoch(), 5, 100, 10).unwrap();
        let mut f = frame(1);
        f.proof.session_epoch = s.auth_epoch();
        s.record_frame(&f, 10).unwrap();
        assert_eq!(s.record_frame(&frame(1), 10), Err(Denied::WrongTarget));
        assert_eq!(s.accept_input(input(), 10), Err(Denied::WrongTarget))
    }
}
#[test]
fn warm_switch_needs_idr_and_preserves_replay_guard() {
    let mut s = live();
    s.accept_input(input(), 10).unwrap();
    assert_eq!(s.accept_input(input(), 10), Err(Denied::Replay));
    assert_eq!(s.switch_target(), Ok(1));
    assert!(!s.display_ready(10));
    assert_eq!(s.auth_epoch(), 4);
    assert_eq!(s.record_frame(&frame(1), 10), Err(Denied::WrongTarget));
    let mut f = frame(2);
    f.proof.target_rev = 1;
    assert_eq!(s.record_frame(&f, 10), Err(Denied::NeedKeyframe));
    f.is_keyframe = true;
    s.record_frame(&f, 10).unwrap();
    assert!(s.display_ready(10));
    assert_eq!(s.accept_input(input(), 10), Err(Denied::WrongTarget));
    let i = Input {
        proof: f.proof,
        ..input()
    };
    assert_eq!(s.accept_input(i, 10), Err(Denied::Replay));
    s.accept_input(Input { request_id: 2, ..i }, 10).unwrap()
}

#[test]
fn expired_display_retires_epoch() {
    let mut s = live();
    assert!(!s.display_ready(100));
    assert_eq!(s.auth_epoch(), 5);
}
