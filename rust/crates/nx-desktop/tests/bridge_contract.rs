use nx_desktop::assets::{self, PRODUCT_VERSION};
use nx_desktop::bridge::{
    self, ArgumentError, Bridge, ParamDefault, BRIDGE_ADAPTER_MARKER, MAX_REQUEST_BYTES, METHODS,
};
use nx_desktop::ports::{
    FakeClock, FakeFiles, FakeHttp, FakeOrcaRead, FakeProcess, FakeUi, Ports, UiCall,
};
use nx_desktop::service::{
    CancelOutcome, FocusGuard, Service, StaleResult, IMPLEMENTED_METHODS, MAX_TRACKED_OPERATIONS,
    OPERATION_TTL_MS,
};
use nx_vault::json::Json;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const SPEC_METHODS: [&str; 88] = [
    "get_data",
    "get_diagnostics",
    "retry_query",
    "dismiss_error",
    "get_resume_details",
    "clear_resume_history",
    "mark_resume_seen",
    "retry_resume_task",
    "open_resume_task",
    "refresh",
    "refresh_one",
    "switch",
    "relay",
    "remove",
    "add_start",
    "adopt_current",
    "choose_program_folder",
    "keep_current_location",
    "install_location",
    "add_cancel",
    "add_finish",
    "reauth_start",
    "reauth_cancel",
    "reauth_finish",
    "vault_secret",
    "vault_import",
    "vault_forget",
    "vault_save",
    "vault_fill_preview",
    "vault_fill_apply",
    "vault_open_exchange",
    "authenticator_preview",
    "authenticator_commit",
    "authenticator_cancel",
    "authenticator_choose",
    "mfa_preview",
    "mfa_choose",
    "mfa_clipboard",
    "mfa_commit",
    "mfa_cancel",
    "read_account_clipboard",
    "copy_text",
    "check_update",
    "open_github",
    "download_update",
    "cancel_update_download",
    "install_update",
    "backup_info",
    "backup_choose",
    "backup_unlock",
    "backup_clear",
    "backup_import",
    "credential_import_choose",
    "credential_import_save",
    "credential_import_clear",
    "account_export_credential",
    "account_copy_login",
    "account_save_login",
    "account_import_login",
    "account_import_credential",
    "backup_export",
    "uninstall_app",
    "set_account_hotkey",
    "set_relay_pick",
    "cancel_relay_pick",
    "consume_reset",
    "set_auto_relay_account",
    "set_early_anchor_account",
    "set_preferences",
    "remote_connection",
    "launch_chatgpt",
    "chatgpt_status",
    "update_account_meta",
    "set_account_meta",
    "get_usage",
    "read_usage",
    "get_archives",
    "restore",
    "get_usage_all",
    "read_usage_all",
    "read_agent_usage",
    "refresh_usage_scope",
    "get_subscription",
    "resize_panel",
    "native_appearance",
    "set_panel_focus_guard",
    "hide",
    "quit",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn src_ui() -> PathBuf {
    repo_root().join("src/ui")
}

fn parse(text: &str) -> Json {
    Json::parse(text).expect("valid JSON")
}

fn request(method: &str, args: Vec<Json>) -> Json {
    Json::object([
        ("id", Json::from("req-1")),
        ("method", Json::from(method)),
        ("args", Json::Array(args)),
    ])
}

fn call(bridge: &mut Bridge, method: &str, args: Vec<Json>) -> Json {
    let generation = bridge.navigation_generation();
    bridge.dispatch_value(generation, &request(method, args))
}

fn call_result(bridge: &mut Bridge, method: &str, args: Vec<Json>) -> Json {
    let response = call(bridge, method, args);
    response
        .get("result")
        .cloned()
        .unwrap_or_else(|| panic!("expected result for {method}, got {response:?}"))
}

fn error_code(response: &Json) -> &str {
    response
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Json::as_str)
        .unwrap_or_else(|| panic!("expected error code, got {response:?}"))
}

fn ui_service(ui: &FakeUi) -> Service {
    Service::with_ports(Ports {
        clock: Box::new(FakeClock::new(1_700_000_000)),
        files: Box::new(FakeFiles::new()),
        process: Box::new(FakeProcess::new(false)),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(ui.clone()),
    })
}

fn assert_no_secret_fields_anywhere(value: &Json, path: &str) {
    const FORBIDDEN: &[&str] = &[
        "password",
        "secret",
        "token",
        "material",
        "exchange_code",
        "exchange_url",
        "recovery_codes",
        "access_token",
        "refresh_token",
        "id_token",
        "api_key",
        "authorization",
    ];
    match value {
        Json::Object(entries) => {
            for (key, child) in entries {
                assert!(
                    !FORBIDDEN.contains(&key.as_str()),
                    "secret key {path}.{key} leaked"
                );
                assert_no_secret_fields_anywhere(child, &format!("{path}.{key}"));
            }
        }
        Json::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                assert_no_secret_fields_anywhere(child, &format!("{path}[{index}]"));
            }
        }
        Json::Str(text) => {
            assert_ne!(text, "must-not-leak", "secret value leaked at {path}");
        }
        _ => {}
    }
}

fn collect_files(directory: &Path, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("read src/ui") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            collect_files(&path, output);
        } else if matches!(
            path.extension().and_then(|value| value.to_str()),
            Some("js" | "html")
        ) {
            output.push(path);
        }
    }
}

fn pywebview_api_calls(text: &str) -> Vec<String> {
    let mut calls = Vec::new();
    let mut rest = text;
    while let Some(index) = rest.find("pywebview") {
        let after = &rest[index + "pywebview".len()..];
        rest = after;
        let trimmed = after.trim_start_matches(|character: char| {
            character == '?' || character == '.' || character.is_whitespace()
        });
        let Some(after_api) = trimmed.strip_prefix("api") else {
            continue;
        };
        let after_api = after_api.trim_start_matches(|character: char| {
            character == '?' || character == '.' || character.is_whitespace()
        });
        let identifier: String = after_api
            .chars()
            .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
            .collect();
        if !identifier.is_empty() && identifier != "api" {
            calls.push(identifier);
        }
    }
    calls
}

fn literal_calls_in(text: &str, marker: &str, output: &mut HashSet<String>) {
    let mut rest = text;
    while let Some(index) = rest.find(marker) {
        let after = &rest[index + marker.len()..];
        rest = after;
        let identifier: String = after
            .chars()
            .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
            .collect();
        if !identifier.is_empty()
            && identifier
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_lowercase())
        {
            output.insert(identifier);
        }
    }
}

fn parse_python_tuple(source: &str, name: &str) -> Vec<String> {
    let needle = format!("{name} = (");
    let start = source.find(&needle).expect("tuple") + needle.len();
    let end = source[start..].find(')').expect("tuple end") + start;
    let body = &source[start..end];
    let mut values = Vec::new();
    let mut chars = body.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\'' || character == '"' {
            let quote = character;
            let mut value = String::new();
            loop {
                match chars.next() {
                    Some(next) if next == quote => break,
                    Some(next) => value.push(next),
                    None => panic!("unterminated tuple string"),
                }
            }
            values.push(value);
        }
    }
    values
}

fn parse_string_constant(source: &str, name: &str) -> String {
    let needle = format!("{name} =");
    let start = source.find(&needle).expect("constant") + needle.len();
    let rest = source[start..].trim_start();
    let mut chars = rest.chars();
    let quote = chars.next().expect("quote");
    assert!(quote == '\'' || quote == '"');
    let mut value = String::new();
    for character in chars {
        if character == quote {
            return value;
        }
        value.push(character);
    }
    panic!("unterminated constant");
}

