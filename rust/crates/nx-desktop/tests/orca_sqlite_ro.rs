#![cfg(windows)]

use nx_continuation::held_notice::HeldNotice;
use nx_continuation::ownership::{classify_ownership, DispatchOwnership};
use nx_continuation::store::{AppendMode, ContinuationStore};
use nx_desktop::orca_read::{
    ownership_for_role, resolve_orca_root, valid_profile_id, OrcaJournalError, OrcaRead,
    OrcaReadError,
};
use nx_desktop::ports::{
    FakeClock, FakeFiles, FakeHttp, FakeProcess, HeadlessUi, PortError, Ports,
};
use nx_desktop::service::Service;
use nx_desktop::sqlite_ro::{
    sqlite_file_uri, DatabaseProbe, ReadOnlyConnection, SqlRow, SqlValue, SqliteError,
    SqliteLibrary, SqliteRead, SqliteReadSession, Winsqlite3,
};
use nx_vault::json::Json;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "nx-desktop-orca-{name}-{}-{counter}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type FarProc = Option<unsafe extern "system" fn() -> isize>;
type TestOpen =
    unsafe extern "system" fn(*const c_char, *mut *mut c_void, i32, *const c_char) -> i32;
type TestClose = unsafe extern "system" fn(*mut c_void) -> i32;
type TestExec = unsafe extern "system" fn(
    *mut c_void,
    *const c_char,
    Option<unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_char, *mut *mut c_char) -> i32>,
    *mut c_void,
    *mut *mut c_char,
) -> i32;
type TestErrMsg = unsafe extern "system" fn(*mut c_void) -> *const c_char;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> FarProc;
}

fn load_symbol<T: Copy>(module: *mut c_void, name: &str) -> T {
    let name_bytes = format!("{name}\0");
    // SAFETY: module is a live module handle and name_bytes is NUL-terminated.
    let procedure = unsafe { GetProcAddress(module, name_bytes.as_ptr().cast()) };
    let procedure = procedure.unwrap_or_else(|| panic!("missing test sqlite symbol {name}"));
    // SAFETY: each requested symbol has the matching test FFI signature.
    unsafe { std::mem::transmute_copy::<unsafe extern "system" fn() -> isize, T>(&procedure) }
}

/// Test-only writable SQLite handle. Production `src/` contains no writable
/// SQLite entry point.
struct TestDb {
    module: *mut c_void,
    db: *mut c_void,
    exec_fn: TestExec,
    errmsg_fn: TestErrMsg,
    close_fn: TestClose,
}

struct WalUnavailableReader;

struct WalUnavailableSession;

impl SqliteReadSession for WalUnavailableSession {
    fn query(&self, _sql: &str, _params: &[SqlValue]) -> Result<Vec<SqlRow>, SqliteError> {
        Err(SqliteError::WalUnavailable(
            "WAL dependency unavailable".to_owned(),
        ))
    }

    fn probe(&self) -> Result<DatabaseProbe, SqliteError> {
        Err(SqliteError::WalUnavailable(
            "WAL dependency unavailable".to_owned(),
        ))
    }

    fn commit(&self) -> Result<(), SqliteError> {
        Ok(())
    }

    fn rollback(&self) -> Result<(), SqliteError> {
        Ok(())
    }
}

impl SqliteRead for WalUnavailableReader {
    fn query(
        &self,
        _db_path: &Path,
        _sql: &str,
        _params: &[SqlValue],
    ) -> Result<Vec<SqlRow>, SqliteError> {
        Err(SqliteError::WalUnavailable(
            "WAL dependency unavailable".to_owned(),
        ))
    }

    fn probe(&self, _db_path: &Path) -> Result<DatabaseProbe, SqliteError> {
        Err(SqliteError::WalUnavailable(
            "WAL dependency unavailable".to_owned(),
        ))
    }

    fn open_session<'a>(
        &'a self,
        _db_path: &'a Path,
    ) -> Result<Box<dyn SqliteReadSession + 'a>, SqliteError> {
        Ok(Box::new(WalUnavailableSession))
    }
}

struct HookSqlite {
    inner: Winsqlite3,
    hook: Rc<dyn Fn(&str)>,
}

impl SqliteRead for HookSqlite {
    fn query(
        &self,
        db_path: &Path,
        sql: &str,
        params: &[SqlValue],
    ) -> Result<Vec<SqlRow>, SqliteError> {
        self.inner.query(db_path, sql, params)
    }

    fn probe(&self, db_path: &Path) -> Result<DatabaseProbe, SqliteError> {
        self.inner.probe(db_path)
    }

    fn open_session<'a>(
        &'a self,
        db_path: &'a Path,
    ) -> Result<Box<dyn SqliteReadSession + 'a>, SqliteError> {
        let inner = self.inner.open_session(db_path)?;
        Ok(Box::new(HookSession {
            inner,
            hook: Rc::clone(&self.hook),
        }))
    }
}

struct HookSession<'a> {
    inner: Box<dyn SqliteReadSession + 'a>,
    hook: Rc<dyn Fn(&str)>,
}

impl SqliteReadSession for HookSession<'_> {
    fn query(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<SqlRow>, SqliteError> {
        (self.hook)(sql);
        self.inner.query(sql, params)
    }

    fn probe(&self) -> Result<DatabaseProbe, SqliteError> {
        self.inner.probe()
    }

    fn commit(&self) -> Result<(), SqliteError> {
        self.inner.commit()
    }

    fn rollback(&self) -> Result<(), SqliteError> {
        self.inner.rollback()
    }
}

struct AfterQuerySqlite {
    inner: Winsqlite3,
    hook: Rc<dyn Fn(&str)>,
}

impl SqliteRead for AfterQuerySqlite {
    fn query(
        &self,
        db_path: &Path,
        sql: &str,
        params: &[SqlValue],
    ) -> Result<Vec<SqlRow>, SqliteError> {
        self.inner.query(db_path, sql, params)
    }

    fn probe(&self, db_path: &Path) -> Result<DatabaseProbe, SqliteError> {
        self.inner.probe(db_path)
    }

    fn open_session<'a>(
        &'a self,
        db_path: &'a Path,
    ) -> Result<Box<dyn SqliteReadSession + 'a>, SqliteError> {
        let inner = self.inner.open_session(db_path)?;
        Ok(Box::new(AfterQuerySession {
            inner,
            hook: Rc::clone(&self.hook),
        }))
    }
}

struct AfterQuerySession<'a> {
    inner: Box<dyn SqliteReadSession + 'a>,
    hook: Rc<dyn Fn(&str)>,
}

impl SqliteReadSession for AfterQuerySession<'_> {
    fn query(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<SqlRow>, SqliteError> {
        let rows = self.inner.query(sql, params)?;
        (self.hook)(sql);
        Ok(rows)
    }

    fn probe(&self) -> Result<DatabaseProbe, SqliteError> {
        self.inner.probe()
    }

    fn commit(&self) -> Result<(), SqliteError> {
        self.inner.commit()
    }

    fn rollback(&self) -> Result<(), SqliteError> {
        self.inner.rollback()
    }
}

impl TestDb {
    fn open(path: &Path) -> Self {
        let wide: Vec<u16> = "winsqlite3.dll"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: wide is NUL-terminated; the returned handle is checked.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        assert!(!module.is_null(), "winsqlite3.dll is required for tests");
        let open_fn: TestOpen = load_symbol(module, "sqlite3_open_v2");
        let close_fn: TestClose = load_symbol(module, "sqlite3_close_v2");
        let exec_fn: TestExec = load_symbol(module, "sqlite3_exec");
        let errmsg_fn: TestErrMsg = load_symbol(module, "sqlite3_errmsg");
        let path_text = CString::new(path.to_string_lossy().as_bytes()).expect("path CString");
        let mut db = null_mut();
        // SAFETY: path_text is live and db is writable output storage; flags
        // select READWRITE|CREATE for the test fixture helper only.
        let code = unsafe { open_fn(path_text.as_ptr(), &mut db, 2 | 4, std::ptr::null()) };
        if code != 0 || db.is_null() {
            let message = if db.is_null() {
                format!("open failed with code {code}")
            } else {
                // SAFETY: db is live and errmsg returns a NUL-terminated string.
                let pointer = unsafe { errmsg_fn(db) };
                if pointer.is_null() {
                    format!("open failed with code {code}")
                } else {
                    unsafe { CStr::from_ptr(pointer) }
                        .to_string_lossy()
                        .into_owned()
                }
            };
            if !db.is_null() {
                // SAFETY: db was allocated by sqlite3_open_v2.
                unsafe {
                    close_fn(db);
                }
            }
            // SAFETY: module was loaded above and is released once.
            unsafe {
                FreeLibrary(module);
            }
            panic!("cannot open test database {}: {message}", path.display());
        }
        Self {
            module,
            db,
            exec_fn,
            errmsg_fn,
            close_fn,
        }
    }

    fn exec(&self, sql: &str) {
        let text = CString::new(sql).expect("SQL CString");
        // SAFETY: db is live, text is NUL-terminated, and null callback/error
        // output are documented sqlite3_exec inputs.
        let code = unsafe { (self.exec_fn)(self.db, text.as_ptr(), None, null_mut(), null_mut()) };
        if code != 0 {
            // SAFETY: db is live and errmsg returns a NUL-terminated string.
            let pointer = unsafe { (self.errmsg_fn)(self.db) };
            let message = if pointer.is_null() {
                format!("SQLite error {code}")
            } else {
                unsafe { CStr::from_ptr(pointer) }
                    .to_string_lossy()
                    .into_owned()
            };
            panic!("test SQL failed ({code}): {message}\nSQL: {sql}");
        }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        if !self.db.is_null() {
            // SAFETY: db belongs to this test handle and is closed once.
            unsafe {
                (self.close_fn)(self.db);
            }
            self.db = null_mut();
        }
        // SAFETY: module was loaded by TestDb::open and is freed once.
        unsafe {
            FreeLibrary(self.module);
        }
    }
}

