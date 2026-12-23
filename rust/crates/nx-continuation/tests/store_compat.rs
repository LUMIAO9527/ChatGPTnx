use nx_continuation::model::turn_digest;
use nx_continuation::store::{
    block_duplicate_claim, default_document, AppendMode, ClaimKey, ContinuationStore,
};
use nx_vault::json::Json;
use nx_vault::sha256::digest_hex;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "nx-continuation-{name}-{}-{counter}",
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

fn ledger_event(
    thread: &str,
    turn: &str,
    cut_key: Option<Vec<&str>>,
    claim: &str,
    cause: &str,
) -> String {
    let mut event = Json::object([
        ("thread_id", Json::from(thread)),
        ("failed_turn_id", Json::from(turn)),
        (
            "cut_key",
            cut_key
                .map(|values| Json::Array(values.into_iter().map(Json::from).collect()))
                .unwrap_or(Json::Null),
        ),
        ("occupied_at", Json::Float(1_700_000_000.0)),
        ("claim", Json::from(claim)),
        ("cause", Json::from(cause)),
    ]);
    if cause == "pre_send_abort" {
        event.set("reason", Json::from("orca_state_pending"));
    }
    event.to_compact().unwrap() + "\n"
}

fn fixture_document(legacy: Vec<String>, size: usize) -> Json {
    let mut work = Json::Object(Vec::new());
    work.set(
        "thread-claimed",
        Json::object([
            ("thread_id", Json::from("thread-claimed")),
            ("turn_id", Json::from("turn-claimed")),
            ("revision", Json::from("r1")),
            ("state", Json::from("queued")),
            ("failure_kind", Json::from("usage_limit")),
            ("note", Json::from("等待可用账号")),
            ("updated_at", Json::Float(1.0)),
        ]),
    );
    work.set(
        "thread-untouched",
        Json::object([
            ("thread_id", Json::from("thread-untouched")),
            ("turn_id", Json::from("turn-untouched")),
            ("revision", Json::from("r2")),
            ("state", Json::from("queued")),
            ("failure_kind", Json::from("usage_limit")),
            ("note", Json::from("等待可用账号")),
            ("updated_at", Json::Float(1.0)),
        ]),
    );
    work.set(
        "thread-sending",
        Json::object([
            ("thread_id", Json::from("thread-sending")),
            ("turn_id", Json::from("turn-sending")),
            ("revision", Json::from("r3")),
            ("state", Json::from("sending")),
            ("failure_kind", Json::from("usage_limit")),
            ("updated_at", Json::Float(1.0)),
        ]),
    );
    work.set(
        "thread-legacy",
        Json::object([
            ("thread_id", Json::from("thread-legacy")),
            ("turn_id", Json::from("turn-legacy")),
            ("revision", Json::from("r4")),
            ("state", Json::from("blocked")),
            ("reason", Json::from("user_stop")),
            ("note", Json::from("已关闭接续")),
            ("updated_at", Json::Float(1.0)),
        ]),
    );
    let switches = Json::Array(vec![Json::object([
        ("operation_id", Json::from("op-1")),
        ("origin", Json::from("a@example.com")),
        ("target", Json::from("b@example.com")),
        ("source", Json::from("auto-limit")),
        ("origin_auth_sha", Json::from("a".repeat(64))),
        ("target_auth_sha", Json::from("b".repeat(64))),
        ("switch_at", Json::Float(1_700_000_000.123)),
        ("commit_fence", Json::Int(1_700_000_000_123)),
        ("expected_account_key", Json::from("c".repeat(64))),
        ("balance", Json::Bool(false)),
        ("models", Json::Array(Vec::new())),
        ("enabled", Json::Bool(true)),
    ])]);
    Json::object([
        ("version", Json::Int(1)),
        ("work", work),
        (
            "history",
            Json::Array(vec![Json::object([
                ("thread_id", Json::from("old")),
                ("state", Json::from("failed")),
            ])]),
        ),
        ("switches", switches),
        (
            "legacy",
            Json::Array(legacy.into_iter().map(Json::from).collect()),
        ),
        ("size", Json::Int(size as i64)),
    ])
}