#[test]
fn registers_exactly_the_88_spec_methods_and_matches_ui_calls() {
    assert_eq!(SPEC_METHODS.len(), 88);
    assert_eq!(METHODS.len(), 88);
    let spec: HashSet<&str> = SPEC_METHODS.into_iter().collect();
    let contract: HashSet<&str> = METHODS.iter().map(|method| method.name).collect();
    assert_eq!(contract.len(), 88, "duplicate method names in contract");
    assert_eq!(contract, spec);
    for name in SPEC_METHODS {
        let spec_entry = bridge::method_spec(name).unwrap_or_else(|| panic!("missing {name}"));
        assert_eq!(spec_entry.name, name);
    }
    assert_eq!(IMPLEMENTED_METHODS.len(), 30);
    for name in IMPLEMENTED_METHODS {
        assert!(bridge::is_known_method(name));
    }

    let mut files = Vec::new();
    collect_files(&src_ui(), &mut files);
    let mut direct_calls = Vec::new();
    for path in &files {
        let text = fs::read_to_string(path).expect("read UI file");
        direct_calls.extend(pywebview_api_calls(&text));
    }
    assert!(
        direct_calls.iter().any(|name| name == "native_appearance"),
        "expected the desktop UI direct bridge call to be discovered"
    );
    for name in &direct_calls {
        assert!(
            contract.contains(name.as_str()),
            "window.pywebview.api.{name} is not registered in the 88-method contract"
        );
    }

    let mut bridge_call_literals: HashSet<String> = HashSet::new();
    for path in &files {
        let relative = path.strip_prefix(src_ui()).expect("relative path");
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        if relative_text.starts_with("remote-mobile/")
            || relative_text.starts_with("vendor/")
            || matches!(
                relative_text.as_str(),
                "demo.js" | "data-preview.js" | "preview.js"
            )
        {
            continue;
        }
        let text = fs::read_to_string(path).expect("read UI file");
        literal_calls_in(&text, "api('", &mut bridge_call_literals);
        literal_calls_in(&text, "api(\"", &mut bridge_call_literals);
        literal_calls_in(&text, "method:'", &mut bridge_call_literals);
        literal_calls_in(&text, "method:\"", &mut bridge_call_literals);
        if relative_text == "app.js" {
            literal_calls_in(&text, "action('", &mut bridge_call_literals);
            literal_calls_in(&text, "action(\"", &mut bridge_call_literals);
        }
    }
    for name in &bridge_call_literals {
        assert!(
            contract.contains(name.as_str()),
            "desktop UI bridge call api('{name}') is not registered"
        );
    }
    for name in [
        "get_data",
        "get_diagnostics",
        "get_resume_details",
        "chatgpt_status",
        "resize_panel",
        "native_appearance",
        "set_panel_focus_guard",
        "hide",
        "quit",
    ] {
        assert!(contract.contains(name));
    }
}

#[test]
fn unknown_reflection_and_malformed_envelopes_are_rejected() {
    let mut bridge = Bridge::new(Service::new());
    let generation = bridge.navigation_generation();

    let unknown = call(&mut bridge, "not_a_method", vec![]);
    assert_eq!(error_code(&unknown), "unknown_method");
    assert_eq!(unknown.get("id").and_then(Json::as_str), Some("req-1"));
    assert!(unknown.get("result").is_none());

    for name in [
        "__proto__",
        "constructor",
        "prototype",
        "_internal",
        "get_data.toString",
        "service::_state",
        "get_data/../../x",
    ] {
        let response = call(&mut bridge, name, vec![]);
        assert_eq!(error_code(&response), "reflection_rejected", "{name}");
    }

    for malformed in [
        r#"{"id":"1","method":"get_data"}"#,
        r#"{"id":"1","method":"get_data","args":{}}"#,
        r#"{"id":"1","method":"get_data","args":[],"extra":true}"#,
        r#"{"id":null,"method":"get_data","args":[]}"#,
        r#"{"id":"1","method":7,"args":[]}"#,
        r#"[]"#,
        r#"not json"#,
    ] {
        let response = parse(&bridge.dispatch(generation, malformed));
        assert!(
            response.get("error").is_some(),
            "expected envelope error for {malformed}"
        );
    }
    let invalid_json = parse(&bridge.dispatch(generation, "not json"));
    assert_eq!(error_code(&invalid_json), "invalid_json");

    // Business failure stays inside result; the protocol envelope remains ok.
    let unavailable = call(&mut bridge, "refresh", vec![]);
    assert!(unavailable.get("error").is_none());
    let business = unavailable.get("result").expect("result");
    assert_eq!(business.get("ok").and_then(Json::as_bool), Some(false));
    assert_eq!(
        business.get("error").and_then(Json::as_str),
        Some("unavailable_in_stage")
    );
    assert_eq!(
        business.get("method").and_then(Json::as_str),
        Some("refresh")
    );
}

#[test]
fn argument_counts_types_and_null_defaults_are_enforced() {
    let mut bridge = Bridge::new(Service::new());

    // Optional nullable argument accepts omitted and explicit null.
    for args in [vec![], vec![Json::Null]] {
        let response = call(&mut bridge, "relay", args);
        assert_eq!(
            response
                .get("result")
                .and_then(|result| result.get("error"))
                .and_then(Json::as_str),
            Some("unavailable_in_stage")
        );
    }
    assert_eq!(
        error_code(&call(&mut bridge, "relay", vec![Json::Int(1)])),
        "invalid_argument_type"
    );
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "relay",
            vec![Json::from("a"), Json::from("b")]
        )),
        "invalid_argument_count"
    );

    // Omitted non-null default resolves; explicit null is a type error.
    let ok = call_result(&mut bridge, "native_appearance", vec![Json::from("dark")]);
    assert_eq!(ok.get("ok").and_then(Json::as_bool), Some(true));
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "native_appearance",
            vec![Json::from("dark"), Json::Null]
        )),
        "invalid_argument_type"
    );
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "native_appearance",
            vec![Json::from("dark"), Json::from("glass"), Json::from("extra")]
        )),
        "invalid_argument_count"
    );
    assert_eq!(
        error_code(&call(&mut bridge, "native_appearance", vec![Json::Null])),
        "invalid_argument_type"
    );
    assert_eq!(
        error_code(&call(&mut bridge, "get_data", vec![Json::Null])),
        "invalid_argument_type"
    );
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "get_data",
            vec![Json::Bool(true), Json::Bool(false)]
        )),
        "invalid_argument_count"
    );

    // Nullable token accepts null; numeric token is rejected.
    assert!(call(&mut bridge, "authenticator_cancel", vec![])
        .get("result")
        .is_some());
    assert!(call(&mut bridge, "authenticator_cancel", vec![Json::Null])
        .get("result")
        .is_some());
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "authenticator_cancel",
            vec![Json::Int(1)]
        )),
        "invalid_argument_type"
    );

    // Payload is required to be an object, or nullable for remote_connection.
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "vault_secret",
            vec![Json::Array(Vec::new())]
        )),
        "invalid_argument_type"
    );
    assert!(
        call(&mut bridge, "vault_secret", vec![Json::Object(Vec::new())])
            .get("result")
            .is_some()
    );
    assert!(call(&mut bridge, "remote_connection", vec![])
        .get("result")
        .is_some());
    assert!(call(
        &mut bridge,
        "remote_connection",
        vec![Json::from("status"), Json::Null]
    )
    .get("result")
    .is_some());
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "remote_connection",
            vec![Json::from("status"), Json::from("bad")]
        )),
        "invalid_argument_type"
    );
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "backup_export",
            vec![Json::Object(Vec::new())]
        )),
        "invalid_argument_count"
    );
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "backup_export",
            vec![Json::Object(Vec::new()), Json::Int(1)]
        )),
        "invalid_argument_type"
    );

    // Direct contract helper proves default vs explicit null semantics.
    let native = bridge::method_spec("native_appearance").expect("native_appearance");
    assert_eq!(
        bridge::resolve_arguments(native, &[Json::from("dark")]).unwrap(),
        vec![Json::from("dark"), Json::from("glass")]
    );
    assert_eq!(
        bridge::resolve_arguments(native, &[Json::from("dark"), Json::Null]),
        Err(ArgumentError::WrongType {
            index: 1,
            name: "material"
        })
    );
    let relay = bridge::method_spec("relay").expect("relay");
    assert_eq!(
        bridge::resolve_arguments(relay, &[]).unwrap(),
        vec![Json::Null]
    );
    assert_eq!(
        bridge::resolve_arguments(relay, &[Json::Null]).unwrap(),
        vec![Json::Null]
    );
    let remote = bridge::method_spec("remote_connection").expect("remote_connection");
    assert_eq!(
        bridge::resolve_arguments(remote, &[]).unwrap(),
        vec![Json::from("status"), Json::Null]
    );
    assert_eq!(
        native
            .params
            .iter()
            .map(|param| param.default)
            .collect::<Vec<_>>(),
        vec![ParamDefault::Required, ParamDefault::Str("glass")]
    );
}