fn sql_text(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn json_text(value: &Json) -> String {
    value.to_compact().expect("compact JSON")
}

fn write_profile_index(root: &Path, profile_id: &str, bom: bool) {
    let mut bytes = Vec::new();
    if bom {
        bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    let document = Json::object([("activeProfileId", Json::from(profile_id))]);
    bytes.extend_from_slice(json_text(&document).as_bytes());
    fs::write(root.join("orca-profile-index.json"), bytes).expect("write profile index");
}

fn write_profile(
    root: &Path,
    profile_id: &str,
    settings: &str,
    bots: &str,
    folders: &str,
    worktree_meta: &str,
) {
    let folder = root.join("profiles").join(profile_id);
    fs::create_dir_all(&folder).expect("profile dir");
    let path = folder.join("profile-state.db");
    let _ = fs::remove_file(&path);
    let db = TestDb::open(&path);
    let mut sql = String::from("CREATE TABLE profile_state_documents(domain TEXT, payload TEXT);");
    for (domain, payload) in [
        ("settings", settings),
        ("bots", bots),
        ("folderWorkspaces", folders),
        ("worktreeMeta", worktree_meta),
    ] {
        sql.push_str(&format!(
            "INSERT INTO profile_state_documents VALUES ({}, {});",
            sql_text(domain),
            sql_text(payload)
        ));
    }
    db.exec(&sql);
}

fn write_orchestration(root: &Path, session_id: &str, status: &str, completed_at: Option<i64>) {
    let path = root.join("orchestration.db");
    let _ = fs::remove_file(&path);
    let db = TestDb::open(&path);
    let completed = completed_at
        .map(|value| value.to_string())
        .unwrap_or_else(|| "NULL".to_owned());
    db.exec(&format!(
        "CREATE TABLE dispatch_contexts(assignee_orca_session_id TEXT, status TEXT, completed_at);\
         CREATE TABLE bot_conversation_acts_for(session_id TEXT);\
         INSERT INTO dispatch_contexts VALUES ({}, {}, {});",
        sql_text(session_id),
        sql_text(status),
        completed
    ));
}

const FULL_DOMAIN_SCHEMA: &str = "\
CREATE TABLE agent_session_records(session_id TEXT, record_json TEXT);\
CREATE TABLE agent_session_tabs(session_id TEXT);\
CREATE TABLE agent_session_background(session_id TEXT);\
CREATE TABLE journal_chat_state(\
  session_id TEXT, epoch TEXT, queue_manual_stop_json TEXT, queue_latest_stop_json TEXT);\
CREATE TABLE journal_items(\
  session_id TEXT, epoch TEXT, item_id TEXT, kind TEXT, ordinal INTEGER,\
  provider_turn_id TEXT, owner_fence INTEGER, root INTEGER, hidden INTEGER,\
  lifecycle_state TEXT, message_role TEXT, live_work INTEGER, unverified_end INTEGER,\
  payload_json TEXT);\
CREATE TABLE journal_submission_attempts(\
  session_id TEXT, epoch TEXT, item_id TEXT, message_id TEXT, ordinal INTEGER,\
  current INTEGER, dispatch_state TEXT, dispatch_fence INTEGER, codex_thread_id TEXT,\
  codex_turn_id TEXT, accepted_sequence INTEGER);\
CREATE TABLE journal_queue_cards(session_id TEXT, epoch TEXT, state TEXT, message_id TEXT);\
CREATE TABLE agent_session_command_receipts(\
  session_id TEXT, operation_id TEXT, caller_key TEXT, status TEXT);\
CREATE TABLE journal_connector_replies(session_id TEXT, sent_at INTEGER);\
ALTER TABLE journal_items ADD COLUMN sequence INTEGER;\
ALTER TABLE journal_items ADD COLUMN signed_out INTEGER DEFAULT 0;\
ALTER TABLE journal_submission_attempts ADD COLUMN attempt_sequence INTEGER;\
ALTER TABLE journal_submission_attempts ADD COLUMN attempt_index INTEGER;\
ALTER TABLE journal_submission_attempts ADD COLUMN submitted_at INTEGER;\
ALTER TABLE journal_submission_attempts ADD COLUMN steer_turn_item_id TEXT;\
ALTER TABLE journal_submission_attempts ADD COLUMN signed_out INTEGER DEFAULT 0;\
ALTER TABLE journal_submission_attempts ADD COLUMN payload_json TEXT;\
ALTER TABLE journal_queue_cards ADD COLUMN revision INTEGER;\
ALTER TABLE journal_queue_cards ADD COLUMN payload_json TEXT;\
ALTER TABLE agent_session_command_receipts ADD COLUMN method TEXT;\
ALTER TABLE agent_session_command_receipts ADD COLUMN accepted_at INTEGER;\
CREATE TABLE journal_ended_turn_counts(session_id TEXT, epoch TEXT, count INTEGER);\
";

fn create_domain(path: &Path) -> TestDb {
    let _ = fs::remove_file(path);
    let db = TestDb::open(path);
    db.exec(FULL_DOMAIN_SCHEMA);
    db
}

#[test]
fn unified_shadow_scans_exact_same_name_hosts_and_orca_roles_without_writes() {
    use nx_continuation::machine::{Host, Ineligible, State, TurnCondition};
    use nx_desktop::continuation_shadow::{Context, ProcessOwner, Watcher};
    use nx_desktop::resume_dispatch::{CliFailure, OrcaCliRunner};

    const THREADS: [&str; 3] = [
        "11111111-1111-4111-8111-111111111111",
        "22222222-2222-4222-8222-222222222222",
        "33333333-3333-4333-8333-333333333333",
    ];
    const TURN: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    const TOKEN: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    const SESSION: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    const NOW: i64 = 1_700_000_020;

    struct Cli {
        send: Cell<bool>,
        params: Cell<bool>,
        reachable: Cell<bool>,
        writes: Cell<usize>,
    }
    impl OrcaCliRunner for Cli {
        fn run(&self, args: &[&str]) -> Result<Json, CliFailure> {
            let value = match args {
                ["agent-context"] => {
                    let entry = |name, args: &[&str]| {
                        Json::object([
                            ("command", Json::from(name)),
                            (
                                "flags",
                                Json::Array(if name == "agent send" {
                                    vec![Json::from("json"), Json::from("retry-request")]
                                } else {
                                    vec![Json::from("json")]
                                }),
                            ),
                            (
                                "positionalArgs",
                                Json::Array(args.iter().copied().map(Json::from).collect()),
                            ),
                        ])
                    };
                    let mut commands = vec![
                        entry("agent show", &["id"]),
                        entry("agent wait", &["request-id"]),
                    ];
                    if self.send.get() {
                        let args: &[_] = if self.params.get() {
                            &["id", "text"]
                        } else {
                            &["id"]
                        };
                        commands.push(entry("agent send", args));
                    }
                    Json::object([("commands", Json::Array(commands))])
                }
                ["agent", "show", id] => {
                    assert_eq!(*id, format!("orca_session_id:{SESSION}"));
                    Json::object([
                        (
                            "orcaSessionId",
                            Json::from(if self.reachable.get() {
                                SESSION
                            } else {
                                "other"
                            }),
                        ),
                        ("kind", Json::from("chat")),
                        (
                            "places",
                            Json::Array(vec![Json::object([
                                ("orcaSessionId", Json::from(SESSION)),
                                ("hostId", Json::from("local")),
                                ("kind", Json::from("chat")),
                                ("agent", Json::from("codex")),
                                ("state", Json::from("done")),
                            ])]),
                        ),
                    ])
                }
                _ => {
                    self.writes.set(self.writes.get() + 1);
                    panic!("shadow invoked an unexpected command");
                }
            };
            Ok(Json::object([("ok", Json::Bool(true)), ("result", value)]))
        }
    }

    let temp = TempDir::new("unified-shadow");
    let home = temp.path().join("codex");
    fs::create_dir(&home).unwrap();
    let history = TestDb::open(&home.join("thread_history_1.sqlite"));
    history.exec(
        "CREATE TABLE thread_turns(thread_id, turn_id, root_turn_id, status, started_at INTEGER,
        completed_at INTEGER, rollout_ordinal INTEGER, error_json);",
    );
    let logs = TestDb::open(&home.join("logs_1.sqlite"));
    logs.exec("CREATE TABLE logs(thread_id, ts INTEGER, target, process_uuid, feedback_log_body);");
    let threads = TestDb::open(&home.join("state_1.sqlite"));
    threads.exec(
        "CREATE TABLE threads(id, title, cwd, rollout_path, attached_thread_parent_id,
        archived INTEGER, agent_role, agent_nickname, thread_source);",
    );
    for (index, thread) in THREADS.iter().enumerate() {
        let error = sql_text(r#"{"codexErrorInfo":"usageLimitExceeded"}"#);
        history.exec(&format!(
            "INSERT INTO thread_turns VALUES ('{thread}', '{TURN}', '{TURN}',
            'failed', {}, {}, 1, {error});",
            NOW - 21,
            NOW - 1
        ));
        logs.exec(&format!(
            r#"INSERT INTO logs VALUES ('{thread}', {}, 'codex_core::session::turn',
            'pid:{}:{TOKEN}', 'submission.id="{TURN}"');"#,
            NOW - 21,
            index + 10
        ));
        threads.exec(&format!(
            "INSERT INTO threads VALUES ('{thread}', 'same title', {}, {},
            NULL, 0, NULL, NULL, 'user');",
            sql_text(home.to_str().unwrap()),
            sql_text(home.join(format!("rollout-{index}")).to_str().unwrap())
        ));
    }

    write_profile_index(temp.path(), "alpha", false);
    write_profile(temp.path(), "alpha", "{}", "[]", "[]", "{}");
    write_orchestration(temp.path(), "another-session", "completed", Some(1));
    let domain_path = temp.path().join("agent-session-domain.db");
    let db = create_domain(&domain_path);
    insert_base_domain(&db, SESSION, "ep", THREADS[2], TURN, 2);
    insert_usage_limit(&db, SESSION, "ep", TURN, 2, 2, 1_800_000_000_000);
    db.exec(
        "INSERT INTO agent_session_background SELECT session_id FROM agent_session_tabs;
             DELETE FROM agent_session_tabs;",
    );
    let cli = Cli {
        send: Cell::new(true),
        params: Cell::new(true),
        reachable: Cell::new(true),
        writes: Cell::new(0),
    };
    let reader = OrcaRead::at(temp.path());
    let sqlite = Winsqlite3::system();
    let reused = Cell::new(false);
    let running_cli = home.join("codex.exe");
    fs::write(&running_cli, b"fixture process image").unwrap();
    let running_cli = running_cli.canonicalize().unwrap();
    let process = |pid, start| {
        let birth = if reused.get() {
            start * 1000 + 1
        } else {
            (start - 1) * 1000
        };
        match pid {
            10 => Some(ProcessOwner::Desktop { birth }),
            11 | 12 => Some(ProcessOwner::Cli {
                birth,
                image: running_cli.clone(),
            }),
            _ => None,
        }
    };
    let watcher = Watcher {
        codex_home: &home,
        sqlite: &sqlite,
        orca: &reader,
        orca_cli: Some(&cli),
        codex_cli: None,
        process_owner: &process,
    };
    let context = Context {
        now: NOW,
        switch_operation: Some("switch-fixture"),
        account_route: "system",
        ..Default::default()
    };
    let before = snapshot_file(&domain_path);
    let found = watcher.scan(NOW - 60, &context);
    assert_eq!(found.len(), 3);
    assert_eq!(
        found
            .iter()
            .map(|d| d.snapshot.as_ref().unwrap().cut.target.host)
            .collect::<Vec<_>>(),
        [Host::ChatGptDesktop, Host::CodexCli, Host::Orca]
    );
    let orca_target = &found[2].snapshot.as_ref().unwrap().cut;
    assert_eq!(
        orca_target.target.workspace,
        found[0].snapshot.as_ref().unwrap().cut.target.workspace
    );
    assert_eq!(orca_target.host_item, Some(("turn1".into(), 2)));
    assert_eq!(found[2].role.as_deref(), Some("ordinary_chat"));
    assert_eq!(snapshot_file(&domain_path), before);

    let unbound_cli = temp.path().join("codex.exe");
    fs::write(&unbound_cli, b"another executable path").unwrap();
    let conflicting = Watcher {
        codex_cli: Some(&unbound_cli),
        ..watcher
    }
    .inspect(THREADS[1], TURN, &context);
    assert_eq!(
        conflicting.assessment.reason,
        Some(Ineligible::IdentityUnknown)
    );
    assert!(conflicting.capabilities.is_none());
    let matching = Watcher {
        codex_cli: Some(&running_cli),
        ..watcher
    }
    .inspect(THREADS[1], TURN, &context);
    let local_cap = matching.capabilities.unwrap().send_message;
    assert!(local_cap.reachable && !local_cap.command && !local_cap.attributable_confirmation);

    let vault = nx_desktop::vault_store::Store::new(temp.path().join("nx"), &home).unwrap();
    let review_reader = reader.clone().with_store_dir(vault.data_dir());
    let service = Service::with_ports(Ports {
        clock: Box::new(FakeClock::new(NOW)),
        files: Box::new(FakeFiles::new()),
        process: Box::new(FakeProcess::new(false)),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(review_reader),
        ui: Box::new(HeadlessUi),
    })
    .with_store(vault.clone());
    // The production service uses the same reader. The fixture has no live
    // Codex PID, so its local submission logs cannot authorize either host.
    let service_scan =
        service.scan_continuation_shadow(&reader, Some(&cli), None, NOW - 60, &context);
    assert_eq!(service_scan[2].snapshot.as_ref().unwrap().cut, *orca_target);
    assert!(service_scan[..2].iter().all(|d| d.snapshot.is_none()));

    use nx_continuation::machine::{Attempt, PreparedAction, Strategy};
    let mut store = ContinuationStore::open(vault.data_dir(), NOW as f64).unwrap();
    let mut verified = found[2].snapshot.clone().unwrap();
    verified.competing_writer = false; // isolated reservation with no external writer
    let attempt = store
        .reserve_attempt(
            &verified,
            PreparedAction {
                cut: verified.cut.clone(),
                expected: verified.revision.clone(),
                strategy: Strategy::SendMessage,
            },
            "fixture-runtime",
            NOW as f64,
        )
        .unwrap()
        .unwrap();
    store
        .update_attempt(&attempt.request().operation, 0, NOW as f64, Attempt::begin)
        .unwrap()
        .unwrap();
    drop(store);
    let details = service.get_resume_details();
    let groups = details.as_array().unwrap();
    let items = groups[0].get("items").unwrap().as_array().unwrap();
    assert_eq!(items[0].str_at("continuation_state"), Some("Reconciling"));
    assert_eq!(items[0].bool_at("can_ack"), Some(false));
    assert_eq!(snapshot_file(&domain_path), before);

    let inspect_orca = || watcher.inspect(THREADS[2], TURN, &context);
    let cap = || inspect_orca().capabilities.unwrap().send_message;
    assert!(!cap().eligible());
    assert!(cap().command && cap().parameters && cap().reachable);
    let surface = inspect_orca().orca_receipt_surface.unwrap();
    assert!(surface.wait_command && surface.retry_request_option && surface.journal_columns);
    assert!(!cap().attributable_confirmation && !cap().lookup_original);
    cli.send.set(false);
    assert!(!cap().command && cap().reachable && !cap().attributable_confirmation);
    cli.send.set(true);
    cli.params.set(false);
    assert!(cap().command && !cap().parameters && cap().reachable);
    cli.params.set(true);
    cli.reachable.set(false);
    assert!(
        cap().command && cap().parameters && !cap().reachable && !cap().attributable_confirmation
    );
    cli.reachable.set(true);
    db.exec("ALTER TABLE journal_queue_cards RENAME COLUMN payload_json TO old_payload;");
    assert!(cap().reachable && !cap().attributable_confirmation);
    assert!(!inspect_orca().orca_receipt_surface.unwrap().journal_columns);
    db.exec("ALTER TABLE journal_queue_cards RENAME COLUMN old_payload TO payload_json;");
    db.exec(
        "UPDATE agent_session_records SET record_json =
        json_set(record_json,'$.location.wslDistro','fixture-wsl');",
    );
    assert!(!cap().reachable);
    assert_eq!(
        inspect_orca().snapshot.unwrap().cut.target.execution_host,
        "local/wsl/fixture-wsl",
    );
    db.exec(
        "UPDATE agent_session_records SET record_json =
        json_remove(record_json,'$.location.wslDistro');",
    );

    let orch = TestDb::open(&temp.path().join("orchestration.db"));
    orch.exec(&format!(
        "INSERT INTO bot_conversation_acts_for VALUES ('{SESSION}');"
    ));
    assert_eq!(inspect_orca().role.as_deref(), Some("bot_thread"));
    let bots = format!(r#"[{{"chatSessionId":"{SESSION}","hostId":"local","id":"bot-a"}}]"#);
    write_profile(temp.path(), "alpha", "{}", &bots, "[]", "{}");
    assert_eq!(inspect_orca().role.as_deref(), Some("local_bot_home"));
    orch.exec(&format!(
        "INSERT INTO dispatch_contexts VALUES ('{SESSION}','stopped',1);"
    ));
    let stopped = inspect_orca();
    assert_eq!(stopped.role.as_deref(), Some("terminated_structworker"));
    assert_eq!(stopped.assessment.state, State::Cancelled);
    orch.exec("UPDATE dispatch_contexts SET status='dispatched',completed_at=NULL WHERE status='stopped';");
    let worker = inspect_orca();
    assert_eq!(worker.role.as_deref(), Some("structworker"));
    assert_eq!(worker.assessment.state, State::Delegated);
    db.exec("UPDATE journal_chat_state SET epoch='after-clear';");
    assert_eq!(
        inspect_orca().assessment.reason,
        Some(Ineligible::StaleTarget)
    );

    let inspect_cli = || watcher.inspect(THREADS[1], TURN, &context);
    reused.set(true);
    assert_eq!(
        inspect_cli().assessment.reason,
        Some(Ineligible::IdentityUnknown)
    );
    reused.set(false);
    logs.exec(&format!(
        "INSERT INTO logs SELECT thread_id, ts, target, 'pid:55:{TOKEN}', feedback_log_body
        FROM logs WHERE thread_id='{}';",
        THREADS[1]
    ));
    assert_eq!(
        inspect_cli().assessment.reason,
        Some(Ineligible::CompetingWriter)
    );
    history.exec(&format!(
        "UPDATE thread_turns SET status='awaitingApproval' WHERE thread_id='{}';",
        THREADS[0]
    ));
    let desktop = || watcher.inspect(THREADS[0], TURN, &context);
    assert_eq!(
        desktop().snapshot.unwrap().condition,
        TurnCondition::AwaitingApproval
    );
    history.exec(&format!(
        "UPDATE thread_turns SET status='aborted' WHERE thread_id='{}';",
        THREADS[0]
    ));
    assert_eq!(desktop().assessment.state, State::Cancelled);
    threads.exec("ALTER TABLE threads RENAME COLUMN cwd TO old_cwd;");
    assert_eq!(
        desktop().assessment.reason,
        Some(Ineligible::IdentityUnknown)
    );
    assert_eq!(cli.writes.get(), 0);
}

