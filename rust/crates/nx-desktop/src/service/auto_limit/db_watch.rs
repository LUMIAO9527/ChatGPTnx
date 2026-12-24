use std::{
    ffi::c_void,
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

type Handle = *mut c_void;

#[repr(C)]
#[derive(Default)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u64,
    event: Handle,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: Handle,
        creation: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    fn CreateEventW(security: Handle, manual: i32, initial: i32, name: *const u16) -> Handle;
    fn ReadDirectoryChangesW(
        directory: Handle,
        buffer: Handle,
        len: u32,
        subtree: i32,
        filter: u32,
        bytes: *mut u32,
        overlapped: *mut Overlapped,
        completion: Handle,
    ) -> i32;
    fn GetOverlappedResult(file: Handle, op: *mut Overlapped, bytes: *mut u32, wait: i32) -> i32;
    fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
    fn CancelIoEx(file: Handle, op: *mut Overlapped) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
}

struct OwnedHandle(Handle);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub(super) type Signal = Arc<Mutex<Option<Instant>>>;
pub(super) type Health = Arc<Mutex<(bool, i64, Option<Instant>)>>;

#[derive(Clone, Copy)]
pub(super) enum Database {
    Desktop,
    Orca,
}

impl Database {
    fn matches(self, name: &str) -> bool {
        let base = name.strip_suffix("-wal").unwrap_or(name);
        match self {
            Self::Desktop => ["thread_history_", "state_", "logs_"].iter().any(|prefix| {
                base.strip_prefix(prefix)
                    .and_then(|name| name.strip_suffix(".sqlite"))
                    .is_some_and(|version| version.parse::<u32>().is_ok())
            }),
            Self::Orca => base == "agent-session-domain.db",
        }
    }
}

pub(super) fn start_with_health(
    path: PathBuf,
    db: Database,
    signal: Signal,
    stop: Arc<AtomicBool>,
    health: Health,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("nx-limit-db-watch".into())
        .spawn(move || {
            let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
            while !stop.load(Ordering::Acquire) {
                watch(&path, db, &signal, &stop, &health);
                if !stop.load(Ordering::Acquire) {
                    if let Ok(mut status) = health.lock() {
                        *status = (
                            false,
                            status.1.saturating_add(1),
                            Some(Instant::now() + Duration::from_secs(1)),
                        );
                    }
                    thread::park_timeout(Duration::from_secs(1));
                }
            }
        })
}

fn relevant(db: Database, mut data: &[u8]) -> bool {
    // An overflow means the directory must be scanned again.
    if data.is_empty() {
        return true;
    }
    while data.len() >= 12 {
        let next = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        let Some(name) = data.get(12..12 + len) else {
            break;
        };
        let name: Vec<_> = name
            .chunks_exact(2)
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect();
        if db.matches(&String::from_utf16_lossy(&name)) {
            return true;
        }
        if next < 12 || next >= data.len() {
            break;
        }
        data = &data[next..];
    }
    false
}