#[test]
fn oversized_and_invalid_requests_are_rejected() {
    let mut bridge = Bridge::new(Service::new());
    let generation = bridge.navigation_generation();
    let huge = Json::object([
        ("id", Json::from("big")),
        ("method", Json::from("set_preferences")),
        (
            "args",
            Json::Array(vec![Json::object([(
                "resume_message",
                Json::from("x".repeat(MAX_REQUEST_BYTES)),
            )])]),
        ),
    ])
    .to_compact()
    .expect("encode huge request");
    assert!(huge.len() > MAX_REQUEST_BYTES);
    let response = parse(
        std::str::from_utf8(&bridge.dispatch_bytes(generation, huge.as_bytes())).expect("utf8"),
    );
    assert_eq!(error_code(&response), "request_too_large");
    assert_eq!(
        response.get("id").and_then(Json::as_str),
        Some("big"),
        "oversized request must echo a valid scalar id to settle the JS Promise"
    );
    let via_string = parse(&bridge.dispatch(generation, &huge));
    assert_eq!(error_code(&via_string), "request_too_large");
    assert_eq!(via_string.get("id").and_then(Json::as_str), Some("big"));

    let numeric_id_huge = format!(
        "{{\"id\":99,\"method\":\"set_preferences\",\"args\":[{{\"resume_message\":\"{}\"}}]}}",
        "x".repeat(MAX_REQUEST_BYTES)
    );
    let numeric_response = parse(
        std::str::from_utf8(&bridge.dispatch_bytes(generation, numeric_id_huge.as_bytes()))
            .expect("utf8"),
    );
    assert_eq!(error_code(&numeric_response), "request_too_large");
    assert_eq!(numeric_response.get("id").and_then(Json::as_i64), Some(99));

    let unsafe_id_huge = format!(
        "{{\"id\":{{\"nested\":1}},\"method\":\"set_preferences\",\"args\":[{{\"resume_message\":\"{}\"}}]}}",
        "x".repeat(MAX_REQUEST_BYTES)
    );
    let unsafe_response = parse(
        std::str::from_utf8(&bridge.dispatch_bytes(generation, unsafe_id_huge.as_bytes()))
            .expect("utf8"),
    );
    assert_eq!(error_code(&unsafe_response), "request_too_large");
    assert!(unsafe_response.get("id").is_some_and(Json::is_null));

    let invalid_json_huge = format!(
        "{{\"id\":\"broken-1\",\"method\":\"get_data\",\"args\":[{{}}{}",
        "x".repeat(MAX_REQUEST_BYTES)
    );
    let invalid_response = parse(
        std::str::from_utf8(&bridge.dispatch_bytes(generation, invalid_json_huge.as_bytes()))
            .expect("utf8"),
    );
    assert_eq!(error_code(&invalid_response), "request_too_large");
    assert_eq!(
        invalid_response.get("id").and_then(Json::as_str),
        Some("broken-1")
    );

    let invalid_utf8 = bridge.dispatch_bytes(generation, &[0xff, 0xfe]);
    let response = parse(std::str::from_utf8(&invalid_utf8).expect("utf8"));
    assert_eq!(error_code(&response), "invalid_utf8");

    let malformed = parse(&bridge.dispatch(generation, "{\"id\":\"bad-json\","));
    assert_eq!(error_code(&malformed), "invalid_json");
    assert_eq!(malformed.get("id").and_then(Json::as_str), Some("bad-json"));

    let decoy_before_top_level = format!(
        "{{\"method\":\"set_preferences\",\"args\":[{{\"id\":\"decoy-id\",\"resume_message\":\"{}\"}}],\"id\":\"real-top-level\"}}",
        "x".repeat(MAX_REQUEST_BYTES)
    );
    let decoy_response = parse(
        std::str::from_utf8(&bridge.dispatch_bytes(generation, decoy_before_top_level.as_bytes()))
            .expect("utf8"),
    );
    assert_eq!(error_code(&decoy_response), "request_too_large");
    assert_eq!(
        decoy_response.get("id").and_then(Json::as_str),
        Some("real-top-level"),
        "nested args id must not be mistaken for the top-level id"
    );

    let nested_only = format!(
        "{{\"method\":\"set_preferences\",\"args\":[{{\"id\":\"decoy-only\",\"resume_message\":\"{}\"}}]}}",
        "x".repeat(MAX_REQUEST_BYTES)
    );
    let nested_response = parse(
        std::str::from_utf8(&bridge.dispatch_bytes(generation, nested_only.as_bytes()))
            .expect("utf8"),
    );
    assert_eq!(error_code(&nested_response), "request_too_large");
    assert!(
        nested_response.get("id").is_some_and(Json::is_null),
        "missing top-level id must return null, not a nested decoy"
    );

    for malformed_delimiter in [
        format!(
            "{{\"method\":\"set_preferences\",\"args\":[{{\"pad\":\"{}\"}},}},\"id\":\"decoy-after-mismatch\"]}}",
            "x".repeat(MAX_REQUEST_BYTES)
        ),
        format!(
            "{{\"method\":\"set_preferences\",\"args\":[{{\"pad\":\"{}\"]}},\"id\":\"decoy-after-mismatch-2\"}}",
            "x".repeat(MAX_REQUEST_BYTES)
        ),
    ] {
        let malformed_response = parse(
            std::str::from_utf8(&bridge.dispatch_bytes(
                generation,
                malformed_delimiter.as_bytes(),
            ))
            .expect("utf8"),
        );
        assert_eq!(error_code(&malformed_response), "request_too_large");
        assert!(
            malformed_response.get("id").is_some_and(Json::is_null),
            "mismatched delimiter must abort id scanning instead of accepting nested decoy"
        );
    }
}