fn session_record(session_id: &str, thread_id: &str, fence: i64, owner_start_ms: i64) -> String {
    let home = r"C:\synthetic\codex-home";
    let record = Json::object([
        ("sessionId", Json::from(session_id)),
        ("provider", Json::from("codex")),
        (
            "location",
            Json::object([("executionHostId", Json::from("local"))]),
        ),
        (
            "providerHandleChain",
            Json::Array(vec![Json::object([(
                "handle",
                Json::object([("threadId", Json::from(thread_id))]),
            )])]),
        ),
        (
            "accountHome",
            Json::object([
                ("variable", Json::from("CODEX_HOME")),
                ("path", Json::from(home)),
            ]),
        ),
        (
            "launchedAccount",
            Json::object([
                ("route", Json::from("system")),
                ("fence", Json::Int(fence)),
                (
                    "accountHome",
                    Json::object([
                        ("variable", Json::from("CODEX_HOME")),
                        ("path", Json::from(home)),
                    ]),
                ),
            ]),
        ),
        (
            "lease",
            Json::object([
                ("runtimeKind", Json::from("native")),
                ("unreconciled", Json::Bool(false)),
                ("claimStatus", Json::from("live")),
                ("runtimeFence", Json::Int(fence)),
                (
                    "ownerProcess",
                    Json::object([
                        ("hostId", Json::from("local")),
                        ("processStartTimeMs", Json::Int(owner_start_ms)),
                    ]),
                ),
            ]),
        ),
    ]);
    json_text(&record)
}

