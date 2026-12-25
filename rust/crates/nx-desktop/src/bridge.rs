//! Explicit allow-list desktop bridge contract (all 88 public methods).
//!
//! The WebView2 host forwards only main-frame, same-origin messages of the
//! shape `{id, method, args: []}` for the current navigation generation. This
//! module validates the envelope, method name, positional argument count and
//! argument types, resolves omitted defaults without conflating them with
//! explicit `null`, then dispatches to the service. Business failures stay in
//! `result` as `{ok: false, ...}`; protocol failures use the top-level `error`.

use crate::service::{Service, IMPLEMENTED_METHODS};
use nx_vault::json::Json;
use std::fmt;

pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub const MAX_METHOD_LENGTH: usize = 64;
pub const BRIDGE_ADAPTER_MARKER: &str = "nx-bridge-adapter-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamType {
    Bool,
    Int,
    Str,
    Object,
    NullableStr,
    NullableObject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamDefault {
    Required,
    Bool(bool),
    Int(i64),
    Str(&'static str),
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamSpec {
    pub name: &'static str,
    pub ty: ParamType,
    pub default: ParamDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MethodSpec {
    pub name: &'static str,
    pub params: &'static [ParamSpec],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgumentError {
    TooMany { maximum: usize, got: usize },
    Missing { index: usize, name: &'static str },
    WrongType { index: usize, name: &'static str },
}

impl fmt::Display for ArgumentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooMany { maximum, got } => {
                write!(formatter, "expected at most {maximum} arguments, got {got}")
            }
            Self::Missing { index, name } => {
                write!(formatter, "missing argument {index} ({name})")
            }
            Self::WrongType { index, name } => {
                write!(formatter, "argument {index} ({name}) has the wrong type")
            }
        }
    }
}

const fn required(name: &'static str, ty: ParamType) -> ParamSpec {
    ParamSpec {
        name,
        ty,
        default: ParamDefault::Required,
    }
}

const fn req_bool(name: &'static str) -> ParamSpec {
    required(name, ParamType::Bool)
}

const fn req_int(name: &'static str) -> ParamSpec {
    required(name, ParamType::Int)
}

const fn req_str(name: &'static str) -> ParamSpec {
    required(name, ParamType::Str)
}

const fn req_obj(name: &'static str) -> ParamSpec {
    required(name, ParamType::Object)
}

const fn opt_bool(name: &'static str, value: bool) -> ParamSpec {
    ParamSpec {
        name,
        ty: ParamType::Bool,
        default: ParamDefault::Bool(value),
    }
}

const fn opt_int(name: &'static str, value: i64) -> ParamSpec {
    ParamSpec {
        name,
        ty: ParamType::Int,
        default: ParamDefault::Int(value),
    }
}

const fn opt_str(name: &'static str, value: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        ty: ParamType::Str,
        default: ParamDefault::Str(value),
    }
}

const fn opt_null_str(name: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        ty: ParamType::NullableStr,
        default: ParamDefault::Null,
    }
}

const fn opt_null_obj(name: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        ty: ParamType::NullableObject,
        default: ParamDefault::Null,
    }
}