#[test]
fn stale_navigation_generations_are_rejected() {
    let mut bridge = Bridge::new(Service::new());
    let first = bridge.navigation_generation();
    let ok = parse(&bridge.dispatch(first, r#"{"id":"1","method":"get_data","args":[]}"#));
    assert!(ok.get("result").is_some());

    let second = bridge.begin_navigation();
    assert_ne!(first, second);
    let stale = parse(&bridge.dispatch(first, r#"{"id":"2","method":"get_data","args":[]}"#));
    assert_eq!(error_code(&stale), "stale_navigation");
    assert_eq!(stale.get("id").and_then(Json::as_str), Some("2"));

    let current = parse(&bridge.dispatch(second, r#"{"id":"3","method":"get_data","args":[]}"#));
    assert!(current.get("result").is_some());
}

#[test]
fn window_commands_validate_enums_and_focus_guard_is_monotonic() {
    let ui = FakeUi::new();
    let mut bridge = Bridge::new(ui_service(&ui));

    assert_eq!(
        call_result(&mut bridge, "resize_panel", vec![])
            .get("ok")
            .and_then(Json::as_bool),
        Some(true)
    );
    assert_eq!(bridge.service().view(), "home");
    assert_eq!(
        call_result(&mut bridge, "resize_panel", vec![Json::from("workspace")])
            .get("ok")
            .and_then(Json::as_bool),
        Some(true)
    );
    assert_eq!(bridge.service().view(), "workspace");
    let invalid_view = call(&mut bridge, "resize_panel", vec![Json::from("detail")]);
    assert_eq!(error_code(&invalid_view), "invalid_view");
    assert!(invalid_view.get("result").is_none());
    assert_eq!(bridge.service().view(), "workspace");

    let dark = call_result(&mut bridge, "native_appearance", vec![Json::from("dark")]);
    assert_eq!(dark.get("ok").and_then(Json::as_bool), Some(true));
    assert_eq!(bridge.service().appearance(), ("dark", "glass"));
    let invalid_appearance = call(&mut bridge, "native_appearance", vec![Json::from("blue")]);
    assert_eq!(error_code(&invalid_appearance), "invalid_appearance");
    assert!(invalid_appearance.get("result").is_none());
    let invalid_material = call(
        &mut bridge,
        "native_appearance",
        vec![Json::from("light"), Json::from("matte")],
    );
    assert_eq!(error_code(&invalid_material), "invalid_material");
    assert!(invalid_material.get("result").is_none());
    assert_eq!(bridge.service().appearance(), ("dark", "glass"));

    let calls_before = ui.calls().len();
    let applied = call_result(
        &mut bridge,
        "set_panel_focus_guard",
        vec![
            Json::Bool(true),
            Json::Bool(false),
            Json::Int(2),
            Json::Bool(true),
        ],
    );
    assert_eq!(applied.get("applied").and_then(Json::as_bool), Some(true));
    assert_eq!(
        bridge.service().focus_guard(),
        FocusGuard {
            add_account_open: true,
            credentials_expanded: false,
            remote_open: true,
            revision: 2,
        }
    );
    assert_eq!(ui.calls().len(), calls_before + 1);

    let stale = call_result(
        &mut bridge,
        "set_panel_focus_guard",
        vec![
            Json::Bool(false),
            Json::Bool(true),
            Json::Int(1),
            Json::Bool(false),
        ],
    );
    assert_eq!(stale.get("ok").and_then(Json::as_bool), Some(true));
    assert_eq!(stale.get("applied").and_then(Json::as_bool), Some(false));
    assert_eq!(bridge.service().focus_guard().revision, 2);
    assert!(bridge.service().focus_guard().add_account_open);
    assert!(!bridge.service().focus_guard().credentials_expanded);
    assert_eq!(ui.calls().len(), calls_before + 1);

    let equal = call_result(
        &mut bridge,
        "set_panel_focus_guard",
        vec![Json::Bool(false), Json::Bool(true), Json::Int(2)],
    );
    assert_eq!(equal.get("applied").and_then(Json::as_bool), Some(false));
    assert_eq!(bridge.service().focus_guard().revision, 2);

    let newer = call_result(
        &mut bridge,
        "set_panel_focus_guard",
        vec![Json::Bool(false), Json::Bool(true), Json::Int(3)],
    );
    assert_eq!(newer.get("applied").and_then(Json::as_bool), Some(true));
    assert_eq!(
        bridge.service().focus_guard(),
        FocusGuard {
            add_account_open: false,
            credentials_expanded: true,
            remote_open: false,
            revision: 3,
        }
    );
    assert!(matches!(
        ui.calls().last(),
        Some(UiCall::SetPanelFocusGuard {
            add_account_open: false,
            credentials_expanded: true,
            revision: 3,
            remote_open: false
        })
    ));

    assert_eq!(
        error_code(&call(
            &mut bridge,
            "set_panel_focus_guard",
            vec![Json::Bool(true), Json::Bool(false), Json::Float(4.0)]
        )),
        "invalid_argument_type"
    );
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "set_panel_focus_guard",
            vec![Json::Bool(true), Json::Bool(false)]
        )),
        "invalid_argument_count"
    );
    assert!(matches!(
        ui.calls().last(),
        Some(UiCall::SetPanelFocusGuard { .. })
    ));

    let hidden = call_result(&mut bridge, "hide", vec![Json::from("blur")]);
    assert_eq!(hidden.get("ok").and_then(Json::as_bool), Some(true));
    assert_eq!(bridge.service().hidden_reason(), Some("blur"));
    let quit = call_result(&mut bridge, "quit", vec![]);
    assert_eq!(quit.get("ok").and_then(Json::as_bool), Some(true));
    assert!(bridge.service().is_quitting());
}

#[test]
fn async_operation_id_separates_acceptance_from_final_result_and_drops_stale() {
    let mut service = Service::new();
    let accepted = service.begin_operation("refresh", Some("manual"));
    assert_eq!(accepted.get("ok").and_then(Json::as_bool), Some(true));
    assert_eq!(accepted.get("accepted").and_then(Json::as_bool), Some(true));
    assert_eq!(
        accepted.get("source").and_then(Json::as_str),
        Some("manual")
    );
    assert!(accepted.get("result").is_none());
    let operation_id = accepted
        .get("operation_id")
        .and_then(Json::as_str)
        .expect("operation_id")
        .to_owned();
    assert_eq!(operation_id.len(), 32);
    assert_eq!(service.last_operation_id(), Some(operation_id.as_str()));
    assert_eq!(service.active_operations(), 1);

    let revision = service.revision();
    let final_result = Json::object([
        ("ok", Json::Bool(true)),
        ("kind", Json::from("refresh")),
        ("completed", Json::Bool(true)),
    ]);
    let delivered = service
        .complete_operation(&operation_id, revision, final_result.clone())
        .expect("current result accepted");
    assert_eq!(delivered, final_result);
    assert_eq!(service.active_operations(), 0);
    assert_eq!(
        service.complete_operation(&operation_id, revision, final_result.clone()),
        Err(StaleResult::AlreadyCompleted)
    );

    // A wrong revision rejects and cleans up the active record.
    let second = service.begin_operation("switch", None);
    let second_id = second
        .get("operation_id")
        .and_then(Json::as_str)
        .expect("id")
        .to_owned();
    let start_revision = service.revision();
    let stale_revision = start_revision.saturating_sub(1);
    let second_token = service.operation_token(&second_id).expect("token");
    assert_eq!(
        service.complete_operation(&second_id, stale_revision, final_result.clone()),
        Err(StaleResult::StaleRevision {
            expected: start_revision,
            got: stale_revision,
        })
    );
    assert!(second_token.is_cancelled());
    assert_eq!(service.active_operations(), 0);
    assert_eq!(
        service.complete_operation(&second_id, start_revision, final_result.clone()),
        Err(StaleResult::Cancelled)
    );
    assert_eq!(
        service.cancel_operation(&second_id),
        CancelOutcome::AlreadyCancelled
    );
    assert_eq!(service.cancel_operation("missing"), CancelOutcome::NotFound);

    // A new operation supersedes and cancels the previous active one.
    let third = service.begin_operation("refresh", Some("manual"));
    let third_id = third
        .get("operation_id")
        .and_then(Json::as_str)
        .expect("id")
        .to_owned();
    let third_token = service.operation_token(&third_id).expect("token");
    let fourth = service.begin_operation("switch", None);
    let fourth_id = fourth
        .get("operation_id")
        .and_then(Json::as_str)
        .expect("id")
        .to_owned();
    assert!(third_token.is_cancelled());
    assert_eq!(service.active_operations(), 1);
    assert_eq!(
        service.complete_operation(&third_id, service.revision(), final_result.clone()),
        Err(StaleResult::Cancelled)
    );

    // A state mutation supersedes an active operation instead of leaving it
    // Active forever.
    let fourth_token = service.operation_token(&fourth_id).expect("token");
    let resized = service
        .dispatch("resize_panel", &[Json::from("workspace")])
        .expect("resize");
    assert_eq!(resized.get("ok").and_then(Json::as_bool), Some(true));
    assert!(fourth_token.is_cancelled());
    assert_eq!(service.active_operations(), 0);
    assert_eq!(
        service.complete_operation(&fourth_id, service.revision(), final_result.clone()),
        Err(StaleResult::Cancelled)
    );

    // A token cancelled from a cloned worker handle still rejects the result.
    let fifth = service.begin_operation("refresh", Some("auto"));
    let fifth_id = fifth
        .get("operation_id")
        .and_then(Json::as_str)
        .expect("id")
        .to_owned();
    let token = service.operation_token(&fifth_id).expect("token");
    assert_eq!(token.operation_id(), fifth_id);
    assert!(!token.is_cancelled());
    token.cancel();
    assert_eq!(service.is_operation_cancelled(&fifth_id), Some(true));
    assert_eq!(
        service.complete_operation(&fifth_id, service.revision(), final_result),
        Err(StaleResult::Cancelled)
    );
    assert_eq!(service.active_operations(), 0);
}

#[test]
fn retry_resume_task_matches_ui_dataset_string_revision() {
    let app = fs::read_to_string(src_ui().join("app.js")).expect("app.js");
    assert!(app.contains("run('retry_resume_task',b.dataset.revision,val,true)"));
    assert!(app.contains("run('retry_resume_task',b.dataset.revision,val)"));

    let spec = bridge::method_spec("retry_resume_task").expect("retry_resume_task");
    assert_eq!(spec.params[0].name, "revision");
    assert_eq!(spec.params[0].ty, bridge::ParamType::Str);
    assert_eq!(spec.params[0].default, ParamDefault::Required);

    let mut bridge = Bridge::new(Service::new());
    let revision = "0123456789abcdef0123456789abcdef";
    for args in [
        vec![Json::from(revision), Json::from("thread-1")],
        vec![
            Json::from(revision),
            Json::from("thread-1"),
            Json::Bool(true),
        ],
    ] {
        let response = call(&mut bridge, "retry_resume_task", args);
        assert!(response.get("error").is_none());
        assert_eq!(
            response
                .get("result")
                .and_then(|result| result.get("error"))
                .and_then(Json::as_str),
            Some("unavailable_in_stage")
        );
    }
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "retry_resume_task",
            vec![Json::Int(42), Json::from("thread-1")]
        )),
        "invalid_argument_type"
    );
    assert_eq!(
        error_code(&call(
            &mut bridge,
            "retry_resume_task",
            vec![Json::from(revision)]
        )),
        "invalid_argument_count"
    );
    for invalid in ["", "   ", "\t\n"] {
        let response = call(
            &mut bridge,
            "retry_resume_task",
            vec![Json::from(invalid), Json::from("thread-1")],
        );
        assert_eq!(
            error_code(&response),
            "invalid_argument_type",
            "empty/whitespace revision must be rejected"
        );
    }
    assert_eq!(
        bridge::resolve_arguments(spec, &[Json::from("   "), Json::from("thread-1")]),
        Err(ArgumentError::WrongType {
            index: 0,
            name: "revision",
        })
    );
}

