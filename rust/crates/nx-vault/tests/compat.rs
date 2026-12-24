use nx_vault::accounts::{
    append_account, current_account, read_accounts, safe_email, write_snapshot,
};
use nx_vault::atomic::{assert_safe_path, atomic_replace, atomic_replace_with};
use nx_vault::base64;
use nx_vault::credential::{
    account_identity_key, content_fingerprint, credential_facts, decode_credential_bytes,
    encode_credential_bytes, exclusive_store_lock, fingerprint, live_credential, parse_credential,
    read_credential_bytes, write_credential_bytes,
};
use nx_vault::json::Json;
use nx_vault::settings::{
    normalize_settings, normalize_state_document, read_state, valid_setting, write_state,
};
use nx_vault::sha256::digest_hex;
use nx_vault::vault::{decode_secret, looks_like_secret, normalize_secret, PutInput, Vault};
use nx_vault::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("nx-vault-{name}-{}-{counter}", std::process::id()));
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

fn fixture_auth(email: &str, workspace: &str, subject: &str, user_id: &str) -> Vec<u8> {
    let payload = Json::object([
        ("email", Json::from(email)),
        ("sub", Json::from(subject)),
        ("user_id", Json::from(user_id)),
    ]);
    let encoded = base64::encode_url_nopad(payload.to_compact().unwrap().as_bytes());
    let id_token = format!("fixture.{encoded}.unsigned");
    let document = Json::object([
        (
            "tokens",
            Json::object([
                ("id_token", Json::from(id_token)),
                ("account_id", Json::from(workspace)),
                ("refresh_token", Json::from("synthetic-private-fixture")),
            ]),
        ),
        ("last_refresh", Json::from("2026-01-01T00:00:00Z")),
    ]);
    let mut bytes = b"\xEF\xBB\xBF".to_vec();
    bytes.extend_from_slice(document.to_pretty().unwrap().as_bytes());
    bytes.extend_from_slice(b"\r\n");
    bytes
}

fn expected_key(subject: &str, workspace: &str) -> String {
    digest_hex(format!("{subject}|{workspace}").as_bytes())
}

#[test]
fn json_roundtrip_matches_python_and_serde_documents() {
    let text = r#"{"a":1,"b":-2.5,"c":"中文\t\"quoted\"","d":[true,false,null],"e":{"nested":[]}}"#;
    let value = Json::parse(text).unwrap();
    assert_eq!(value.int_at("a"), Some(1));
    assert_eq!(value.number_at("b"), Some(-2.5));
    assert_eq!(value.str_at("c"), Some("中文\t\"quoted\""));
    assert_eq!(value.get("d").unwrap().as_array().unwrap().len(), 3);
    let compact = value.to_compact().unwrap();
    assert_eq!(Json::parse(&compact).unwrap(), value);
    // UTF-8 BOM and CRLF from Python's state/auth writers parse cleanly.
    let mut raw = b"\xEF\xBB\xBF {\"x\": 1.0}\r\n".to_vec();
    assert_eq!(Json::parse_bytes(&raw).unwrap().number_at("x"), Some(1.0));
    raw.extend_from_slice(b" trailing");
    assert!(Json::parse_bytes(&raw).is_err());
    assert!(Json::parse("\"\\ud83d\\ude00\"").is_ok());
    assert!(Json::parse("\"\\ud800\"").is_err());
    assert!(Json::parse("01").is_err());
    // Duplicate keys resolve to the last value like Python dicts.
    assert_eq!(
        Json::parse("{\"k\":1,\"k\":2}").unwrap().int_at("k"),
        Some(2)
    );
}

