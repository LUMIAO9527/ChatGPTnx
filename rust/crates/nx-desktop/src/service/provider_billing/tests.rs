use super::*;
use crate::bridge::Bridge;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;

const KEY: &str = "fake-phase-2b-test-key";

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(nx_vault::random_hex(8)))
    }

    fn store(&self) -> Store {
        let store = Store::new(self.0.join("store"), self.0.join("codex")).unwrap();
        store.ensure_layout().unwrap();
        store
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn call(bridge: &mut Bridge, method: &str, args: Vec<Json>) -> Json {
    let generation = bridge.navigation_generation();
    let response = bridge.dispatch_value(
        generation,
        &Json::object([
            ("id", "fixture".into()),
            ("method", method.into()),
            ("args", Json::Array(args)),
        ]),
    );
    assert!(!String::from_utf8(response.to_bytes().unwrap())
        .unwrap()
        .contains(KEY));
    response
        .get("result")
        .unwrap_or_else(|| panic!("{method}: {response:?}"))
        .clone()
}

fn statement() -> Json {
    Json::parse(
        r#"{
      "account":"fixture@example.test","start":"2026-12-21","end":"2027-01-21",
      "provider":"openai","region":"intl","currency":"USD","capture":"complete","paid":"20",
      "usage":[{
        "date":"2026-12-22","model":"gpt-6.3-astra","model_provider":"openai","market":"intl",
        "funding":"subscription","tier":"standard_up_to_272k",
        "tokens":{"input":1000000,"output":1000000,"cache_read":0,"cache_write":0,
                  "cache_write_5m":0,"cache_write_30m":0,"cache_write_1h":0,"cache_write_12h":0}
      }]
    }"#,
    )
    .unwrap()
}

#[test]
fn provider_refresh_reports_refresh_in_progress_at_concurrency_limit() {
    let root = Temp::new();
    let store = root.store();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let client = ProviderClient::loopback(store.data_dir(), listener.local_addr().unwrap().port());
    let mut billing = Billing::load(&store, client).unwrap();
    let bound = billing
        .bind(
            &store,
            &Json::object([
                ("provider", "deepseek".into()),
                ("account", "wallet A".into()),
                ("credential", KEY.into()),
            ]),
        )
        .unwrap();
    let finish: Vec<_> = (0..MAX_RUNNING)
        .map(|_| {
            let (sender, receiver) = std::sync::mpsc::channel::<()>();
            billing.retired.push(std::thread::spawn(move || {
                let _ = receiver.recv();
                Refresh {
                    status: Status::Network,
                    snapshot: None,
                }
            }));
            sender
        })
        .collect();

    let mut service = Service::new().with_store(store);
    service.provider_billing = Some(billing);
    let mut bridge = Bridge::new(service);
    let result = call(
        &mut bridge,
        "provider_refresh",
        vec![bound.str_at("id").unwrap().into()],
    );
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.str_at("error"), Some("refresh_in_progress"));
    drop(finish);
}

