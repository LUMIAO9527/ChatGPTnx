//! One host-owned session per transport. All times are host monotonic microseconds.
#![forbid(unsafe_code)]
use nx_proto::{Frame, Input, Proof};
use std::collections::VecDeque;

const HISTORY: usize = 64;

#[derive(Debug, PartialEq, Eq)]
pub enum Denied {
    Closed,
    WrongTarget,
    NeedKeyframe,
    Stale,
    Replay,
    InvalidLease,
}
#[derive(Debug, Clone, Copy)]
struct Lease {
    id: u64,
    until: u64,
}

pub struct Session {
    epoch: u64,
    target: u64,
    lease: Option<Lease>,
    history: VecDeque<(u64, u64)>,
    last_request: Option<u64>,
    max_age: u64,
}
impl Session {
    pub fn new(auth_epoch: u64, max_age_us: u64) -> Self {
        Self {
            epoch: auth_epoch,
            target: 0,
            lease: None,
            history: VecDeque::new(),
            last_request: None,
            max_age: max_age_us,
        }
    }
    pub fn auth_epoch(&self) -> u64 {
        self.epoch
    }
    pub fn target_rev(&self) -> u64 {
        self.target
    }
    pub fn display_ready(&mut self, now: u64) -> bool {
        if self.lease.is_some_and(|l| now >= l.until) {
            self.revoke()
        }
        !self.history.is_empty()
    }
    /// Called only by the host. Renewal after expiry requires a fresh epoch.
    pub fn grant(&mut self, epoch: u64, id: u64, until: u64, now: u64) -> Result<(), Denied> {
        if epoch == u64::MAX || epoch != self.epoch || self.lease.is_some() || until <= now {
            return Err(Denied::InvalidLease);
        }
        self.lease = Some(Lease { id, until });
        Ok(())
    }
    pub fn revoke(&mut self) {
        self.lease = None;
        self.history.clear();
        self.last_request = None;
        // Retire the epoch even if a delayed grant arrives.
        self.epoch = self.epoch.saturating_add(1);
    }
    pub fn auth_changed(&mut self, new_epoch: u64) {
        self.revoke();
        self.epoch = self.epoch.max(new_epoch);
    }
    pub fn switch_target(&mut self) -> Result<u64, Denied> {
        self.history.clear();
        let Some(next) = self.target.checked_add(1) else {
            self.revoke();
            return Err(Denied::Closed);
        };
        self.target = next;
        Ok(next)
    }
    pub fn rotate_target(&mut self, epoch: u64, revision: u64, now: u64) -> Result<(), Denied> {
        let lease = self.lease.ok_or(Denied::Closed)?;
        if epoch != self.epoch || self.target.checked_add(1) != Some(revision) || now >= lease.until
        {
            return Err(Denied::InvalidLease);
        }
        let next = nx_proto::target_switch_epoch(epoch, revision).ok_or(Denied::InvalidLease)?;
        self.switch_target()?;
        if epoch != next {
            self.epoch = next;
            self.lease = Some(Lease { id: next, ..lease });
            self.last_request = None;
        }
        Ok(())
    }

    fn check(&mut self, p: Proof, now: u64) -> Result<Lease, Denied> {
        let lease = self.lease.ok_or(Denied::Closed)?;
        if now >= lease.until {
            self.revoke();
            return Err(Denied::Closed);
        }
        if p.session_epoch != self.epoch || p.target_rev != self.target {
            return Err(Denied::WrongTarget);
        }
        Ok(lease)
    }
    fn recent(&self, sample: u64, now: u64) -> bool {
        now.checked_sub(sample)
            .is_some_and(|age| age <= self.max_age)
    }
    pub fn record_frame(&mut self, f: &Frame, now: u64) -> Result<(), Denied> {
        self.check(f.proof, now)?;
        if !self.recent(f.sample_qpc_us, now) {
            return Err(Denied::Stale);
        }
        if let Some(&(last, _)) = self.history.back() {
            if f.proof.seq <= last {
                return Err(Denied::Replay);
            }
        } else if !f.is_keyframe {
            return Err(Denied::NeedKeyframe);
        }
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back((f.proof.seq, f.sample_qpc_us));
        Ok(())
    }
    /// Request IDs strictly increase within an epoch, including across target switches.
    pub fn accept_input(&mut self, i: Input, now: u64) -> Result<(), Denied> {
        let lease = self.check(i.proof, now)?;
        if lease.id != i.lease_id {
            return Err(Denied::InvalidLease);
        }
        if self.last_request.is_some_and(|id| i.request_id <= id) {
            return Err(Denied::Replay);
        }
        if !self
            .history
            .iter()
            .any(|&(seq, time)| seq == i.proof.seq && self.recent(time, now))
        {
            return Err(Denied::Stale);
        }
        self.last_request = Some(i.request_id);
        Ok(())
    }
}