#[test]
fn sha256_and_base64_known_vectors() {
    assert_eq!(
        digest_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        digest_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        digest_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    assert_eq!(base64::encode(b"foo"), "Zm9v");
    assert_eq!(base64::decode("Zm9v").unwrap(), b"foo");
    assert_eq!(base64::decode("Zg==").unwrap(), b"f");
    assert!(base64::decode("!!!").is_err());
    let url = base64::encode_url_nopad(b"\xfb\xff\xfe");
    assert!(!url.contains(['+', '/', '=']));
    assert_eq!(base64::decode_url(&url).unwrap(), b"\xfb\xff\xfe");
}

#[test]
fn auth_json_compatibility_reads_plaintext_without_mutating_it() {
    let temp = TempDir::new("auth");
    let raw = fixture_auth(
        "fixture@example.com",
        "synthetic-account",
        "subject-1",
        "user-1",
    );
    let auth = temp.path().join("auth.json");
    fs::write(&auth, &raw).unwrap();

    // Plain auth.json is accepted byte-for-byte, including its BOM.
    assert_eq!(decode_credential_bytes(&raw).unwrap(), raw);
    let facts = credential_facts(&auth).unwrap();
    assert_eq!(facts.digest, digest_hex(&raw));
    assert_eq!(facts.content, digest_hex(&raw));
    assert_eq!(facts.email.as_deref(), Some("fixture@example.com"));
    assert_eq!(facts.workspace.as_deref(), Some("synthetic-account"));
    assert_eq!(facts.subject.as_deref(), Some("subject-1"));
    assert_eq!(
        facts.account_key.as_deref(),
        Some(expected_key("subject-1", "synthetic-account").as_str())
    );
    assert_eq!(facts.mtime_ms(), facts.mtime_ns as i64 / 1_000_000);
    assert_eq!(fingerprint(&auth).unwrap(), digest_hex(&raw));
    assert_eq!(content_fingerprint(&auth).unwrap(), digest_hex(&raw));
    assert_eq!(
        account_identity_key(&auth, "fixture@example.com"),
        expected_key("subject-1", "synthetic-account")
    );
    assert!(live_credential(&facts, facts.account_key.as_deref().unwrap()).is_ok());
    assert_eq!(
        live_credential(&facts, &"0".repeat(64)),
        Err("account_changed")
    );

    // A missing subject or workspace fails closed instead of falling back to e-mail.
    let minimal = b"{\"tokens\":{\"account_id\":\"synthetic-account\"}}";
    fs::write(&auth, minimal).unwrap();
    let minimal_facts = credential_facts(&auth).unwrap();
    assert_eq!(
        live_credential(&minimal_facts, &"0".repeat(64)),
        Err("account_guard_unavailable")
    );
}

#[test]
fn dpapi_envelope_roundtrip_and_tamper_rejection() {
    let temp = TempDir::new("dpapi");
    let raw = fixture_auth("snapshot@example.com", "workspace-1", "subject-2", "user-2");
    let envelope = encode_credential_bytes(&raw).unwrap();
    assert!(String::from_utf8_lossy(&envelope).contains("chatgptnx_credential"));
    assert!(!String::from_utf8_lossy(&envelope).contains("synthetic-private-fixture"));
    assert_eq!(decode_credential_bytes(&envelope).unwrap(), raw);
    let document = Json::parse_bytes(&envelope).unwrap();
    assert_eq!(document.int_at("chatgptnx_credential"), Some(1));
    assert_eq!(document.str_at("protection"), Some("dpapi-current-user"));
    // Re-encryption uses fresh randomness.
    assert_ne!(encode_credential_bytes(&raw).unwrap(), envelope);

    let malformed = Json::parse_bytes(&envelope).unwrap();
    let mut malformed = malformed;
    malformed.set("data", Json::from("!!!"));
    let bad = malformed.to_bytes().unwrap();
    assert!(matches!(
        decode_credential_bytes(&bad),
        Err(Error::Credential(_))
    ));
    let unsupported = br#"{"chatgptnx_credential":2,"protection":"dpapi-current-user","data":""}"#;
    assert!(decode_credential_bytes(unsupported).is_err());

    let path = temp
        .path()
        .join("snapshots")
        .join("snapshot@example.com.json");
    write_credential_bytes(
        &path,
        &raw,
        Some((1_700_000_000_000_000_000, 1_700_000_000_000_000_000)),
    )
    .unwrap();
    let on_disk = fs::read(&path).unwrap();
    assert!(!String::from_utf8_lossy(&on_disk).contains("synthetic-private-fixture"));
    assert_eq!(read_credential_bytes(&path).unwrap(), raw);
    assert_eq!(fingerprint(&path).unwrap(), digest_hex(&on_disk));
    assert_ne!(fingerprint(&path).unwrap(), facts_digest_of(&raw));
    let metadata = fs::metadata(&path).unwrap();
    let modified = metadata
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    assert_eq!(modified, 1_700_000_000_000_000_000);
    // No temporary files remain.
    assert!(fs::read_dir(path.parent().unwrap())
        .unwrap()
        .all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
}

fn facts_digest_of(raw: &[u8]) -> String {
    parse_credential(raw).unwrap().digest
}

#[test]
fn atomic_replace_failure_preserves_original_and_cleans_temp() {
    let temp = TempDir::new("atomic");
    let path = temp.path().join("document.json");
    atomic_replace(&path, b"original", false).unwrap();
    let error = atomic_replace_with(&path, b"replacement", false, None, |_| {
        Err(Error::credential("synthetic verify failure"))
    });
    assert!(matches!(error, Err(Error::Credential(_))));
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    // A hard-linked credential path is rejected before any I/O.
    let linked = temp.path().join("linked.json");
    fs::hard_link(&path, &linked).unwrap();
    assert!(matches!(
        assert_safe_path(&linked),
        Err(Error::Credential(_))
    ));
    fs::remove_file(&linked).unwrap();
}

#[cfg(windows)]
fn dacl_is_protected(path: &Path) -> bool {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    const DACL_SECURITY_INFORMATION: u32 = 4;
    const SE_DACL_PROTECTED: u16 = 0x1000;

    #[link(name = "advapi32")]
    extern "system" {
        fn GetFileSecurityW(
            file: *const u16,
            info: u32,
            descriptor: *mut c_void,
            length: u32,
            needed: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorControl(
            descriptor: *mut c_void,
            control: *mut u16,
            revision: *mut u32,
        ) -> i32;
    }

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let mut needed = 0u32;
    // SAFETY: sizing probe with a null buffer and zero length.
    unsafe {
        GetFileSecurityW(
            wide.as_ptr(),
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    assert!(needed > 0);
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    // SAFETY: buffer is aligned and large enough for `needed` bytes.
    let ok = unsafe {
        GetFileSecurityW(
            wide.as_ptr(),
            DACL_SECURITY_INFORMATION,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    assert_ne!(ok, 0);
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: buffer holds a valid security descriptor from GetFileSecurityW.
    let ok = unsafe {
        GetSecurityDescriptorControl(buffer.as_mut_ptr().cast(), &mut control, &mut revision)
    };
    assert_ne!(ok, 0);
    control & SE_DACL_PROTECTED != 0
}

#[cfg(windows)]
fn deny_parent_write_dac(path: &Path) {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 4;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl: *const u16,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            descriptor: *mut c_void,
            present: *mut i32,
            dacl: *mut *mut c_void,
            defaulted: *mut i32,
        ) -> i32;
        fn SetNamedSecurityInfoW(
            name: *mut u16,
            object_type: u32,
            security_info: u32,
            owner: *mut c_void,
            group: *mut c_void,
            dacl: *mut c_void,
            sacl: *mut c_void,
        ) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    // Everyone may still create/write children (OICI FA is inherited), but
    // WRITE_DAC on the directory itself is denied for both the owner (OW) and
    // Everyone without inheritance.
    let sddl: Vec<u16> = "D:P(D;;0x00040000;;;OW)(D;;0x00040000;;;WD)(A;OICI;FA;;;WD)"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: sddl is NUL-terminated and descriptor is local storage.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(ok, 0);
    assert!(!descriptor.is_null());
    let mut present = 0i32;
    let mut defaulted = 0i32;
    let mut dacl = std::ptr::null_mut();
    // SAFETY: descriptor is valid until LocalFree; outputs are locals.
    let ok =
        unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) };
    assert_ne!(ok, 0);
    assert_ne!(present, 0);
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    // SAFETY: wide is NUL-terminated; descriptor owns the DACL passed in.
    let status = unsafe {
        SetNamedSecurityInfoW(
            wide.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null_mut(),
        )
    };
    // SAFETY: descriptor is owned by this function.
    unsafe {
        LocalFree(descriptor);
    }
    assert_eq!(status, 0, "failed to deny parent WRITE_DAC");
}

#[cfg(windows)]
#[test]
fn atomic_private_failures_leave_existing_acls_untouched() {
    let temp = TempDir::new("atomic-acl");
    let folder = temp.path().join("private");
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("document.json");
    fs::write(&path, b"original").unwrap();
    let original_folder = dacl_is_protected(&folder);
    let original_file = dacl_is_protected(&path);
    assert!(!original_folder);
    assert!(!original_file);

    // Verify failure after temp creation: bytes preserved, temp removed, and
    // neither the existing target nor its existing parent ACL is modified.
    let error = atomic_replace_with(&path, b"replacement", true, None, |_| {
        Err(Error::credential("synthetic verify failure"))
    });
    assert!(matches!(error, Err(Error::Credential(_))));
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(dacl_is_protected(&folder), original_folder);
    assert_eq!(dacl_is_protected(&path), original_file);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);

    // Replace failure: renaming a file over an existing directory fails after
    // temp creation and must not alter the directory or parent ACL.
    let target_dir = folder.join("target-dir");
    fs::create_dir_all(&target_dir).unwrap();
    let original_target_dir = dacl_is_protected(&target_dir);
    assert!(!original_target_dir);
    assert!(atomic_replace_with(&target_dir, b"data", true, None, |_| Ok(())).is_err());
    assert!(target_dir.is_dir());
    assert_eq!(dacl_is_protected(&target_dir), original_target_dir);
    assert_eq!(dacl_is_protected(&folder), original_folder);
    assert!(fs::read_dir(&folder).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .ends_with(".tmp")));

    // Successful private replacement hardens the file and existing parent.
    atomic_replace_with(&path, b"replacement", true, None, |_| Ok(())).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
    assert!(dacl_is_protected(&path));
    assert!(dacl_is_protected(&folder));
}

#[cfg(windows)]
#[test]
fn atomic_private_parent_acl_denial_after_commit_reports_committed() {
    let temp = TempDir::new("atomic-acl-committed");
    let folder = temp.path().join("private");
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("document.json");
    atomic_replace(&path, b"original", false).unwrap();
    deny_parent_write_dac(&folder);

    let error = atomic_replace_with(&path, b"replacement", true, None, |_| Ok(()))
        .expect_err("parent ACL tightening must fail after the replacement commits");
    assert!(matches!(error, Error::CommittedAcl(_)));
    assert!(error.is_committed());
    assert!(error.to_string().contains("Write committed"));
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
    assert!(fs::read_dir(&folder).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .ends_with(".tmp")));
}

#[test]
fn settings_schema_normalizes_and_drops_unknown_or_legacy_keys() {
    let raw = Json::parse(
        r#"{
          "appearance":"dark","window_material":"bogus","autostart":true,
          "auto_relay":"yes","task_continuation":false,"early_anchor":1,
          "resume_message":"  spaced  ","resume_source_thread_id":"not-a-uuid",
          "poll_minutes":0,"query_timeout":60,"query_workers":9,
          "auto_relay_excluded":["b@example.com","", "b@example.com","a@example.com"],
          "terminal_profiles":"pwsh","orca_relay":true,"unknown_key":1,
          "notify_low":true
        }"#,
    )
    .unwrap();
    let settings = normalize_settings(&raw);
    assert_eq!(settings.str_at("appearance"), Some("dark"));
    assert_eq!(settings.str_at("window_material"), Some("glass"));
    assert_eq!(settings.bool_at("autostart"), Some(true));
    assert_eq!(settings.bool_at("auto_relay"), Some(false));
    assert_eq!(settings.bool_at("task_continuation"), Some(false));
    assert_eq!(settings.bool_at("early_anchor"), Some(false));
    assert_eq!(settings.str_at("resume_message"), Some("继续"));
    assert_eq!(settings.int_at("poll_minutes"), Some(10));
    assert_eq!(settings.int_at("query_timeout"), Some(60));
    assert_eq!(settings.int_at("query_workers"), Some(2));
    assert_eq!(settings.str_at("resume_source_thread_id"), Some(""));
    assert_eq!(
        settings
            .get("auto_relay_excluded")
            .unwrap()
            .as_array()
            .unwrap(),
        &[Json::from("b@example.com"), Json::from("a@example.com")]
    );
    assert!(!settings.contains_key("orca_relay"));
    assert!(!settings.contains_key("unknown_key"));
    assert_eq!(settings.bool_at("notify_low"), Some(true));

    assert!(valid_setting(
        "resume_source_thread_id",
        &Json::from("12345678-1234-1234-1234-123456789abc")
    ));
    assert!(!valid_setting("resume_message", &Json::from(" bad")));
    assert!(!valid_setting("resume_message", &Json::from("")));
    assert!(!valid_setting("poll_minutes", &Json::Bool(true)));
    assert!(!valid_setting("query_timeout", &Json::Int(181)));
}