/// The complete desktop bridge allow-list in specification order.
pub const METHODS: &[MethodSpec] = &[
    // State, diagnostics, resume records
    MethodSpec {
        name: "get_data",
        params: &[opt_bool("initial", false)],
    },
    MethodSpec {
        name: "get_diagnostics",
        params: &[],
    },
    MethodSpec {
        name: "export_diagnostics",
        params: &[opt_bool("poll", false)],
    },
    MethodSpec {
        name: "retry_query",
        params: &[req_str("email")],
    },
    MethodSpec {
        name: "dismiss_error",
        params: &[req_str("error_id")],
    },
    MethodSpec {
        name: "get_resume_details",
        params: &[],
    },
    MethodSpec {
        name: "clear_resume_history",
        params: &[],
    },
    MethodSpec {
        name: "mark_resume_seen",
        params: &[req_str("session_id")],
    },
    MethodSpec {
        name: "retry_resume_task",
        params: &[
            // app.js passes `b.dataset.revision`, a string revision from the
            // continuation row (not a JSON number).
            req_str("revision"),
            req_str("thread_id"),
            opt_bool("confirm", false),
        ],
    },
    MethodSpec {
        name: "open_resume_task",
        params: &[req_str("thread_id")],
    },
    // Accounts, quota refresh, login, install location
    MethodSpec {
        name: "refresh",
        params: &[],
    },
    MethodSpec {
        name: "refresh_one",
        params: &[req_str("email"), opt_bool("visible", false)],
    },
    MethodSpec {
        name: "switch",
        params: &[req_str("email")],
    },
    MethodSpec {
        name: "recover_switch",
        params: &[],
    },
    MethodSpec {
        name: "relay",
        params: &[opt_null_str("email")],
    },
    MethodSpec {
        name: "remove",
        params: &[req_str("email")],
    },
    MethodSpec {
        name: "add_start",
        params: &[
            opt_null_str("email"),
            opt_bool("use_existing", false),
            opt_bool("download", false),
            opt_bool("desktop_fallback", false),
        ],
    },
    MethodSpec {
        name: "adopt_current",
        params: &[],
    },
    MethodSpec {
        name: "choose_program_folder",
        params: &[],
    },
    MethodSpec {
        name: "keep_current_location",
        params: &[],
    },
    MethodSpec {
        name: "install_location",
        params: &[req_str("target")],
    },
    MethodSpec {
        name: "add_cancel",
        params: &[opt_bool("download_only", false)],
    },
    MethodSpec {
        name: "add_finish",
        params: &[],
    },
    MethodSpec {
        name: "reauth_start",
        params: &[
            req_str("email"),
            opt_bool("use_existing", false),
            opt_bool("download", false),
            opt_bool("desktop_fallback", false),
        ],
    },
    MethodSpec {
        name: "reauth_cancel",
        params: &[opt_bool("download_only", false)],
    },
    MethodSpec {
        name: "reauth_finish",
        params: &[],
    },
    // Vault, authenticator, MFA, clipboard
    MethodSpec {
        name: "vault_secret",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "vault_import",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "vault_forget",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "vault_save",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "vault_fill_preview",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "vault_fill_apply",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "vault_open_exchange",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "authenticator_preview",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "authenticator_commit",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "authenticator_cancel",
        params: &[opt_null_str("token")],
    },
    MethodSpec {
        name: "authenticator_choose",
        params: &[],
    },
    MethodSpec {
        name: "mfa_preview",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "mfa_choose",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "mfa_clipboard",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "mfa_commit",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "mfa_cancel",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "read_account_clipboard",
        params: &[],
    },
    MethodSpec {
        name: "copy_text",
        params: &[req_str("text")],
    },
    // Updates, backup, migration, uninstall
    MethodSpec {
        name: "check_update",
        params: &[],
    },
    MethodSpec {
        name: "open_github",
        params: &[],
    },
    MethodSpec {
        name: "download_update",
        params: &[],
    },
    MethodSpec {
        name: "cancel_update_download",
        params: &[],
    },
    MethodSpec {
        name: "install_update",
        params: &[],
    },
    MethodSpec {
        name: "backup_info",
        params: &[],
    },
    MethodSpec {
        name: "codex_capability",
        params: &[],
    },
    MethodSpec {
        name: "observe_update",
        params: &[],
    },
    MethodSpec {
        name: "get_request_status",
        params: &[req_str("request_id")],
    },
    MethodSpec {
        name: "backup_choose",
        params: &[],
    },
    MethodSpec {
        name: "backup_unlock",
        params: &[req_str("password")],
    },
    MethodSpec {
        name: "backup_clear",
        params: &[],
    },
    MethodSpec {
        name: "backup_import",
        params: &[req_obj("options")],
    },
    MethodSpec {
        name: "credential_import_choose",
        params: &[],
    },
    MethodSpec {
        name: "credential_import_save",
        params: &[],
    },
    MethodSpec {
        name: "credential_import_clear",
        params: &[],
    },
    MethodSpec {
        name: "account_export_credential",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "account_copy_login",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "account_save_login",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "account_import_login",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "account_import_credential",
        params: &[req_obj("payload")],
    },
    MethodSpec {
        name: "backup_export",
        params: &[req_obj("options"), req_str("password")],
    },
    MethodSpec {
        name: "uninstall_app",
        params: &[opt_bool("keep", true)],
    },
    // Settings, remote connection, account metadata, usage
    MethodSpec {
        name: "set_account_hotkey",
        params: &[req_str("email"), opt_null_str("shortcut")],
    },
    MethodSpec {
        name: "set_relay_pick",
        params: &[opt_null_str("email")],
    },
    MethodSpec {
        name: "cancel_relay_pick",
        params: &[req_str("email")],
    },
    MethodSpec {
        name: "consume_reset",
        params: &[
            req_str("email"),
            req_str("credit_id"),
            req_str("request_id"),
        ],
    },
    MethodSpec {
        name: "set_auto_relay_account",
        params: &[req_str("email"), req_bool("enabled")],
    },
    MethodSpec {
        name: "set_early_anchor_account",
        params: &[req_str("email"), req_bool("enabled")],
    },
    MethodSpec {
        name: "set_preferences",
        params: &[req_obj("changes")],
    },
    MethodSpec {
        name: "remote_connection",
        params: &[opt_str("action", "status"), opt_null_obj("payload")],
    },
    MethodSpec {
        name: "launch_chatgpt",
        params: &[],
    },
    MethodSpec {
        name: "chatgpt_status",
        params: &[],
    },
    MethodSpec {
        name: "update_account_meta",
        params: &[req_str("email"), req_obj("changes")],
    },
    MethodSpec {
        name: "set_account_meta",
        params: &[
            req_str("email"),
            opt_str("alias", ""),
            opt_null_str("subscription_date"),
        ],
    },
    MethodSpec {
        name: "get_usage",
        params: &[req_str("email"), opt_bool("force", false)],
    },
    MethodSpec {
        name: "read_usage",
        params: &[req_str("email")],
    },
    MethodSpec {
        name: "get_archives",
        params: &[],
    },
    MethodSpec {
        name: "restore",
        params: &[req_str("key")],
    },
    MethodSpec {
        name: "get_usage_all",
        params: &[opt_bool("force", false)],
    },
    MethodSpec {
        name: "read_usage_all",
        params: &[opt_int("days", 30)],
    },
    MethodSpec {
        name: "read_agent_usage",
        params: &[
            opt_int("days", 30),
            opt_str("platform", "all"),
            opt_null_str("account"),
            opt_bool("force", false),
            opt_bool("include_activity", true),
        ],
    },
    MethodSpec {
        name: "refresh_usage_scope",
        params: &[opt_null_str("email")],
    },
    MethodSpec {
        name: "get_subscription",
        params: &[req_str("email"), opt_bool("force", false)],
    },
    MethodSpec {
        name: "provider_bind",
        params: &[req_obj("binding")],
    },
    MethodSpec {
        name: "provider_unbind",
        params: &[req_str("id")],
    },
    MethodSpec {
        name: "provider_refresh",
        params: &[opt_null_str("id")],
    },
    MethodSpec {
        name: "provider_savings",
        params: &[req_obj("statement")],
    },
    // Window
    MethodSpec {
        name: "resize_panel",
        params: &[opt_str("view", "home")],
    },
    MethodSpec {
        name: "native_appearance",
        params: &[req_str("appearance"), opt_str("material", "glass")],
    },
    MethodSpec {
        name: "set_panel_focus_guard",
        params: &[
            req_bool("add_account_open"),
            req_bool("credentials_expanded"),
            req_int("revision"),
            opt_bool("remote_open", false),
            opt_bool("modal_open", false),
            opt_bool("browser_dialog", false),
        ],
    },
    MethodSpec {
        name: "hide",
        params: &[opt_str("reason", "user")],
    },
    MethodSpec {
        name: "quit",
        params: &[],
    },
];