#[test]
fn reads_python_fixture_and_repairs_crash_state() {
    let temp = TempDir::new("fixture");
    let folder = temp.path();
    let cut = ["/root/orca", "sid", "ep", "turn-cut"];
    let ledger = format!(
        "{}{}{}",
        ledger_event(
            "thread-claimed",
            "turn-claimed",
            Some(cut.to_vec()),
            "c1",
            "usage_limit",
        ),
        ledger_event("thread-legacy", "turn-legacy", None, "c2", "usage_limit"),
        ledger_event("thread-legacy", "turn-legacy", None, "c2", "manual_ack"),
    );
    fs::write(folder.join("send_once.jsonl"), &ledger).unwrap();
    let legacy = vec![turn_digest("turn-legacy")];
    let document = fixture_document(legacy, ledger.len());
    fs::write(
        folder.join("continuation.json"),
        document.to_pretty().unwrap().into_bytes(),
    )
    .unwrap();

    let store = ContinuationStore::open(folder, 500.0).unwrap();
    assert!(!store.blocked);
    let rows = store.work_rows();
    assert_eq!(rows.len(), 4);
    let by_thread = |thread: &str| {
        rows.iter()
            .find(|row| row.str_at("thread_id") == Some(thread))
            .unwrap()
            .clone()
    };
    let claimed = by_thread("thread-claimed");
    assert_eq!(claimed.str_at("state"), Some("failed"));
    assert_eq!(claimed.str_at("note"), Some("发送结果待核实"));
    assert_eq!(claimed.bool_at("unresolved"), Some(true));
    assert_eq!(claimed.str_at("claim"), Some("c1"));
    assert_eq!(
        claimed.get("cut_key").unwrap().as_array().unwrap(),
        &cut.iter()
            .map(|value| Json::from(*value))
            .collect::<Vec<_>>()[..]
    );
    assert_ne!(claimed.str_at("revision"), Some("r1"));
    assert_eq!(claimed.number_at("updated_at"), Some(500.0));

    let untouched = by_thread("thread-untouched");
    assert_eq!(untouched.str_at("state"), Some("queued"));
    assert_eq!(untouched.str_at("revision"), Some("r2"));
    assert_eq!(untouched.number_at("updated_at"), Some(1.0));

    let sending = by_thread("thread-sending");
    assert_eq!(sending.str_at("state"), Some("failed"));
    assert_eq!(sending.bool_at("unresolved"), Some(true));
    assert!(sending.get("claim").unwrap().is_null());

    let legacy_row = by_thread("thread-legacy");
    assert_eq!(legacy_row.str_at("state"), Some("blocked"));
    assert_eq!(legacy_row.str_at("reason"), Some("user_stop"));

    // Consumed views: legacy digest, ledger claim via cut_key and provider IDs.
    assert!(store.consumed(&legacy_row));
    let mut alias_row = claimed.clone();
    alias_row.remove("cut_key");
    // A row carrying only the claimed provider IDs, or a null cut_key, is an
    // alias of the cut-key claim and must stay consumed.
    assert!(store.consumed(&alias_row));
    assert!(store.has_claim(&alias_row));
    let mut null_cut_key = alias_row.clone();
    null_cut_key.set("cut_key", Json::Null);
    assert!(store.consumed(&null_cut_key));
    assert!(store.has_claim(&null_cut_key));
    assert_eq!(
        ClaimKey::from_row(&alias_row).unwrap(),
        ClaimKey::pair("thread-claimed", "turn-claimed")
    );
    let duplicate = Json::object([
        ("thread_id", Json::from("thread-claimed")),
        ("turn_id", Json::from("turn-claimed")),
    ]);
    assert!(store.consumed(&duplicate));
    assert!(!store.consumed(&untouched));

    // Projection now records the persisted ledger size and repaired rows.
    let persisted =
        Json::parse_bytes(&fs::read(folder.join("continuation.json")).unwrap()).unwrap();
    assert_eq!(persisted.int_at("size"), Some(ledger.len() as i64));
    assert_eq!(
        persisted
            .get_path(&["work", "thread-claimed", "state"])
            .unwrap()
            .as_str(),
        Some("failed")
    );
    assert_eq!(
        persisted.get("legacy").unwrap().as_array().unwrap().len(),
        1
    );
    assert_eq!(
        persisted.get("switches").unwrap().as_array().unwrap().len(),
        1
    );
    assert_eq!(
        persisted.get("history").unwrap().as_array().unwrap().len(),
        1
    );
}

