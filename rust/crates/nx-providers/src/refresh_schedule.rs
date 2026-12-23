//! Shared refresh policy. Callers supply role assignments, successful query
//! timestamps and window resets. Time is monotonic milliseconds except for
//! service timestamps, which are Unix seconds.

use std::collections::{hash_map::DefaultHasher, HashMap};
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Active,
    NextUp,
    Pool,
}

impl Role {
    pub const ALL: [Self; 3] = [Self::Active, Self::NextUp, Self::Pool];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn for_account<K: PartialEq + ?Sized>(
        key: &K,
        active: Option<&K>,
        next: Option<&K>,
    ) -> Self {
        if Some(key) == active {
            Self::Active
        } else if Some(key) == next {
            Self::NextUp
        } else {
            Self::Pool
        }
    }

    pub fn cadence(self) -> Option<u64> {
        match self {
            Self::Active => Some(120_000),
            Self::NextUp => Some(300_000),
            Self::Pool => None,
        }
    }

    pub fn fresh(self, now: i64, success_at: Option<i64>) -> bool {
        self.cadence().is_some_and(|ms| {
            success_at
                .is_some_and(|stamp| (0..(ms / 1_000) as i64).contains(&now.saturating_sub(stamp)))
        })
    }
}

pub const POOL_FALLBACK_MS: u64 = 3 * 60 * 60 * 1_000;
pub const NEVER: u64 = u64::MAX;

/// Independent lanes shared by switching and non-switching providers. A
/// provider without a next account leaves `NextUp` empty. Its worker can use
/// the same ranking and readiness rules without manufacturing a switch event.
pub struct Queues<K, V>([HashMap<K, V>; 3]);

impl<K, V> Default for Queues<K, V> {
    fn default() -> Self {
        Self(Default::default())
    }
}