fn watch(path: &[u16], db: Database, signal: &Signal, stop: &AtomicBool, health: &Health) {
    // Directory subscriptions survive SQLite WAL deletion and recreation.
    let dir = unsafe { CreateFileW(path.as_ptr(), 1, 7, null_mut(), 3, 0x42000000, null_mut()) };
    if dir as isize == -1 {
        return;
    }
    let dir = OwnedHandle(dir);
    let event = unsafe { CreateEventW(null_mut(), 0, 0, std::ptr::null()) };
    if event.is_null() {
        return;
    }
    let event = OwnedHandle(event);
    let mut buffer = [0u32; 4096];
    while !stop.load(Ordering::Acquire) {
        let mut op = Overlapped {
            event: event.0,
            ..Overlapped::default()
        };
        let queued = unsafe {
            ReadDirectoryChangesW(
                dir.0,
                buffer.as_mut_ptr().cast(),
                16384,
                0,
                0x19,
                null_mut(),
                &mut op,
                null_mut(),
            )
        };
        if queued == 0 {
            return;
        }
        if let Ok(mut status) = health.lock() {
            *status = (true, 0, None);
        }
        let mut bytes = 0;
        loop {
            let status = unsafe { WaitForSingleObject(event.0, 250) };
            if status == 0 {
                break;
            }
            if status != 258 || stop.load(Ordering::Acquire) {
                // Drain the outstanding I/O before releasing its stack buffers.
                unsafe {
                    CancelIoEx(dir.0, &mut op);
                    GetOverlappedResult(dir.0, &mut op, &mut bytes, 1);
                }
                return;
            }
        }
        if unsafe { GetOverlappedResult(dir.0, &mut op, &mut bytes, 0) } == 0 {
            return;
        }
        let data = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), bytes as usize) };
        if relevant(db, data) {
            if let Ok(mut pending) = signal.lock() {
                pending.get_or_insert_with(Instant::now);
            }
        }
    }
}

const POLL: Duration = Duration::from_secs(20);
const SCAN: Duration = Duration::from_secs(2);
const MERGE: Duration = Duration::from_millis(150);
pub(super) const RETRY: Duration = Duration::from_millis(500);

pub(super) struct Schedule {
    pub(super) due: Instant,
    pub(super) scan_due: Instant,
    pub(super) retry: Option<Instant>,
}
impl Schedule {
    pub(super) fn next(&mut self, now: Instant, change: &Signal) -> Option<Wake> {
        if now >= self.due {
            self.due = now + POLL;
            self.scan_due = now + SCAN;
            return Some(Wake::Poll);
        }
        if self.retry.is_some_and(|retry| now >= retry) {
            self.retry = None;
            return Some(Wake::Retry);
        }
        let mut change = change.lock().unwrap();
        if change.is_some_and(|c| now >= c + MERGE) {
            *change = None;
            self.retry.get_or_insert(now + RETRY);
            self.scan_due = now + SCAN;
            return Some(Wake::Event);
        }
        if now >= self.scan_due {
            self.scan_due = now + SCAN;
            return Some(Wake::Scan);
        }
        None
    }
}

#[derive(Clone, Copy)]
pub(super) enum Wake {
    Event,
    Poll,
    Retry,
    Scan,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_failure_wakes_watcher_without_a_global_switch_delay() {
        let start = Instant::now();
        let signal = Signal::default();
        let mut schedule = Schedule {
            due: start + POLL,
            scan_due: start + SCAN,
            retry: None,
        };
        for offset in [1, 10, 12] {
            let now = start + Duration::from_secs(offset);
            *signal.lock().unwrap() = Some(now - MERGE);
            if matches!(schedule.next(now, &signal), Some(Wake::Retry)) {
                assert!(matches!(schedule.next(now, &signal), Some(Wake::Event)));
            }
            assert!(signal.lock().unwrap().is_none());
        }
    }

    #[test]
    fn continuous_changes_cannot_starve_poll_or_retry() {
        let start = Instant::now();
        let signal = Signal::default();
        let mut schedule = Schedule {
            due: start + POLL,
            scan_due: start + SCAN,
            retry: None,
        };
        for step in 1..100 {
            let now = start + Duration::from_millis(200 * step);
            *signal.lock().unwrap() = Some(now - MERGE);
            assert!(matches!(
                schedule.next(now, &signal),
                Some(Wake::Event | Wake::Retry)
            ));
        }
        let due = start + POLL;
        *signal.lock().unwrap() = Some(due - MERGE);
        schedule.retry = Some(due);
        assert!(matches!(schedule.next(due, &signal), Some(Wake::Poll)));
        assert!(matches!(schedule.next(due, &signal), Some(Wake::Retry)));
        assert!(matches!(schedule.next(due, &signal), Some(Wake::Event)));
        assert_eq!(schedule.due, due + POLL);
    }
}