#[test]
fn append_ledger_is_idempotent_and_abort_ack_release_claims() {
    let temp = TempDir::new("append");
    let folder = temp.path();
    let mut store = ContinuationStore::open(folder, 100.0).unwrap();
    assert!(!store.blocked);
    assert_eq!(store.work_rows().len(), 0);
    assert!(folder.join("continuation.json").exists());
    assert!(folder.join("send_once.jsonl").exists());

    let mut row = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("revision", Json::from("rev")),
        ("state", Json::from("queued")),
        ("failure_kind", Json::from("usage_limit")),
        ("origin", Json::from("a@example.com")),
    ]);
    let first_claim = store
        .transaction(100.0, |store| {
            store.data.set("work", {
                let mut work = Json::Object(Vec::new());
                work.set("thread-1", row.clone());
                work
            });
            let appended = store.append(&mut row, AppendMode::Claim, 100.0)?;
            assert!(appended);
            let claim = row.str_at("claim").unwrap().to_owned();
            assert_eq!(claim.len(), 32);
            // A second claim for the same turn is refused.
            assert!(!store.append(&mut row, AppendMode::Claim, 101.0)?);
            store
                .data
                .get_mut("work")
                .unwrap()
                .set("thread-1", row.clone());
            Ok(claim)
        })
        .unwrap();
    assert_eq!(row.str_at("claim"), Some(first_claim.as_str()));
    {
        let reopened = ContinuationStore::open(folder, 102.0).unwrap();
        assert!(!reopened.blocked);
        let stored = &reopened.work_rows()[0];
        // A queued row with a live ledger claim is uncertain, never resent.
        assert_eq!(stored.str_at("state"), Some("failed"));
        assert_eq!(stored.bool_at("unresolved"), Some(true));
        assert_eq!(stored.str_at("claim"), Some(first_claim.as_str()));
        assert!(reopened.consumed(stored));
    }

    // Wrong claim cannot release the record.
    let mut wrong = row.clone();
    wrong.set("claim", Json::from("wrong"));
    store
        .transaction(103.0, |store| {
            assert!(!store.append(&mut wrong, AppendMode::Ack, 103.0)?);
            Ok(())
        })
        .unwrap();
    // Matching claim releases it (manual_ack), and the turn may be claimed again.
    let second_claim = store
        .transaction(104.0, |store| {
            let mut live = store.work_rows()[0].clone();
            live.set("state", Json::from("blocked"));
            assert!(store.append(&mut live, AppendMode::Ack, 104.0)?);
            assert_eq!(live.str_at("claim"), Some(first_claim.as_str()));
            store
                .data
                .get_mut("work")
                .unwrap()
                .set("thread-1", live.clone());
            Ok(())
        })
        .map(|()| {
            assert!(!store.consumed(&row));
            let mut again = row.clone();
            again.remove("claim");
            store
                .transaction(105.0, |store| {
                    assert!(store.append(&mut again, AppendMode::Claim, 105.0)?);
                    store
                        .data
                        .get_mut("work")
                        .unwrap()
                        .set("thread-1", again.clone());
                    Ok(again.str_at("claim").unwrap().to_owned())
                })
                .unwrap()
        })
        .unwrap();
    assert_ne!(second_claim, first_claim);

    // Abort requires the matching claim and records its reason; the row is free.
    let aborted = store
        .transaction(106.0, |store| {
            let mut live = store.work_rows()[0].clone();
            assert!(store.append(
                &mut live,
                AppendMode::Abort {
                    reason: Some("orca_state_pending".to_owned())
                },
                106.0
            )?);
            store
                .data
                .get_mut("work")
                .unwrap()
                .set("thread-1", live.clone());
            Ok(live)
        })
        .unwrap();
    let ledger = fs::read_to_string(folder.join("send_once.jsonl")).unwrap();
    let lines: Vec<Json> = ledger
        .lines()
        .map(|line| Json::parse(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 4); // claim, ack, claim, abort
    assert_eq!(
        lines.last().unwrap().str_at("cause"),
        Some("pre_send_abort")
    );
    assert_eq!(
        lines.last().unwrap().str_at("reason"),
        Some("orca_state_pending")
    );
    assert_eq!(
        lines.last().unwrap().str_at("claim"),
        aborted.str_at("claim")
    );
    assert!(!store.consumed(&aborted));
    // A missing failure_kind cannot create an untyped ledger record.
    let mut untyped = Json::object([
        ("thread_id", Json::from("thread-2")),
        ("turn_id", Json::from("turn-2")),
    ]);
    assert!(store
        .append(&mut untyped, AppendMode::Claim, 107.0)
        .is_err());

    // Duplicate reservation helper blocks the row instead of resending.
    let mut duplicate = row.clone();
    block_duplicate_claim(&mut duplicate, 108.0);
    assert_eq!(duplicate.str_at("state"), Some("blocked"));
    assert_eq!(duplicate.str_at("note"), Some("该回合已有发送记录"));
    assert_eq!(
        ClaimKey::pair("thread-1", "turn-1").0,
        vec!["thread-1".to_owned(), "turn-1".to_owned()]
    );
    assert_eq!(
        ClaimKey::from_row(&duplicate).unwrap().0,
        vec!["thread-1".to_owned(), "turn-1".to_owned()]
    );
    let _ = default_document();
}