impl<K, V> std::ops::Deref for Queues<K, V> {
    type Target = [HashMap<K, V>; 3];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<K, V> std::ops::DerefMut for Queues<K, V> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<K: Eq + Hash + Ord + Clone, V> Queues<K, V> {
    pub fn take(&mut self, key: &K) -> Option<(Role, V)> {
        Role::ALL
            .into_iter()
            .find_map(|role| self[role.index()].remove(key).map(|value| (role, value)))
    }

    pub fn select(
        &self,
        role: Role,
        now: u64,
        timing: impl Fn(&V) -> (u64, Option<i64>, Option<u64>),
        available: impl Fn(&K) -> bool,
    ) -> Option<K> {
        self[role.index()]
            .iter()
            .filter_map(|(key, value)| {
                let (due, last_success, last_dispatch) = timing(value);
                (due <= now && available(key))
                    .then_some(((last_success, last_dispatch, due, key), key))
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, key)| key.clone())
    }
}

pub fn spread(key: &impl Hash, range: u64) -> u64 {
    let mut hash = DefaultHasher::new();
    key.hash(&mut hash);
    hash.finish() % range
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolEvent {
    Switch,
    Panel,
    Recover,
}

impl PoolEvent {
    pub fn due(self, key: &impl Hash, now: u64, unix: i64, success_at: Option<i64>) -> Option<u64> {
        let (max_age, delay, jitter) = match self {
            Self::Switch => (180, 3_000, 27_001),
            Self::Panel => (1_800, 5_000, 25_001),
            Self::Recover => (1_800, 60_000, 30_001),
        };
        if success_at.is_some_and(|stamp| (0..max_age).contains(&unix.saturating_sub(stamp))) {
            return None;
        }
        Some(now.saturating_add(delay + spread(key, jitter)))
    }
}

/// One trigger per observed window. A completed request covers resets up to
/// its dispatch time. Skipped attempts may defer a reset without consuming it.
#[derive(Clone, Default)]
pub struct WindowResets {
    known: Vec<(i64, u64)>,
    settled_through: Option<i64>,
    skip_through: Option<i64>,
    not_before: u64,
}

impl WindowResets {
    pub fn observe(
        &mut self,
        key: &impl Hash,
        now: u64,
        unix: i64,
        covered_through: Option<i64>,
        resets: impl IntoIterator<Item = i64>,
    ) {
        let Some(covered_through) = covered_through else {
            return;
        };
        let mut known = Vec::new();
        for reset in resets {
            if reset <= covered_through
                || self.settled_through.is_some_and(|stamp| reset <= stamp)
                || self.skip_through.is_some_and(|stamp| reset <= stamp)
            {
                continue;
            }
            let due = self
                .known
                .iter()
                .find(|(stamp, _)| *stamp == reset)
                .map_or_else(
                    || {
                        now.saturating_add(
                            (reset.saturating_sub(unix).max(0) as u64).saturating_mul(1_000),
                        )
                        .saturating_add(5_000 + spread(&(key, reset), 25_001))
                    },
                    |(_, due)| *due,
                );
            known.push((reset, due));
        }
        self.known = known;
    }

    pub fn due(&self) -> Option<u64> {
        self.known
            .iter()
            .map(|(_, due)| *due)
            .min()
            .map(|due| due.max(self.not_before))
    }

    pub fn settled(&mut self, unix: i64) {
        self.settled_through = Some(self.settled_through.map_or(unix, |old| old.max(unix)));
        self.known.retain(|(stamp, _)| *stamp > unix);
        self.not_before = 0;
    }

    pub fn defer_until(&mut self, due: u64) {
        self.not_before = due;
    }

    pub fn recover(&mut self, unix: i64) {
        self.skip_through = Some(self.skip_through.map_or(unix, |old| old.max(unix)));
        self.known.clear();
        self.not_before = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_schedule_two_roles_without_switch_and_oldest_pool_first() {
        let mut queues = Queues::default();
        queues[Role::Active.index()].insert("primary", (0, Some(999), None));
        queues[Role::Pool.index()].insert("newer", (10, Some(998), None));
        queues[Role::Pool.index()].insert("older", (12, Some(100), None));
        assert_eq!(
            queues.select(Role::Active, 0, |entry| *entry, |_| true),
            Some("primary")
        );
        assert_eq!(
            queues.select(Role::NextUp, 30, |entry| *entry, |_| true),
            None
        );
        assert_eq!(
            queues.select(Role::Pool, 30, |entry| *entry, |_| true),
            Some("older")
        );
        assert_eq!(Role::Active.cadence(), Some(120_000));
        assert_eq!(Role::NextUp.cadence(), Some(300_000));
        assert_eq!(Role::Pool.cadence(), None);
        assert_eq!(
            Role::for_account("primary", Some("primary"), None),
            Role::Active
        );
        assert_eq!(
            Role::for_account("older", Some("primary"), None),
            Role::Pool
        );
        assert!(Role::Active.fresh(1_000, Some(881)));
        assert!(!Role::Active.fresh(1_000, Some(880)));
        assert!(PoolEvent::Panel
            .due(&"older", 30, 2_000, Some(100))
            .is_some());
        assert!(PoolEvent::Panel
            .due(&"newer", 30, 2_000, Some(998))
            .is_none());
        assert_eq!(
            queues.select(Role::Pool, 30, |entry| *entry, |key| *key != "older"),
            Some("newer")
        );
        assert!(PoolEvent::Panel
            .due(&"newer", 30, 2_798, Some(998))
            .is_some());
    }

    #[test]
    fn quota_schedule_reset_only_due_account_and_does_not_rearm_after_dispatch() {
        let mut first = WindowResets::default();
        let mut second = WindowResets::default();
        first.observe(&"first", 0, 100, Some(90), [110, 130]);
        second.observe(&"second", 0, 100, Some(90), [500]);
        let due = first.due().unwrap();
        assert!((15_000..=40_000).contains(&due));
        assert!(second.due().unwrap() >= 405_000);
        first.observe(&"first", 4_000, 104, Some(90), [110, 130]);
        assert_eq!(first.due(), Some(due));
        first.defer_until(due + 45_000);
        first.observe(&"first", due + 1_000, 125, Some(90), [110, 130]);
        assert_eq!(first.due(), Some(due + 45_000));
        first.settled(109);
        assert_eq!(first.due(), Some(due));
        first.settled(110);
        assert!(first.due().unwrap() >= 35_000);
        first.settled(140);
        first.observe(&"first", 41_000, 141, Some(90), [110, 130]);
        assert_eq!(first.due(), None);
        second.recover(510);
        second.observe(&"second", 510_000, 510, Some(90), [500]);
        assert_eq!(second.due(), None);
    }
}