fn insert_base_domain(
    db: &TestDb,
    session_id: &str,
    epoch: &str,
    thread_id: &str,
    turn_id: &str,
    fence: i64,
) {
    let record = session_record(session_id, thread_id, fence, 1_700_000_000_000);
    db.exec(&format!(
        "INSERT INTO agent_session_records VALUES ({}, {});\
         INSERT INTO agent_session_tabs VALUES ({});\
         INSERT INTO journal_chat_state VALUES ({}, {}, NULL, NULL);\
         INSERT INTO journal_items(\
           session_id, epoch, item_id, kind, ordinal, provider_turn_id, owner_fence, root, hidden,\
           lifecycle_state, message_role, live_work, unverified_end, payload_json, sequence, signed_out\
         ) VALUES ({}, {}, 'user1', 'message', 1, NULL, {fence}, 0, 0, NULL, 'user', 0, 0, '{{}}', 1, 0);\
         INSERT INTO journal_submission_attempts(\
           session_id, epoch, item_id, message_id, ordinal, current, dispatch_state, dispatch_fence,\
           codex_thread_id, codex_turn_id, accepted_sequence, attempt_sequence, attempt_index,\
           submitted_at, steer_turn_item_id, signed_out, payload_json\
         ) VALUES ({}, {}, 'user1', 'original', 1, 1, 'accepted', {fence}, {}, {}, 7, 1, 1,\
           1700000000000, NULL, 0, '{{}}');",
        sql_text(session_id),
        sql_text(&record),
        sql_text(session_id),
        sql_text(session_id),
        sql_text(epoch),
        sql_text(session_id),
        sql_text(epoch),
        sql_text(session_id),
        sql_text(epoch),
        sql_text(thread_id),
        sql_text(turn_id),
    ));
}

fn insert_usage_limit(
    db: &TestDb,
    session_id: &str,
    epoch: &str,
    turn_id: &str,
    owner_fence: i64,
    status_owner_fence: i64,
    resets_at_ms: i64,
) {
    let status_payload = Json::object([
        (
            "turnScope",
            Json::object([("turnItemId", Json::from("turn1"))]),
        ),
        (
            "body",
            Json::object([(
                "failure",
                Json::object([
                    ("kind", Json::from("usageLimitReached")),
                    (
                        "usageLimit",
                        Json::object([("resetsAt", Json::Int(resets_at_ms))]),
                    ),
                ]),
            )]),
        ),
    ]);
    db.exec(&format!(
        "INSERT INTO journal_items(\
           session_id, epoch, item_id, kind, ordinal, provider_turn_id, owner_fence, root, hidden,\
           lifecycle_state, message_role, live_work, unverified_end, payload_json, sequence, signed_out\
         ) VALUES ({}, {}, 'turn1', 'turn', 2, {}, {owner_fence}, 1, 0, 'completed', NULL, 0, 0,\
           '{{}}', NULL, 0);\
         INSERT INTO journal_items(\
           session_id, epoch, item_id, kind, ordinal, provider_turn_id, owner_fence, root, hidden,\
           lifecycle_state, message_role, live_work, unverified_end, payload_json, sequence, signed_out\
         ) VALUES ({}, {}, 'status1', 'status', 3, NULL, {status_owner_fence}, 1, 0, NULL, NULL, 0, 0,\
           {}, 99, 0);",
        sql_text(session_id),
        sql_text(epoch),
        sql_text(turn_id),
        sql_text(session_id),
        sql_text(epoch),
        sql_text(&json_text(&status_payload)),
    ));
}

fn continuation_item(
    thread_id: &str,
    turn_id: &str,
    operation_id: &str,
    state: &str,
    updated_at: f64,
) -> Json {
    Json::object([
        ("thread_id", Json::from(thread_id)),
        ("turn_id", Json::from(turn_id)),
        ("revision", Json::from("rev-1")),
        ("state", Json::from(state)),
        ("failure_kind", Json::from("usage_limit")),
        ("origin", Json::from("a@example.com")),
        ("target", Json::from("b@example.com")),
        ("operation_id", Json::from(operation_id)),
        ("source", Json::from("auto-limit")),
        ("commit_fence", Json::Int(1_800_000_000_000)),
        ("updated_at", Json::Float(updated_at)),
        ("note", Json::from("等待接续")),
    ])
}

#[derive(Debug, PartialEq, Eq)]
struct FileSnapshot {
    len: u64,
    modified: Option<SystemTime>,
    bytes: Vec<u8>,
}