pub fn method_spec(name: &str) -> Option<&'static MethodSpec> {
    METHODS.iter().find(|method| method.name == name)
}

pub fn is_known_method(name: &str) -> bool {
    method_spec(name).is_some()
}

fn default_value(default: ParamDefault) -> Option<Json> {
    match default {
        ParamDefault::Required => None,
        ParamDefault::Bool(value) => Some(Json::Bool(value)),
        ParamDefault::Int(value) => Some(Json::Int(value)),
        ParamDefault::Str(value) => Some(Json::from(value)),
        ParamDefault::Null => Some(Json::Null),
    }
}

fn matches_type(ty: ParamType, value: &Json) -> bool {
    match ty {
        ParamType::Bool => matches!(value, Json::Bool(_)),
        ParamType::Int => matches!(value, Json::Int(_)),
        ParamType::Str => matches!(value, Json::Str(_)),
        ParamType::Object => matches!(value, Json::Object(_)),
        ParamType::NullableStr => matches!(value, Json::Str(_) | Json::Null),
        ParamType::NullableObject => matches!(value, Json::Object(_) | Json::Null),
    }
}

/// Validate positional arguments and fill omitted defaults. Explicit `null`
/// is accepted only for nullable parameters and is never treated as "omitted"
/// for a parameter whose default is non-null.
pub fn resolve_arguments(spec: &MethodSpec, provided: &[Json]) -> Result<Vec<Json>, ArgumentError> {
    if provided.len() > spec.params.len() {
        return Err(ArgumentError::TooMany {
            maximum: spec.params.len(),
            got: provided.len(),
        });
    }
    let mut resolved = Vec::with_capacity(spec.params.len());
    for (index, param) in spec.params.iter().enumerate() {
        let value = if let Some(value) = provided.get(index) {
            if !(matches_type(param.ty, value)
                || param.name == "days" && value.as_str() == Some("all"))
            {
                return Err(ArgumentError::WrongType {
                    index,
                    name: param.name,
                });
            }
            value.clone()
        } else {
            match default_value(param.default) {
                Some(value) => value,
                None => {
                    return Err(ArgumentError::Missing {
                        index,
                        name: param.name,
                    });
                }
            }
        };
        if param.name == "revision"
            && param.ty == ParamType::Str
            && value.as_str().is_some_and(|text| text.trim().is_empty())
        {
            return Err(ArgumentError::WrongType {
                index,
                name: param.name,
            });
        }
        resolved.push(value);
    }
    Ok(resolved)
}