#[test]
fn stale_operations_expire_and_eviction_is_bounded() {
    let clock = FakeClock::new(1_700_000_000);
    let ui = FakeUi::new();
    let mut service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(FakeProcess::new(false)),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(ui),
    });

    let active = service.begin_operation("refresh", Some("manual"));
    let active_id = active
        .get("operation_id")
        .and_then(Json::as_str)
        .expect("id")
        .to_owned();
    let active_token = service.operation_token(&active_id).expect("token");
    assert_eq!(service.tracked_operations(), 1);
    assert_eq!(service.active_operations(), 1);
    clock.set_monotonic(OPERATION_TTL_MS);
    assert_eq!(service.expire_operations(), 1);
    assert!(active_token.is_cancelled());
    assert_eq!(service.tracked_operations(), 0);
    assert_eq!(service.active_operations(), 0);
    assert!(service.operation_token(&active_id).is_none());
    assert_eq!(
        service.complete_operation(&active_id, service.revision(), Json::Null),
        Err(StaleResult::UnknownOperation)
    );

    let completed = service.begin_operation("refresh", None);
    let completed_id = completed
        .get("operation_id")
        .and_then(Json::as_str)
        .expect("id")
        .to_owned();
    let completed_revision = service.revision();
    assert_eq!(
        service
            .complete_operation(&completed_id, completed_revision, Json::Null)
            .expect("complete"),
        Json::Null
    );
    assert_eq!(service.tracked_operations(), 1);
    clock.set_monotonic(OPERATION_TTL_MS * 2);
    assert_eq!(service.expire_operations(), 1);
    assert_eq!(service.tracked_operations(), 0);

    let mut first_id = None;
    let mut first_token = None;
    let mut last_id = None;
    for index in 0..(MAX_TRACKED_OPERATIONS + 32) {
        let accepted = service.begin_operation("refresh", Some("auto"));
        let id = accepted
            .get("operation_id")
            .and_then(Json::as_str)
            .expect("id")
            .to_owned();
        if index == 0 {
            first_token = service.operation_token(&id);
            first_id = Some(id.clone());
        }
        last_id = Some(id);
    }
    assert_eq!(service.tracked_operations(), MAX_TRACKED_OPERATIONS);
    let first_token = first_token.expect("first token");
    assert!(first_token.is_cancelled());
    assert!(service
        .operation_token(first_id.as_deref().expect("first id"))
        .is_none());
    assert_eq!(service.active_operations(), 1);
    assert!(service
        .operation_token(last_id.as_deref().expect("last id"))
        .is_some());
}