fn snapshot_file(path: &Path) -> FileSnapshot {
    let metadata = fs::metadata(path).expect("metadata");
    FileSnapshot {
        len: metadata.len(),
        modified: metadata.modified().ok(),
        bytes: fs::read(path).expect("read snapshot"),
    }
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, FileSnapshot> {
    fn walk(root: &Path, current: &Path, out: &mut BTreeMap<PathBuf, FileSnapshot>) {
        for entry in fs::read_dir(current).expect("read dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .expect("relative path")
                    .to_path_buf();
                out.insert(relative, snapshot_file(&path));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn assert_tree_unchanged(
    before: &BTreeMap<PathBuf, FileSnapshot>,
    after: &BTreeMap<PathBuf, FileSnapshot>,
) {
    let mut differences = Vec::new();
    for (path, snapshot) in before {
        match after.get(path) {
            None => differences.push(format!("{}: removed", path.display())),
            Some(current) if current != snapshot => differences.push(format!(
                "{}: len {}->{}, mtime {:?}->{:?}, bytes_equal={}",
                path.display(),
                snapshot.len,
                current.len,
                snapshot.modified,
                current.modified,
                snapshot.bytes == current.bytes
            )),
            Some(_) => {}
        }
    }
    for path in after.keys() {
        if !before.contains_key(path) {
            differences.push(format!("{}: created", path.display()));
        }
    }
    assert!(
        differences.is_empty(),
        "files changed: {}",
        differences.join("; ")
    );
}

#[test]
fn uri_escaping_and_missing_dll_are_explicit() {
    let path = PathBuf::from(r"C:\Synthetic Dir\db?#%.db");
    let uri = sqlite_file_uri(&path).expect("uri");
    assert_eq!(uri, "file:///C:/Synthetic%20Dir/db%3F%23%25.db?mode=ro");
    assert!(!uri.contains("immutable"));
    assert!(matches!(
        sqlite_file_uri(Path::new("relative.db")),
        Err(SqliteError::InvalidPath(_))
    ));
    assert!(valid_profile_id("alpha-1_x.y"));
    assert!(!valid_profile_id(""));
    assert!(!valid_profile_id("_alpha"));
    assert!(!valid_profile_id("a/b"));
    assert!(!valid_profile_id(&"a".repeat(65)));
    assert_eq!(
        resolve_orca_root(Some(path.as_path())).expect("explicit root"),
        path
    );

    let temp = TempDir::new("missing-dll");
    let missing = temp.path().join("does-not-exist.dll");
    assert!(matches!(
        SqliteLibrary::load_from(&missing),
        Err(SqliteError::Unavailable(_))
    ));
    let db_path = temp.path().join("any.db");
    assert!(matches!(
        ReadOnlyConnection::open_with_dll(Some(&missing), &db_path),
        Err(SqliteError::Unavailable(_))
    ));

    write_profile_index(temp.path(), "alpha", false);
    write_profile(temp.path(), "alpha", "{}", "[]", "[]", "{}");
    let reader = OrcaRead::new(Some(temp.path().to_path_buf())).with_dll_path(&missing);
    let error = reader
        .dispatch_ownership("sid")
        .expect_err("missing DLL must not be silent");
    assert!(matches!(error, OrcaReadError::Unavailable(_)));
    assert!(error.is_unavailable());
    assert!(matches!(
        reader.probe_domain_schema(),
        Err(OrcaReadError::Unavailable(_))
    ));
    let details = nx_desktop::ports::OrcaReadPort::resume_details(&reader);
    assert!(matches!(details, Err(PortError::Unavailable)));
}

#[test]
fn wal_read_only_query_succeeds_without_modification() {
    let temp = TempDir::new("wal");
    let db_path = temp.path().join("wal.db");
    let writer = TestDb::open(&db_path);
    writer.exec(
        "PRAGMA journal_mode=WAL;\
         CREATE TABLE values_table(value TEXT);\
         INSERT INTO values_table VALUES ('wal-ok');",
    );
    // Keep the writer open so the WAL and SHM sidecars exist.
    let db_before = snapshot_file(&db_path);
    let wal_path = temp.path().join("wal.db-wal");
    let wal_before = snapshot_file(&wal_path);
    let shm_path = temp.path().join("wal.db-shm");
    let shm_before = snapshot_file(&shm_path);
    let names_before: Vec<PathBuf> = snapshot_tree(temp.path()).into_keys().collect();
    let connection = ReadOnlyConnection::open(&db_path).expect("read-only WAL open");
    assert!(connection.uri().ends_with("?mode=ro&readonly_shm=1"));
    assert!(!connection.uri().contains("immutable"));
    let rows = connection
        .query("SELECT value FROM values_table", &[])
        .expect("WAL read");
    assert_eq!(rows[0].str("value"), Some("wal-ok"));
    let probe = connection.probe().expect("probe");
    assert!(probe.sqlite_master);
    assert!(probe.pragma_table_info);
    assert!(probe.json_extract);
    assert!(probe.json_valid);
    assert!(probe.query_only);
    assert!(probe.readonly);
    drop(connection);
    assert_eq!(snapshot_file(&db_path), db_before);
    assert_eq!(snapshot_file(&wal_path), wal_before);
    assert!(
        snapshot_file(&shm_path) == shm_before,
        "shared-memory file changed"
    );
    let names_after: Vec<PathBuf> = snapshot_tree(temp.path()).into_keys().collect();
    assert_eq!(
        names_before, names_after,
        "read-only WAL open created files"
    );

    // The read-only boundary maps a missing WAL dependency explicitly to
    // Unknown rather than falling back to a read-write open.
    let reader =
        OrcaRead::new(Some(temp.path().to_path_buf())).with_sqlite(Rc::new(WalUnavailableReader));
    assert_eq!(
        reader.dispatch_ownership("sid").expect("fail closed"),
        DispatchOwnership::Unknown
    );
    assert!(SqliteError::WalUnavailable("missing".to_owned()).is_unknown());
    drop(writer);
}

#[test]
fn idle_wal_read_leaves_directory_unchanged_without_sidecars() {
    let temp = TempDir::new("wal-no-sidecars");
    let path = temp.path().join("idle.db");
    let writer = TestDb::open(&path);
    writer.exec("PRAGMA journal_mode=WAL; CREATE TABLE a(value); INSERT INTO a VALUES (42);");
    drop(writer);

    let directory = || {
        fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = directory();
    assert_eq!(before, ["idle.db".into()].into_iter().collect());
    let connection = ReadOnlyConnection::open(&path).unwrap();
    assert_eq!(
        connection.query("SELECT value FROM a", &[]).unwrap()[0].int("value"),
        Some(42)
    );
    assert_eq!(directory(), before);
    drop(connection);
    assert_eq!(directory(), before);
    assert!(!temp.path().join("idle.db-wal").exists());
    assert!(!temp.path().join("idle.db-shm").exists());

    // A writable handle excludes immutable access even before it starts a transaction.
    // The live read must not create sidecars on that path either.
    let _writer = TestDb::open(&path);
    let connection = ReadOnlyConnection::open(&path).unwrap();
    assert!(connection.uri().contains("readonly_shm=1"));
    let result = connection.query("SELECT value FROM a", &[]);
    match result {
        Ok(rows) => assert_eq!(rows[0].int("value"), Some(42)),
        Err(error) => assert!(error.is_unknown(), "unexpected error: {error:?}"),
    }
    assert_eq!(directory(), before);
    drop(connection);
    assert_eq!(directory(), before);
}

#[test]
fn wal_without_shared_memory_fails_closed_without_creating_a_sidecar() {
    let source = TempDir::new("wal-with-shm");
    let live = source.path().join("live.db");
    let writer = TestDb::open(&live);
    writer.exec("PRAGMA journal_mode=WAL; CREATE TABLE a(value); INSERT INTO a VALUES (42);");
    let replica = TempDir::new("wal-without-shm");
    let database = replica.path().join("live.db");
    fs::copy(&live, &database).unwrap();
    fs::copy(
        source.path().join("live.db-wal"),
        replica.path().join("live.db-wal"),
    )
    .unwrap();
    let before = snapshot_tree(replica.path());
    assert_eq!(before.len(), 2);
    let result = ReadOnlyConnection::open(&database)
        .and_then(|connection| connection.query("SELECT value FROM a", &[]));
    assert!(result.unwrap_err().is_unknown());
    assert_tree_unchanged(&before, &snapshot_tree(replica.path()));
    assert!(!replica.path().join("live.db-shm").exists());
}

#[test]
fn busy_timeout_fails_closed_unknown_without_read_write_fallback() {
    let temp = TempDir::new("busy");
    write_profile_index(temp.path(), "alpha", false);
    write_profile(temp.path(), "alpha", "{}", "[]", "[]", "{}");
    write_orchestration(temp.path(), "sid", "dispatched", None);
    let orch_path = temp.path().join("orchestration.db");
    let writer = TestDb::open(&orch_path);
    writer.exec("BEGIN EXCLUSIVE;");
    let before = snapshot_file(&orch_path);
    let reader = OrcaRead::new(Some(temp.path().to_path_buf()));
    let started = Instant::now();
    let ownership = reader
        .dispatch_ownership("sid")
        .expect("busy must map to Unknown, not an error");
    let elapsed = started.elapsed();
    assert_eq!(ownership, DispatchOwnership::Unknown);
    assert!(
        elapsed >= Duration::from_millis(230),
        "expected ~250ms busy timeout, got {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "busy timeout took too long: {elapsed:?}"
    );
    assert_eq!(before, snapshot_file(&orch_path));
    assert_eq!(
        reader.resolve_orca_role(Some("thread-1"), Some("turn-1"), None),
        "unknown"
    );
    writer.exec("ROLLBACK;");
    drop(writer);
}

#[test]
fn profile_bom_switch_and_invalid_documents_are_safe() {
    let temp = TempDir::new("profile");
    write_profile_index(temp.path(), "alpha", true);
    write_profile(
        temp.path(),
        "alpha",
        "{}",
        r#"[{"id":"alpha-bot","chatSessionId":"sid","hostId":"local"}]"#,
        "[]",
        "{}",
    );
    write_profile(
        temp.path(),
        "beta",
        r#"{"automaticAccountSwitching":true}"#,
        r#"[{"id":"beta-bot","chatSessionId":"other","hostId":"local"}]"#,
        r#"[{"id":"folder-beta"}]"#,
        "{}",
    );
    let reader = OrcaRead::new(Some(temp.path().to_path_buf()));
    assert_eq!(reader.active_profile_id().expect("profile"), "alpha");
    let alpha = reader.read_profile_state().expect("alpha state");
    assert_eq!(alpha.profile_id, "alpha");
    assert!(!alpha.self_managed());
    assert!(!alpha.automatic_account_switching);
    assert_eq!(alpha.bots.as_array().expect("bots").len(), 1);

    write_profile_index(temp.path(), "beta", true);
    let beta = reader.read_profile_state().expect("beta state");
    assert_eq!(beta.profile_id, "beta");
    assert!(beta.self_managed());
    assert_eq!(beta.folder_workspaces.as_array().expect("folders").len(), 1);

    // Self-managed switching yields without projecting resume details.
    let store_dir = temp.path().join("nx-data");
    let mut store = ContinuationStore::open(&store_dir, 10.0).expect("store");
    store
        .transaction(10.0, |store| {
            let mut work = Json::Object(Vec::new());
            work.set(
                "thread-1",
                continuation_item("thread-1", "turn-1", "op-1", "queued", 10.0),
            );
            store.data.set("work", work);
            Ok(())
        })
        .expect("seed work");
    let yielding = reader.clone().with_store_dir(&store_dir);
    let snapshot = yielding.continuation_snapshot(true).expect("snapshot");
    assert!(snapshot.self_managed);
    assert!(snapshot.groups.is_empty());
    assert!(snapshot.summary.is_none());

    // Invalid activeProfileId and non-boolean settings are rejected safely.
    for invalid in ["../escape", "a/b", "_bad", &"a".repeat(65)] {
        write_profile_index(temp.path(), invalid, false);
        assert!(matches!(
            reader.read_profile_state(),
            Err(OrcaReadError::InvalidProfile(_))
        ));
    }
    write_profile_index(temp.path(), "bad-settings", false);
    write_profile(
        temp.path(),
        "bad-settings",
        r#"{"automaticAccountSwitching":"yes"}"#,
        "[]",
        "[]",
        "{}",
    );
    assert!(matches!(
        reader.read_profile_state(),
        Err(OrcaReadError::Schema(_))
    ));

    // Missing required table/column and missing profile document fail safe.
    write_profile_index(temp.path(), "missing-doc", false);
    write_profile(temp.path(), "missing-doc", "{}", "[]", "[]", "{}");
    let db_path = temp
        .path()
        .join("profiles")
        .join("missing-doc")
        .join("profile-state.db");
    let db = TestDb::open(&db_path);
    db.exec("DELETE FROM profile_state_documents WHERE domain='bots';");
    drop(db);
    assert!(matches!(
        reader.read_profile_state(),
        Err(OrcaReadError::Schema(_))
    ));
    let db = TestDb::open(&db_path);
    db.exec("ALTER TABLE profile_state_documents RENAME COLUMN payload TO data;");
    drop(db);
    assert!(matches!(
        reader.read_profile_state(),
        Err(OrcaReadError::Schema(_))
    ));
}

#[test]
fn ownership_attribution_is_unique_and_fail_closed() {
    let temp = TempDir::new("ownership");
    write_profile_index(temp.path(), "alpha", false);
    write_profile(temp.path(), "alpha", "{}", "[]", "[]", "{}");
    write_orchestration(temp.path(), "sid", "dispatched", None);
    let domain_path = temp.path().join("agent-session-domain.db");
    let db = create_domain(&domain_path);
    insert_base_domain(&db, "sid", "ep", "thread-1", "turn-1", 2);
    insert_usage_limit(&db, "sid", "ep", "turn-1", 2, 2, 1_800_000_000_000);
    drop(db);
    let reader = OrcaRead::new(Some(temp.path().to_path_buf()));
    assert_eq!(
        reader.dispatch_ownership("sid").expect("ownership"),
        DispatchOwnership::Managed
    );
    assert_eq!(
        reader.resolve_orca_role(Some("thread-1"), Some("turn-1"), None),
        "structworker"
    );
    assert!(classify_ownership(Some("orca"), Some("structworker")).is_native());
    assert_eq!(
        ownership_for_role(Some("orca"), Some("structworker")),
        nx_continuation::model::Ownership::OrcaNative
    );
    let record =
        Json::parse(&session_record("sid", "thread-1", 2, 1_700_000_000_000)).expect("record");
    let role = reader.role_for_record("sid", &record).expect("role");
    assert_eq!(role.role, "structworker");
    assert!(role.is_native());

    // Unknown status must fail closed as unknown.
    write_orchestration(temp.path(), "sid", "unexpected", None);
    assert_eq!(
        reader.dispatch_ownership("sid").expect("unknown status"),
        DispatchOwnership::Unknown
    );
    assert_eq!(
        reader.resolve_orca_role(Some("thread-1"), Some("turn-1"), None),
        "unknown"
    );
    // Missing required ownership table/column also fails closed.
    let orch = temp.path().join("orchestration.db");
    let bad = TestDb::open(&orch);
    bad.exec("ALTER TABLE dispatch_contexts RENAME COLUMN completed_at TO done_at;");
    drop(bad);
    assert_eq!(
        reader.dispatch_ownership("sid").expect("schema drift"),
        DispatchOwnership::Unknown
    );
    write_orchestration(temp.path(), "sid", "dispatched", None);

    // Duplicate owner attribution must be rejected, never guessed from title.
    let db = TestDb::open(&domain_path);
    db.exec(&format!(
        "INSERT INTO agent_session_records VALUES ('sid-2', {});\
         INSERT INTO journal_chat_state VALUES ('sid-2', 'ep', NULL, NULL);\
         INSERT INTO journal_submission_attempts(\
           session_id, epoch, item_id, message_id, ordinal, current, dispatch_state, dispatch_fence,\
           codex_thread_id, codex_turn_id, accepted_sequence, attempt_sequence, attempt_index,\
           submitted_at, steer_turn_item_id, signed_out, payload_json\
         ) VALUES ('sid-2', 'ep', 'user2', 'original-2', 1, 1, 'accepted', 2, 'thread-1', 'turn-1',\
           7, 1, 1, 1700000000000, NULL, 0, '{{}}');",
        sql_text(&session_record("sid-2", "thread-1", 2, 1_700_000_000_000))
    ));
    drop(db);
    assert!(matches!(
        reader.submission_session("thread-1", "turn-1"),
        Err(OrcaReadError::Ambiguous(_))
    ));
    assert_eq!(
        reader.resolve_orca_role(Some("thread-1"), Some("turn-1"), None),
        "unknown"
    );
    assert!(matches!(
        reader.resolve_orca_role_checked(Some("thread-1"), Some("turn-1"), None),
        Err(OrcaReadError::Ambiguous(_))
    ));
}

#[test]
fn manual_stop_queue_cards_and_held_notice_checks() {
    let temp = TempDir::new("journal");
    write_profile_index(temp.path(), "alpha", false);
    write_profile(temp.path(), "alpha", "{}", "[]", "[]", "{}");
    let domain_path = temp.path().join("agent-session-domain.db");
    let db = create_domain(&domain_path);
    insert_base_domain(&db, "sid", "ep", "thread-1", "turn-1", 2);
    insert_usage_limit(&db, "sid", "ep", "turn-1", 2, 2, 1_800_000_000_000);
    let item = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("failure_kind", Json::from("usage_limit")),
        ("source", Json::from("auto-limit")),
        ("operation_id", Json::from("op-1")),
        ("commit_fence", Json::Int(1_800_000_000_000)),
    ]);
    let reader = OrcaRead::new(Some(temp.path().to_path_buf()));
    assert!(reader
        .idle_journal("sid", "ep", &item, 2, false)
        .expect("idle")
        .is_none());
    assert!(!reader.pending_card("sid", "ep").expect("card"));

    // Manual stop document blocks continuation.
    let stop = Json::object([
        (
            "event",
            Json::object([
                ("turnId", Json::from("turn-1")),
                ("reason", Json::from("user-stop")),
            ]),
        ),
        ("sequence", Json::Int(6)),
    ]);
    db.exec(&format!(
        "UPDATE journal_chat_state SET queue_manual_stop_json={} WHERE session_id='sid';",
        sql_text(&json_text(&stop))
    ));
    let error = reader
        .idle_journal("sid", "ep", &item, 2, false)
        .expect_err("manual stop");
    assert_eq!(error.reason_code(), "user_stop");
    db.exec("UPDATE journal_chat_state SET queue_manual_stop_json=NULL;");

    // A pending queue card blocks unless it is the one clean held notice.
    db.exec(
        "INSERT INTO journal_queue_cards(session_id, epoch, state, message_id) \
         VALUES ('sid', 'ep', 'paused', 'q1');",
    );
    assert!(reader.pending_card("sid", "ep").expect("card"));
    let error = reader
        .idle_journal("sid", "ep", &item, 2, false)
        .expect_err("queue pending");
    assert_eq!(error.reason_code(), "orca_queue_pending");
    assert!(matches!(error, OrcaJournalError::QueuePending { .. }));
    db.exec("UPDATE journal_queue_cards SET state='withdrawn' WHERE message_id='q1';");
    assert!(!reader.pending_card("sid", "ep").expect("withdrawn card"));
    assert!(reader
        .idle_journal("sid", "ep", &item, 2, false)
        .expect("withdrawn card is inert")
        .is_none());
    db.exec("DELETE FROM journal_queue_cards;");

    // A single unedited unattended pre-commit orchestration card is allowed.
    let payload = Json::object([
        (
            "queuedAt",
            Json::object([("epoch", Json::from("ep")), ("sequence", Json::Int(100))]),
        ),
        ("unattended", Json::Bool(true)),
        ("deliveryMode", Json::from("queue")),
        ("optionsAgent", Json::from("codex")),
        ("holdReason", Json::Null),
        ("returnedReason", Json::Null),
        ("returnedRejection", Json::Null),
        ("consumedAs", Json::Null),
    ]);
    db.exec(&format!(
        "INSERT INTO journal_queue_cards(session_id, epoch, state, message_id, revision, payload_json) \
         VALUES ('sid', 'ep', 'waiting', 'notice', 1, {});\
         INSERT INTO agent_session_command_receipts(\
           session_id, operation_id, caller_key, status, method, accepted_at\
         ) VALUES ('sid', 'notice', 'trusted-local:orchestration:session:sid', 'accepted',\
           'agentSession.send', 1700000000000);",
        sql_text(&json_text(&payload))
    ));
    let held = reader
        .idle_journal("sid", "ep", &item, 2, true)
        .expect("held notice")
        .expect("allowed");
    let _: &HeldNotice = &held;
    assert_eq!(held.key, "notice");
    assert_eq!(held.sequence, 100);
    assert_eq!(held.accepted, 1_700_000_000_000);
    // A changed revision rejects the held notice.
    db.exec("UPDATE journal_queue_cards SET revision=2 WHERE message_id='notice';");
    let error = reader
        .idle_journal("sid", "ep", &item, 2, true)
        .expect_err("revised card");
    assert_eq!(error.reason_code(), "orca_queue_pending");
    drop(db);
}

#[test]
fn missing_domain_tables_and_columns_fail_closed_safely() {
    let temp = TempDir::new("domain-schema");
    write_profile_index(temp.path(), "alpha", false);
    write_profile(temp.path(), "alpha", "{}", "[]", "[]", "{}");
    let domain_path = temp.path().join("agent-session-domain.db");
    let db = TestDb::open(&domain_path);
    db.exec("CREATE TABLE journal_items(session_id TEXT, epoch TEXT);");
    drop(db);
    let reader = OrcaRead::new(Some(temp.path().to_path_buf()));
    let item = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("failure_kind", Json::from("usage_limit")),
    ]);
    assert!(matches!(
        reader.probe_domain_schema(),
        Err(OrcaReadError::Schema(_))
    ));
    assert!(matches!(
        reader.idle_journal("sid", "ep", &item, 2, false),
        Err(OrcaJournalError::SchemaDrift(_))
    ));

    let _ = fs::remove_file(&domain_path);
    let db = create_domain(&domain_path);
    db.exec("ALTER TABLE journal_items RENAME COLUMN payload_json TO payload;");
    drop(db);
    assert!(matches!(
        reader.probe_domain_schema(),
        Err(OrcaReadError::Schema(_))
    ));
    let error = reader
        .idle_journal("sid", "ep", &item, 2, false)
        .expect_err("missing required column");
    assert_eq!(error.reason_code(), "orca_schema_drift");
}

#[test]
fn usage_limit_scope_and_owner_fence_checks() {
    let temp = TempDir::new("usage");
    write_profile_index(temp.path(), "alpha", false);
    write_profile(temp.path(), "alpha", "{}", "[]", "[]", "{}");
    let domain_path = temp.path().join("agent-session-domain.db");
    let db = create_domain(&domain_path);
    insert_base_domain(&db, "sid", "ep", "thread-1", "turn-1", 2);
    insert_usage_limit(&db, "sid", "ep", "turn-1", 2, 2, 1_800_000_000_000);
    drop(db);
    let reader = OrcaRead::new(Some(temp.path().to_path_buf()));
    let cut = reader
        .usage_limit_cut("sid", "ep", "thread-1", "turn-1", Some(2))
        .expect("usage limit cut");
    assert_eq!(cut.turn_item_id, "turn1");
    assert_eq!(cut.owner_fence, 2);
    assert_eq!(cut.resets_at_ms, 1_800_000_000_000);
    let bounds = reader
        .usage_limit_bounds("sid", "ep", "thread-1", "turn-1", Some(2))
        .expect("bounds");
    assert_eq!(bounds.opened_ordinal, 2);
    assert_eq!(bounds.failed_ordinal, 3);
    assert!(matches!(
        reader.usage_limit_cut("sid", "ep", "thread-1", "turn-1", Some(3)),
        Err(OrcaJournalError::Excluded(code)) if code == "orca_limit_unverified"
    ));

    // A mismatched owner_fence or status scope fails closed.
    let db = TestDb::open(&domain_path);
    db.exec("UPDATE journal_items SET owner_fence=3 WHERE item_id='status1';");
    drop(db);
    assert!(matches!(
        reader.usage_limit_cut("sid", "ep", "thread-1", "turn-1", Some(2)),
        Err(OrcaJournalError::Excluded(code)) if code == "orca_limit_unverified"
    ));
    let db = TestDb::open(&domain_path);
    db.exec(
        "UPDATE journal_items SET owner_fence=2,\
         payload_json=json_set(payload_json, '$.turnScope.turnItemId', 'other') \
         WHERE item_id='status1';",
    );
    drop(db);
    assert!(matches!(
        reader.usage_limit_cut("sid", "ep", "thread-1", "turn-1", Some(2)),
        Err(OrcaJournalError::Excluded(code)) if code == "orca_limit_unverified"
    ));

    // Owner evidence maps the synthetic lease and auth mtime fence.
    let db = TestDb::open(&domain_path);
    db.exec(
        "UPDATE journal_items SET payload_json=\
         '{\"turnScope\":{\"turnItemId\":\"turn1\"},\"body\":{\"failure\":{\
           \"kind\":\"usageLimitReached\",\"usageLimit\":{\"resetsAt\":1800000000000}}}}' \
         WHERE item_id='status1';",
    );
    drop(db);
    let home = temp.path().join("codex-home");
    fs::create_dir_all(&home).expect("home");
    fs::write(home.join("auth.json"), b"{}").expect("auth");
    let evidence = reader
        .owner_evidence(
            &home,
            &Json::object([
                ("thread_id", Json::from("thread-1")),
                ("turn_id", Json::from("turn-1")),
            ]),
        )
        .expect("evidence")
        .expect("evidence row");
    assert_eq!(evidence.dispatch_fence, Some(2));
    assert_eq!(evidence.runtime, Some(2));
    assert_eq!(evidence.claim_status.as_deref(), Some("live"));
    assert_eq!(evidence.unreconciled, Some(false));
    assert_eq!(evidence.owner_start_ms, Some(1_700_000_000_000));
    assert_eq!(evidence.launched_fence, Some(2));
    assert_eq!(evidence.launched_route.as_deref(), Some("system"));
    assert!(evidence.auth_mtime_ms.is_some());
}

#[test]
fn external_databases_are_never_mutated_and_continuation_survives_restart() {
    let temp = TempDir::new("immutable");
    let root = temp.path().join("orca");
    let store_dir = temp.path().join("nx-data");
    fs::create_dir_all(&root).expect("root");
    write_profile_index(&root, "alpha", true);
    write_profile(&root, "alpha", "{}", "[]", "[]", "{}");
    write_orchestration(&root, "sid", "dispatched", None);
    let domain_path = root.join("agent-session-domain.db");
    let db = create_domain(&domain_path);
    insert_base_domain(&db, "sid", "ep", "thread-1", "turn-1", 2);
    insert_usage_limit(&db, "sid", "ep", "turn-1", 2, 2, 1_800_000_000_000);
    drop(db);
    let reader = OrcaRead::with_root_and_store(&root, &store_dir);
    let item = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("failure_kind", Json::from("usage_limit")),
        ("source", Json::from("auto-limit")),
        ("operation_id", Json::from("op-1")),
        ("commit_fence", Json::Int(1_800_000_000_000)),
    ]);
    let before = snapshot_tree(&root);
    let profile = reader.read_profile_state().expect("profile");
    assert_eq!(profile.profile_id, "alpha");
    assert_eq!(
        reader.dispatch_ownership("sid").expect("ownership"),
        DispatchOwnership::Managed
    );
    assert_eq!(
        reader.resolve_orca_role(Some("thread-1"), Some("turn-1"), None),
        "structworker"
    );
    assert!(reader
        .idle_journal("sid", "ep", &item, 2, false)
        .expect("idle")
        .is_none());
    let _ = reader
        .usage_limit_cut("sid", "ep", "thread-1", "turn-1", Some(2))
        .expect("cut");
    let _ = reader
        .owner_evidence(&temp.path().join("missing-home"), &item)
        .expect("owner evidence");
    assert_tree_unchanged(&before, &snapshot_tree(&root));

    // Persist a queued continuation in NX's own store and check that the
    // service snapshot includes it without touching Orca databases.
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("time")
        .as_secs_f64();
    let mut store = ContinuationStore::open(&store_dir, now).expect("store");
    store
        .transaction(now, |store| {
            let mut work = Json::Object(Vec::new());
            work.set(
                "thread-1",
                continuation_item("thread-1", "turn-1", "op-1", "queued", now),
            );
            store.data.set("work", work);
            Ok(())
        })
        .expect("seed continuation");
    drop(store);

    let service = Service::with_ports(Ports {
        clock: Box::new(FakeClock::new(now as i64)),
        files: Box::new(FakeFiles::new()),
        process: Box::new(FakeProcess::new(false)),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(reader.clone()),
        ui: Box::new(HeadlessUi),
    });
    let data = service.get_data(false);
    let summary = data.get("resume").expect("resume summary");
    assert!(
        !summary.is_null(),
        "get_data must expose the resume summary"
    );
    assert_eq!(summary.str_at("id"), Some("op-1"));
    assert_eq!(summary.str_at("phase"), Some("resuming"));
    let details = service.get_resume_details();
    let groups = details.as_array().expect("groups");
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].str_at("id"), Some("op-1"));
    assert_tree_unchanged(&before, &snapshot_tree(&root));

    // Claim once, restart, and verify the append-only ledger prevents a
    // duplicate resend and repairs sending/queued crash state.
    let mut row = continuation_item("thread-1", "turn-1", "op-1", "queued", now);
    let first = reader.claim_once(&mut row).expect("first claim");
    assert!(first);
    assert!(row.str_at("claim").is_some());
    let ledger_path = store_dir.join("send_once.jsonl");
    let ledger_after_first = fs::read(&ledger_path).expect("ledger");
    assert_eq!(
        ledger_after_first
            .iter()
            .filter(|byte| **byte == b'\n')
            .count(),
        1
    );

    let restarted = OrcaRead::with_root_and_store(&root, &store_dir);
    let snapshot = restarted
        .continuation_snapshot(true)
        .expect("restarted snapshot");
    assert!(!snapshot.blocked);
    assert_eq!(snapshot.groups.len(), 1);
    let item_view = &snapshot.groups[0]
        .get("items")
        .and_then(Json::as_array)
        .expect("items")[0];
    assert_eq!(item_view.str_at("state"), Some("failed"));
    assert_eq!(item_view.str_at("note"), Some("发送结果待核实"));
    assert_eq!(item_view.bool_at("can_ack"), Some(true));
    let mut second_row = continuation_item("thread-1", "turn-1", "op-1", "queued", now);
    let second = restarted.claim_once(&mut second_row).expect("second claim");
    assert!(!second, "restart must not duplicate a claim");
    assert_eq!(fs::read(&ledger_path).expect("ledger"), ledger_after_first);
    assert_tree_unchanged(&before, &snapshot_tree(&root));

    // The public claim API writes only the NX ledger, not the Orca DBs.
    let mut direct_store = ContinuationStore::open(&store_dir, now).expect("store reopened");
    let stored = direct_store.work_rows();
    assert_eq!(stored.len(), 1);
    assert!(stored[0].bool_at("unresolved").unwrap_or(false));
    direct_store
        .transaction(now, |store| {
            let mut row = store.work_rows()[0].clone();
            row.set("state", Json::from("queued"));
            let result = store.append(&mut row, AppendMode::Claim, now)?;
            assert!(!result);
            Ok(())
        })
        .expect("duplicate claim rejected");
}