#[test]
fn provider_bridge_loopback_bind_refresh_unbind_and_savings() {
    let root = Temp::new();
    let store = root.store();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let client = ProviderClient::loopback(store.data_dir(), listener.local_addr().unwrap().port());
    let mut service = Service::new().with_store(store.clone());
    service.provider_billing = Some(Billing::load(&store, client.clone()).unwrap());
    let mut bridge = Bridge::new(service);
    let bound = call(
        &mut bridge,
        "provider_bind",
        vec![Json::object([
            ("provider", "deepseek".into()),
            ("account", "wallet A".into()),
            ("credential", KEY.into()),
        ])],
    );
    let id = bound.str_at("id").unwrap().to_owned();
    assert_eq!(bound.bool_at("ok"), Some(true));
    assert_eq!(
        call(&mut bridge, "provider_refresh", vec![id.as_str().into()]).bool_at("ok"),
        Some(true)
    );
    assert!(
        !fs::read_to_string(store.data_dir().join("provider-accounts.json"))
            .unwrap()
            .contains(KEY)
    );

    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let (mut stream, _) = loop {
        match listener.accept() {
            Ok(connection) => break connection,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("mock connection: {e}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut request = BufReader::new(&mut stream);
    let mut headers = String::new();
    loop {
        let start = headers.len();
        assert_ne!(request.read_line(&mut headers).unwrap(), 0);
        if &headers[start..] == "\r\n" {
            break;
        }
    }
    assert!(headers.starts_with("GET /user/balance HTTP/1.1"));
    assert!(headers.lines().any(|line| line
        .split_once(':')
        .is_some_and(|(k, v)| k.eq_ignore_ascii_case("authorization")
            && v.trim().strip_prefix("Bearer ") == Some(KEY))));
    let body = r#"{"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"120.25","granted_balance":"20.25","topped_up_balance":"100"}]}"#;
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    drop(stream);

    let rows = loop {
        let data = call(&mut bridge, "get_data", vec![false.into()]);
        let rows = data
            .get("provider_accounts")
            .and_then(Json::as_array)
            .unwrap();
        if rows[0].bool_at("refreshing") == Some(false) {
            break rows.to_vec();
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(rows[0].str_at("status"), Some("fresh"));
    let wallets = rows[0]
        .get_path(&["snapshot", "wallets"])
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(
        wallets[0].get("available").unwrap().str_at("amount"),
        Some("120.25")
    );
    assert_eq!(
        Billing::load(&store, client.clone()).unwrap().entries.len(),
        1
    );
    assert_eq!(
        call(&mut bridge, "provider_unbind", vec![id.into()]).bool_at("ok"),
        Some(true)
    );
    assert!(Billing::load(&store, client).unwrap().entries.is_empty());
    assert!(call(&mut bridge, "get_data", vec![])
        .get("provider_accounts")
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());

    let mut input = statement();
    input.set("save", true.into());
    let savings = call(&mut bridge, "provider_savings", vec![input]);
    assert_eq!(savings.str_at("status"), Some("complete"));
    assert_eq!(
        savings.get("api_equivalent").unwrap().str_at("amount"),
        Some("48")
    );
    assert_eq!(
        savings.get("difference").unwrap().str_at("amount"),
        Some("28")
    );
    let again = call(
        &mut bridge,
        "provider_savings",
        vec![Json::object([("account", "fixture@example.test".into())])],
    );
    assert_eq!(again, savings);
}

#[test]
fn provider_savings_marks_unpriced_usage_without_filling_zero() {
    let root = Temp::new();
    let store = root.store();
    let mut input = statement();
    let mut priced = input.get("usage").unwrap().as_array().unwrap()[0].clone();
    let matched = priced.clone();
    priced.set("model", "no-such-model".into());
    input.set("usage", vec![matched, priced.clone()].into());
    let partial = savings::query(&store, &input).unwrap();
    assert_eq!(partial.str_at("status"), Some("partial"));
    assert_eq!(partial.str_at("priced_tokens"), Some("2000000"));
    assert_eq!(partial.str_at("observed_tokens"), Some("4000000"));
    assert_eq!(partial.get("difference"), Some(&Json::Null));
    input.set("allocated_paid", "10".into());
    assert_eq!(
        savings::query(&store, &input)
            .unwrap()
            .str_at("difference_scope"),
        Some("covered")
    );
    input.set("usage", vec![priced].into());
    let unavailable = savings::query(&store, &input).unwrap();
    assert_eq!(unavailable.str_at("status"), Some("unavailable"));
    assert_eq!(unavailable.get("api_equivalent"), Some(&Json::Null));
}

#[test]
fn provider_savings_counts_unattributed_usage_and_bounds_positive_savings() {
    let root = Temp::new();
    let store = root.store();
    let mut input = statement();
    let covered = input.get("usage").unwrap().as_array().unwrap()[0].clone();
    let mut unknown = covered.clone();
    unknown.set("funding", "unknown".into());
    let mut outside = unknown.clone();
    outside.set("date", "2027-01-21".into());
    let mut direct = covered.clone();
    direct.set("funding", "api".into());
    input.set("usage", vec![covered, unknown, outside, direct].into());
    let partial = savings::query(&store, &input).unwrap();
    assert_eq!(partial.str_at("status"), Some("partial"));
    assert_eq!(partial.bool_at("sampled"), Some(false));
    assert_eq!(partial.str_at("priced_tokens"), Some("2000000"));
    assert_eq!(partial.str_at("observed_tokens"), Some("4000000"));
    assert_eq!(partial.str_at("unattributed_tokens"), Some("2000000"));
    assert_eq!(partial.get("difference"), Some(&Json::Null));
    assert_eq!(
        partial.get("minimum_savings").unwrap().str_at("amount"),
        Some("28")
    );
    for paid in [Json::Null, "48".into(), "49".into()] {
        input.set("paid", paid);
        assert_eq!(
            savings::query(&store, &input)
                .unwrap()
                .get("minimum_savings"),
            Some(&Json::Null)
        );
    }
}

#[test]
fn provider_copilot_cached_report_preserves_period_at_utc_rollover() {
    use nx_providers::{AiCreditReport, BillingScope, Date, Period};
    let january = UNIX_EPOCH + Duration::from_secs(1_798_761_600);
    let december = january - Duration::from_secs(1);
    let scope = BillingScope::Personal(Account {
        provider: Provider::GitHub,
        product: Product::Copilot,
        region: Region::International,
        account_id: "fixture".into(),
    });
    let report = BalanceSnapshot {
        scope,
        captured_at: december,
        source: "fixture",
        freshness: Freshness::DelayedBilling {
            provider_data_at: None,
        },
        stale: true,
        available_for_api: None,
        wallets: vec![],
        quota_windows: vec![],
        ai_credit_usage: Some(AiCreditReport {
            username: "fixture".into(),
            period: Period {
                start: Date::new(2026, 12, 1).unwrap(),
                end: Date::new(2027, 1, 1).unwrap(),
            },
            items: vec![],
        }),
    };
    assert_eq!(
        snapshot(&report, december)
            .get("billing")
            .unwrap()
            .bool_at("current_period"),
        Some(true)
    );
    let projected = snapshot(&report, january);
    let billing = projected.get("billing").unwrap();
    assert_eq!(billing.bool_at("current_period"), Some(false));
    assert_eq!(billing.str_at("start"), Some("2026-12-01"));
    assert_eq!(billing.str_at("end"), Some("2027-01-01"));
    assert_eq!(projected.bool_at("stale"), Some(true));
}