#[test]
fn ledger_truncates_incomplete_trailing_record_and_rejects_shrink() {
    let temp = TempDir::new("trailing");
    let folder = temp.path();
    let complete = ledger_event("t1", "u1", None, "c1", "usage_limit");
    let partial = "{\"thread_id\":\"t2\",\"failed_turn_id\":";
    fs::write(
        folder.join("send_once.jsonl"),
        format!("{complete}{partial}"),
    )
    .unwrap();
    let document = Json::object([
        ("version", Json::Int(1)),
        ("work", Json::object([] as [(&str, Json); 0])),
        ("history", Json::Array(Vec::new())),
        ("switches", Json::Array(Vec::new())),
        ("legacy", Json::Array(Vec::new())),
        ("size", Json::Int(complete.len() as i64)),
    ]);
    fs::write(
        folder.join("continuation.json"),
        document.to_bytes().unwrap(),
    )
    .unwrap();
    let mut store = ContinuationStore::open(folder, 200.0).unwrap();
    assert!(!store.blocked);
    let mut row = Json::object([
        ("thread_id", Json::from("t3")),
        ("turn_id", Json::from("u3")),
        ("state", Json::from("queued")),
        ("failure_kind", Json::from("usage_limit")),
    ]);
    store
        .transaction(201.0, |store| {
            assert!(store.append(&mut row, AppendMode::Claim, 201.0)?);
            Ok(())
        })
        .unwrap();
    let ledger_text = fs::read_to_string(folder.join("send_once.jsonl")).unwrap();
    let lines: Vec<&str> = ledger_text.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(Json::parse(lines[1]).is_ok());

    // Recorded projection size larger than the newline-terminated ledger is
    // a rollback/shrink: fail closed.
    let temp2 = TempDir::new("shrink");
    let folder2 = temp2.path();
    fs::write(folder2.join("send_once.jsonl"), &complete).unwrap();
    let mut shrunk = document;
    shrunk.set("size", Json::Int((complete.len() + 5) as i64));
    fs::write(
        folder2.join("continuation.json"),
        shrunk.to_bytes().unwrap(),
    )
    .unwrap();
    let blocked = ContinuationStore::open(folder2, 300.0).unwrap();
    assert!(blocked.blocked);
    assert!(blocked.work_rows().is_empty());
}

#[test]
fn corrupt_projection_version_and_missing_ledger_fail_closed_with_recovery() {
    // Corrupt JSON is preserved byte-for-byte under recovery/.
    let temp = TempDir::new("corrupt");
    let folder = temp.path();
    let raw = b"{not json";
    fs::write(folder.join("continuation.json"), raw).unwrap();
    let store = ContinuationStore::open(folder, 400.0).unwrap();
    assert!(store.blocked);
    assert!(store.work_rows().is_empty());
    let recovery = store.recovery_path.clone().unwrap();
    assert!(recovery.exists());
    assert_eq!(fs::read(&recovery).unwrap(), raw);
    assert!(recovery.to_string_lossy().contains("recovery"));

    // Unsupported version.
    let temp2 = TempDir::new("version");
    let folder2 = temp2.path();
    fs::write(folder2.join("send_once.jsonl"), b"").unwrap();
    let mut document = default_document();
    document.set("version", Json::Int(2));
    fs::write(
        folder2.join("continuation.json"),
        document.to_bytes().unwrap(),
    )
    .unwrap();
    assert!(ContinuationStore::open(folder2, 400.0).unwrap().blocked);

    // continuation.json without send_once.jsonl is refused.
    let temp3 = TempDir::new("missing-ledger");
    let folder3 = temp3.path();
    let mut document = default_document();
    document.set("size", Json::Int(0));
    fs::write(
        folder3.join("continuation.json"),
        document.to_bytes().unwrap(),
    )
    .unwrap();
    assert!(ContinuationStore::open(folder3, 400.0).unwrap().blocked);

    // A fresh folder with a non-empty ledger cannot silently reset history.
    let temp4 = TempDir::new("orphan-ledger");
    let folder4 = temp4.path();
    fs::write(
        folder4.join("send_once.jsonl"),
        ledger_event("t", "u", None, "c", "usage_limit"),
    )
    .unwrap();
    assert!(ContinuationStore::open(folder4, 400.0).unwrap().blocked);
}