#[test]
fn late_result_after_ttl_is_rejected_without_manual_cleanup() {
    let clock = FakeClock::new(1_700_000_000);
    let ui = FakeUi::new();
    let mut service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(FakeProcess::new(false)),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(ui),
    });

    let accepted = service.begin_operation("refresh", Some("manual"));
    let operation_id = accepted
        .get("operation_id")
        .and_then(Json::as_str)
        .expect("id")
        .to_owned();
    let revision = service.revision();
    let token = service.operation_token(&operation_id).expect("token");
    clock.set_monotonic(OPERATION_TTL_MS);

    // Deliberately do NOT call expire_operations() first: completion itself
    // must expire the idle operation and reject the late result.
    assert_eq!(
        service.complete_operation(
            &operation_id,
            revision,
            Json::object([("ok", Json::Bool(true))])
        ),
        Err(StaleResult::UnknownOperation)
    );
    assert!(token.is_cancelled());
    assert_eq!(service.active_operations(), 0);
    assert_eq!(service.tracked_operations(), 0);
    assert!(service.operation_token(&operation_id).is_none());
}

#[test]
fn public_port_json_uses_allowlist_projection_with_nested_secret_stripping() {
    let orca = FakeOrcaRead::new();
    let identity = "a".repeat(64);
    let usage = Json::object([
        (
            "available",
            Json::object([
                ("codex", Json::Bool(true)),
                ("token", Json::Bool(true)),
                ("material", Json::Bool(true)),
            ]),
        ),
        (
            "rows",
            Json::Array(vec![Json::object([
                ("id", Json::from("codex")),
                ("name", Json::from("Codex")),
                ("platform", Json::from("codex")),
                ("tokens", Json::from("123")),
                (
                    "costs",
                    Json::Array(vec![Json::object([
                        ("currency", Json::from("USD")),
                        ("amount", Json::from("1.23")),
                        ("token", Json::from("must-not-leak")),
                    ])]),
                ),
                (
                    "quota",
                    Json::object([
                        (
                            "groups",
                            Json::Array(vec![Json::object([
                                ("name", Json::from("Gemini")),
                                ("token", Json::from("must-not-leak")),
                                (
                                    "buckets",
                                    Json::Array(vec![Json::object([
                                        ("window", Json::from("5h")),
                                        ("remaining_fraction", Json::Float(0.5)),
                                        ("material", Json::from("must-not-leak")),
                                    ])]),
                                ),
                            ])]),
                        ),
                        ("updated_at", Json::Int(5)),
                        ("secret", Json::from("must-not-leak")),
                    ]),
                ),
                ("secret", Json::from("must-not-leak")),
                ("material", Json::from("must-not-leak")),
                (
                    "nested",
                    Json::object([("token", Json::from("must-not-leak"))]),
                ),
            ])]),
        ),
        (
            "stats",
            Json::object([
                (
                    "codex",
                    Json::object([
                        ("tokens", Json::from("9")),
                        ("input", Json::from("1")),
                        ("secret", Json::from("must-not-leak")),
                        ("material", Json::from("must-not-leak")),
                    ]),
                ),
                (
                    "codex_accounts",
                    Json::object(vec![
                        (
                            identity.clone(),
                            Json::object([
                                ("tokens", Json::from("5")),
                                ("token", Json::from("must-not-leak")),
                            ]),
                        ),
                        (
                            "token".to_owned(),
                            Json::object([("tokens", Json::from("6"))]),
                        ),
                    ]),
                ),
                ("token", Json::from("must-not-leak")),
                ("material", Json::from("must-not-leak")),
            ]),
        ),
        (
            "costs",
            Json::Array(vec![Json::object([
                ("currency", Json::from("CNY")),
                ("amount", Json::from("2.00")),
                ("unpriced_models", Json::Array(vec![Json::from("m1")])),
                ("token", Json::from("must-not-leak")),
            ])]),
        ),
        ("pending", Json::Bool(true)),
        ("access_token", Json::from("must-not-leak")),
        ("token", Json::from("must-not-leak")),
        ("material", Json::from("must-not-leak")),
    ]);
    orca.set_cached_agent_usage(usage);
    orca.set_resume_details(Json::Array(vec![Json::object([
        ("id", Json::from("resume-1")),
        ("phase", Json::from("queued")),
        ("updated_at", Json::Int(10)),
        ("token", Json::from("must-not-leak")),
        ("material", Json::from("must-not-leak")),
        (
            "items",
            Json::Array(vec![Json::object([
                ("thread_id", Json::from("thread-1")),
                ("revision", Json::from("revision-1")),
                ("state", Json::from("queued")),
                ("note", Json::from("hello")),
                ("token", Json::from("must-not-leak")),
                ("material", Json::from("must-not-leak")),
                ("secret", Json::from("must-not-leak")),
                (
                    "nested",
                    Json::object([("token", Json::from("must-not-leak"))]),
                ),
            ])]),
        ),
    ])]));
    let ui = FakeUi::new();
    let service = Service::with_ports(Ports {
        clock: Box::new(FakeClock::new(1_700_000_000)),
        files: Box::new(FakeFiles::new()),
        process: Box::new(FakeProcess::new(false)),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(orca),
        ui: Box::new(ui),
    });
    let mut bridge = Bridge::new(service);

    let initial = call_result(&mut bridge, "get_data", vec![Json::Bool(true)]);
    let agent = initial.get("agent_usage").expect("agent_usage");
    assert_eq!(
        agent
            .get("available")
            .and_then(|available| available.get("codex"))
            .and_then(Json::as_bool),
        Some(true)
    );
    assert!(!agent
        .get("available")
        .expect("available")
        .contains_key("token"));
    assert_eq!(agent.get("pending").and_then(Json::as_bool), Some(true));
    let row = &agent.get("rows").and_then(Json::as_array).expect("rows")[0];
    assert_eq!(row.get("name").and_then(Json::as_str), Some("Codex"));
    assert_eq!(row.get("tokens").and_then(Json::as_str), Some("123"));
    assert!(!row.contains_key("secret"));
    assert!(!row.contains_key("material"));
    assert!(!row.contains_key("nested"));
    assert!(!row.get("quota").expect("quota").contains_key("secret"));
    let quota_group = &row
        .get("quota")
        .and_then(|quota| quota.get("groups"))
        .and_then(Json::as_array)
        .expect("groups")[0];
    assert_eq!(
        quota_group.get("name").and_then(Json::as_str),
        Some("Gemini")
    );
    assert!(!quota_group.contains_key("token"));
    assert!(!quota_group
        .get("buckets")
        .and_then(Json::as_array)
        .expect("buckets")[0]
        .contains_key("material"));
    assert!(!row
        .get("costs")
        .and_then(Json::as_array)
        .expect("row costs")[0]
        .contains_key("token"));
    let stats = agent.get("stats").expect("stats");
    assert_eq!(
        stats
            .get("codex")
            .and_then(|codex| codex.get("tokens"))
            .and_then(Json::as_str),
        Some("9")
    );
    assert!(!stats.get("codex").expect("codex").contains_key("secret"));
    assert!(!stats.contains_key("token"));
    let accounts = stats.get("codex_accounts").expect("codex_accounts");
    assert_eq!(
        accounts
            .get(&identity)
            .and_then(|entry| entry.get("tokens"))
            .and_then(Json::as_str),
        Some("5")
    );
    assert!(!accounts
        .get(&identity)
        .expect("identity")
        .contains_key("token"));
    assert!(!accounts.contains_key("token"));
    assert!(!agent.contains_key("access_token"));
    assert!(!agent.contains_key("token"));
    assert!(!agent.contains_key("material"));
    assert!(!agent.get("costs").and_then(Json::as_array).expect("costs")[0].contains_key("token"));
    assert_no_secret_fields_anywhere(&initial, "get_data(initial)");

    let resume = call_result(&mut bridge, "get_resume_details", vec![]);
    let group = &resume.as_array().expect("groups")[0];
    assert_eq!(group.get("id").and_then(Json::as_str), Some("resume-1"));
    assert_eq!(group.get("phase").and_then(Json::as_str), Some("queued"));
    assert!(!group.contains_key("token"));
    assert!(!group.contains_key("material"));
    let item = &group.get("items").and_then(Json::as_array).expect("items")[0];
    assert_eq!(
        item.get("thread_id").and_then(Json::as_str),
        Some("thread-1")
    );
    assert_eq!(
        item.get("revision").and_then(Json::as_str),
        Some("revision-1")
    );
    assert_eq!(item.get("note").and_then(Json::as_str), Some("hello"));
    assert!(!item.contains_key("token"));
    assert!(!item.contains_key("material"));
    assert!(!item.contains_key("secret"));
    assert!(!item.contains_key("nested"));
    assert_no_secret_fields_anywhere(&resume, "get_resume_details");
}