#[test]
fn unconfigured_nx_store_never_touches_orca_root() {
    let temp = TempDir::new("no-fallback");
    let root = temp.path().join("orca");
    fs::create_dir_all(&root).expect("orca root");
    write_profile_index(&root, "alpha", true);
    write_profile(&root, "alpha", "{}", "[]", "[]", "{}");
    let data_dir = root.join("_data");
    fs::create_dir_all(&data_dir).expect("data dir");
    let trap = Json::object([
        ("version", Json::Int(1)),
        (
            "work",
            Json::object([(
                "thread-1",
                continuation_item("thread-1", "turn-1", "op-1", "queued", 10.0),
            )]),
        ),
        ("history", Json::Array(Vec::new())),
        ("switches", Json::Array(Vec::new())),
        ("legacy", Json::Array(Vec::new())),
        ("size", Json::Int(0)),
    ]);
    let trap_path = data_dir.join("continuation.json");
    let trap_bytes = trap.to_pretty().expect("trap JSON").into_bytes();
    fs::write(&trap_path, &trap_bytes).expect("write trap");
    let before = snapshot_tree(&root);
    let reader = OrcaRead::new(Some(root.clone())).without_store();
    assert!(reader.continuation_dir().is_none());

    let details = reader.continuation_snapshot(true).expect("details");
    assert!(details.groups.is_empty());
    assert!(details.summary.is_none());
    assert!(!details.blocked);
    let summary = reader.continuation_snapshot(false).expect("summary");
    assert!(summary.summary.is_none());
    let mut row = continuation_item("thread-1", "turn-1", "op-1", "queued", 10.0);
    assert!(matches!(
        reader.claim_once(&mut row),
        Err(OrcaReadError::Unavailable(_))
    ));

    assert_tree_unchanged(&before, &snapshot_tree(&root));
    assert!(!data_dir.join("continuation.lock").exists());
    assert!(!data_dir.join("send_once.jsonl").exists());
    assert_eq!(
        fs::read(&trap_path).expect("trap bytes"),
        trap_bytes,
        "trap continuation file must remain untouched"
    );
}

