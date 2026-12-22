use nx_desktop::{legacy_profile, lifecycle, ports::Ports, Service};
use nx_vault::{accounts, credential, json::Json, settings};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn import(root: &Path, paths: &[PathBuf]) -> std::io::Result<bool> {
    let candidates: Vec<_> = paths
        .iter()
        .cloned()
        .map(legacy_profile::Candidate::explicit)
        .collect();
    legacy_profile::import(root, &candidates)
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(nx_vault::random_hex(16));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn put(root: &Path, name: &str, bytes: &[u8]) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let windows_path = |path: &Path| path.to_string_lossy().replace('/', "\\");
    let result = std::process::Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(windows_path(link))
        .arg(windows_path(target))
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn imports_portable_and_flat_profiles_then_reads_native_settings() {
    for (legacy_data, pass_data_path) in [("Nx/_data", true), ("ChatGPTnx", false)] {
        let fixture = Fixture::new();
        let old_data = fixture.0.join(legacy_data);
        let old = if pass_data_path {
            old_data.parent().unwrap()
        } else {
            &old_data
        };
        let new = fixture.0.join("new");
        put(old, "accounts.txt", b"\xef\xbb\xbfLegacy@example.com\r\n");
        put(
            &old_data,
            "config.json",
            br#"{"settings":{"query_timeout":61,"appearance":"light"}}"#,
        );
        put(
            &old_data,
            "settings.json",
            br#"{"appearance":"dark","orca_relay":true}"#,
        );
        put(&old_data, "state.json", br#"{"settings":{"poll_minutes":17},"usage":{"legacy@example.com":{"count":8}},"usage_archive":{"legacy@example.com":{"old":true}},"login":{"pending":true}}"#);
        put(&old_data, "agent-quota.json", br#"{"snapshots":{}}"#);
        put(
            &old_data,
            "agent-usage.json",
            br#"{"30":{"rows":[{"platform":"codex","id":"codex"}]}}"#,
        );
        put(&old_data, "continuation.json", br#"{"version":1,"work":{},"history":[{"thread_id":"history"}],"switches":[],"legacy":[],"size":0}"#);
        put(&old_data, "send_once.jsonl", b"");
        put(&old_data, "history/index.json", b"{}");
        put(&old_data, "uninstall-request.json", b"{}");
        assert!(import(&new, &[old_data.clone()]).unwrap());
        let state = settings::read_state(&new.join("_data/state.json")).unwrap();
        let config = settings::settings_from_state(&state);
        assert_eq!(config.str_at("appearance"), Some("dark"));
        assert_eq!(config.int_at("query_timeout"), Some(61));
        assert_eq!(config.int_at("poll_minutes"), Some(17));
        assert!(state.get("login").unwrap().is_null());
        assert!(state
            .get_path(&["usage_archive", "legacy@example.com", "old"])
            .is_some());
        assert_eq!(
            accounts::read_accounts(&new.join("accounts.txt")).unwrap(),
            ["Legacy@example.com"]
        );
        assert!(!new.join("_data/uninstall-request.json").exists());
        for name in [
            "agent-quota.json",
            "agent-usage.json",
            "continuation.json",
            "send_once.jsonl",
            "history/index.json",
        ] {
            assert_eq!(
                fs::read(new.join("_data").join(name)).unwrap(),
                fs::read(old_data.join(name)).unwrap()
            );
        }
        let location = lifecycle::evaluate_location(&new, None, &lifecycle::SystemFileIdentity);
        assert!(!location.setup_required());
        Service::open(&new, fixture.0.join("codex"), Ports::headless()).unwrap();
        put(old, "accounts.txt", b"later@example.com\n");
        assert!(!import(&new, &[old_data]).unwrap());
        assert_eq!(
            accounts::read_accounts(&new.join("accounts.txt")).unwrap(),
            ["Legacy@example.com"]
        );
    }
}

#[test]
fn existing_target_and_originals_are_preserved() {
    let fixture = Fixture::new();
    let old = fixture.0.join("old");
    let new = fixture.0.join("new");
    put(&old, "accounts.txt", b"old@example.com\n");
    put(&new, "_data/agent-quota.json", b"{}");
    assert!(!import(&new, &[old.clone()]).unwrap());
    assert!(!new.join("accounts.txt").exists());
    assert!(!import(&old, &[old.clone()]).unwrap());
    assert_eq!(
        fs::read(old.join("accounts.txt")).unwrap(),
        b"old@example.com\n"
    );
}

#[test]
fn resumes_a_partially_published_import() {
    let fixture = Fixture::new();
    let new = fixture.0.join("new");
    put(&new, "accounts.txt", b"resumed@example.com\n");
    put(
        &new,
        "_wip/legacy-import-pending/_data/legacy-import.json",
        br#"{"version":1}"#,
    );
    put(
        &new,
        "_wip/legacy-import-pending/_data/state.json",
        br#"{"settings":{"appearance":"dark"}}"#,
    );
    assert!(import(&new, &[]).unwrap());
    assert!(new.join("_data/legacy-import.json").is_file());
    assert!(!new.join("_wip/legacy-import-pending").exists());
    assert_eq!(
        accounts::read_accounts(&new.join("accounts.txt")).unwrap(),
        ["resumed@example.com"]
    );
    assert!(!import(&new, &[]).unwrap());
}

#[test]
fn interrupted_import_does_not_replace_new_destination_data() {
    let fixture = Fixture::new();
    let new = fixture.0.join("new");
    put(
        &new,
        "_data/state.json",
        br#"{"settings":{"appearance":"light"}}"#,
    );
    put(
        &new,
        "_wip/legacy-import-pending/_data/legacy-import.json",
        b"{}",
    );
    put(
        &new,
        "_wip/legacy-import-pending/_data/state.json",
        br#"{"settings":{"appearance":"dark"}}"#,
    );
    put(
        &new,
        "_wip/legacy-import-pending/accounts.txt",
        b"resumed@example.com\n",
    );
    assert!(import(&new, &[]).unwrap());
    assert_eq!(
        fs::read(new.join("_data/state.json")).unwrap(),
        br#"{"settings":{"appearance":"light"}}"#
    );
    assert!(!new.join("_wip/legacy-import-pending").exists());
    assert!(new.join("_data/legacy-import.json").exists());
    assert_eq!(
        fs::read(new.join("accounts.txt")).unwrap(),
        b"resumed@example.com\n"
    );
    assert!(!import(&new, &[]).unwrap());
}

#[test]
fn accepts_roster_inside_portable_data_folder() {
    let fixture = Fixture::new();
    let data = fixture.0.join("old/_data");
    let new = fixture.0.join("new");
    put(&data, "accounts.txt", b"old@example.com\n");
    assert!(import(&new, &[data]).unwrap());
    assert_eq!(
        accounts::read_accounts(&new.join("accounts.txt")).unwrap(),
        ["old@example.com"]
    );
}

#[test]
fn discovery_requires_installation_identity_and_prefers_a_usable_profile() {
    let fixture = Fixture::new();
    let unrelated = fixture.0.join("unrelated");
    let weak = fixture.0.join("Nx");
    let real = fixture.0.join("ChatGPTnx");
    let new = fixture.0.join("new");
    put(&unrelated, "accounts.txt", b"unrelated@example.com\n");
    put(&unrelated, ".chatgptnx-location", b"{}");
    put(
        &unrelated,
        "_data/state.json",
        br#"{"settings":{"appearance":"light"}}"#,
    );
    put(&weak, "_data/agent-quota.json", b"{}");
    put(&real, "accounts.txt", b"real@example.com\n");
    put(
        &real,
        "_data/state.json",
        br#"{"settings":{"appearance":"dark"}}"#,
    );
    let candidates = [unrelated, weak, real].map(legacy_profile::Candidate::discovered);
    assert!(!legacy_profile::import(&new, &candidates[..1]).unwrap());
    assert!(legacy_profile::import(&new, &candidates).unwrap());
    assert_eq!(
        accounts::read_accounts(&new.join("accounts.txt")).unwrap(),
        ["real@example.com"]
    );
}

#[test]
fn refuses_nested_source_and_target_in_both_directions() {
    let fixture = Fixture::new();
    let parent = fixture.0.join("ChatGPTnx");
    let child = parent.join("new");
    put(&parent, "accounts.txt", b"parent@example.com\n");
    assert!(!import(&child, &[parent.clone()]).unwrap());
    assert!(!child.exists());
    let outer = fixture.0.join("outer");
    let inner = outer.join("Nx");
    put(
        &inner,
        "_data/state.json",
        br#"{"settings":{"appearance":"dark"}}"#,
    );
    assert!(!import(&outer, &[inner.join("_data")]).unwrap());
    assert!(!outer.join("_data").exists());
}

#[cfg(windows)]
#[test]
fn credential_snapshot_outranks_an_earlier_quota_only_candidate() {
    let fixture = Fixture::new();
    let weak = fixture.0.join("Nx");
    let real = fixture.0.join("ChatGPTnx");
    let new = fixture.0.join("new");
    put(&weak, "_data/agent-quota.json", b"{}");
    let snapshot = br#"{"tokens":{"access_token":"fixture-token"}}"#;
    put(&real, "snapshots/nested/real.json", snapshot);
    let candidates = [weak, real].map(legacy_profile::Candidate::discovered);
    assert!(legacy_profile::import(&new, &candidates).unwrap());
    assert_eq!(
        credential::read_credential_bytes(&new.join("snapshots/nested/real.json")).unwrap(),
        snapshot
    );
    assert!(!new.join("_data/agent-quota.json").exists());
}

#[test]
fn cleans_only_generated_orphan_staging_names_even_when_target_is_initialized() {
    let fixture = Fixture::new();
    let root = fixture.0.join("new");
    let orphan = "_wip/legacy-import-00000000000000000000000000000001";
    put(&root, &format!("{orphan}/_data/state.json"), b"{}");
    put(&root, "_wip/legacy-import-user-notes/state.json", b"{}");
    put(&root, "_data/state.json", b"{}");
    assert!(!import(&root, &[]).unwrap());
    assert!(!root.join(orphan).exists());
    assert!(root
        .join("_wip/legacy-import-user-notes/state.json")
        .is_file());
    assert!(root.join("_data/state.json").is_file());
}

#[test]
fn does_not_import_a_multiply_linked_source_file() {
    let fixture = Fixture::new();
    let old = fixture.0.join("old");
    let new = fixture.0.join("new");
    put(&fixture.0, "unrelated.txt", b"unrelated@example.com\n");
    put(&old, "_data/state.json", b"{}");
    fs::hard_link(fixture.0.join("unrelated.txt"), old.join("accounts.txt")).unwrap();
    assert!(import(&new, &[old]).unwrap());
    assert!(!new.join("accounts.txt").exists());
    assert_eq!(
        fs::read(fixture.0.join("unrelated.txt")).unwrap(),
        b"unrelated@example.com\n"
    );
}

#[cfg(windows)]
#[test]
fn pending_does_not_publish_through_a_destination_junction() {
    let fixture = Fixture::new();
    let new = fixture.0.join("new");
    let outside = fixture.0.join("outside");
    put(&outside, "keep.json", b"outside");
    put(
        &new,
        "_wip/legacy-import-pending/_data/legacy-import.json",
        b"{}",
    );
    put(&new, "_wip/legacy-import-pending/_data/state.json", b"{}");
    junction(&new.join("_data"), &outside);
    assert!(import(&new, &[]).unwrap());
    assert!(!new.join("_wip/legacy-import-pending").exists());
    assert!(!outside.join("state.json").exists());
    assert_eq!(fs::read(outside.join("keep.json")).unwrap(), b"outside");
}

#[cfg(windows)]
#[test]
fn cleanup_unlinks_a_nested_junction_without_cleaning_its_target() {
    let fixture = Fixture::new();
    let root = fixture.0.join("new");
    let outside = fixture.0.join("outside");
    let orphan = root.join("_wip/legacy-import-00000000000000000000000000000002");
    put(&orphan, "accounts.txt", b"orphan@example.com\n");
    put(&outside, "keep.json", b"outside");
    junction(&orphan.join("junction"), &outside);
    assert!(!import(&root, &[]).unwrap());
    assert!(!orphan.exists());
    assert_eq!(fs::read(outside.join("keep.json")).unwrap(), b"outside");
}

#[test]
fn malformed_legacy_guard_fields_keep_continuation_fail_closed() {
    use nx_continuation::store::ContinuationStore;
    let fixture = Fixture::new();
    let malformed_block = fixture.0.join("bad-block");
    put(&malformed_block, "resume.json", br#"{"blocked":"false"}"#);
    assert!(ContinuationStore::open(&malformed_block, 1.0)
        .unwrap()
        .is_blocked());
    let malformed_attempt = fixture.0.join("bad-attempt");
    put(
        &malformed_attempt,
        "resume.json",
        br#"{"pending":[{"thread_id":"t1","turn_id":"x1","attempts":"0"}]}"#,
    );
    let store = ContinuationStore::open(&malformed_attempt, 1.0).unwrap();
    assert!(!store.is_blocked());
    assert!(store
        .legacy()
        .contains(&ContinuationStore::digest_turn("x1")));
    let no_turn = fixture.0.join("no-turn");
    put(
        &no_turn,
        "resume.json",
        br#"{"pending":[{"thread_id":"t1","attempts":null}]}"#,
    );
    assert!(ContinuationStore::open(&no_turn, 1.0).unwrap().is_blocked());
}

#[test]
fn imports_resume_history_as_inactive_and_retains_send_claims() {
    let fixture = Fixture::new();
    let old = fixture.0.join("old");
    let new = fixture.0.join("new");
    let raw = br#"{"sessions":[{"updated_at":42,"items":[{"thread_id":"t1","turn_id":"x1","state":"done"}]}],"pending":[{"thread_id":"t2","turn_id":"x2","state":"acting"}]}"#;
    put(&old, "_data/resume.json", raw);
    assert!(import(&new, &[old.clone()]).unwrap());
    let data = new.join("_data");
    let store = nx_continuation::store::ContinuationStore::open(&data, 45.0).unwrap();
    assert!(!store.is_blocked());
    assert_eq!(store.legacy().len(), 2);
    assert!(store
        .legacy()
        .contains(&nx_continuation::store::ContinuationStore::digest_turn(
            "x1"
        )));
    let history = Json::parse_bytes(&fs::read(data.join("continuation.json")).unwrap()).unwrap();
    assert_eq!(
        history
            .get("history")
            .and_then(Json::as_array)
            .unwrap()
            .len(),
        2
    );
    assert!(history
        .get("work")
        .and_then(Json::as_object)
        .unwrap()
        .is_empty());
    assert_eq!(fs::read(data.join("resume.legacy.json")).unwrap(), raw);
    assert_eq!(fs::read(old.join("_data/resume.json")).unwrap(), raw);
    assert_eq!(
        nx_continuation::store::ContinuationStore::open(&data, 49.0)
            .unwrap()
            .legacy(),
        store.legacy()
    );
}

#[test]
fn corrupt_snapshot_and_state_do_not_block_other_files() {
    let fixture = Fixture::new();
    let old = fixture.0.join("old");
    let new = fixture.0.join("new");
    put(&old, "accounts.txt", b"old@example.com\n");
    put(&old, "_data/state.json", b"{truncated");
    put(&old, "_data/vault.json", b"[]");
    put(&old, "_data/agent-quota.json", b"{broken");
    put(&old, "snapshots/broken.json", b"not json");
    put(&old, "_data/send_once.jsonl", b"{broken\n");
    assert!(import(&new, &[old.clone()]).unwrap());
    assert!(!new.join("snapshots/broken.json").exists());
    assert!(!new.join("_data/vault.json").exists());
    assert!(!new.join("_data/agent-quota.json").exists());
    assert_eq!(
        fs::read(new.join("_data/legacy-recovery/agent-quota.json")).unwrap(),
        b"{broken"
    );
    let state = settings::read_state(&new.join("_data/state.json")).unwrap();
    assert_eq!(
        settings::settings_from_state(&state).bool_at("task_continuation"),
        Some(false)
    );
    assert_eq!(
        fs::read(new.join("_data/legacy-recovery/state.json")).unwrap(),
        b"{truncated"
    );
    let marker =
        Json::parse_bytes(&fs::read(new.join("_data/legacy-import.json")).unwrap()).unwrap();
    assert_eq!(marker.int_at("skipped"), Some(4));
    let ledger = nx_continuation::store::ContinuationStore::open(&new.join("_data"), 1.0).unwrap();
    assert!(ledger.is_blocked());
    assert_eq!(
        fs::read(old.join("_data/send_once.jsonl")).unwrap(),
        b"{broken\n"
    );
    Service::open(&new, fixture.0.join("codex"), Ports::headless()).unwrap();
}

#[cfg(windows)]
#[test]
fn encrypted_vault_and_snapshot_stay_readable_and_legacy_plaintext_is_protected() {
    let fixture = Fixture::new();
    let old = fixture.0.join("old");
    let new = fixture.0.join("new");
    let secret = br#"{"tokens":{}}"#;
    put(&old, "snapshots/legacy.json", secret);
    let encrypted = credential::encode_credential_bytes(secret).unwrap();
    put(&old, "snapshots/recovery/protected.json", &encrypted);
    let vault = credential::encode_credential_bytes(
        br#"{"schema":"chatgptnx_vault","version":1,"accounts":[]}"#,
    )
    .unwrap();
    put(&old, "_data/vault.json", &vault);
    assert!(import(&new, &[old.clone()]).unwrap());
    assert_eq!(fs::read(new.join("_data/vault.json")).unwrap(), vault);
    assert_eq!(
        fs::read(new.join("snapshots/recovery/protected.json")).unwrap(),
        encrypted
    );
    assert_eq!(
        credential::read_credential_bytes(&new.join("snapshots/legacy.json")).unwrap(),
        secret
    );
    assert_ne!(fs::read(new.join("snapshots/legacy.json")).unwrap(), secret);
    assert_eq!(fs::read(old.join("snapshots/legacy.json")).unwrap(), secret);
}