#[test]
fn archive_hash_and_legacy_claims_are_verified() {
    let temp = TempDir::new("archive");
    let folder = temp.path();
    let legacy_raw = Json::object([
        ("blocked", Json::Bool(false)),
        ("claims", Json::Array(vec![Json::from("d".repeat(64))])),
    ])
    .to_bytes()
    .unwrap();
    fs::write(folder.join("resume.legacy.json"), &legacy_raw).unwrap();
    fs::write(folder.join("send_once.jsonl"), b"").unwrap();
    let mut document = default_document();
    document.set("legacy", Json::Array(vec![Json::from("d".repeat(64))]));
    document.set("archive", Json::from(digest_hex(&legacy_raw)));
    fs::write(
        folder.join("continuation.json"),
        document.to_bytes().unwrap(),
    )
    .unwrap();
    let store = ContinuationStore::open(folder, 500.0).unwrap();
    assert!(!store.blocked);
    assert_eq!(store.legacy(), vec!["d".repeat(64)]);

    // Archive bytes changed after the hash was recorded: fail closed.
    fs::write(folder.join("resume.legacy.json"), b"{\"claims\":[]}").unwrap();
    assert!(ContinuationStore::open(folder, 501.0).unwrap().blocked);

    // Claims not listed in legacy are rejected even when the hash matches.
    let temp2 = TempDir::new("archive-claims");
    let folder2 = temp2.path();
    let legacy_raw = Json::object([("claims", Json::Array(vec![Json::from("e".repeat(64))]))])
        .to_bytes()
        .unwrap();
    fs::write(folder2.join("resume.legacy.json"), &legacy_raw).unwrap();
    fs::write(folder2.join("send_once.jsonl"), b"").unwrap();
    let mut document = default_document();
    document.set("archive", Json::from(digest_hex(&legacy_raw)));
    fs::write(
        folder2.join("continuation.json"),
        document.to_bytes().unwrap(),
    )
    .unwrap();
    assert!(ContinuationStore::open(folder2, 500.0).unwrap().blocked);
}

