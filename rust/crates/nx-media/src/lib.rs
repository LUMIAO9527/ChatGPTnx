//! Caller-supplied monotonic microseconds. Use one queue per target.
#![forbid(unsafe_code)]
use nx_proto::Frame;
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

pub struct FrameQueue {
    pending: VecDeque<Frame>,
    age: u64,
    capacity: usize,
    reference: Option<(nx_proto::Proof, u32)>,
}
impl FrameQueue {
    pub fn new(capacity: usize, max_age_us: u64) -> Self {
        assert!(capacity > 0);
        Self {
            pending: VecDeque::new(),
            capacity,
            age: max_age_us,
            reference: None,
        }
    }
    pub fn needs_idr(&self) -> bool {
        self.reference.is_none()
    }
    /// A popped frame was discarded before delivery.
    pub fn invalidate_reference(&mut self) {
        self.reference = None;
    }
    fn drop_front(&mut self) {
        self.pending.pop_front();
        self.reference = None
    }
    fn expire(&mut self, now: u64) {
        while self
            .pending
            .front()
            .is_some_and(|f| f.sample_qpc_us > now || now - f.sample_qpc_us > self.age)
        {
            self.drop_front()
        }
    }
    pub fn push(&mut self, f: Frame, now: u64) {
        self.expire(now);
        if self.pending.len() == self.capacity {
            self.drop_front()
        }
        self.pending.push_back(f);
        self.expire(now);
    }
    pub fn pop(&mut self, now: u64) -> Option<Frame> {
        self.expire(now);
        while let Some(f) = self.pending.pop_front() {
            if f.sample_qpc_us > now || now - f.sample_qpc_us > self.age {
                self.reference = None;
                continue;
            }
            if !f.is_keyframe
                && !self.reference.is_some_and(|(p, c)| {
                    p.session_epoch == f.proof.session_epoch
                        && p.target_rev == f.proof.target_rev
                        && p.seq.checked_add(1) == Some(f.proof.seq)
                        && c == f.config_rev
                })
            {
                self.reference = None;
                continue;
            }
            self.reference = Some((f.proof, f.config_rev));
            return Some(f);
        }
        None
    }
}

/// Startup requests at 0, 150 and 300 ms. PLI and switch share the retry limit.
pub struct Keyframes {
    last_request: Option<u64>,
    last_idr: Option<u64>,
    pending: bool,
    startup: u8,
}
impl Default for Keyframes {
    fn default() -> Self {
        Self {
            startup: 3,
            last_request: None,
            last_idr: None,
            pending: false,
        }
    }
}
impl Keyframes {
    pub fn request(&mut self) {
        self.pending = true
    }
    pub fn on_idr(&mut self, now: u64) {
        self.pending = false;
        self.last_idr = Some(now)
    }
    pub fn poll(&mut self, now: u64) -> bool {
        if self
            .last_request
            .is_some_and(|t| now.saturating_sub(t) < 150_000)
        {
            return false;
        }
        if self.startup == 0
            && !self.pending
            && self
                .last_idr
                .is_some_and(|t| now.saturating_sub(t) < 2_000_000)
        {
            return false;
        }
        self.startup = self.startup.saturating_sub(1);
        self.last_request = Some(now);
        self.pending = true;
        true
    }
}

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub enum Tier {
    Low,
    #[default]
    Medium,
    High,
}
#[derive(Default)]
pub struct Quality {
    tier: Tier,
    good_since: Option<u64>,
    cooldown_until: u64,
}
impl Quality {
    pub fn observe(&mut self, now: u64, rtt_ms: u32, ack_lag_ms: u32) -> Tier {
        if now < self.cooldown_until {
            return self.tier;
        }
        let next = if rtt_ms >= 200 || ack_lag_ms >= 250 {
            self.good_since = None;
            match self.tier {
                Tier::High => Tier::Medium,
                _ => Tier::Low,
            }
        } else if rtt_ms <= 80 && ack_lag_ms <= 100 {
            let start = *self.good_since.get_or_insert(now);
            if now.saturating_sub(start) < 5_000_000 {
                return self.tier;
            }
            match self.tier {
                Tier::Low => Tier::Medium,
                _ => Tier::High,
            }
        } else {
            self.good_since = None;
            return self.tier;
        };
        if next != self.tier {
            self.tier = next;
            self.good_since = None;
            self.cooldown_until = now.saturating_add(1_000_000)
        }
        self.tier
    }
}

#[derive(Default)]
pub struct EncoderHealth<K> {
    failures: HashMap<K, (u64, u64)>,
}
impl<K: Eq + Hash> EncoderHealth<K> {
    pub fn failed(&mut self, source: K, now: u64) {
        let (delay, until) = self.failures.entry(source).or_insert((0, 0));
        *delay = (*delay * 2).clamp(100_000, 5_000_000);
        *until = now.saturating_add(*delay)
    }
    pub fn available(&self, source: &K, now: u64) -> bool {
        !matches!(self.failures.get(source),Some((_,until)) if *until>now)
    }
    pub fn reset(&mut self, source: &K) {
        self.failures.remove(source);
    }
}