fn sample_string(name: &str) -> &'static str {
    match name {
        "appearance" => "light",
        "view" => "home",
        "material" => "glass",
        "reason" => "user",
        "action" => "status",
        _ => "sample",
    }
}

/// Build valid full-arity sample arguments for contract smoke checks.
pub fn sample_arguments(spec: &MethodSpec) -> Vec<Json> {
    spec.params
        .iter()
        .map(|param| {
            if let Some(value) = default_value(param.default) {
                return value;
            }
            match param.ty {
                ParamType::Bool => Json::Bool(false),
                ParamType::Int => Json::Int(0),
                ParamType::Str => Json::from(sample_string(param.name)),
                ParamType::Object => Json::Object(Vec::new()),
                ParamType::NullableStr | ParamType::NullableObject => Json::Null,
            }
        })
        .collect()
}

fn error_envelope(id: Json, code: &str, message: &str) -> Json {
    Json::object([
        ("id", id),
        (
            "error",
            Json::object([("code", Json::from(code)), ("message", Json::from(message))]),
        ),
    ])
}

fn safe_scalar_id(value: &Json) -> Json {
    match value {
        Json::Str(text) if !text.is_empty() && text.len() <= 128 => Json::Str(text.clone()),
        Json::Int(number) => Json::Int(*number),
        _ => Json::Null,
    }
}

fn skip_ws(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && bytes[index].is_ascii_whitespace() {
        index += 1;
    }
    index
}

fn skip_json_string(bytes: &[u8], index: usize) -> Option<usize> {
    if bytes.get(index) != Some(&b'"') {
        return None;
    }
    let mut cursor = index + 1;
    let mut escaped = false;
    while cursor < bytes.len() {
        let byte = bytes[cursor];
        if escaped {
            escaped = false;
            cursor += 1;
        } else if byte == b'\\' {
            escaped = true;
            cursor += 1;
        } else if byte == b'"' {
            return Some(cursor + 1);
        } else {
            cursor += 1;
        }
    }
    None
}

fn skip_json_value(bytes: &[u8], index: usize) -> Option<usize> {
    let mut cursor = skip_ws(bytes, index);
    let byte = *bytes.get(cursor)?;
    match byte {
        b'"' => skip_json_string(bytes, cursor),
        b'{' | b'[' => {
            let mut stack: Vec<u8> = Vec::new();
            while cursor < bytes.len() {
                match bytes[cursor] {
                    b'"' => {
                        cursor = skip_json_string(bytes, cursor)?;
                    }
                    b'{' => {
                        stack.push(b'}');
                        cursor += 1;
                    }
                    b'[' => {
                        stack.push(b']');
                        cursor += 1;
                    }
                    b'}' | b']' => {
                        let expected = stack.pop()?;
                        if expected != bytes[cursor] {
                            return None;
                        }
                        cursor += 1;
                        if stack.is_empty() {
                            return Some(cursor);
                        }
                    }
                    _ => cursor += 1,
                }
            }
            None
        }
        _ => {
            while cursor < bytes.len()
                && !matches!(
                    bytes[cursor],
                    b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'
                )
            {
                cursor += 1;
            }
            Some(cursor)
        }
    }
}

