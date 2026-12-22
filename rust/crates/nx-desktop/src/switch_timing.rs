use std::{
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub(crate) struct SwitchTiming {
    id: String,
    path: PathBuf,
    started: Instant,
}

impl SwitchTiming {
    #[cfg(windows)]
    pub(crate) fn new(dir: &std::path::Path) -> Self {
        Self {
            id: nx_vault::random_hex(16),
            path: dir.join("switch-timing.jsonl"),
            started: Instant::now(),
        }
    }

    pub(crate) fn mark(&self, stage: &'static str) {
        self.at(stage, Instant::now(), utc_ms(SystemTime::now()));
    }

    #[cfg(windows)]
    pub(crate) fn external(&self, stage: &'static str, utc_ms: u128) {
        self.write(stage, utc_ms, "null");
    }

    pub(crate) fn at(&self, stage: &'static str, at: Instant, utc_ms: u128) {
        let elapsed_ms = if at < self.started {
            -(self.started.duration_since(at).as_millis() as i64)
        } else {
            at.duration_since(self.started).as_millis() as i64
        };
        self.write(stage, utc_ms, &elapsed_ms.to_string());
    }

    fn write(&self, stage: &'static str, utc_ms: u128, elapsed_ms: &str) {
        if self.id.is_empty() || nx_vault::atomic::assert_safe_path(&self.path).is_err() {
            return;
        }
        let line = format!(
            "{{\"id\":\"{}\",\"stage\":\"{stage}\",\"utc_ms\":{utc_ms},\"elapsed_ms\":{elapsed_ms}}}\n",
            self.id,
        );
        if let Ok(mut file) = OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.path)
        {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

pub(crate) fn utc_ms(time: SystemTime) -> u128 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
