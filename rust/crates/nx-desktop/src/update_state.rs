use crate::panel_focus::{BlurLease, BlurLeases, BlurReason};
use crate::updater::{self, Release, ReleaseSource};
use nx_vault::json::Json;
use std::io::{Error, Result};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{self, Receiver, TryRecvError},
    Arc,
};

enum Completed {
    Checked(Release),
    Downloaded(Vec<u8>),
}
struct Job {
    receiver: Receiver<Result<Completed>>,
    cancel: Arc<AtomicBool>,
    checking: bool,
    progress: Arc<Progress>,
    blur: Option<BlurLease>,
}

#[derive(Default)]
struct Progress {
    read: AtomicUsize,
    total: AtomicUsize,
}

pub(crate) struct Updates {
    pub executable: PathBuf,
    source: Arc<dyn ReleaseSource>,
    next_check: i64,
    job: Option<Job>,
    release: Option<Release>,
    download: Option<Vec<u8>>,
    status: &'static str,
    detail: String,
    failure_stage: Option<&'static str>,
    install_blur: Option<BlurLease>,
}
impl Updates {
    pub fn new(executable: PathBuf, source: Arc<dyn ReleaseSource>) -> Self {
        Self {
            executable,
            source,
            next_check: 0,
            job: None,
            release: None,
            download: None,
            status: "idle",
            detail: String::new(),
            failure_stage: None,
            install_blur: None,
        }
    }
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn tick(&mut self, now: i64, scheduled: bool) {
        if let Some(job) = &self.job {
            let result = match job.receiver.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Err(Error::other("update worker stopped")),
                Err(TryRecvError::Empty) => return,
            };
            let checking = job.checking;
            let cancelled = job.cancel.load(Ordering::Acquire);
            self.job = None;
            match result {
                Ok(Completed::Checked(release)) => {
                    self.next_check = now.saturating_add(6 * 60 * 60);
                    let same_image = self.release.as_ref().is_some_and(|old| {
                        old.version == release.version && old.image == release.image
                    });
                    if !same_image || !release.available {
                        self.download = None;
                    }
                    self.status = if self.download.is_some() {
                        "ready"
                    } else if release.available {
                        "available"
                    } else {
                        "current"
                    };
                    self.release = Some(release);
                }
                Ok(Completed::Downloaded(bytes)) if !cancelled => {
                    self.download = Some(bytes);
                    self.status = "ready";
                }
                _ if cancelled => self.status = "available",
                _ => {
                    self.next_check = now.saturating_add(15 * 60);
                    self.failure_stage = Some(if checking { "check" } else { "download" });
                    self.status = "error";
                    self.detail = if checking {
                        "release check failed"
                    } else {
                        "release download failed"
                    }
                    .into();
                }
            }
        }
        if scheduled && now >= self.next_check && self.status != "installing" {
            let _ = self.start(true, None);
        }
    }
    pub fn protect_check(&mut self, leases: &BlurLeases) -> bool {
        if let Some(job) = self.job.as_mut().filter(|job| job.checking) {
            leases.sync(&mut job.blur, BlurReason::Update, true);
            true
        } else {
            false
        }
    }

    pub fn start(&mut self, checking: bool, leases: Option<&BlurLeases>) -> Result<()> {
        if self.busy() || self.status == "installing" {
            return Err(Error::other("update operation is busy"));
        }
        let release = if checking {
            None
        } else {
            Some(
                self.release
                    .clone()
                    .filter(|item| item.available)
                    .ok_or_else(|| Error::other("no newer release"))?,
            )
        };
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let source = self.source.clone();
        let blur = leases.map(|leases| leases.acquire(BlurReason::Update));
        let progress = Arc::new(Progress::default());
        let worker_progress = progress.clone();
        std::thread::Builder::new()
            .name("nx-update-download".into())
            .spawn(move || {
                let result = match release {
                    Some(release) => updater::download_with_progress(
                        source.as_ref(),
                        &release,
                        &flag,
                        &|read, total| {
                            worker_progress
                                .total
                                .store(total.unwrap_or(0), Ordering::Relaxed);
                            worker_progress.read.store(read, Ordering::Release);
                        },
                    )
                    .map(Completed::Downloaded),
                    None => updater::check(source.as_ref(), crate::assets::PRODUCT_VERSION, &flag)
                        .map(Completed::Checked),
                };
                let _ = sender.send(result);
            })?;
        self.status = if checking { "checking" } else { "downloading" };
        self.detail.clear();
        self.failure_stage = None;
        if !checking {
            self.download = None;
        }
        self.job = Some(Job {
            receiver,
            cancel,
            checking,
            progress,
            blur,
        });
        Ok(())
    }
    pub fn cancel(&self) {
        if let Some(job) = self.job.as_ref().filter(|job| !job.checking) {
            job.cancel.store(true, Ordering::Release);
        }
    }
    pub fn install(
        &mut self,
        leases: &BlurLeases,
        quit: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let (Some(release), Some(bytes)) = (&self.release, &self.download) else {
            return Err(Error::other("no verified download"));
        };
        let blur = leases.acquire(BlurReason::Update);
        updater::prepare_update(
            &self.executable,
            crate::assets::PRODUCT_VERSION,
            release,
            bytes,
            quit,
        )?;
        self.install_blur = Some(blur);
        self.status = "installing";
        Ok(())
    }
    pub fn snapshot(&self) -> Json {
        let job = self.job.as_ref().filter(|job| !job.checking);
        let (bytes, total) = job.map_or((0, 0), |job| {
            (
                job.progress.read.load(Ordering::Acquire),
                job.progress.total.load(Ordering::Relaxed),
            )
        });
        Json::object([
            ("status", Json::from(self.status)),
            ("current", Json::from(crate::assets::PRODUCT_VERSION)),
            ("installable", Json::Bool(self.executable.is_file())),
            (
                "available",
                Json::Bool(self.release.as_ref().is_some_and(|r| r.available)),
            ),
            (
                "version",
                self.release
                    .as_ref()
                    .map_or(Json::Null, |r| Json::from(r.version.clone())),
            ),
            (
                "notes",
                self.release
                    .as_ref()
                    .map_or(Json::Null, |r| Json::from(r.notes.clone())),
            ),
            ("message", Json::from(self.detail.clone())),
            (
                "failure_stage",
                self.failure_stage.map_or(Json::Null, Json::from),
            ),
            ("bytes_downloaded", Json::Int(bytes as i64)),
            (
                "bytes_total",
                if total == 0 {
                    Json::Null
                } else {
                    Json::Int(total as i64)
                },
            ),
            (
                "cancelling",
                Json::Bool(job.is_some_and(|job| job.cancel.load(Ordering::Acquire))),
            ),
            (
                "progress",
                match (self.download.is_some(), total) {
                    (true, _) => Json::Int(100),
                    (_, 0) => Json::Null,
                    _ => Json::Int((bytes.saturating_mul(100) / total).min(100) as i64),
                },
            ),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{HttpRequest, HttpResponse};

    struct OfflineReleaseSource;

    impl ReleaseSource for OfflineReleaseSource {
        fn get(
            &self,
            _request: &HttpRequest,
            _limit: usize,
            _cancel: &AtomicBool,
        ) -> Result<HttpResponse> {
            Err(Error::other("fixture release unavailable"))
        }
    }

    #[test]
    fn scheduled_checks_recover_in_background_without_acquiring_focus() {
        let leases = BlurLeases::default();
        let mut updates = Updates::new(PathBuf::new(), Arc::new(OfflineReleaseSource));
        updates.tick(1000, true);
        assert_eq!(updates.snapshot().str_at("status"), Some("checking"));
        assert!(!leases.holds(BlurReason::Update));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while updates.busy() && std::time::Instant::now() < deadline {
            updates.tick(1000, true);
            std::thread::yield_now();
        }
        assert_eq!(updates.snapshot().str_at("failure_stage"), Some("check"));
        updates.tick(1899, true);
        assert!(!updates.busy());
        updates.tick(1900, true);
        assert_eq!(updates.snapshot().str_at("status"), Some("checking"));
        assert!(!leases.holds(BlurReason::Update));
    }

    #[test]
    fn update_check_takeover_progress_cancel_and_disconnect_release_only_update_lease() {
        let leases = BlurLeases::default();
        let modal = leases.acquire(BlurReason::Modal);
        let mut updates = Updates::new(PathBuf::new(), Arc::new(updater::SystemReleaseSource));
        let (sender, receiver) = mpsc::channel();
        updates.job = Some(Job {
            receiver,
            checking: true,
            cancel: Arc::default(),
            progress: Arc::default(),
            blur: None,
        });
        assert!(!leases.holds(BlurReason::Update));
        assert!(updates.protect_check(&leases));
        assert!(leases.holds(BlurReason::Update));
        drop(sender);
        updates.tick(1, false);
        assert_eq!(updates.snapshot().str_at("failure_stage"), Some("check"));
        assert!(!leases.holds(BlurReason::Update));
        let (sender, receiver) = mpsc::channel();
        let progress = Arc::new(Progress::default());
        updates.job = Some(Job {
            receiver,
            checking: false,
            cancel: Arc::default(),
            progress: progress.clone(),
            blur: Some(leases.acquire(BlurReason::Update)),
        });
        progress.read.store(25, Ordering::Release);
        assert_eq!(updates.snapshot().get("progress"), Some(&Json::Null));
        progress.total.store(100, Ordering::Release);
        let data = updates.snapshot();
        assert_eq!(data.int_at("bytes_downloaded"), Some(25));
        assert_eq!(data.int_at("bytes_total"), Some(100));
        assert_eq!(data.int_at("progress"), Some(25));
        updates.cancel();
        updates.tick(2, false);
        assert_eq!(updates.snapshot().bool_at("cancelling"), Some(true));
        assert!(leases.holds(BlurReason::Update));
        sender.send(Err(Error::other("cancelled"))).unwrap();
        updates.tick(3, false);
        assert!(!leases.holds(BlurReason::Update));
        assert!(leases.holds(BlurReason::Modal));
        drop(modal);
        assert!(!leases.suppressed());
    }
}