fn scalar_id_at(text: &str, index: usize) -> Json {
    let bytes = text.as_bytes();
    let Some(&byte) = bytes.get(index) else {
        return Json::Null;
    };
    if byte == b'"' {
        let Some(end) = skip_json_string(bytes, index) else {
            return Json::Null;
        };
        if let Ok(parsed @ Json::Str(_)) = Json::parse(&text[index..end]) {
            return safe_scalar_id(&parsed);
        }
        return Json::Null;
    }
    if byte == b'-' || byte.is_ascii_digit() {
        let mut cursor = index;
        while cursor < bytes.len()
            && !matches!(
                bytes[cursor],
                b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'
            )
        {
            cursor += 1;
        }
        if let Ok(parsed @ Json::Int(_)) = Json::parse(&text[index..cursor]) {
            return safe_scalar_id(&parsed);
        }
    }
    Json::Null
}

/// Best-effort extraction of a valid scalar top-level `id` property from a
/// rejected request so the caller's pending Promise can still be settled.
/// Nested objects (for example a decoy `id` inside `args`) are never read.
fn extract_safe_id(text: &str) -> Json {
    let bytes = text.as_bytes();
    let mut cursor = skip_ws(bytes, 0);
    if bytes.get(cursor) != Some(&b'{') {
        return Json::Null;
    }
    cursor += 1;
    loop {
        cursor = skip_ws(bytes, cursor);
        match bytes.get(cursor) {
            Some(b'}') | None => return Json::Null,
            Some(b',') => {
                cursor += 1;
            }
            Some(b'"') => {
                let Some(end) = skip_json_string(bytes, cursor) else {
                    return Json::Null;
                };
                let key = match Json::parse(&text[cursor..end]) {
                    Ok(Json::Str(key)) => key,
                    _ => return Json::Null,
                };
                cursor = skip_ws(bytes, end);
                if bytes.get(cursor) != Some(&b':') {
                    return Json::Null;
                }
                cursor = skip_ws(bytes, cursor + 1);
                if key == "id" {
                    return scalar_id_at(text, cursor);
                }
                let Some(next) = skip_json_value(bytes, cursor) else {
                    return Json::Null;
                };
                cursor = next;
            }
            _ => return Json::Null,
        }
    }
}

fn reflection_attempt(method: &str) -> bool {
    method.starts_with('_')
        || method.contains('.')
        || method.contains(':')
        || method.contains('/')
        || method.contains('\\')
        || method.contains('[')
        || method.contains(']')
        || matches!(
            method,
            "constructor"
                | "prototype"
                | "__proto__"
                | "toString"
                | "valueOf"
                | "hasOwnProperty"
                | "then"
                | "apply"
                | "call"
                | "bind"
        )
}

fn argument_error_code(error: &ArgumentError) -> &'static str {
    match error {
        ArgumentError::TooMany { .. } | ArgumentError::Missing { .. } => "invalid_argument_count",
        ArgumentError::WrongType { .. } => "invalid_argument_type",
    }
}

pub struct Bridge {
    service: Service,
    navigation_generation: u64,
    receipts: std::collections::VecDeque<(Json, Json)>,
}

impl Bridge {
    pub fn new(service: Service) -> Self {
        Self {
            service,
            navigation_generation: 1,
            receipts: Default::default(),
        }
    }

    pub fn service(&self) -> &Service {
        &self.service
    }

    pub fn service_mut(&mut self) -> &mut Service {
        &mut self.service
    }

    pub fn into_service(self) -> Service {
        self.service
    }

    pub fn navigation_generation(&self) -> u64 {
        self.navigation_generation
    }

    /// Advance the navigation generation; all older in-flight documents are
    /// rejected from this point on.
    pub fn begin_navigation(&mut self) -> u64 {
        self.service.reset_panel_focus();
        self.receipts.clear();
        self.navigation_generation = self.navigation_generation.wrapping_add(1);
        self.navigation_generation
    }