#[test]
fn reopening_archive_validates_implicit_claims_and_malformed_guard_fields() {
    let attempted =
        r#"{"blocked":false,"sessions":[{"items":[{"turn_id":"old-turn","attempts":"0"}]}]}"#;
    for (archive, claims, blocked) in [
        (attempted, vec![], true),
        (attempted, vec![turn_digest("old-turn")], false),
        (r#"{"blocked":"false"}"#, vec![], true),
        (r#"{"blocked":true}"#, vec![], true),
        (r#"{"pending":[{"attempts":null}]}"#, vec![], true),
        (r#"{"pending":[{"attempts":0}]}"#, vec![], false),
    ] {
        let temp = TempDir::new("archive-guards");
        let folder = temp.path();
        fs::write(folder.join("resume.legacy.json"), archive).unwrap();
        fs::write(folder.join("send_once.jsonl"), b"").unwrap();
        let mut saved = default_document();
        saved.set("archive", digest_hex(archive.as_bytes()).into());
        saved.set(
            "legacy",
            Json::Array(claims.iter().cloned().map(Json::from).collect()),
        );
        fs::write(folder.join("continuation.json"), saved.to_bytes().unwrap()).unwrap();
        let reopened = ContinuationStore::open(folder, 500.0).unwrap();
        assert_eq!(reopened.is_blocked(), blocked, "{archive}, {claims:?}");
        if !blocked {
            assert_eq!(reopened.legacy(), claims);
        }
    }
}

#[test]
fn malformed_ledger_records_and_claim_release_mismatch_block() {
    for content in [
        "not json\n".to_owned(),
        ledger_event("t", "u", None, "c1", "manual_ack"),
        ledger_event("t", "u", None, "c1", "pre_send_abort"),
        "{\"thread_id\":\"t\",\"failed_turn_id\":\"u\",\"claim\":\"c\"}\n".to_owned(),
    ] {
        let temp = TempDir::new("malformed");
        let folder = temp.path();
        fs::write(folder.join("send_once.jsonl"), &content).unwrap();
        let mut document = default_document();
        document.set("size", Json::Int(content.len() as i64));
        fs::write(
            folder.join("continuation.json"),
            document.to_bytes().unwrap(),
        )
        .unwrap();
        let store = ContinuationStore::open(folder, 600.0).unwrap();
        assert!(store.blocked, "expected blocked for {content:?}");
    }
}

#[test]
fn cut_key_alias_blocks_duplicate_claims_for_stale_and_restarted_stores() {
    let temp = TempDir::new("aliases");
    let folder = temp.path();
    let mut first = ContinuationStore::open(folder, 10.0).unwrap();
    let mut stale_peer = ContinuationStore::open(folder, 10.0).unwrap();
    let cut = ["/root/orca", "sid", "ep", "turn-cut"];
    let mut claimed = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("revision", Json::from("rev")),
        ("state", Json::from("queued")),
        ("failure_kind", Json::from("usage_limit")),
        (
            "cut_key",
            Json::Array(cut.iter().map(|value| Json::from(*value)).collect()),
        ),
    ]);
    assert!(first.append(&mut claimed, AppendMode::Claim, 11.0).unwrap());
    let claim = claimed.str_at("claim").unwrap().to_owned();

    let mut missing_cut = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("state", Json::from("queued")),
        ("failure_kind", Json::from("usage_limit")),
    ]);
    assert!(!stale_peer
        .append(&mut missing_cut, AppendMode::Claim, 12.0)
        .unwrap());
    assert!(missing_cut.get("claim").is_none());
    let mut null_cut = missing_cut.clone();
    null_cut.set("cut_key", Json::Null);
    assert!(!stale_peer
        .append(&mut null_cut, AppendMode::Claim, 13.0)
        .unwrap());
    assert!(null_cut.get("claim").is_none());

    assert_eq!(
        fs::read_to_string(folder.join("send_once.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    let mut restarted = ContinuationStore::open(folder, 14.0).unwrap();
    assert!(!restarted.blocked);
    assert!(restarted.consumed(&missing_cut));
    assert!(restarted.consumed(&null_cut));
    assert!(restarted.has_claim(&missing_cut));
    assert!(restarted.has_claim(&null_cut));
    let mut retried = missing_cut.clone();
    assert!(!restarted
        .append(&mut retried, AppendMode::Claim, 15.0)
        .unwrap());
    assert!(retried.get("claim").is_none());
    assert_eq!(
        fs::read_to_string(folder.join("send_once.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(claimed.str_at("claim"), Some(claim.as_str()));
}

#[test]
fn restart_repairs_queued_alias_row_with_null_cut_key() {
    let temp = TempDir::new("null-cut-repair");
    let folder = temp.path();
    let cut = vec!["/root/orca", "sid", "ep", "turn-cut"];
    let ledger = ledger_event(
        "thread-1",
        "turn-1",
        Some(cut.clone()),
        "claim-1",
        "usage_limit",
    );
    fs::write(folder.join("send_once.jsonl"), &ledger).unwrap();
    let mut document = default_document();
    let mut work = Json::Object(Vec::new());
    work.set(
        "thread-1",
        Json::object([
            ("thread_id", Json::from("thread-1")),
            ("turn_id", Json::from("turn-1")),
            ("revision", Json::from("r1")),
            ("state", Json::from("queued")),
            ("failure_kind", Json::from("usage_limit")),
            ("cut_key", Json::Null),
            ("updated_at", Json::Float(1.0)),
        ]),
    );
    document.set("work", work);
    document.set("size", Json::Int(ledger.len() as i64));
    fs::write(
        folder.join("continuation.json"),
        document.to_bytes().unwrap(),
    )
    .unwrap();

    let store = ContinuationStore::open(folder, 20.0).unwrap();
    assert!(!store.blocked);
    let row = &store.work_rows()[0];
    assert_eq!(row.str_at("state"), Some("failed"));
    assert_eq!(row.bool_at("unresolved"), Some(true));
    assert_eq!(row.str_at("claim"), Some("claim-1"));
    assert_eq!(
        row.get("cut_key").unwrap().as_array().unwrap(),
        &cut.iter()
            .map(|value| Json::from(*value))
            .collect::<Vec<_>>()[..]
    );
}

#[test]
fn concurrent_append_keeps_every_record_and_restart_claims_all() {
    const THREADS: usize = 6;
    const PER_THREAD: usize = 8;
    let temp = TempDir::new("concurrent-append");
    let folder = temp.path();
    let stores: Vec<ContinuationStore> = (0..THREADS)
        .map(|_| ContinuationStore::open(folder, 100.0).unwrap())
        .collect();
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::new();
    for (worker, mut store) in stores.into_iter().enumerate() {
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let mut claims = Vec::new();
            for index in 0..PER_THREAD {
                let thread = format!("thread-{worker}-{index}");
                let turn = format!("turn-{worker}-{index}");
                let mut row = Json::object([
                    ("thread_id", Json::from(&thread)),
                    ("turn_id", Json::from(&turn)),
                    ("state", Json::from("queued")),
                    ("failure_kind", Json::from("usage_limit")),
                ]);
                let claimed = store
                    .append(&mut row, AppendMode::Claim, 101.0 + index as f64)
                    .unwrap();
                assert!(claimed, "claim {thread}");
                claims.push((thread, turn, row.str_at("claim").unwrap().to_owned()));
            }
            claims
        }));
    }
    let mut all = Vec::new();
    for handle in handles {
        all.extend(handle.join().unwrap());
    }
    assert_eq!(all.len(), THREADS * PER_THREAD);

    let ledger = fs::read_to_string(folder.join("send_once.jsonl")).unwrap();
    let lines: Vec<&str> = ledger.lines().collect();
    assert_eq!(lines.len(), THREADS * PER_THREAD);
    let mut claims = std::collections::HashSet::new();
    for line in &lines {
        let event = Json::parse(line).unwrap();
        assert!(claims.insert(event.str_at("claim").unwrap().to_owned()));
    }
    assert_eq!(claims.len(), THREADS * PER_THREAD);

    let restarted = ContinuationStore::open(folder, 200.0).unwrap();
    assert!(!restarted.blocked);
    for (thread, turn, claim) in &all {
        let row = Json::object([
            ("thread_id", Json::from(thread)),
            ("turn_id", Json::from(turn)),
        ]);
        assert!(restarted.consumed(&row), "{thread}/{turn}");
        let null_row = Json::object([
            ("thread_id", Json::from(thread)),
            ("turn_id", Json::from(turn)),
            ("cut_key", Json::Null),
        ]);
        assert!(restarted.consumed(&null_row), "{thread}/{turn}");
        assert!(claims.contains(claim));
    }
    assert_eq!(
        fs::read_to_string(folder.join("send_once.jsonl"))
            .unwrap()
            .lines()
            .count(),
        THREADS * PER_THREAD
    );
}

#[test]
fn nested_transaction_opening_second_store_completes_without_deadlock() {
    let temp = TempDir::new("nested-transaction");
    let first_folder = temp.path().join("first");
    let second_folder = temp.path().join("second");
    let mut first = ContinuationStore::open(&first_folder, 100.0).unwrap();
    let second_path = first
        .transaction(101.0, |outer| {
            let mut second = ContinuationStore::open(&second_folder, 102.0)?;
            second.transaction(103.0, |inner| {
                inner.data.set("nested", Json::from("committed"));
                Ok(())
            })?;
            outer.data.set("outer", Json::from("committed"));
            Ok(second.path.clone())
        })
        .unwrap();
    assert_eq!(second_path, second_folder.join("continuation.json"));
    let first_document =
        Json::parse_bytes(&fs::read(first_folder.join("continuation.json")).unwrap()).unwrap();
    assert_eq!(first_document.str_at("outer"), Some("committed"));
    let second_document =
        Json::parse_bytes(&fs::read(second_folder.join("continuation.json")).unwrap()).unwrap();
    assert_eq!(second_document.str_at("nested"), Some("committed"));
}
