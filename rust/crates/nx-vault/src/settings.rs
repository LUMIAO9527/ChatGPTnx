//! Persisted settings schema compatible with `state.json` and `settings`.
//! Invalid data never enables automation.
use crate::atomic::atomic_replace;
use crate::error::Result;
use crate::json::Json;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

const LEGACY: [&str; 1] = ["orca_relay"];
const BOOLEANS: [&str; 7] = [
    "autostart",
    "auto_relay",
    "early_anchor",
    "task_continuation",
    "notify_low",
    "notify_reset_expiry",
    "notify_credential",
];
const ENUMS: [(&str, &[&str]); 3] = [
    ("appearance", &["system", "light", "dark"]),
    ("window_material", &["glass", "solid"]),
    ("resume_transport", &["desktop_bridge", "desktop_ui"]),
];
const RANGES: [(&str, i64, i64); 3] = [
    ("poll_minutes", 1, 1440),
    ("query_timeout", 5, 180),
    ("query_workers", 1, 2),
];
const LIST_KEYS: [&str; 2] = ["auto_relay_excluded", "early_anchor_accounts"];
const STATE_KEYS: [&str; 15] = [
    "settings",
    "cache",
    "account_meta",
    "usage",
    "usage_revision",
    "usage_archive",
    "login",
    "adding",
    "reauth",
    "subscriptions",
    "hotkeys",
    "reset_expiry_notices",
    "relay_wait",
    "relay_pick",
    "model_refusals",
];

pub fn default_settings() -> Json {
    Json::object([
        ("appearance", Json::from("system")),
        ("window_material", Json::from("glass")),
        ("autostart", Json::from(false)),
        ("auto_relay", Json::from(false)),
        ("auto_relay_excluded", Json::Array(Vec::new())),
        ("terminal_profiles", Json::from("")),
        ("early_anchor", Json::from(false)),
        ("early_anchor_accounts", Json::Array(Vec::new())),
        ("task_continuation", Json::from(true)),
        ("resume_message", Json::from("继续")),
        ("resume_transport", Json::from("desktop_ui")),
        ("resume_source_thread_id", Json::from("")),
        ("notify_low", Json::from(false)),
        ("notify_reset_expiry", Json::from(true)),
        ("notify_credential", Json::from(true)),
        ("poll_minutes", Json::Int(10)),
        ("query_timeout", Json::Int(45)),
        ("query_workers", Json::Int(2)),
    ])
}

pub fn valid_setting(key: &str, value: &Json) -> bool {
    if key == "resume_message" {
        return match value {
            Json::Str(text) => {
                let length = text.chars().count();
                text.trim() == text
                    && (1..=200).contains(&length)
                    && !text.chars().any(char::is_control)
            }
            _ => false,
        };
    }
    if key == "terminal_profiles" {
        return match value {
            Json::Str(text) => {
                text.chars().count() <= 2048
                    && (text.is_empty() || !text.chars().any(char::is_control))
            }
            _ => false,
        };
    }
    if key == "resume_source_thread_id" {
        return match value {
            Json::Str(text) => text.is_empty() || is_uuid(text),
            _ => false,
        };
    }
    if LIST_KEYS.contains(&key) {
        return match value {
            Json::Array(items) => items.iter().all(|item| item.as_str().is_some()),
            _ => false,
        };
    }
    if let Some((_, allowed)) = ENUMS.iter().find(|(name, _)| *name == key) {
        return value.as_str().is_some_and(|text| allowed.contains(&text));
    }
    if let Some((_, low, high)) = RANGES.iter().find(|(name, _, _)| *name == key) {
        return value
            .as_i64()
            .is_some_and(|number| (*low..=*high).contains(&number));
    }
    if BOOLEANS.contains(&key) || matches!(default_settings().get(key), Some(Json::Bool(_))) {
        return value.as_bool().is_some();
    }
    false
}

fn is_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 8 | 13 | 18 | 23) {
            if *byte != b'-' {
                return false;
            }
        } else if !matches!(byte, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    true
}

fn dedupe_limited(items: &Json) -> Json {
    let mut seen = HashSet::new();
    let mut output = Vec::new();
    if let Some(values) = items.as_array() {
        for value in values {
            if let Some(text) = value.as_str() {
                if !text.is_empty() && seen.insert(text.to_owned()) {
                    output.push(Json::from(text));
                    if output.len() == 100 {
                        break;
                    }
                }
            }
        }
    }
    Json::Array(output)
}

pub fn normalize_settings(raw: &Json) -> Json {
    let mut settings = default_settings();
    if let Some(entries) = raw.as_object() {
        for (key, value) in entries {
            if LEGACY.contains(&key.as_str()) {
                continue;
            }
            if valid_setting(key, value) {
                settings.set(key, value.clone());
            } else if matches!(
                key.as_str(),
                "auto_relay" | "task_continuation" | "early_anchor"
            ) {
                settings.set(key, Json::Bool(false));
            }
        }
    }
    for key in LIST_KEYS {
        if let Some(value) = settings.get(key) {
            let normalized = dedupe_limited(value);
            settings.set(key, normalized);
        }
    }
    settings
}

/// Normalize a persisted `state.json` document, dropping unknown keys and
/// applying the same settings schema as the main application.
pub fn normalize_state_document(raw: &Json) -> Json {
    let mut state = Json::object([] as [(&str, Json); 0]);
    if let Some(entries) = raw.as_object() {
        for (key, value) in entries {
            if STATE_KEYS.contains(&key.as_str()) && key != "settings" {
                state.set(key, value.clone());
            }
        }
    }
    let settings_source = raw.get("settings").cloned().unwrap_or(Json::Null);
    state.set("settings", normalize_settings(&settings_source));
    if !matches!(state.get("cache"), Some(Json::Object(_))) {
        state.set(
            "cache",
            Json::object([
                ("updated", Json::Null),
                ("current", Json::Null),
                ("accounts", Json::Array(Vec::new())),
            ]),
        );
    }
    for key in [
        "account_meta",
        "usage",
        "usage_archive",
        "subscriptions",
        "hotkeys",
    ] {
        if !matches!(state.get(key), Some(Json::Object(_))) {
            state.set(key, Json::object([] as [(&str, Json); 0]));
        }
    }
    for key in [
        "usage_revision",
        "login",
        "adding",
        "reauth",
        "relay_pick",
        "relay_wait",
        "reset_expiry_notices",
        "model_refusals",
    ] {
        if state.get(key).is_none() {
            let default = if key == "usage_revision" {
                Json::Int(0)
            } else {
                Json::Null
            };
            state.set(key, default);
        }
    }
    state
}

pub fn read_state(path: &Path) -> Result<Json> {
    let raw = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(normalize_state_document(&Json::object(
                [] as [(&str, Json); 0]
            )))
        }
        Err(error) => return Err(error.into()),
    };
    let document = match Json::parse_bytes(&raw) {
        Ok(value @ Json::Object(_)) => value,
        _ => {
            return Ok(normalize_state_document(&Json::object(
                [] as [(&str, Json); 0]
            )))
        }
    };
    Ok(normalize_state_document(&document))
}

pub fn write_state(path: &Path, state: &Json) -> Result<()> {
    let bytes = state.to_pretty()?.into_bytes();
    atomic_replace(path, &bytes, false)
}

pub fn settings_from_state(state: &Json) -> Json {
    normalize_settings(state.get("settings").unwrap_or(&Json::Null))
}

pub fn settings_to_state(state: &mut Json, settings: &Json) {
    state.set("settings", normalize_settings(settings));
}