#[test]
fn concurrent_manual_stop_and_queue_share_one_snapshot() {
    let temp = TempDir::new("snapshot");
    write_profile_index(temp.path(), "alpha", false);
    write_profile(temp.path(), "alpha", "{}", "[]", "[]", "{}");
    let domain_path = temp.path().join("agent-session-domain.db");
    let writer = TestDb::open(&domain_path);
    writer.exec(FULL_DOMAIN_SCHEMA);
    writer.exec("PRAGMA journal_mode=WAL;");
    insert_base_domain(&writer, "sid", "ep", "thread-1", "turn-1", 2);
    writer.exec(
        "INSERT INTO journal_queue_cards(session_id, epoch, state, message_id) \
         VALUES ('sid', 'ep', 'paused', 'q1');",
    );

    let triggered = Rc::new(Cell::new(false));
    let writer_slot = Rc::new(RefCell::new(Some(writer)));
    let hook = {
        let triggered = Rc::clone(&triggered);
        let writer_slot = Rc::clone(&writer_slot);
        Rc::new(move |sql: &str| {
            if !(sql.contains("FROM journal_queue_cards") && sql.contains("COALESCE(state,'')")) {
                return;
            }
            if triggered.replace(true) {
                return;
            }
            let borrowed = writer_slot.borrow();
            let writer = borrowed.as_ref().expect("writer remains open");
            let stop = r#"{"sequence":99,"event":{"turnId":"turn-1","reason":"user-stop"}}"#;
            writer.exec(&format!(
                "UPDATE journal_chat_state SET queue_manual_stop_json={} \
                 WHERE session_id='sid';",
                sql_text(stop)
            ));
            writer.exec("DELETE FROM journal_queue_cards WHERE session_id='sid';");
        })
    };
    let reader = OrcaRead::new(Some(temp.path().to_path_buf())).with_sqlite(Rc::new(HookSqlite {
        inner: Winsqlite3::system(),
        hook,
    }));
    let item = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
    ]);
    let result = reader.idle_journal("sid", "ep", &item, 2, false);
    assert!(triggered.get(), "concurrent writer hook must have fired");
    assert!(
        matches!(result, Err(OrcaJournalError::QueuePending { .. })),
        "single read transaction must keep the initial queued-card snapshot: {result:?}"
    );

    // The writer's commit is now visible to a fresh snapshot: manual stop wins.
    let next = reader
        .idle_journal("sid", "ep", &item, 2, false)
        .expect_err("fresh transaction sees the committed manual stop");
    assert_eq!(next.reason_code(), "user_stop");
    writer_slot.borrow_mut().take();
}

#[test]
fn single_item_unqueued_wrong_owner_fence_is_rejected() {
    let temp = TempDir::new("single-owner");
    write_profile_index(temp.path(), "alpha", false);
    write_profile(temp.path(), "alpha", "{}", "[]", "[]", "{}");
    let domain_path = temp.path().join("agent-session-domain.db");
    let db = create_domain(&domain_path);
    insert_base_domain(&db, "sid", "ep", "thread-1", "turn-1", 2);
    insert_usage_limit(&db, "sid", "ep", "turn-1", 2, 3, 1_800_000_000_000);
    drop(db);
    let reader = OrcaRead::new(Some(temp.path().to_path_buf()));
    let item = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("failure_kind", Json::from("usage_limit")),
        ("source", Json::from("auto-limit")),
        ("operation_id", Json::from("op-1")),
        ("commit_fence", Json::Int(1_800_000_000_000)),
    ]);
    assert!(!reader.pending_card("sid", "ep").expect("no queue"));
    let error = reader
        .idle_journal("sid", "ep", &item, 2, false)
        .expect_err("wrong owner_fence on single unqueued item must fail closed");
    assert_eq!(error.reason_code(), "orca_limit_unverified");
}

