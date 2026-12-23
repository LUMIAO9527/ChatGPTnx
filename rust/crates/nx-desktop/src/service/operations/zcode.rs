//! Only explicitly bound Coding Plan grants may be used online.
use super::*;
use nx_providers::refresh_schedule::Role;
use nx_vault::credential::{
    decode_credential_bytes, encode_credential_bytes, is_lower_hex_64, FORMAT_KEY,
};
#[derive(Default)]
pub(super) struct Probe {
    work: Option<std::thread::JoinHandle<()>>,
    last: Option<i64>,
    queued: Option<Option<String>>,
}
impl Probe {
    pub(super) fn refresh(
        &mut self,
        home: &Path,
        data: &Path,
        now: i64,
        force: bool,
        target: Option<&str>,
    ) {
        if target.is_some_and(|s| !s.starts_with("zcode:grant:")) {
            return;
        }
        if self.work.as_ref().is_some_and(|w| !w.is_finished()) {
            if force {
                self.queued = Some(target.map(str::to_owned));
            }
            return;
        }
        let pending = self.queued.take();
        let target = if force {
            target.map(str::to_owned)
        } else {
            pending.clone().flatten()
        };
        let force = force || pending.is_some();
        if !force && Role::Active.fresh(now, self.last) {
            return;
        }
        self.last = Some(now);
        let data = data.to_owned();
        let cache = home.join(".zcode/v2/coding-plan-cache.json");
        self.work = Some(std::thread::spawn(move || {
            let bound = std::env::var("NX_ZCODE_PLAN_PROVIDER")
                .ok()
                .zip(std::env::var("NX_ZCODE_PLAN_KEY").ok());
            let _ = update(
                &data,
                &cache,
                now,
                force,
                target.as_deref(),
                bound,
                |provider, key| {
                    let res = crate::quota_net::zcode_plan(provider, key).ok()?;
                    if res.status == 401 {
                        return Some(Json::Null);
                    }
                    if res.status != 200 {
                        return None;
                    }
                    parse_reply(&res.body)
                },
            );
        }));
    }
}
fn parse_reply(body: &[u8]) -> Option<Json> {
    Json::parse_bytes(body)
        .ok()
        .filter(|v| v.as_object().is_some())
}
fn id(provider: &str, key: &str) -> Option<String> {
    if !matches!(provider, "zai" | "bigmodel")
        || key.is_empty()
        || key.len() > 8192
        || !key.bytes().all(|v| v.is_ascii_graphic())
    {
        return None;
    }
    Some(nx_vault::sha256::digest_hex(
        format!("nx-plan:{provider}:{key}").as_bytes(),
    ))
}
fn limits(v: &Json, at: i64) -> Option<Json> {
    if v.bool_at("success") == Some(false) {
        return None;
    }
    let mut buckets = vec![];
    for item in v.get("data").unwrap_or(v).get("limits")?.as_array()? {
        let window = match (
            item.str_at("type"),
            item.int_at("unit"),
            item.int_at("number"),
        ) {
            (Some("TOKENS_LIMIT"), Some(6), _) => "weekly",
            (Some("TOKENS_LIMIT"), Some(3), Some(5)) => "5h",
            (Some("TIME_LIMIT"), Some(5), Some(1)) => "mcp",
            _ => continue,
        };
        let Some(used) = item
            .number_at("percentage")
            .filter(|v| (0.0..=100.0).contains(v))
        else {
            continue;
        };
        let mut bucket = Json::object([
            ("window", window.into()),
            ("remaining_fraction", Json::Float((100.0 - used) / 100.0)),
        ]);
        if let Some(n) = item
            .int_at("nextResetTime")
            .filter(|n| (1..4102444800000).contains(n))
        {
            bucket.set(
                "reset_time",
                Json::Int(if n < 100000000000 { n * 1000 } else { n }),
            );
        }
        buckets.push(bucket);
    }
    if buckets.is_empty() {
        return None;
    }
    Some(Json::object([
        ("updated_at", at.into()),
        (
            "groups",
            Json::Array(vec![Json::object([
                ("name", "".into()),
                ("buckets", Json::Array(buckets)),
            ])]),
        ),
    ]))
}
fn reopen(path: &Path, expected: &str) -> Option<(String, String)> {
    let wrapped = logs::source(path.into())?;
    if wrapped.int_at(FORMAT_KEY) != Some(1) {
        return None;
    }
    let bytes = decode_credential_bytes(&wrapped.to_bytes().ok()?).ok()?;
    let grant = Json::parse_bytes(&bytes).ok()?;
    let p = grant.str_at("provider")?;
    let k = grant.str_at("nx_plan_key_v1")?;
    (id(p, k)? == expected).then(|| (p.into(), k.into()))
}
fn update(
    data: &Path,
    cache: &Path,
    now: i64,
    force: bool,
    target: Option<&str>,
    bound: Option<(String, String)>,
    mut fetch: impl FnMut(&str, &str) -> Option<Json>,
) -> Option<()> {
    let path = data.join("zcode-plans.json");
    let mut plans = if path.exists() {
        logs::source(path.clone())?
    } else {
        Json::Object(vec![])
    };
    let original = plans.clone();
    let current = bound.as_ref().and_then(|(p, k)| id(p, k));
    if let Some(key) = &current {
        if plans.get(key).is_none() {
            plans.set(key, Json::Object(vec![]));
        }
    } else if let Some(c) = logs::source(cache.into()) {
        let at = c.int_at("updatedAt").unwrap_or_default();
        if let Some(q) = limits(
            c.get("quota").unwrap_or(&c),
            if at > 100000000000 { at / 1000 } else { at },
        ) {
            plans.set("cache", Json::object([("quota", q)]));
        }
    }
    for (hash, row) in plans.as_object_mut()? {
        if !is_lower_hex_64(hash) {
            continue;
        }
        let active = Role::for_account(hash.as_str(), current.as_deref(), None) == Role::Active;
        row.set("active", active.into());
        if target.is_some_and(|t| t != format!("zcode:grant:{hash}")) || !force && !active {
            continue;
        }
        let path = data.join(format!("zcode-{hash}.dpapi"));
        let Some((p, k)) = (if active {
            bound.clone()
        } else {
            reopen(&path, hash)
        }) else {
            row.set("status", "reauth".into());
            continue;
        };
        match fetch(&p, &k) {
            Some(Json::Null) => {
                if nx_vault::atomic::assert_safe_path(&path).is_ok() {
                    let _ = fs::remove_file(path);
                }
                row.set("status", "reauth".into());
            }
            Some(value) if limits(&value, now).is_some() => {
                let q = limits(&value, now)?;
                if active && reopen(&path, hash).is_none() {
                    let doc = Json::object([
                        ("provider", p.as_str().into()),
                        ("nx_plan_key_v1", k.as_str().into()),
                    ]);
                    let raw = encode_credential_bytes(&doc.to_bytes().ok()?).ok()?;
                    nx_vault::atomic::atomic_replace(&path, &raw, true).ok()?;
                }
                row.set("quota", q);
                row.set("status", "ready".into());
            }
            _ => row.set("status", "failed".into()),
        }
    }
    if original != plans {
        let bytes = plans.to_bytes().ok()?;
        if bytes.len() > 2097152 {
            return None;
        }
        nx_vault::atomic::atomic_replace(&path, &bytes, true).ok()?;
    }
    Some(())
}
pub(super) fn enrich(data: &Path, rows: &mut Vec<Json>, available: &mut Json) {
    let Some(plans) = logs::source(data.join("zcode-plans.json")) else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let mut out = vec![];
    for (key, entry) in plans.as_object().unwrap_or_default() {
        let cache = key == "cache";
        if !cache && !is_lower_hex_64(key) {
            continue;
        }
        let mut quota = entry.get("quota").cloned().unwrap_or(Json::Object(vec![]));
        let stale = cache
            || entry.str_at("status") != Some("ready")
            || quota
                .int_at("updated_at")
                .is_none_or(|t| !(0..300).contains(&(now - t)));
        quota.set("stale", stale.into());
        let mut row = Json::object([
            ("platform", "zcode".into()),
            ("id", format!("zcode:grant:{key}").into()),
            ("grant_only", (!cache).into()),
            ("device_total", cache.into()),
            ("included", false.into()),
            (
                "name",
                if cache {
                    "本机套餐快照".into()
                } else {
                    format!("套餐授权 · {}", &key[..8]).into()
                },
            ),
            ("quota", quota),
            ("stale", stale.into()),
            (
                "wallet_status",
                entry.str_at("status").unwrap_or("cached").into(),
            ),
        ]);
        if entry.get("quota").is_none() {
            row.remove("quota");
        }
        if !cache {
            row.set("active", entry.bool_at("active").unwrap_or(false).into());
        }
        out.push(row);
    }
    if out.is_empty() {
        return;
    }
    available.set("zcode", true.into());
    if let Some(r) = rows.iter_mut().find(|r| r.str_at("id") == Some("zcode")) {
        r.remove("quota");
    }
    rows.retain(|r| r.str_at("id") != Some("zcode") || r.get("tokens").is_some());
    rows.extend(
        crate::service::project_usage_report(&Json::object([("rows", Json::Array(out))]))
            .get("rows")
            .and_then(Json::as_array)
            .unwrap_or_default()
            .iter()
            .cloned(),
    );
}
#[test]
fn plan_reopens_only_the_bound_provider() {
    let dir = std::env::temp_dir().join(format!("nx-plans-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let cache = dir.join("empty");
    let quota = Json::parse(
        r#"{"data":{"limits":[{"type":"TOKENS_LIMIT","unit":3,"number":5,"percentage":27}]}}"#,
    )
    .unwrap();
    for p in ["zai", "bigmodel"] {
        update(
            &dir,
            &cache,
            1,
            false,
            None,
            Some((p.into(), "sample".into())),
            |host, _| {
                assert_eq!(host, p);
                Some(quota.clone())
            },
        )
        .unwrap();
    }
    let key = id("zai", "sample").unwrap();
    let mut calls = 0;
    update(
        &dir,
        &cache,
        2,
        true,
        Some(&format!("zcode:grant:{key}")),
        None,
        |host, k| {
            calls += 1;
            assert_eq!(host, "zai");
            assert_eq!(k, "sample");
            Some(quota.clone())
        },
    )
    .unwrap();
    assert_eq!(calls, 1);
    assert!(id("untrusted", "sample").is_none());
    assert!(parse_reply(b"null").is_none());
    update(
        &dir,
        &cache,
        3,
        false,
        None,
        Some(("zai".into(), "new-sample".into())),
        |_, _| parse_reply(b"null"),
    )
    .unwrap();
    let mut rows = vec![];
    enrich(&dir, &mut rows, &mut Json::Object(vec![]));
    assert!(rows
        .iter()
        .any(|r| r.str_at("wallet_status") == Some("failed") && r.get("quota").is_none()));
    assert!(reopen(&dir.join(format!("zcode-{key}.dpapi")), &key).is_some());
    fs::remove_dir_all(dir).unwrap();
}