#[test]
fn read_only_state_methods_and_unimplemented_unavailable_contract() {
    let orca = FakeOrcaRead::new();
    let resume_fixture_with_secret = Json::Array(vec![Json::object([
        ("id", Json::from("resume-1")),
        ("phase", Json::from("queued")),
        ("secret", Json::from("must-not-leak")),
        ("password", Json::from("must-not-leak")),
    ])]);
    let expected_resume = Json::Array(vec![Json::object([
        ("id", Json::from("resume-1")),
        ("phase", Json::from("queued")),
        ("items", Json::Array(Vec::new())),
    ])]);
    orca.set_resume_details(resume_fixture_with_secret);
    orca.set_cached_agent_usage(Json::object([
        ("rows", Json::Array(Vec::new())),
        ("access_token", Json::from("must-not-leak")),
    ]));
    let process = FakeProcess::new(true);
    let ui = FakeUi::new();
    let service = Service::with_ports(Ports {
        clock: Box::new(FakeClock::new(1_700_000_123)),
        files: Box::new(FakeFiles::new()),
        process: Box::new(process),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(orca),
        ui: Box::new(ui),
    });
    let mut bridge = Bridge::new(service);

    let data = call_result(&mut bridge, "get_data", vec![]);
    for key in [
        "version",
        "updated",
        "accounts",
        "current",
        "operation",
        "switching",
        "refreshing",
        "background_refreshing",
        "login",
        "adding",
        "add_state",
        "add_login_status",
        "reauth",
        "login_progress",
        "login_result",
        "update",
        "last_error",
        "last_result",
        "recent_results",
        "hotkeys",
        "settings",
        "relay_wait",
        "terminal_relay",
        "relay_email",
        "auto_relay_email",
        "relay_order",
        "chatgpt_running",
        "pending",
        "location",
        "usage_revision",
        "vault",
        "vault_error",
        "mfa_pending",
        "resume",
        "monitor_health",
    ] {
        assert!(data.contains_key(key), "missing get_data field {key}");
    }
    assert!(!data.contains_key("agent_usage"));
    assert_eq!(
        data.get("version").and_then(Json::as_str),
        Some(PRODUCT_VERSION)
    );
    assert_eq!(
        data.get("chatgpt_running").and_then(Json::as_bool),
        Some(true)
    );
    assert_eq!(
        data.get("update")
            .unwrap()
            .get("status")
            .and_then(Json::as_str),
        Some("idle")
    );
    let initial = call_result(&mut bridge, "get_data", vec![Json::Bool(true)]);
    assert!(initial.get("agent_usage").is_some());
    assert!(initial.get("agent_usage").unwrap().get("rows").is_some());

    let diagnostics = call_result(&mut bridge, "get_diagnostics", vec![]);
    assert_eq!(diagnostics.get("ok").and_then(Json::as_bool), Some(true));
    let diagnostics_text = diagnostics
        .get("text")
        .and_then(Json::as_str)
        .expect("diagnostics text");
    let diagnostics_json = parse(diagnostics_text);
    assert_eq!(
        diagnostics_json.get("version").and_then(Json::as_str),
        Some(PRODUCT_VERSION)
    );
    assert_eq!(
        diagnostics_json.get("generated_at").and_then(Json::as_i64),
        Some(1_700_000_123)
    );
    assert!(diagnostics_json
        .get("accounts")
        .and_then(Json::as_array)
        .is_some());

    let resume = call_result(&mut bridge, "get_resume_details", vec![]);
    assert_eq!(resume, expected_resume);
    let status = call_result(&mut bridge, "chatgpt_status", vec![]);
    assert_eq!(status.get("running").and_then(Json::as_bool), Some(true));

    // Public snapshots never expose secret-bearing keys.
    fn assert_no_secret_keys(value: &Json, path: &str) {
        const SECRET_KEYS: &[&str] = &[
            "password",
            "secret",
            "exchange_code",
            "recovery_codes",
            "token",
            "material",
            "access_token",
            "refresh_token",
            "id_token",
        ];
        match value {
            Json::Object(entries) => {
                for (key, child) in entries {
                    assert!(
                        !SECRET_KEYS.contains(&key.as_str()),
                        "secret key {path}.{key} leaked"
                    );
                    assert_no_secret_keys(child, &format!("{path}.{key}"));
                }
            }
            Json::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    assert_no_secret_keys(child, &format!("{path}[{index}]"));
                }
            }
            _ => {}
        }
    }
    assert_no_secret_keys(&data, "get_data");
    assert_no_secret_keys(&initial, "get_data(initial)");
    assert_no_secret_keys(&diagnostics, "get_diagnostics");
    assert_no_secret_keys(&resume, "get_resume_details");

    for spec in METHODS {
        if IMPLEMENTED_METHODS.contains(&spec.name) {
            continue;
        }
        let response = call(&mut bridge, spec.name, bridge::sample_arguments(spec));
        assert!(
            response.get("error").is_none(),
            "{} protocol error",
            spec.name
        );
        let result = response.get("result").expect("result");
        assert_eq!(
            result.get("ok").and_then(Json::as_bool),
            Some(false),
            "{} must not fake ok:true",
            spec.name
        );
        assert_eq!(
            result.get("error").and_then(Json::as_str),
            Some("unavailable_in_stage"),
            "{}",
            spec.name
        );
        assert_eq!(
            result.get("method").and_then(Json::as_str),
            Some(spec.name),
            "{}",
            spec.name
        );
    }
}

