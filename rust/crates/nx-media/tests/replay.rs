use nx_media::*;
use nx_proto::*;
fn sample(seq: u64, is_keyframe: bool) -> Frame {
    Frame {
        proof: Proof {
            seq,
            session_epoch: 1,
            target_rev: 1,
        },
        sample_qpc_us: seq * 10,
        config_rev: 1,
        is_keyframe,
        payload: vec![1],
    }
}
#[test]
fn stale_reference_blocks_dependents_until_idr() {
    let mut q = FrameQueue::new(3, 15);
    q.push(sample(1, true), 10);
    assert!(q.pop(10).is_some());
    q.push(sample(2, false), 20);
    q.push(sample(3, false), 30);
    assert!(q.pop(36).is_none());
    assert!(q.needs_idr());
    q.push(sample(4, false), 40);
    assert!(q.pop(40).is_none());
    q.push(sample(5, true), 50);
    assert!(q.pop(50).is_some());
    assert!(!q.needs_idr());
    q.push(sample(6, false), 60);
    assert!(q.pop(60).is_some())
}
#[test]
fn overflow_and_sequence_gaps_break_reference() {
    let mut q = FrameQueue::new(1, 100);
    q.push(sample(1, true), 10);
    q.pop(10).unwrap();
    q.push(sample(2, false), 20);
    q.push(sample(3, false), 30);
    assert!(q.pop(30).is_none());
    q.push(sample(4, true), 40);
    q.pop(40).unwrap();
    q.push(sample(6, false), 60);
    assert!(q.pop(60).is_none());
    assert!(q.needs_idr())
}
#[test]
fn burst_switch_pli_and_periodic() {
    let mut k = Keyframes::default();
    for t in [0, 150_000, 300_000] {
        assert!(k.poll(t));
        k.on_idr(t);
        assert!(!k.poll(t + 1))
    }
    k.request();
    assert!(!k.poll(449_999));
    assert!(k.poll(450_000));
    k.request();
    assert!(!k.poll(450_001));
    assert!(k.poll(600_000));
    k.on_idr(610_000);
    assert!(!k.poll(760_000));
    assert!(!k.poll(2_609_999));
    assert!(k.poll(2_610_000))
}
#[test]
fn hysteresis_and_cooldown() {
    let mut q = Quality::default();
    assert_eq!(q.observe(0, 200, 0), Tier::Low);
    for t in [1_000_000, 4_000_000, 7_000_000] {
        assert_eq!(q.observe(t, 60, 50), Tier::Low);
        assert_eq!(q.observe(t + 1, 100, 50), Tier::Low)
    }
    assert_eq!(q.observe(8_000_000, 60, 50), Tier::Low);
    assert_eq!(q.observe(13_000_000, 60, 50), Tier::Medium);
    assert_eq!(q.observe(13_100_000, 60, 300), Tier::Medium);
    assert_eq!(q.observe(14_000_000, 60, 300), Tier::Low)
}
#[test]
fn backoff_capped_and_local() {
    let mut h = EncoderHealth::default();
    h.failed(1, 0);
    assert!(!h.available(&1, 99_999));
    assert!(h.available(&2, 0));
    for _ in 0..10 {
        h.failed(1, 100_000)
    }
    assert!(!h.available(&1, 5_099_999));
    assert!(h.available(&1, 5_100_000));
    h.reset(&1);
    h.failed(1, 5_100_000);
    assert!(h.available(&1, 5_200_000))
}

#[test]
fn reference_bound_to_epoch_target_and_config() {
    for field in 0..3 {
        let mut q = FrameQueue::new(2, 100);
        q.push(sample(1, true), 10);
        q.pop(10).unwrap();
        let mut f = sample(2, false);
        match field {
            0 => f.proof.session_epoch += 1,
            1 => f.proof.target_rev += 1,
            _ => f.config_rev += 1,
        }
        q.push(f, 20);
        assert!(q.pop(20).is_none());
        assert!(q.needs_idr())
    }
}
