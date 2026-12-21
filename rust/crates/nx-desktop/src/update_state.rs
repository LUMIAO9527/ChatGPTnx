use crate::updater::{self, Release, ReleaseSource};
use nx_vault::json::Json;
use std::io::{Error, Result};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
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
                _ if checking => {
                    self.next_check = now.saturating_add(15 * 60);
                    self.status = "error";
                    self.detail = "release check failed".into();
                }
                _ => {
                    self.status = "error";
                    self.detail = "release download failed".into();
                }
            }
        }
        if scheduled && now >= self.next_check && self.status != "installing" {
            let _ = self.start(true);
        }
    }
    pub fn start(&mut self, checking: bool) -> Result<()> {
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
        std::thread::Builder::new()
            .name("nx-update-download".into())
            .spawn(move || {
                let result = match release {
                    Some(release) => updater::download(source.as_ref(), &release, &flag)
                        .map(Completed::Downloaded),
                    None => updater::check(source.as_ref(), crate::assets::PRODUCT_VERSION, &flag)
                        .map(Completed::Checked),
                };
                let _ = sender.send(result);
            })?;
        self.status = if checking { "checking" } else { "downloading" };
        self.detail.clear();
        if !checking {
            self.download = None;
        }
        self.job = Some(Job {
            receiver,
            cancel,
            checking,
        });
        Ok(())
    }
    pub fn cancel(&self) {
        if let Some(job) = self.job.as_ref().filter(|job| !job.checking) {
            job.cancel.store(true, Ordering::Release);
        }
    }
    pub fn install(&mut self, quit: impl FnOnce() -> Result<()>) -> Result<()> {
        let (Some(release), Some(bytes)) = (&self.release, &self.download) else {
            return Err(Error::other("no verified download"));
        };
        updater::prepare_update(
            &self.executable,
            crate::assets::PRODUCT_VERSION,
            release,
            bytes,
            quit,
        )?;
        self.status = "installing";
        Ok(())
    }
    pub fn snapshot(&self) -> Json {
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
                "progress",
                Json::Int(if self.download.is_some() { 100 } else { 0 }),
            ),
        ])
    }
}