#[test]
fn embedded_desktop_html_and_mobile_digest_table_are_complete() {
    let root = repo_root();
    let version_source = fs::read_to_string(root.join("src/nx/version.py")).expect("version.py");
    let source_version = parse_string_constant(&version_source, "APP_VERSION");
    assert_eq!(PRODUCT_VERSION, source_version);
    assert_ne!(PRODUCT_VERSION, "0.1.0");
    assert_eq!(env!("CARGO_PKG_VERSION"), "0.1.0");

    let build_source = fs::read_to_string(root.join("tools/build.py")).expect("tools/build.py");
    let styles = parse_python_tuple(&build_source, "STYLES");
    let scripts = parse_python_tuple(&build_source, "SCRIPTS");
    let html = assets::desktop_html();
    assert!(html.starts_with("<!doctype html>\n"));
    assert!(html.contains("<title>n× · ChatGPTnx</title>"));
    assert!(html.contains("<body class=\"live\"><div id=\"app\"></div>"));
    assert!(html.contains("window.NX_CONFIG=Object.freeze("));
    assert!(html.contains("window.NX_BRAND_MARK="));
    assert!(html.contains("window.NX_SUPPORT_QR=\"data:image/png;base64,"));
    assert!(html.contains("--panel-width:312px;--panel-height:458px;--list-page-size:5;"));
    assert!(!html.contains("window.NX_SETUP="));
    assert!(!html.contains("@example.com"));
    assert!(!html.contains("function seed("));
    assert!(!html.contains("window.NX_CATALOG"));
    assert!(!html.contains(BRIDGE_ADAPTER_MARKER));
    assert_eq!(
        assets::desktop_html_digest(),
        nx_vault::sha256::digest_hex(html.as_bytes())
    );

    let ui_dir = src_ui();
    let expected_css = format!(
        ":root{{--panel-width:312px;--panel-height:458px;--list-page-size:5;}}\n{}",
        styles
            .iter()
            .map(|name| fs::read_to_string(ui_dir.join(name)).expect("style"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(html.contains(&format!("<style>{expected_css}</style>")));
    let expected_js = scripts
        .iter()
        .map(|name| fs::read_to_string(ui_dir.join(name)).expect("script"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(html.contains(&expected_js));
    for demo in [
        "vendor/jsQR.js",
        "demo-qr-images.js",
        "demo-authenticator.js",
        "demo.js",
        "data-preview.js",
        "preview.js",
    ] {
        assert!(!styles.contains(&demo.to_owned()));
        assert!(!scripts.contains(&demo.to_owned()));
    }

    let setup = Json::object([
        ("first_run", Json::Bool(true)),
        ("location", Json::from("D:/ChatGPTnx")),
    ]);
    let with_setup = assets::desktop_html_with_setup(&setup);
    assert!(with_setup.contains("window.NX_SETUP="));
    assert!(with_setup.contains("\nwindow.NX_CONFIG=Object.freeze("));
    assert!(with_setup.find("window.NX_SETUP=") < with_setup.find("window.NX_CONFIG="));
    let brand_line = html
        .lines()
        .find(|line| line.starts_with("window.NX_BRAND_MARK="))
        .expect("brand line");
    assert!(
        brand_line.starts_with("window.NX_BRAND_MARK=\"\\u003csvg"),
        "inline brand JSON must escape '<'"
    );
    let hostile_setup = Json::object([
        ("location", Json::from("</script><script>alert(1)</script>")),
        ("unicode", Json::from("line\u{2028}sep\u{2029}end&<>")),
    ]);
    let hostile_html = assets::desktop_html_with_setup(&hostile_setup);
    assert!(!hostile_html.contains("</script><script>alert(1)</script>"));
    assert!(hostile_html.contains("\\u003c/script\\u003e\\u003cscript\\u003e"));
    assert!(hostile_html.contains("\\u2028"));
    assert!(hostile_html.contains("\\u2029"));
    assert!(hostile_html.contains("\\u0026"));
    assert!(hostile_html.contains("\\u003c\\u003e"));

    let remote_source =
        fs::read_to_string(root.join("src/nx/remote_assets.py")).expect("remote_assets.py");
    let files = parse_python_tuple(&remote_source, "FILES");
    let pin = parse_string_constant(&remote_source, "SOURCE_SHA256");
    let manifest = assets::mobile_assets();
    assert_eq!(manifest.len(), files.len());
    assert_eq!(manifest.len(), 11);
    assert_eq!(assets::MOBILE_SOURCE_PIN, pin);
    assert_eq!(assets::MOBILE_SOURCE_DIGEST, pin);
    assert_eq!(
        assets::mobile_manifest()
            .get("source_digest")
            .and_then(Json::as_str),
        Some(pin.as_str())
    );
    let mut digest_inputs: Vec<(&str, Vec<u8>)> = Vec::new();
    for (asset, expected_name) in manifest.iter().zip(files.iter()) {
        assert_eq!(asset.name, expected_name);
        assert!(!asset.bytes.is_empty(), "{} is empty", asset.name);
        let source_path = if asset.name == "tokens.css" {
            ui_dir.join(asset.name)
        } else {
            ui_dir.join("remote-mobile").join(asset.name)
        };
        let disk_bytes = fs::read(&source_path).expect("mobile source");
        assert_eq!(asset.bytes, disk_bytes.as_slice(), "{} bytes", asset.name);
        assert_eq!(
            asset.sha256,
            nx_vault::sha256::digest_hex(&disk_bytes),
            "{} digest",
            asset.name
        );
        let text = String::from_utf8_lossy(asset.bytes);
        assert!(!text.contains("window.pywebview"), "{}", asset.name);
        assert!(!text.contains(BRIDGE_ADAPTER_MARKER), "{}", asset.name);
        digest_inputs.push((asset.name, disk_bytes));
    }
    let digest_views: Vec<(&str, &[u8])> = digest_inputs
        .iter()
        .map(|(name, bytes)| (*name, bytes.as_slice()))
        .collect();
    assert_eq!(nx_desktop_mobile_source_digest(&digest_views), pin);
    assert!(assets::mobile_asset("index.html").is_some());
    assert!(assets::mobile_asset("missing.js").is_none());
}

fn nx_desktop_mobile_source_digest(files: &[(&str, &[u8])]) -> String {
    let mut names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
    names.sort_unstable();
    let mut hasher = nx_vault::sha256::Sha256::new();
    for name in names {
        let bytes = files
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, bytes)| *bytes)
            .unwrap_or(&[]);
        let mut normalized = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
                normalized.push(b'\n');
                index += 2;
            } else {
                normalized.push(bytes[index]);
                index += 1;
            }
        }
        hasher.update(name.as_bytes());
        hasher.update(&[0]);
        hasher.update(&normalized);
        hasher.update(&[0]);
    }
    nx_vault::sha256::hex(&hasher.finalize())
}

#[test]
fn bridge_adapter_installs_api_and_never_mentions_mobile() {
    let script = nx_desktop::bridge_adapter_js();
    assert!(script.contains(BRIDGE_ADAPTER_MARKER));
    assert!(script.contains("window.pywebview"));
    assert!(script.contains("pywebviewready"));
    assert!(script.contains("window.chrome"));
    assert!(script.contains("host.postMessage"));
    assert!(script.contains("bridge_destroyed"));
    for name in SPEC_METHODS {
        assert!(
            script.contains(&format!("\"{name}\"")),
            "missing adapter method {name}"
        );
    }
    assert!(script.contains("const maxRequestBytes = 65536;"));
    assert!(script.contains("const utf8ByteLength = value =>"));
    assert!(script.contains("if (utf8ByteLength(payload) > maxRequestBytes)"));
    assert!(script.contains("reject(new Error('request_too_large'))"));
    let size_check = script
        .find("if (utf8ByteLength(payload) > maxRequestBytes)")
        .expect("size check");
    let reject = script
        .find("reject(new Error('request_too_large'))")
        .expect("size rejection");
    let pending = script.find("pending.set(id").expect("pending registration");
    let post = script
        .find("host.postMessage(payload)")
        .expect("postMessage");
    assert!(size_check < reject);
    assert!(
        reject < pending,
        "oversized request must reject before pending"
    );
    assert!(
        pending < post,
        "oversized request must reject before postMessage"
    );
    assert!(script.matches("\"get_data\"").count() >= 1);
    let html = assets::desktop_html();
    assert!(!html.contains(BRIDGE_ADAPTER_MARKER));
}
