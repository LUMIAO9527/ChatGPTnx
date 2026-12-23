use nx_desktop::ports::{HttpRequest, HttpResponse};
use nx_desktop::shell::{RegistryError, RegistryPort, AUTOSTART_KEY, AUTOSTART_VALUE};
use nx_desktop::uninstaller::{apply_committed, SystemFiles};
use nx_desktop::updater::{
    self, ApplyPort, Candidate, Image, Launch, Outcome, ReleaseSource, Transaction, BINARY_LIMIT,
    METADATA_LIMIT,
};
use nx_vault::{json::Json, sha256};
use std::collections::VecDeque;
use std::fs;
use std::io::{Error, Result};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use std::time::Duration;

fn image(byte: u8) -> Vec<u8> {
    let mut result = vec![byte; 1024];
    result[..2].copy_from_slice(b"MZ");
    result
}
fn write_json(path: &Path, value: &Json) {
    fs::write(path, value.to_compact().unwrap()).unwrap();
}
fn response(status: u16, body: Vec<u8>) -> HttpResponse {
    HttpResponse {
        status,
        headers: vec![],
        body,
    }
}

struct Source(Mutex<VecDeque<HttpResponse>>, bool);
impl Source {
    fn new(responses: Vec<HttpResponse>) -> Self {
        Self(Mutex::new(responses.into()), false)
    }
}
impl ReleaseSource for Source {
    fn get(&self, req: &HttpRequest, _: usize, cancelled: &AtomicBool) -> Result<HttpResponse> {
        if req.url.starts_with("https://api.github.com/") {
            assert_eq!(
                req.url,
                "https://api.github.com/repositories/1390625230/releases/latest"
            );
        }
        if self.1 {
            cancelled.store(true, Ordering::Release);
        }
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| Error::other("unexpected HTTP request"))
    }
}
fn metadata(size: usize, hash: &str) -> HttpResponse {
    response(200, format!(r#"{{"url":"https://api.github.com/repos/luirai/ChatGPTnx/releases/12","tag_name":"v3.0.1","draft":false,"prerelease":false,"assets":[{{"state":"uploaded","name":"ChatGPTnx.exe","size":{size},"digest":"sha256:{hash}","browser_download_url":"https://github.com/luirai/ChatGPTnx/releases/download/v3.0.1/ChatGPTnx.exe"}}]}}"#).into_bytes())
}

#[test]
fn renamed_repository_owner_is_bound_to_numeric_lookup() {
    let cancel = AtomicBool::new(false);
    let body = String::from_utf8(metadata(1024, &"a".repeat(64)).body).unwrap();
    let check = |s: String| {
        updater::check(
            &Source::new(vec![response(200, s.into_bytes())]),
            "3.0.0",
            &cancel,
        )
    };
    assert!(check(body.replace("luirai", "new-owner")).is_ok());
    assert!(check(body.replacen("luirai", "new-owner", 1)).is_err());
    assert!(check(body.replace("ChatGPTnx/", "other/")).is_err());
    assert!(check(body.replace("luirai", "../other")).is_err());
    let redirect = HttpResponse {
        status: 302,
        headers: vec![(
            "Location".into(),
            "https://api.github.com/repos/other/ChatGPTnx/releases/latest".into(),
        )],
        body: vec![],
    };
    let source = Source::new(vec![redirect, response(200, body.into_bytes())]);
    assert!(updater::check(&source, "3.0.0", &cancel).is_err());
}

#[test]
fn release_requires_bounded_metadata_asset_and_matching_digest() {
    let binary = image(3);
    let hash = sha256::digest_hex(&binary);
    let cancel = AtomicBool::new(false);
    let mut stale = metadata(binary.len(), &hash);
    stale.body = String::from_utf8(stale.body)
        .unwrap()
        .replace(
            "https://github.com/luirai/",
            "https://github.com/former-owner/",
        )
        .into_bytes();
    assert!(updater::check(&Source::new(vec![stale]), "3.0.0", &cancel).is_err());
    assert!(updater::check(
        &Source::new(vec![response(200, vec![0; METADATA_LIMIT + 1])]),
        "3.0.0",
        &cancel
    )
    .is_err());
    assert!(updater::check(
        &Source::new(vec![metadata(BINARY_LIMIT + 1, &hash)]),
        "3.0.0",
        &cancel
    )
    .is_err());
    let source = Source::new(vec![
        metadata(binary.len(), &hash),
        response(200, binary.clone()),
    ]);
    let release = updater::check(&source, "3.0.0", &cancel).unwrap();
    assert!(release.available);
    assert_eq!(
        updater::download(&source, &release, &cancel).unwrap(),
        binary
    );
    assert!(updater::download(
        &Source::new(vec![response(200, image(4))]),
        &release,
        &cancel
    )
    .is_err());
    assert!(updater::download(
        &Source::new(vec![response(200, vec![0; binary.len() + 1])]),
        &release,
        &cancel
    )
    .is_err());
}

#[test]
fn non_allowlisted_redirect_and_cancellation_fail_before_accepting_bytes() {
    let bytes = image(3);
    let hash = sha256::digest_hex(&bytes);
    let cancel = AtomicBool::new(false);
    let release = updater::check(
        &Source::new(vec![metadata(bytes.len(), &hash)]),
        "3.0.0",
        &cancel,
    )
    .unwrap();
    for url in [
        "http://github.com/a",
        "https://github.com.evil.test/a",
        "https://github.com@evil.test/a",
    ] {
        let source = Source::new(vec![
            HttpResponse {
                status: 302,
                headers: vec![("Location".into(), url.into())],
                body: Vec::new(),
            },
            response(200, bytes.clone()),
        ]);
        assert!(updater::download(&source, &release, &cancel).is_err());
        assert_eq!(source.0.lock().unwrap().len(), 1);
    }
    let mut source = Source::new(vec![response(200, bytes)]);
    source.1 = true;
    assert_eq!(
        updater::download(&source, &release, &cancel)
            .unwrap_err()
            .to_string(),
        "cancelled"
    );
}

struct Fixture {
    home: PathBuf,
    install: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let home = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("nx-maintenance")
            .join(nx_vault::random_hex(16));
        let install = home.join("installed");
        fs::create_dir_all(&install).unwrap();
        fs::write(install.join("ChatGPTnx.exe"), image(1)).unwrap();
        Self { home, install }
    }
    fn transaction(&self) -> Transaction {
        let batch = self.install.join("_wip/update").join("a".repeat(32));
        fs::create_dir_all(&batch).unwrap();
        fs::write(batch.join("candidate.exe"), image(2)).unwrap();
        Transaction {
            executable: self.install.join("ChatGPTnx.exe"),
            batch,
            old: Image::measure(&image(1)),
            new: Image::measure(&image(2)),
            current: "3.0.0".into(),
            target: "3.0.1".into(),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[test]
fn successful_update_ack_returns_exit_zero() {
    use nx_desktop::service::Service;
    use nx_desktop::webview_host::{
        DynamicWebView2Host, HostedDocument, WebViewConfig, WebViewError, WebViewHost,
        WebViewRuntime,
    };

    #[derive(Default)]
    struct ReadyHost(bool);
    impl WebViewHost for ReadyHost {
        fn create(&mut self, _: &WebViewConfig) -> std::result::Result<(), WebViewError> {
            Ok(())
        }
        fn load(&mut self, _: u64, _: &HostedDocument) -> std::result::Result<(), WebViewError> {
            self.0 = true;
            Ok(())
        }
        fn run_script(&mut self, _: &str) -> std::result::Result<(), WebViewError> {
            Ok(())
        }
        fn destroy(&mut self) -> std::result::Result<(), WebViewError> {
            Ok(())
        }
    }

    let config = WebViewConfig::default();
    let mut normal = WebViewRuntime::new(ReadyHost::default(), Service::new());
    assert_eq!(
        normal
            .start_for_cli(&config, None::<fn(&mut ReadyHost) -> std::io::Result<()>>)
            .unwrap(),
        0
    );
    assert!(normal.host().0);
    let mut runtime = WebViewRuntime::new(ReadyHost::default(), Service::new());
    let exit = runtime
        .start_for_cli(
            &config,
            Some(|host: &mut ReadyHost| {
                assert!(host.0);
                Ok(())
            }),
        )
        .unwrap();
    assert_eq!(exit, 0);

    let mut runtime = WebViewRuntime::new(DynamicWebView2Host::new(), Service::new());
    let error = runtime
        .start_for_cli(
            &config,
            Some(|_: &mut DynamicWebView2Host| panic!("ACK without a live window")),
        )
        .unwrap_err();
    assert_eq!(error.code, "webview2_unavailable");
}

#[test]
fn uninstall_confirmation_uses_utf8_chinese() {
    let prompt = nx_desktop::uninstaller::CONFIRM_PROMPT;
    assert!(prompt.starts_with("卸载 ChatGPTnx？"));
    assert!(prompt.contains("是：保留账号与数据。"));
    assert!(prompt.contains("否：删除此设备保存的账号与数据。"));
    assert!(prompt.contains("取消：返回。"));
    assert!(!prompt.contains(['?', '\u{fffd}']));
}

#[test]
fn maintenance_lock_uses_writable_temp_storage() {
    let fixture = Fixture::new();
    let lock = updater::lock(&fixture.install).unwrap();
    assert!(updater::lock(&fixture.install).is_err());
    assert_eq!(fs::read_dir(&fixture.home).unwrap().count(), 1);
    let root = std::path::absolute(&fixture.install).unwrap();
    let key = sha256::digest_hex(root.to_string_lossy().to_lowercase().as_bytes());
    let path = std::env::temp_dir().join(format!("chatgptnx-maintenance-{key}.lock"));
    assert!(path.is_file());
    drop(lock);
    fs::remove_file(path).unwrap();
}

fn backups(transaction: &Transaction) -> PathBuf {
    transaction
        .batch
        .parent()
        .unwrap()
        .join("backups")
        .join(transaction.batch.file_name().unwrap())
}

#[derive(Clone, Copy)]
enum Ack {
    Good,
    CleanExit,
    WrongToken,
    WrongPid,
    Dead,
    Timeout,
}

struct FakeChild {
    pid: u32,
    live: bool,
    clean_exit: bool,
    stops: std::rc::Rc<std::cell::Cell<usize>>,
}
impl Candidate for FakeChild {
    fn pid(&self) -> u32 {
        self.pid
    }
    fn alive(&mut self) -> Result<bool> {
        Ok(self.live)
    }
    fn exited_successfully(&mut self) -> Result<bool> {
        Ok(self.clean_exit)
    }
    fn stop(&mut self) -> Result<()> {
        self.stops.set(self.stops.get() + 1);
        self.live = false;
        Ok(())
    }
}
#[derive(Default)]
struct Processes {
    launches: Vec<Launch>,
    acks: VecDeque<Ack>,
    stops: std::rc::Rc<std::cell::Cell<usize>>,
    locked: bool,
    corrupt: bool,
}
impl ApplyPort for Processes {
    fn launch(&mut self, launch: &Launch) -> Result<Box<dyn Candidate>> {
        let ack = self.acks.pop_front().expect("unexpected launch");
        let pid = 101 + self.launches.len() as u32;
        self.launches.push(launch.clone());
        assert!(!launch.batch.join("started.json").exists());
        if !matches!(ack, Ack::Timeout) {
            write_json(
                &launch.batch.join("started.json"),
                &Json::object([
                    ("ready", Json::Bool(true)),
                    ("version", Json::from(launch.version.clone())),
                    (
                        "token",
                        Json::from(if matches!(ack, Ack::WrongToken) {
                            "0".repeat(32)
                        } else {
                            launch.token.clone()
                        }),
                    ),
                    (
                        "pid",
                        Json::Int(if matches!(ack, Ack::WrongPid) {
                            2
                        } else {
                            pid.into()
                        }),
                    ),
                    ("launcher_pid", Json::Int(0)),
                    ("payload_id", Json::from("")),
                ]),
            );
        }
        if self.corrupt {
            fs::write(launch.batch.join("previous.exe"), b"corrupt").unwrap();
        }
        Ok(Box::new(FakeChild {
            pid,
            live: !matches!(ack, Ack::Dead | Ack::CleanExit),
            clean_exit: matches!(ack, Ack::CleanExit),
            stops: self.stops.clone(),
        }))
    }
    fn replace(&mut self, path: &Path, bytes: &[u8]) -> Result<()> {
        if self.locked {
            return Err(Error::other("locked"));
        }
        nx_vault::atomic::atomic_replace(path, bytes, false).map_err(Error::other)
    }
    fn ack_timeout(&self) -> Duration {
        Duration::from_millis(5)
    }
}

#[test]
fn upgrade_verifies_started_and_keeps_previous() {
    let fixture = Fixture::new();
    let transaction = fixture.transaction();
    let mut port = Processes {
        acks: [Ack::CleanExit].into(),
        ..Default::default()
    };
    assert_eq!(transaction.apply(&mut port).unwrap(), Outcome::Installed);
    assert!(!transaction.batch.exists());
    assert_eq!(fs::read(&transaction.executable).unwrap(), image(2));
    assert_eq!(
        fs::read(backups(&transaction).join("previous.exe")).unwrap(),
        image(1)
    );
    assert!(transaction.apply(&mut port).is_err());
}

#[test]
fn mismatched_or_dead_ack_and_timeout_trigger_fresh_recovery() {
    for first in [Ack::WrongToken, Ack::WrongPid, Ack::Dead, Ack::Timeout] {
        let fixture = Fixture::new();
        let transaction = fixture.transaction();
        let mut port = Processes {
            acks: [first, Ack::Timeout, Ack::Good].into(),
            ..Default::default()
        };
        assert_eq!(transaction.apply(&mut port).unwrap(), Outcome::RolledBack);
        assert_eq!(port.stops.get(), 2);
        assert_eq!(fs::read(&transaction.executable).unwrap(), image(1));
        assert_eq!(
            fs::read(backups(&transaction).join("failed.exe")).unwrap(),
            image(2)
        );
        assert_ne!(port.launches[0].token, port.launches[1].token);
        assert_ne!(port.launches[1].token, port.launches[2].token);
        assert_ne!(port.launches[1].batch, port.launches[2].batch);
        assert!(!transaction.batch.exists());
        assert!(!port.launches[2].batch.exists());
    }
}

#[test]
fn locked_destination_keeps_old_image_and_still_requires_recovery_ack() {
    let fixture = Fixture::new();
    let transaction = fixture.transaction();
    let mut port = Processes {
        locked: true,
        acks: [Ack::Good].into(),
        ..Default::default()
    };
    assert_eq!(transaction.apply(&mut port).unwrap(), Outcome::RolledBack);
    assert_eq!(port.launches[0].version, "3.0.0");
    assert_eq!(fs::read(&transaction.executable).unwrap(), image(1));
    assert_eq!(
        fs::read(backups(&transaction).join("failed.exe")).unwrap(),
        image(2)
    );
}

#[test]
fn corrupt_previous_or_failed_recovery_ack_needs_recovery() {
    for corrupt in [false, true] {
        let fixture = Fixture::new();
        let transaction = fixture.transaction();
        let mut port = Processes {
            corrupt,
            acks: [Ack::Timeout; 3].into(),
            ..Default::default()
        };
        assert_eq!(
            transaction.apply(&mut port).unwrap(),
            Outcome::RecoveryNeeded
        );
        assert_eq!(port.launches.len(), if corrupt { 2 } else { 3 });
        assert_eq!(
            fs::read(backups(&transaction).join("failed.exe")).unwrap(),
            image(2)
        );
    }
}

#[test]
fn changed_plan_reused_batch_and_bad_token_rejected() {
    let fixture = Fixture::new();
    let transaction = fixture.transaction();
    let worker = transaction.batch.join("helper.exe");
    fs::write(&worker, image(1)).unwrap();
    let plan = transaction.batch.join("plan.json");
    fs::write(&plan, b"{}").unwrap();
    let hash = sha256::digest_hex(b"{}");
    fs::write(plan, b"{ }").unwrap();
    assert_eq!(
        updater::apply_helper(&transaction.batch, &hash, &worker)
            .unwrap_err()
            .to_string(),
        "plan digest mismatch"
    );
    let ack = transaction.batch.join("started.json");
    for token in ["A".repeat(32), "0".repeat(31), "x".repeat(32)] {
        assert!(Launch::load(&transaction.executable, &ack, &token, "3.0.1").is_err());
    }
    fs::write(transaction.batch.join("applying"), b"").unwrap();
    assert_eq!(
        transaction
            .apply(&mut Processes::default())
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists
    );
}

#[test]
fn reparse_batch_refused_before_image_changes() {
    let fixture = Fixture::new();
    let transaction = fixture.transaction();
    let relocated = transaction.batch.parent().unwrap().join("relocated");
    fs::rename(&transaction.batch, &relocated).unwrap();
    #[cfg(windows)]
    {
        let junction = std::process::Command::new("cmd")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(transaction.batch.file_name().unwrap())
            .arg("relocated")
            .current_dir(transaction.batch.parent().unwrap())
            .output()
            .unwrap();
        assert!(junction.status.success(), "{:?}", junction);
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&relocated, &transaction.batch).unwrap();
    assert!(transaction.apply(&mut Processes::default()).is_err());
    assert_eq!(fs::read(&transaction.executable).unwrap(), image(1));
}

#[derive(Default)]
struct Registry(Vec<(String, String)>);
impl RegistryPort for Registry {
    fn set_string(&mut self, _: &str, _: &str, _: &str) -> std::result::Result<(), RegistryError> {
        unreachable!()
    }
    fn delete_value(&mut self, key: &str, name: &str) -> std::result::Result<(), RegistryError> {
        self.0.push((key.into(), name.into()));
        Ok(())
    }
}

#[test]
fn uninstall_requires_matching_prepared_and_commit_and_obeys_keep() {
    for keep in [true, false] {
        let fixture = Fixture::new();
        let exe = fixture.install.join("ChatGPTnx.exe");
        let token = "b".repeat(32);
        let staging = fixture.home.join(".chatgptnx-uninstall");
        let batch = staging.join(&token);
        fs::create_dir_all(&batch).unwrap();
        fs::write(batch.join("helper.exe"), image(1)).unwrap();
        let data = ["_data", "accounts.txt", "snapshots"];
        for name in data {
            fs::write(fixture.install.join(name), b"user data").unwrap();
        }
        fs::create_dir_all(fixture.install.join("_wip/runtime")).unwrap();
        let mut registry = Registry::default();
        let mut run =
            || apply_committed(&SystemFiles, &mut registry, &exe, keep, &batch, &token, 7);
        assert!(run().is_err());
        write_json(
            &batch.join("prepared.json"),
            &Json::object([("token", Json::from(token.clone())), ("pid", Json::Int(7))]),
        );
        assert!(run().is_err());
        write_json(
            &batch.join("commit.json"),
            &Json::object([("token", Json::from("wrong"))]),
        );
        assert!(run().is_err());
        assert!(exe.is_file());
        for name in data {
            assert_eq!(fs::read(fixture.install.join(name)).unwrap(), b"user data");
        }
        write_json(
            &batch.join("commit.json"),
            &Json::object([("token", Json::from(token.clone()))]),
        );
        run().unwrap();
        assert!(!batch.exists());
        assert!(!staging.exists());
        assert_eq!(registry.0, [(AUTOSTART_KEY.into(), AUTOSTART_VALUE.into())]);
        assert!(!exe.exists());
        assert!(!fixture.install.join("_wip/runtime").exists());
        assert_eq!(fixture.install.exists(), keep);
        for name in data {
            assert_eq!(fixture.install.join(name).exists(), keep);
        }
    }
}

#[cfg(windows)]
#[test]
fn running_uninstall_helper_removes_staging_after_exit() {
    const FIXTURE_PATH: &str = "NX_TEST_UNINSTALL_HOME";
    let token = "c".repeat(32);
    if let Some(home) = std::env::var_os(FIXTURE_PATH) {
        let home = PathBuf::from(home);
        let batch = home.join(".chatgptnx-uninstall").join(&token);
        let pid = std::process::id();
        write_json(
            &batch.join("prepared.json"),
            &Json::object([
                ("token", Json::from(token.clone())),
                ("pid", Json::Int(pid.into())),
            ]),
        );
        write_json(
            &batch.join("commit.json"),
            &Json::object([("token", Json::from(token.clone()))]),
        );
        apply_committed(
            &SystemFiles,
            &mut Registry::default(),
            &home.join("installed/ChatGPTnx.exe"),
            false,
            &batch,
            &token,
            pid,
        )
        .unwrap();
        assert!(batch.join("helper.exe").exists());
        return;
    }

    let fixture = Fixture::new();
    let staging = fixture.home.join(".chatgptnx-uninstall");
    let batch = staging.join(token);
    fs::create_dir_all(&batch).unwrap();
    let helper = batch.join("helper.exe");
    fs::copy(std::env::current_exe().unwrap(), &helper).unwrap();
    let output = std::process::Command::new(&helper)
        .args([
            "--exact",
            "running_uninstall_helper_removes_staging_after_exit",
        ])
        .env(FIXTURE_PATH, &fixture.home)
        .current_dir(&batch)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while staging.exists() {
        assert!(std::time::Instant::now() < deadline, "staging still exists");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!fixture.install.exists());
}

#[test]
fn service_checks_again_after_failure_and_success_at_the_required_intervals() {
    check_retry_intervals(false);
}

#[test]
fn download_failure_schedules_a_check_after_fifteen_minutes() {
    check_retry_intervals(true);
}

fn check_retry_intervals(download_failure: bool) {
    use nx_desktop::ports::{FakeClock, Ports};
    use nx_desktop::service::Service;
    use std::sync::Arc;
    use std::time::Instant;

    let fixture = Fixture::new();
    let bytes = image(2);
    let hash = sha256::digest_hex(&bytes);
    let mut responses = vec![
        response(503, Vec::new()),
        metadata(bytes.len(), &hash),
        metadata(bytes.len(), &hash),
    ];
    if download_failure {
        responses.insert(0, metadata(bytes.len(), &hash));
    }
    let source = Arc::new(Source::new(responses));
    let clock = FakeClock::new(1);
    let ports = Ports {
        clock: Box::new(clock.clone()),
        ..Ports::headless()
    };
    let mut service = Service::with_ports(ports)
        .with_maintenance(fixture.install.join("ChatGPTnx.exe"), source.clone());
    let status = |service: &Service| {
        service
            .get_data(false)
            .get("update")
            .unwrap()
            .str_at("status")
            .unwrap()
            .to_owned()
    };
    let await_status = |service: &Service, expected| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if status(service) == expected {
                break;
            }
            assert!(Instant::now() < deadline, "did not reach {expected}");
            std::thread::yield_now();
        }
    };
    if download_failure {
        await_status(&service, "available");
        assert_eq!(
            service.dispatch("download_update", &[]).unwrap().get("ok"),
            Some(&Json::Bool(true))
        );
    }
    await_status(&service, "error");
    clock.advance(899);
    assert_eq!(status(&service), "error");
    assert_eq!(source.0.lock().unwrap().len(), 2);
    clock.advance(1);
    await_status(&service, "available");
    clock.advance(6 * 60 * 60 - 1);
    assert_eq!(status(&service), "available");
    assert_eq!(source.0.lock().unwrap().len(), 1);
    clock.advance(1);
    await_status(&service, "available");
    assert!(source.0.lock().unwrap().is_empty());
}