    /// Dispatch a raw main-frame WebMessage payload with the navigation
    /// generation reported by the host.
    pub fn dispatch_bytes(&mut self, navigation_generation: u64, request: &[u8]) -> Vec<u8> {
        if request.len() > MAX_REQUEST_BYTES {
            let id = std::str::from_utf8(request)
                .map(extract_safe_id)
                .unwrap_or(Json::Null);
            return error_envelope(
                id,
                "request_too_large",
                "bridge request exceeds the maximum size",
            )
            .to_compact()
            .unwrap_or_else(|_| {
                "{\"id\":null,\"error\":{\"code\":\"request_too_large\"}}".to_owned()
            })
            .into_bytes();
        }
        let Ok(text) = std::str::from_utf8(request) else {
            return error_envelope(
                Json::Null,
                "invalid_utf8",
                "bridge request is not valid UTF-8",
            )
            .to_compact()
            .unwrap_or_else(|_| "{\"id\":null,\"error\":{\"code\":\"invalid_utf8\"}}".to_owned())
            .into_bytes();
        };
        self.dispatch_str(navigation_generation, text)
            .to_compact()
            .unwrap_or_else(|_| {
                "{\"id\":null,\"error\":{\"code\":\"serialization_failed\"}}".to_owned()
            })
            .into_bytes()
    }

    pub fn dispatch(&mut self, navigation_generation: u64, request: &str) -> String {
        self.dispatch_str(navigation_generation, request)
            .to_compact()
            .unwrap_or_else(|_| {
                "{\"id\":null,\"error\":{\"code\":\"serialization_failed\"}}".to_owned()
            })
    }

    pub fn dispatch_str(&mut self, navigation_generation: u64, request: &str) -> Json {
        if request.len() > MAX_REQUEST_BYTES {
            return error_envelope(
                extract_safe_id(request),
                "request_too_large",
                "bridge request exceeds the maximum size",
            );
        }
        let message = match Json::parse(request) {
            Ok(message) => message,
            Err(_) => {
                return error_envelope(
                    extract_safe_id(request),
                    "invalid_json",
                    "bridge request is not valid JSON",
                )
            }
        };
        self.dispatch_value(navigation_generation, &message)
    }

    pub fn dispatch_value(&mut self, navigation_generation: u64, message: &Json) -> Json {
        let Some(entries) = message.as_object() else {
            return error_envelope(
                Json::Null,
                "invalid_envelope",
                "bridge request must be a JSON object",
            );
        };
        if entries.len() != 3
            || !entries
                .iter()
                .all(|(key, _)| matches!(key.as_str(), "id" | "method" | "args"))
        {
            let id = message.get("id").map(safe_scalar_id).unwrap_or(Json::Null);
            return error_envelope(
                id,
                "invalid_envelope",
                "bridge request must contain exactly id, method, and args",
            );
        }
        let id = match message.get("id") {
            Some(value @ (Json::Str(_) | Json::Int(_))) => value.clone(),
            _ => {
                return error_envelope(
                    Json::Null,
                    "invalid_envelope",
                    "bridge id must be a string or integer",
                )
            }
        };
        let method = match message.get("method") {
            Some(Json::Str(value)) if !value.is_empty() && value.len() <= MAX_METHOD_LENGTH => {
                value.clone()
            }
            _ => {
                return error_envelope(
                    id,
                    "invalid_envelope",
                    "bridge method must be a non-empty string",
                )
            }
        };
        let args = match message.get("args") {
            Some(Json::Array(values)) => values.clone(),
            _ => {
                return error_envelope(id, "invalid_envelope", "bridge args must be an array");
            }
        };
        if navigation_generation != self.navigation_generation {
            return error_envelope(
                id,
                "stale_navigation",
                "bridge request belongs to a stale navigation generation",
            );
        }
        if args.len() > 64 {
            return error_envelope(id, "invalid_argument_count", "too many bridge arguments");
        }
        if reflection_attempt(&method) {
            return error_envelope(
                id,
                "reflection_rejected",
                "internal method reflection is not allowed",
            );
        }
        let Some(spec) = method_spec(&method) else {
            return error_envelope(id, "unknown_method", "bridge method is not allow-listed");
        };
        let resolved = match resolve_arguments(spec, &args) {
            Ok(values) => values,
            Err(error) => {
                return error_envelope(id, argument_error_code(&error), &error.to_string())
            }
        };
        if method == "get_request_status" {
            let receipt = self
                .receipts
                .iter()
                .rev()
                .find(|(key, _)| key == &resolved[0])
                .map(|(_, value)| value.clone())
                .unwrap_or(Json::Null);
            return Json::object([("id", id), ("result", receipt)]);
        }
        let result = self.service.dispatch(&method, &resolved);
        if let Ok(value) = &result {
            if let Some(ok) = value.bool_at("ok").filter(|_| tracked_request(&method)) {
                let mut receipt = Json::object([
                    ("ok", ok.into()),
                    (
                        "operation_id",
                        value.get("operation_id").cloned().unwrap_or(Json::Null),
                    ),
                    (
                        "committed",
                        value.get("committed").cloned().unwrap_or(Json::Null),
                    ),
                    (
                        "already_current",
                        value.get("already_current").cloned().unwrap_or(Json::Null),
                    ),
                ]);
                let extras: &[&str] = match method.as_str() {
                    "backup_import" => &[
                        "added",
                        "merged",
                        "needs_login",
                        "usage_count",
                        "preferences_applied",
                    ],
                    "backup_export" => &["cancelled", "filename", "count"],
                    _ => &[],
                };
                for &key in extras {
                    if let Some(field) = value.get(key) {
                        receipt.set(key, field.clone());
                    }
                }
                self.receipts.push_back((id.clone(), receipt));
                if self.receipts.len() > 64 {
                    self.receipts.pop_front();
                }
            }
        }
        match result {
            Ok(value) => Json::object([("id", id), ("result", value)]),
            Err(error) => error_envelope(id, error.code, &error.message),
        }
    }
}

