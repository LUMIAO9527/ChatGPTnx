use super::{ProcessEvidence, WINDOW};
use crate::desktop_resume::{pin_standalone_cli, PinnedCli};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Hold verified Windows process objects independently of the quota scan.
/// A finished process still has its original birth and exit time.
#[derive(Debug, Default)]
pub(crate) struct CliProcesses(Mutex<HashMap<u32, PinnedCli>>);

impl CliProcesses {
    pub(super) fn evidence(&self, pid: u32) -> Option<ProcessEvidence> {
        if let Some(found) = self.0.lock().ok()?.get(&pid).and_then(evidence) {
            return Some(found);
        }
        let pinned = pin_standalone_cli(pid)?;
        evidence(self.0.lock().ok()?.entry(pid).or_insert(pinned))
    }

    pub(crate) fn observe(
        self: &Arc<Self>,
        stop: Arc<AtomicBool>,
    ) -> std::io::Result<JoinHandle<()>> {
        let processes = self.clone();
        thread::Builder::new()
            .name("nx-cli-owners".into())
            .spawn(move || {
                let mut previous = HashSet::new();
                while !stop.load(Ordering::Acquire) {
                    if let Ok(pids) = crate::ports::win_desktop::codex_processes() {
                        let current: HashSet<_> = pids.into_iter().collect();
                        let discovered = current
                            .difference(&previous)
                            .filter_map(|&pid| Some((pid, pin_standalone_cli(pid)?)))
                            .collect::<Vec<_>>();
                        let cutoff = SystemTime::now()
                            .duration_since(UNIX_EPOCH + Duration::from_secs(WINDOW as u64 + 10))
                            .map_or(0, |duration| duration.as_nanos() as u64);
                        if let Ok(mut cache) = processes.0.lock() {
                            cache.retain(|_, process| {
                                process.lifetime_ns().is_some_and(|(_, exit)| {
                                    exit.is_none_or(|stamp| stamp > cutoff)
                                })
                            });
                            cache.extend(discovered);
                        }
                        previous = current;
                    }
                    thread::park_timeout(Duration::from_millis(150));
                }
            })
    }
}

pub(super) fn live_evidence(pid: u32) -> Option<ProcessEvidence> {
    evidence(&pin_standalone_cli(pid)?)
}

fn evidence(process: &PinnedCli) -> Option<ProcessEvidence> {
    let (birth_ns, exit_ns) = process.lifetime_ns()?;
    Some(ProcessEvidence {
        birth_ns,
        exit_ns,
        program: process.image().to_str()?.to_owned(),
    })
}