#[test]
fn state_json_read_write_roundtrip_keeps_nfs_and_normalizes_settings() {
    let temp = TempDir::new("state");
    let path = temp.path().join("_data").join("state.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let raw = Json::parse(
        r#"{"settings":{"task_continuation":"broken","resume_message":"继续"},"cache":{"accounts":[]},"unknown":"drop","relay_pick":"a@example.com"}"#,
    )
    .unwrap();
    fs::write(&path, raw.to_bytes().unwrap()).unwrap();
    let state = read_state(&path).unwrap();
    assert_eq!(
        state.get_path(&["settings", "task_continuation"]).unwrap(),
        &Json::Bool(false)
    );
    assert_eq!(state.str_at("relay_pick"), Some("a@example.com"));
    assert!(!state.contains_key("unknown"));
    write_state(&path, &state).unwrap();
    assert_eq!(read_state(&path).unwrap(), state);
    assert!(normalize_state_document(&Json::Null)
        .get("settings")
        .is_some());
}

#[test]
fn accounts_roster_preserves_comments_order_and_snapshot_identity() {
    let temp = TempDir::new("accounts");
    let order = temp.path().join("accounts.txt");
    fs::write(
        &order,
        "\u{feff}# custom comment\n\nfirst@example.com\n# another\nfirst@example.com\nSecond@Example.com\n",
    )
    .unwrap();
    let emails = read_accounts(&order).unwrap();
    assert_eq!(emails, vec!["first@example.com", "Second@Example.com"]);
    append_account(&order, "second@example.com").unwrap();
    let bytes = String::from_utf8(fs::read(&order).unwrap()).unwrap();
    assert!(bytes.contains("# custom comment"));
    assert_eq!(
        bytes.matches("econd@Example.com").count() + bytes.matches("econd@example.com").count(),
        1
    );
    assert!(safe_email("a b@example.com").is_err());
    assert!(safe_email("nope").is_err());

    let snapshots = temp.path().join("snapshots");
    let raw = fixture_auth("Second@Example.com", "workspace-2", "subject-3", "user-3");
    write_snapshot(&snapshots, "Second@Example.com", &raw).unwrap();
    let auth = temp.path().join("auth.json");
    fs::write(&auth, &raw).unwrap();
    assert_eq!(
        current_account(&snapshots, &auth, &emails).as_deref(),
        Some("Second@Example.com")
    );
    // Same person with a different workspace is not the same snapshot.
    let other = fixture_auth(
        "Second@Example.com",
        "other-workspace",
        "subject-3",
        "user-3",
    );
    fs::write(&auth, &other).unwrap();
    assert_eq!(current_account(&snapshots, &auth, &emails), None);
}

