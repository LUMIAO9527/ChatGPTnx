use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy)]
pub enum BlurReason {
    Switch,
    Login,
    NativeDialog,
    Setup,
    AddAccount,
    Credentials,
    Remote,
    Modal,
    BrowserDialog,
    Update,
}

#[derive(Default)]
struct State {
    counts: [Cell<usize>; BlurReason::Update as usize + 1],
    revision: Cell<u64>,
}

/// Shared by the desktop service and its owning window on the UI thread.
#[derive(Clone, Default)]
pub struct BlurLeases(Rc<State>);

#[must_use]
pub struct BlurLease {
    leases: BlurLeases,
    reason: BlurReason,
}

impl BlurLeases {
    pub fn acquire(&self, reason: BlurReason) -> BlurLease {
        let count = &self.0.counts[reason as usize];
        count.set(count.get() + 1);
        self.advance();
        BlurLease {
            leases: self.clone(),
            reason,
        }
    }

    pub fn holds(&self, reason: BlurReason) -> bool {
        self.0.counts[reason as usize].get() != 0
    }

    pub fn suppressed(&self) -> bool {
        self.0.counts.iter().any(|count| count.get() != 0)
    }

    pub(crate) fn revision(&self) -> u64 {
        self.0.revision.get()
    }

    fn advance(&self) {
        self.0.revision.set(self.revision().wrapping_add(1));
    }

    pub(crate) fn sync(&self, slot: &mut Option<BlurLease>, reason: BlurReason, active: bool) {
        if active {
            if slot.is_none() {
                *slot = Some(self.acquire(reason));
            }
        } else {
            *slot = None;
        }
    }
}

impl Drop for BlurLease {
    fn drop(&mut self) {
        let count = &self.leases.0.counts[self.reason as usize];
        count.set(count.get() - 1);
        self.leases.advance();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_leases_stack_by_reason_and_by_owner() {
        let leases = BlurLeases::default();
        let remote = leases.acquire(BlurReason::Remote);
        let switch = leases.acquire(BlurReason::Switch);
        let other_switch = leases.acquire(BlurReason::Switch);
        drop(switch);
        assert!(leases.holds(BlurReason::Switch));
        drop(other_switch);
        assert!(!leases.holds(BlurReason::Switch));
        assert!(leases.suppressed());
        drop(remote);
        assert!(!leases.suppressed());
    }

    #[test]
    fn blur_lease_releases_after_error_and_unwind() {
        let leases = BlurLeases::default();
        let error = (|| -> Result<(), ()> {
            let _dialog = leases.acquire(BlurReason::NativeDialog);
            Err(())?;
            Ok(())
        })();
        assert!(error.is_err());
        assert!(!leases.suppressed());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _switch = leases.acquire(BlurReason::Switch);
            panic!("aborted switch");
        }));
        assert!(result.is_err());
        assert!(!leases.suppressed());
    }
}