#[test]
fn wal_query_error_preserves_path_and_is_not_not_found() {
    let temp = TempDir::new("wal-io");
    let db_path = temp.path().join("wal-error.db");
    let writer = TestDb::open(&db_path);
    writer.exec(
        "PRAGMA journal_mode=WAL;\
         CREATE TABLE a(value TEXT);\
         CREATE TABLE b(value TEXT);\
         INSERT INTO a VALUES ('a');\
         INSERT INTO b VALUES ('b');",
    );
    let connection = ReadOnlyConnection::open(&db_path).expect("open WAL database");
    assert_eq!(
        connection
            .query("SELECT value FROM a", &[])
            .expect("read a")[0]
            .str("value"),
        Some("a")
    );
    let wal_path = temp.path().join("wal-error.db-wal");
    let wal_file = fs::OpenOptions::new()
        .write(true)
        .open(&wal_path)
        .expect("open WAL file");
    wal_file.set_len(64).expect("truncate WAL file");
    let error = connection
        .query("SELECT value FROM b", &[])
        .expect_err("truncated WAL must produce an I/O error");
    assert!(
        matches!(error, SqliteError::WalUnavailable(_)),
        "WAL I/O error should retain the existing WAL path, got {error:?}"
    );
    assert!(!matches!(error, SqliteError::NotFound(_)));
    drop(connection);
    drop(writer);
}

#[test]
fn concurrent_managed_dispatch_and_acts_share_one_snapshot() {
    let temp = TempDir::new("role-snapshot");
    write_profile_index(temp.path(), "alpha", false);
    write_profile(temp.path(), "alpha", "{}", "[]", "[]", "{}");
    let domain_path = temp.path().join("agent-session-domain.db");
    let domain = TestDb::open(&domain_path);
    domain.exec("CREATE TABLE journal_connector_replies(session_id TEXT, sent_at INTEGER);");
    drop(domain);

    let orchestration_path = temp.path().join("orchestration.db");
    let writer = TestDb::open(&orchestration_path);
    writer.exec(
        "PRAGMA journal_mode=WAL;\
         CREATE TABLE dispatch_contexts(\
           assignee_orca_session_id TEXT, status TEXT, completed_at);\
         CREATE TABLE bot_conversation_acts_for(session_id TEXT);\
         INSERT INTO bot_conversation_acts_for VALUES ('sid');",
    );
    let triggered = Rc::new(Cell::new(false));
    let writer_slot = Rc::new(RefCell::new(Some(writer)));
    let hook = {
        let triggered = Rc::clone(&triggered);
        let writer_slot = Rc::clone(&writer_slot);
        Rc::new(move |sql: &str| {
            // Fire immediately after the ownership SELECT completes, still
            // inside the first transaction and before any second transaction
            // (split implementation) could pin its own sqlite_master snapshot.
            if !sql.contains("FROM dispatch_contexts") {
                return;
            }
            if triggered.replace(true) {
                return;
            }
            let borrowed = writer_slot.borrow();
            let writer = borrowed.as_ref().expect("writer remains open");
            writer.exec(
                "BEGIN IMMEDIATE;\
                 INSERT INTO dispatch_contexts VALUES ('sid','dispatched',NULL);\
                 DELETE FROM bot_conversation_acts_for WHERE session_id='sid';\
                 COMMIT;",
            );
        })
    };
    let reader =
        OrcaRead::new(Some(temp.path().to_path_buf())).with_sqlite(Rc::new(AfterQuerySqlite {
            inner: Winsqlite3::system(),
            hook,
        }));
    let record = Json::object([(
        "location",
        Json::object([("executionHostId", Json::from("local"))]),
    )]);
    let role = reader.role_for_record("sid", &record).expect("role");
    assert!(triggered.get(), "concurrent writer hook must have fired");
    assert_eq!(
        role.role, "bot_thread",
        "ownership and acts must come from the same pre-commit snapshot"
    );
    assert_eq!(role.ownership, DispatchOwnership::Inactive);

    // A fresh call observes the writer's committed managed dispatch.
    let fresh = reader.role_for_record("sid", &record).expect("fresh role");
    assert_eq!(fresh.role, "structworker");
    assert_eq!(fresh.ownership, DispatchOwnership::Managed);
    writer_slot.borrow_mut().take();
}

#[path = "../src/service/auto_limit/db_watch.rs"]
mod db_watch;

#[test]
fn switch_watch_observes_sqlite_commits_and_wal_recreation() {
    use db_watch::{Database, Health, Schedule, Signal, Wake, RETRY};
    use std::sync::{atomic::AtomicBool, Arc};

    for (name, kind) in [
        ("thread_history_1.sqlite", Database::Desktop),
        ("state_5.sqlite", Database::Desktop),
        ("logs_1.sqlite", Database::Desktop),
        ("agent-session-domain.db", Database::Orca),
    ] {
        let temp = TempDir::new("switch-watch");
        let path = temp.path().join(name);
        let signal = Signal::default();
        let stop = Arc::new(AtomicBool::new(false));
        let health = Health::default();
        let watcher = db_watch::start_with_health(
            temp.path().to_path_buf(),
            kind,
            signal.clone(),
            stop.clone(),
            health.clone(),
        )
        .expect("watcher thread");
        let mut schedule = Schedule {
            due: Instant::now() + Duration::from_secs(20),
            scan_due: Instant::now() + Duration::from_secs(2),
            retry: None,
        };

        let writer = TestDb::open(&path);
        writer.exec("PRAGMA journal_mode=WAL; CREATE TABLE fixture(seq INTEGER);");
        let count = || {
            ReadOnlyConnection::open(&path)
                .and_then(|db| db.query("SELECT count(*) AS n FROM fixture", &[]))
                .ok()
                .and_then(|rows| rows[0].int("n"))
        };
        // Wait for subscription by writing until a notification is acknowledged.
        let started = Instant::now();
        while signal.lock().unwrap().is_none() {
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "{name} subscription"
            );
            writer.exec("INSERT INTO fixture VALUES (0);");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(*health.lock().unwrap(), (true, 0, None));
        let mut expected = count().unwrap();
        let mut samples = Vec::new();
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(35));
            signal.lock().unwrap().take();
            let committed = Instant::now();
            writer.exec("INSERT INTO fixture VALUES (1); INSERT INTO fixture VALUES (2);");
            expected += 2;
            loop {
                if let Some(Wake::Event) = schedule.next(Instant::now(), &signal) {
                    assert_eq!(count(), Some(expected));
                    samples.push(committed.elapsed().as_millis());
                    break;
                }
                assert!(committed.elapsed() < Duration::from_secs(3), "{name} WAL");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        drop(writer);
        let mut wal = path.as_os_str().to_os_string();
        wal.push("-wal");
        assert!(!PathBuf::from(&wal).exists(), "{name} WAL removed");
        std::thread::sleep(Duration::from_millis(35));
        signal.lock().unwrap().take();
        let writer = TestDb::open(&path);
        let committed = Instant::now();
        writer.exec("INSERT INTO fixture VALUES (3);");
        assert!(PathBuf::from(&wal).exists(), "{name} WAL recreated");
        loop {
            if let Some(Wake::Event) = schedule.next(Instant::now(), &signal) {
                assert_eq!(count(), Some(expected + 1));
                samples.push(committed.elapsed().as_millis());
                break;
            }
            assert!(
                committed.elapsed() < Duration::from_secs(3),
                "{name} recreated WAL"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        stop.store(true, Ordering::Release);
        watcher.join().unwrap();
        signal.lock().unwrap().take();
        drop(writer);
        let writer = TestDb::open(&path);
        writer.exec("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE; INSERT INTO fixture VALUES (4);");
        let busy = ReadOnlyConnection::open(&path)
            .and_then(|db| db.query("SELECT count(*) FROM fixture", &[]));
        assert!(matches!(busy, Err(SqliteError::Busy(_))));
        writer.exec("COMMIT;");
        let now = Instant::now();
        schedule.retry = Some(now + RETRY);
        assert!(schedule.next(now + RETRY / 2, &signal).is_none());
        assert!(matches!(
            schedule.next(now + RETRY, &signal),
            Some(Wake::Retry)
        ));
        assert_eq!(count(), Some(expected + 2));

        // Advance to the real scheduled deadline to exercise a dropped notification.
        assert!(matches!(
            schedule.next(schedule.due - Duration::from_millis(1), &signal),
            Some(Wake::Scan)
        ));
        assert!(matches!(
            schedule.next(schedule.due, &signal),
            Some(Wake::Poll)
        ));
        assert_eq!(count(), Some(expected + 2));
        eprintln!("{name} commit_to_observation_ms={samples:?} fallback_interval_ms=2000");
    }
}

#[test]
fn switch_watch_scans_history_after_a_lost_notification() {
    use db_watch::{Schedule, Signal, Wake};
    let temp = TempDir::new("switch-poll");
    let path = temp.path().join("thread_history_1.sqlite");
    let writer = TestDb::open(&path);
    writer.exec("PRAGMA journal_mode=WAL; CREATE TABLE fixture(seq INTEGER);");
    let signal = Signal::default();
    let committed = Instant::now();
    let mut schedule = Schedule {
        due: committed,
        scan_due: committed,
        retry: None,
    };
    assert!(matches!(
        schedule.next(committed, &signal),
        Some(Wake::Poll)
    ));
    writer.exec("INSERT INTO fixture VALUES (42);");
    loop {
        if matches!(schedule.next(Instant::now(), &signal), Some(Wake::Scan)) {
            let row = ReadOnlyConnection::open(&path)
                .unwrap()
                .query("SELECT seq FROM fixture", &[])
                .unwrap();
            assert_eq!(row[0].int("seq"), Some(42));
            eprintln!(
                "fallback_scan_commit_to_observation_ms={}",
                committed.elapsed().as_millis()
            );
            break;
        }
        assert!(committed.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
}