fn tracked_request(method: &str) -> bool {
    matches!(
        method,
        "switch"
            | "relay"
            | "backup_import"
            | "backup_export"
            | "credential_import_save"
            | "remote_connection"
    )
}

/// Small document-creation adapter for the desktop panel only. It is never
/// injected into the mobile HTML served by the remote routes.
pub fn bridge_adapter_js() -> String {
    let names = METHODS
        .iter()
        .map(|method| format!("{:?}", method.name))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"/* {marker} */
(() => {{
  'use strict';
  const methods = [{names}];
  const maxRequestBytes = {max_request_bytes};
  const pending = new Map();
  window.addEventListener('nx-panel-rendered', () => {{
    window.chrome?.webview?.postMessage('nx-panel-ready');
  }}, {{once:true}});
  let sequence = 0;
  let destroyed = false;
  const utf8ByteLength = value => {{
    let bytes = 0;
    for (let index = 0; index < value.length; index++) {{
      const code = value.charCodeAt(index);
      if (code < 0x80) {{
        bytes += 1;
      }} else if (code < 0x800) {{
        bytes += 2;
      }} else if (code >= 0xd800 && code <= 0xdbff && index + 1 < value.length
          && value.charCodeAt(index + 1) >= 0xdc00 && value.charCodeAt(index + 1) <= 0xdfff) {{
        bytes += 4;
        index++;
      }} else {{
        bytes += 3;
      }}
    }}
    return bytes;
  }};
  const host = window.chrome && window.chrome.webview;
  const api = {{}};
  for (const method of methods) {{
    api[method] = (...args) => new Promise((resolve, reject) => {{
      if (destroyed) {{
        reject(new Error('bridge_destroyed'));
        return;
      }}
      if (!host || typeof host.postMessage !== 'function') {{
        reject(new Error('bridge_unavailable'));
        return;
      }}
      const id = 'nx-' + (++sequence);
      let payload;
      try {{
        payload = JSON.stringify({{id, method, args}});
      }} catch (error) {{
        reject(error);
        return;
      }}
      if (utf8ByteLength(payload) > maxRequestBytes) {{
        reject(new Error('request_too_large'));
        return;
      }}
      if (pending.size >= 64) {{
        reject(new Error('bridge_busy'));
        return;
      }}
      const read = /^(get_|read_|poll_)/.test(method)
        || ['backup_info','codex_capability','observe_update'].includes(method)
        || method === 'remote_connection' && args[0] === 'status';
      const dialog = ['backup_choose','backup_export','credential_import_choose','choose_program_folder',
        'account_export_credential','install_location'].includes(method);
      const timeout = dialog ? 300000 : read ? 12000 : 90000;
      const timer = setTimeout(() => {{
        if (!pending.delete(id)) return;
        const code = read ? 'bridge_timeout' : 'bridge_result_unknown';
        reject(Object.assign(new Error(code), {{code, requestId:id}}));
      }}, timeout);
      pending.set(id, {{resolve, reject, timer}});
      try {{
        host.postMessage(payload);
      }} catch (error) {{
        pending.delete(id);
        clearTimeout(timer);
        reject(error);
      }}
    }});
  }}
  {qr_input}
  Object.freeze(api);
  const bridge = Object.freeze({{api}});
  try {{
    Object.defineProperty(window, 'pywebview', {{
      value: bridge,
      configurable: false,
      writable: false
    }});
  }} catch (_) {{
    window.pywebview = bridge;
  }}
  if (host && typeof host.addEventListener === 'function') {{
    host.addEventListener('message', event => {{
      let data = event && event.data;
      if (typeof data === 'string') {{
        try {{ data = JSON.parse(data); }} catch (_) {{ return; }}
      }}
      if (!data || typeof data !== 'object' || data.id === undefined) return;
      const entry = pending.get(data.id);
      if (!entry) return;
      pending.delete(data.id);
      clearTimeout(entry.timer);
      if (Object.prototype.hasOwnProperty.call(data, 'error')) {{
        const error = data.error;
        entry.reject(Object.assign(
          new Error(String((error && error.message) || error || 'bridge_error')),
          {{code: error?.code}}
        ));
      }} else {{
        entry.resolve(data.result);
      }}
    }});
  }}
  const destroy = () => {{
    destroyed = true;
    for (const entry of pending.values()) {{
      clearTimeout(entry.timer);
      entry.reject(new Error('bridge_destroyed'));
    }}
    pending.clear();
  }};
  try {{
    Object.defineProperty(window, '__nxBridgeDestroy', {{
      value: destroy,
      configurable: false,
      writable: false
    }});
  }} catch (_) {{
    window.__nxBridgeDestroy = destroy;
  }}
  window.addEventListener('pagehide', destroy);
  window.addEventListener('beforeunload', destroy);
  const ready = () => {{
    try {{ window.dispatchEvent(new Event('pywebviewready')); }} catch (_) {{}}
  }};
  if (document.readyState === 'loading') {{
    window.addEventListener('DOMContentLoaded', () => queueMicrotask(ready), {{once: true}});
  }} else {{
    queueMicrotask(ready);
  }}
}})();
"#,
        qr_input = include_str!("qr_input.js"),
        marker = BRIDGE_ADAPTER_MARKER,
        names = names,
        max_request_bytes = MAX_REQUEST_BYTES
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeCheck {
    pub methods: usize,
    pub implemented: usize,
    pub unavailable: usize,
}

/// Non-interactive contract smoke test used by `--bridge-check` and tests.
pub fn self_check(bridge: &mut Bridge) -> Result<BridgeCheck, String> {
    let generation = bridge.navigation_generation();
    let mut implemented = 0usize;
    let mut unavailable = 0usize;
    for spec in METHODS {
        let request = Json::object([
            ("id", Json::from(format!("self-{}", spec.name))),
            ("method", Json::from(spec.name)),
            ("args", Json::Array(sample_arguments(spec))),
        ]);
        let response = bridge.dispatch_value(generation, &request);
        if response.get("id").is_none()
            || response.get("result").is_none()
            || response.get("error").is_some()
        {
            return Err(format!("{}: invalid response envelope", spec.name));
        }
        let result = response
            .get("result")
            .ok_or_else(|| format!("{}: missing result", spec.name))?;
        if IMPLEMENTED_METHODS.contains(&spec.name) {
            if result.get("error").and_then(Json::as_str) == Some("unavailable_in_stage") {
                return Err(format!(
                    "{}: implemented method reported unavailable",
                    spec.name
                ));
            }
            if spec.name == "get_resume_details" && result.as_array().is_none() {
                return Err("get_resume_details: expected an array".to_owned());
            }
            implemented += 1;
        } else {
            if result.get("ok").and_then(Json::as_bool) != Some(false)
                || result.get("error").and_then(Json::as_str) != Some("unavailable_in_stage")
                || result.get("method").and_then(Json::as_str) != Some(spec.name)
            {
                return Err(format!(
                    "{}: expected explicit unavailable_in_stage",
                    spec.name
                ));
            }
            unavailable += 1;
        }
    }
    let unknown = bridge.dispatch_value(
        generation,
        &Json::object([
            ("id", Json::from("unknown")),
            ("method", Json::from("definitely_not_a_method")),
            ("args", Json::Array(Vec::new())),
        ]),
    );
    if unknown
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Json::as_str)
        != Some("unknown_method")
    {
        return Err("unknown method was not rejected".to_owned());
    }
    Ok(BridgeCheck {
        methods: METHODS.len(),
        implemented,
        unavailable,
    })
}