#[test]
fn vault_roundtrip_encrypts_secrets_and_refuses_plaintext_downgrade() {
    let temp = TempDir::new("vault");
    let path = temp.path().join("_data").join("vault.json");
    let key = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    let password = "Passw0rd-Letmein-42";
    let mut vault = Vault::open(&path).unwrap();
    assert!(vault.is_empty());
    vault
        .put(
            Some(" Me@Example.com "),
            PutInput {
                password: Some(password.to_owned()),
                secret: Some(key.to_owned()),
                ..PutInput::default()
            },
        )
        .unwrap();
    let reloaded = Vault::open(&path).unwrap();
    let entry = reloaded.get("me@example.com").unwrap();
    assert_eq!(entry.email, "Me@Example.com");
    assert_eq!(entry.password, password);
    assert_eq!(entry.secret, key);
    let disk = fs::read(&path).unwrap();
    assert!(!String::from_utf8_lossy(&disk).contains(password));
    assert!(!String::from_utf8_lossy(&disk).contains(key));
    assert!(String::from_utf8_lossy(&disk).contains("chatgptnx_credential"));

    let public = reloaded.public();
    let row = &public.as_array().unwrap()[0];
    assert_eq!(row.bool_at("has_password"), Some(true));
    assert_eq!(row.bool_at("has_secret"), Some(true));
    assert!(!row.contains_key("password"));
    assert!(!row.contains_key("secret"));

    let mut vault = Vault::open(&path).unwrap();
    vault
        .put(
            Some("a@b.com"),
            PutInput {
                password: Some(password.to_owned()),
                secret: Some(" gezd gnbv gy3t qojq gezd gnbv gy3t qojq ".to_owned()),
                ..PutInput::default()
            },
        )
        .unwrap();
    assert_eq!(vault.get("a@b.com").unwrap().secret, key);
    vault
        .put(
            Some("a@b.com"),
            PutInput {
                label: Some("主力号".to_owned()),
                ..PutInput::default()
            },
        )
        .unwrap();
    assert_eq!(vault.get("a@b.com").unwrap().password, password);
    assert_eq!(vault.get("a@b.com").unwrap().label, "主力号");
    vault.record_login("a@b.com", "phone").unwrap();
    assert_eq!(vault.get("a@b.com").unwrap().last_result, "phone");
    assert!(vault.get("a@b.com").unwrap().last_login_at > 0.0);
    vault.record_login("a@b.com", "unknown-result").unwrap();
    assert_eq!(vault.get("a@b.com").unwrap().last_result, "stopped");
    assert!(vault.forget("A@B.com").unwrap());
    assert!(!vault.forget("a@b.com").unwrap());

    assert!(normalize_secret("tooshort").is_err());
    assert!(looks_like_secret(key));
    let uri = format!("otpauth://totp/OpenAI?secret={key}&digits=6&period=30&algorithm=SHA1");
    assert_eq!(normalize_secret(&uri).unwrap(), key);
    assert!(normalize_secret(&format!("otpauth://totp/OpenAI?secret={key}&digits=8")).is_err());
    assert!(matches!(
        vault.put(Some("bad email"), PutInput::default()),
        Err(Error::Invalid(_))
    ));

    // A plaintext JSON roster on disk must never be adopted.
    let plain_path = temp.path().join("plain.json");
    fs::write(
        &plain_path,
        r#"{"schema":"chatgptnx_vault","version":1,"accounts":[{"email":"a@b.com"}]}"#,
    )
    .unwrap();
    assert!(Vault::open(&plain_path).is_err());
    // A protected document with a foreign schema is refused.
    let foreign = temp.path().join("foreign.json");
    write_credential_bytes(&foreign, br#"{"schema":"other"}"#, None).unwrap();
    assert!(Vault::open(&foreign).is_err());
}

#[test]
fn vault_base32_rejects_impossible_lengths() {
    for length in [17, 19, 22] {
        let secret = "A".repeat(length);
        assert!(normalize_secret(&secret).is_err(), "length {length}");
        assert!(decode_secret(&secret).is_err(), "length {length}");
    }
}

#[test]
fn vault_base32_requires_zero_padding_bits() {
    for (length, final_symbol) in [(16, 'B'), (18, 'E'), (20, 'Q'), (21, 'C'), (23, 'I')] {
        let prefix = "A".repeat(length - 1);
        let canonical = format!("{prefix}{final_symbol}");
        assert_eq!(normalize_secret(&canonical).unwrap(), canonical);
        let mut decoded = vec![0; length * 5 / 8];
        *decoded.last_mut().unwrap() = 1;
        assert_eq!(decode_secret(&canonical).unwrap(), decoded);
        if length != 16 {
            let noncanonical = format!("{prefix}B");
            assert!(normalize_secret(&noncanonical).is_err(), "length {length}");
            assert!(decode_secret(&noncanonical).is_err(), "length {length}");
        }
    }
}

#[test]
fn credential_store_lock_is_exclusive_within_process() {
    let temp = TempDir::new("lock");
    let snapshots = temp.path().join("snapshots");
    let first = exclusive_store_lock(&snapshots).unwrap();
    // The same share-none handle cannot be opened twice.
    assert!(exclusive_store_lock(&snapshots).is_err());
    drop(first);
    assert!(exclusive_store_lock(&snapshots).is_ok());
}
