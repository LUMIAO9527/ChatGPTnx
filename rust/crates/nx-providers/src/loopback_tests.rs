use super::*;
use crate::*;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

const DEEPSEEK: &str = r#"{"is_available":true,"balance_infos":[
    {"currency":"CNY","total_balance":"110.00","granted_balance":"10.00","topped_up_balance":"100.00"},
    {"currency":"USD","total_balance":"12.345678901234","granted_balance":"2.345678901234","topped_up_balance":"10.00"}]}"#;
const KIMI: &str = r#"{"code":0,"status":true,"data":{
    "available_balance":4.23e0,"cash_balance":-0.125,"voucher_balance":4.23}}"#;

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("nx-providers-{}", nx_vault::random_hex(16))))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        if self.0.exists() {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

fn listener() -> TcpListener {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn client(root: &TestRoot, listener: &TcpListener) -> ProviderClient {
    ProviderClient::loopback(&root.0, listener.local_addr().unwrap().port())
}

fn account(provider: Provider, region: Region, id: &str) -> Account {
    Account {
        provider,
        product: if provider == Provider::GitHub {
            Product::Copilot
        } else {
            Product::Api
        },
        region,
        account_id: id.to_owned(),
    }
}

fn incoming(listener: &TcpListener) -> (TcpStream, String) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(stream);
                let mut headers = String::new();
                loop {
                    let start = headers.len();
                    assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
                    if &headers[start..] == "\r\n" {
                        return (reader.into_inner(), headers);
                    }
                }
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5))
            }
            Err(error) => panic!("missing mock request ({})", error.kind()),
        }
    }
}

fn respond(mut stream: TcpStream, status: u16, headers: &str, body: &str) {
    write!(
        stream,
        "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn assert_bearer(headers: &str, bearer: &str) {
    assert!(headers.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("authorization")
                && value.trim().strip_prefix("Bearer ") == Some(bearer)
        })
    }));
}

fn money(currency: Currency, amount: &str) -> Money {
    Money {
        currency,
        amount: Decimal::parse(amount).unwrap(),
    }
}

#[test]
fn deepseek_parallel_accounts_and_currency_values_are_isolated() {
    let root = TestRoot::new();
    let server = listener();
    let client = client(&root, &server);
    let account_a = account(Provider::DeepSeek, Region::International, "a");
    let account_b = account(Provider::DeepSeek, Region::International, "b");
    let a = client.bind(account_a.clone(), "fixture-ds-a").unwrap();
    let b = client.bind(account_b.clone(), "fixture-ds-b").unwrap();

    thread::scope(|threads| {
        let a_worker = threads.spawn(|| client.read_snapshot(&a));
        let b_worker = threads.spawn(|| client.read_snapshot(&b));
        // Both requests must arrive before either receives a response.
        let requests = [incoming(&server), incoming(&server)];
        let mut seen = Vec::new();
        for (stream, headers) in requests {
            assert!(headers.starts_with("GET /user/balance HTTP/1.1\r\n"));
            let is_a = headers.contains("fixture-ds-a");
            let bearer = if is_a { "fixture-ds-a" } else { "fixture-ds-b" };
            assert_bearer(&headers, bearer);
            seen.push(is_a);
            let payload = if is_a {
                DEEPSEEK.to_owned()
            } else {
                DEEPSEEK.replace("110.00", "210.00")
            };
            respond(stream, 200, "", &payload);
        }
        assert_ne!(seen[0], seen[1]);
        let a = a_worker.join().unwrap().snapshot.unwrap();
        let b = b_worker.join().unwrap().snapshot.unwrap();
        assert_eq!(a.scope, BillingScope::KeyWallet(account_a));
        assert_eq!(b.scope, BillingScope::KeyWallet(account_b));
        assert_eq!(a.wallets[0].available, money(Currency::Cny, "110"));
        assert_eq!(b.wallets[0].available, money(Currency::Cny, "210"));
        assert_eq!(
            a.wallets[1].available,
            money(Currency::Usd, "12.345678901234")
        );
        assert_eq!(
            a.wallets[1].granted,
            Some(money(Currency::Usd, "2.345678901234"))
        );
        assert_eq!(a.wallets[1].purchased, Some(money(Currency::Usd, "10")));
    });
}

#[test]
fn moonshot_regional_grants_share_account_id_and_refresh_in_parallel() {
    let root = TestRoot::new();
    let server = listener();
    let client = client(&root, &server);
    let cn = account(Provider::Moonshot, Region::China, "a");
    let intl = account(Provider::Moonshot, Region::International, "a");
    assert_eq!(
        official::request(&cn, SystemTime::now())
            .unwrap()
            .route
            .host,
        "api.moonshot.cn"
    );
    assert_eq!(
        official::request(&intl, SystemTime::now())
            .unwrap()
            .route
            .host,
        "api.moonshot.ai"
    );
    let a = client.bind(cn, "fixture-kimi-cn").unwrap();
    let b = client.bind(intl, "fixture-kimi-intl").unwrap();

    thread::scope(|threads| {
        let a_worker = threads.spawn(|| client.read_snapshot(&a));
        let b_worker = threads.spawn(|| client.read_snapshot(&b));
        let requests = [incoming(&server), incoming(&server)];
        let mut seen = Vec::new();
        for (stream, headers) in requests {
            assert!(headers.starts_with("GET /v1/users/me/balance HTTP/1.1\r\n"));
            let is_cn = headers.contains("fixture-kimi-cn");
            assert_bearer(
                &headers,
                if is_cn {
                    "fixture-kimi-cn"
                } else {
                    "fixture-kimi-intl"
                },
            );
            seen.push(is_cn);
            respond(stream, 200, "", KIMI);
        }
        assert_ne!(seen[0], seen[1]);
        let a = a_worker.join().unwrap().snapshot.unwrap();
        let b = b_worker.join().unwrap().snapshot.unwrap();
        assert_eq!(a.source, "https://platform.kimi.com/docs/api/balance");
        assert_eq!(b.source, "https://platform.kimi.ai/docs/api/balance");
        assert_eq!(a.wallets[0].purchased, Some(money(Currency::Cny, "-0.125")));
        assert_eq!(b.wallets[0].purchased, Some(money(Currency::Usd, "-0.125")));
        assert_eq!(b.wallets[0].granted, Some(money(Currency::Usd, "4.23")));
        assert_eq!(a.wallets[0].available, money(Currency::Cny, "4.23"));
        assert_eq!(a.available_for_api, Some(true));
    });
}

#[test]
fn one_in_flight_request_per_bound_grant() {
    let root = TestRoot::new();
    let server = listener();
    let client = client(&root, &server);
    let a = client
        .bind(
            account(Provider::DeepSeek, Region::China, "a"),
            "fixture-one-flight",
        )
        .unwrap();

    thread::scope(|threads| {
        let first = threads.spawn(|| client.read_snapshot(&a));
        let (stream, _) = incoming(&server);
        let second_client = ProviderClient::loopback(&root.0, server.local_addr().unwrap().port());
        let connection = &a;
        let second = threads.spawn(move || second_client.read_snapshot(connection));
        let state = client
            .accounts
            .lock()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .clone();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let participants = Arc::strong_count(state.lock().unwrap().flight.as_ref().unwrap());
            if participants >= 3 {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        respond(stream, 200, "", DEEPSEEK);
        assert_eq!(first.join().unwrap(), second.join().unwrap());
        assert_eq!(
            server.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    });
}

fn next_mock(
    server: &TcpListener,
    client: &ProviderClient,
    connection: &Connection,
    status: u16,
    headers: &str,
    body: &str,
) -> Refresh {
    thread::scope(|threads| {
        let worker = threads.spawn(|| client.read_snapshot(connection));
        let (stream, _) = incoming(server);
        respond(stream, status, headers, body);
        worker.join().unwrap()
    })
}

#[test]
fn unauthorized_revokes_only_own_grant_and_preserves_last_seen() {
    let root = TestRoot::new();
    let server = listener();
    let client = client(&root, &server);
    let a = client
        .bind(
            account(Provider::DeepSeek, Region::China, "a"),
            "fixture-revoke-a",
        )
        .unwrap();
    let b = client
        .bind(
            account(Provider::DeepSeek, Region::China, "b"),
            "fixture-revoke-b",
        )
        .unwrap();
    let bound_files: Vec<_> = fs::read_dir(root.0.join("provider-credentials-v1"))
        .unwrap()
        .flat_map(|entry| fs::read_dir(entry.unwrap().path()).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| fs::read(path).unwrap())
        .collect();
    assert_eq!(bound_files.len(), 2);
    for raw in bound_files {
        let text = String::from_utf8(raw).unwrap();
        assert!(text.contains("dpapi-current-user"));
        assert!(!text.contains("fixture-revoke"));
    }
    let fresh = next_mock(&server, &client, &a, 200, "", DEEPSEEK)
        .snapshot
        .unwrap();
    let rejected = next_mock(&server, &client, &a, 401, "", "ignored");
    assert_eq!(rejected.status, Status::Reauthorize);
    let stale = rejected.snapshot.unwrap();
    assert!(stale.stale);
    assert_eq!(stale.wallets, fresh.wallets);
    assert_eq!(stale.captured_at, fresh.captured_at);
    assert_eq!(client.read_snapshot(&a).status, Status::Reauthorize);
    assert_eq!(
        server.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(
        next_mock(&server, &client, &b, 200, "", DEEPSEEK).status,
        Status::Fresh
    );
    let account_a = a.account().clone();
    let port = server.local_addr().unwrap().port();
    drop(client);
    let reopened = ProviderClient::loopback(&root.0, port);
    let recovered = reopened.resume(account_a.clone()).unwrap().unwrap();
    assert_eq!(
        reopened.read_snapshot(&recovered).status,
        Status::Reauthorize
    );
    reopened.disconnect(&recovered).unwrap();
    assert_eq!(
        reopened.read_snapshot(&recovered).status,
        Status::Disconnected
    );
    assert_eq!(reopened.resume(account_a).unwrap(), None);
}

#[test]
fn ordinary_long_windows_path_supports_vault_refresh_and_revocation() {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};

    let root = TestRoot::new();
    let mut long_root = root.0.clone();
    while long_root.as_os_str().encode_wide().count() < 270 {
        long_root.push("余额".repeat(32));
    }
    assert!(matches!(
        long_root.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    ));
    let server = listener();
    let port = server.local_addr().unwrap().port();
    let account = account(Provider::DeepSeek, Region::China, "long-path");
    let client = ProviderClient::loopback(&long_root, port);
    let connection = client.bind(account.clone(), "fixture-long-path").unwrap();
    let identity = nx_vault::sha256::digest_hex(b"deepseek/api/cn/long-path");
    let grant = long_root
        .join("provider-credentials-v1")
        .join(&identity[..24])
        .join(format!("{}.json", &identity[24..32]));
    assert!(grant.is_file());
    drop(client);

    let reopened = ProviderClient::loopback(&long_root, port);
    assert_eq!(
        reopened.resume(account.clone()).unwrap(),
        Some(connection.clone())
    );
    assert_eq!(
        next_mock(&server, &reopened, &connection, 200, "", DEEPSEEK).status,
        Status::Fresh
    );
    reopened.disconnect(&connection).unwrap();
    assert_eq!(reopened.resume(account).unwrap(), None);
}

#[test]
fn legacy_provider_grants_remain_readable_and_revocable() {
    let root = TestRoot::new();
    let server = listener();
    let account = account(Provider::DeepSeek, Region::China, "legacy");
    let identity = nx_vault::sha256::digest_hex(b"deepseek/api/cn/legacy");
    let path = root
        .0
        .join("provider-credentials-v1")
        .join(&identity)
        .join("grant.json");
    let doc = nx_vault::Json::object([
        ("version", nx_vault::Json::Int(1)),
        ("binding", nx_vault::Json::from(&identity)),
        ("generation", nx_vault::Json::from("legacy-generation")),
        ("token", nx_vault::Json::from("fixture-legacy-grant")),
        ("revoked", nx_vault::Json::Null),
    ]);
    nx_vault::write_credential_bytes(&path, &doc.to_bytes().unwrap(), None).unwrap();

    let client = client(&root, &server);
    let connection = client.resume(account.clone()).unwrap().unwrap();
    assert_eq!(
        next_mock(&server, &client, &connection, 200, "", DEEPSEEK).status,
        Status::Fresh
    );
    client.disconnect(&connection).unwrap();
    assert_eq!(client.resume(account).unwrap(), None);
}

#[test]
fn rate_limit_honors_retry_after_and_refreshes_when_due() {
    let root = TestRoot::new();
    let server = listener();
    let client = client(&root, &server);
    let a = client
        .bind(
            account(Provider::DeepSeek, Region::China, "a"),
            "fixture-limit",
        )
        .unwrap();
    assert_eq!(
        next_mock(&server, &client, &a, 200, "", DEEPSEEK).status,
        Status::Fresh
    );
    let limited = next_mock(&server, &client, &a, 429, "Retry-After: 1\r\n", "{}");
    let Status::RateLimited { retry_at } = limited.status else {
        panic!("expected 429, got {:?}", limited.status);
    };
    assert!(retry_at.duration_since(SystemTime::now()).unwrap() <= Duration::from_secs(1));
    assert!(limited.snapshot.as_ref().unwrap().stale);
    assert_eq!(client.read_snapshot(&a), limited);
    assert_eq!(
        server.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    thread::sleep(
        retry_at
            .duration_since(SystemTime::now())
            .unwrap_or_default()
            + Duration::from_millis(20),
    );
    assert_eq!(
        next_mock(&server, &client, &a, 200, "", DEEPSEEK).status,
        Status::Fresh
    );
    assert_eq!(
        http::parse_retry_after("Wed, 23 Dec 2026 10:00:00 GMT", UNIX_EPOCH),
        Some(UNIX_EPOCH + Duration::from_secs(1_798_020_000)),
    );
}

#[test]
fn github_403_and_429_honor_primary_reset_and_retry_after() {
    let root = TestRoot::new();
    let server = listener();
    let client = client(&root, &server);
    let reset_seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 120;
    let reset_at = UNIX_EPOCH + Duration::from_secs(reset_seconds);
    let primary = format!("X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: {reset_seconds}\r\n");

    let a = client
        .bind(
            account(Provider::GitHub, Region::International, "primary-limit"),
            "fixture-primary",
        )
        .unwrap();
    let b = client
        .bind(
            account(Provider::GitHub, Region::International, "secondary-limit"),
            "fixture-secondary",
        )
        .unwrap();
    let c = client
        .bind(
            account(Provider::GitHub, Region::International, "combined-limit"),
            "fixture-combined",
        )
        .unwrap();
    let forbidden = format!("X-RateLimit-Remaining: 5\r\nX-RateLimit-Reset: {reset_seconds}\r\n");
    assert_eq!(
        next_mock(&server, &client, &a, 403, &forbidden, "{}").status,
        Status::Forbidden
    );
    let limited_403 = next_mock(&server, &client, &a, 403, &primary, "{}");
    assert_eq!(
        limited_403.status,
        Status::RateLimited { retry_at: reset_at }
    );
    assert_eq!(client.read_snapshot(&a), limited_403);

    let short_retry = format!("{primary}Retry-After: 1\r\n");
    let limited_by_reset = next_mock(&server, &client, &c, 429, &short_retry, "{}");
    assert_eq!(
        limited_by_reset.status,
        Status::RateLimited { retry_at: reset_at }
    );
    assert_eq!(client.read_snapshot(&c), limited_by_reset);

    let both = format!("{primary}Retry-After: 180\r\n");
    let before = SystemTime::now();
    let limited_429 = next_mock(&server, &client, &b, 429, &both, "{}");
    let Status::RateLimited { retry_at } = limited_429.status else {
        panic!("expected a rate limit, got {:?}", limited_429.status);
    };
    assert!(retry_at >= before + Duration::from_secs(180));
    assert!(retry_at <= SystemTime::now() + Duration::from_secs(180));
    assert_eq!(client.read_snapshot(&b), limited_429);
    assert_eq!(
        server.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn github_403_distinguishes_secondary_rate_limit_from_missing_permission() {
    let root = TestRoot::new();
    let server = listener();
    let client = client(&root, &server);
    let connection = client
        .bind(
            account(Provider::GitHub, Region::International, "github-forbidden"),
            "fixture-github-forbidden",
        )
        .unwrap();
    let headers = "X-RateLimit-Remaining: 5\r\n";
    let forbidden = next_mock(
        &server,
        &client,
        &connection,
        403,
        headers,
        r#"{"message":"Resource not accessible by personal access token","documentation_url":"https://example.test/secondary rate limit"}"#,
    );
    assert_eq!(forbidden.status, Status::Forbidden);

    let before = SystemTime::now();
    let limited = next_mock(
        &server,
        &client,
        &connection,
        403,
        headers,
        r#"{"message":"You have exceeded a secondary rate limit. Please wait before trying again."}"#,
    );
    let Status::RateLimited { retry_at } = limited.status else {
        panic!("expected a secondary rate limit, got {:?}", limited.status);
    };
    assert!(retry_at >= before + Duration::from_secs(60));
    assert!(retry_at <= SystemTime::now() + Duration::from_secs(60));
    assert_eq!(client.read_snapshot(&connection), limited);
    assert_eq!(
        server.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn redirect_never_contacts_the_other_origin_and_offline_retains_stale() {
    let root = TestRoot::new();
    let server = listener();
    let other = listener();
    let client = client(&root, &server);
    let a = client
        .bind(
            account(Provider::DeepSeek, Region::China, "a"),
            "fixture-redirect",
        )
        .unwrap();
    let fresh = next_mock(&server, &client, &a, 200, "", DEEPSEEK)
        .snapshot
        .unwrap();
    let location = format!(
        "Location: http://127.0.0.1:{}/capture\r\n",
        other.local_addr().unwrap().port()
    );
    let redirected = next_mock(&server, &client, &a, 302, &location, "");
    assert_eq!(redirected.status, Status::RedirectBlocked);
    assert_eq!(
        other.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(server);
    let offline = client.read_snapshot(&a);
    assert_eq!(offline.status, Status::Network);
    let stale = offline.snapshot.unwrap();
    assert!(stale.stale);
    assert_eq!(stale.captured_at, fresh.captured_at);
    assert_eq!(stale.wallets, fresh.wallets);
}

#[test]
fn in_flight_401_cannot_revoke_replacement_grant() {
    let root = TestRoot::new();
    let server = listener();
    let client = client(&root, &server);
    let account = account(Provider::DeepSeek, Region::China, "a");
    let old = client.bind(account.clone(), "fixture-old").unwrap();
    let new = thread::scope(|threads| {
        let worker = threads.spawn(|| client.read_snapshot(&old));
        let (stream, headers) = incoming(&server);
        assert_bearer(&headers, "fixture-old");
        let new = client.bind(account, "fixture-new").unwrap();
        respond(stream, 401, "", "");
        assert_eq!(worker.join().unwrap().status, Status::BindingChanged);
        new
    });
    assert_eq!(client.disconnect(&old), Err(Status::BindingChanged));
    assert_eq!(
        next_mock(&server, &client, &new, 200, "", DEEPSEEK).status,
        Status::Fresh
    );
}

#[test]
fn copilot_reports_personal_identity_delayed_usage_and_optional_token_fields() {
    let root = TestRoot::new();
    let server = listener();
    let client = client(&root, &server);
    let a_account = account(Provider::GitHub, Region::International, "test-user");
    let a = client.bind(a_account.clone(), "fixture-pat-a").unwrap();
    let b = client
        .bind(
            account(Provider::GitHub, Region::International, "other-user"),
            "fixture-pat-b",
        )
        .unwrap();
    let payload = thread::scope(|threads| {
        let worker = threads.spawn(|| client.read_snapshot(&a));
        let (stream, headers) = incoming(&server);
        assert_bearer(&headers, "fixture-pat-a");
        assert!(headers
            .to_ascii_lowercase()
            .contains("x-github-api-version: 2026-03-10"));
        let request = headers.lines().next().unwrap();
        let time = request
            .strip_prefix("GET /users/test-user/settings/billing/ai_credit/usage?year=")
            .unwrap()
            .strip_suffix(" HTTP/1.1")
            .unwrap();
        let (year, month) = time.split_once("&month=").unwrap();
        let payload = format!(
            r#"{{"user":"Test-User","timePeriod":{{"year":{year},"month":{month}}},
          "usageItems":[{{"product":"Copilot AI Credits","sku":"AI Credit","model":"GPT-5",
          "unitType":"ai-credits","grossQuantity":150,"discountQuantity":100,"netQuantity":50,
          "grossAmount":1.5,"discountAmount":1,"netAmount":0.5,"tokenInput":300,"tokenCacheRead":80}}]}}"#
        );
        respond(stream, 200, "", &payload);
        let snapshot = worker.join().unwrap().snapshot.unwrap();
        assert_eq!(snapshot.scope, BillingScope::Personal(a_account));
        assert_eq!(
            snapshot.freshness,
            Freshness::DelayedBilling {
                provider_data_at: None
            }
        );
        assert!(snapshot.wallets.is_empty() && snapshot.quota_windows.is_empty());
        let row = &snapshot.ai_credit_usage.as_ref().unwrap().items[0];
        assert_eq!(row.net_amount, money(Currency::Usd, "0.5"));
        assert_eq!(row.reported_tokens.cache_read, Some(80));
        assert_eq!(row.reported_tokens.cache_write, None);
        payload
    });
    let wrong_identity = next_mock(&server, &client, &b, 200, "", &payload);
    assert_eq!(wrong_identity.status, Status::IdentityMismatch);
    assert!(wrong_identity.snapshot.is_none());
}

#[test]
fn mock_wallet_currencies_feed_separate_savings_with_cached_input() {
    let root = TestRoot::new();
    let server = listener();
    let client = client(&root, &server);
    let a = client
        .bind(
            account(Provider::DeepSeek, Region::China, "a"),
            "fixture-estimate",
        )
        .unwrap();
    let wallet = next_mock(&server, &client, &a, 200, "", DEEPSEEK)
        .snapshot
        .unwrap();
    let scope = BillingScope::Personal(account(
        Provider::Moonshot,
        Region::China,
        "sample-subscription",
    ));
    let date = Date::new(2026, 12, 22).unwrap();
    let period = Period {
        start: date,
        end: Date::new(2027, 1, 1).unwrap(),
    };
    for entry in &wallet.wallets {
        let currency = entry.available.currency;
        let cn = currency == Currency::Cny;
        let market = if cn {
            Region::China
        } else {
            Region::International
        };
        let row = UsageRecord {
            scope: scope.clone(),
            funding: UsageFunding::Subscription,
            date,
            model_provider: Provider::DeepSeek,
            model: "deepseek-flash".to_owned(),
            price_market: market,
            currency,
            price_tier: Some(PriceTier::Peak),
            tokens: TokenCounts {
                input: Some(1_000_000),
                cache_read: Some(1_000_000),
                output: Some(1_000_000),
                ..TokenCounts::ZERO
            },
        };
        let unknown = UsageRecord {
            model: "unpriced".to_owned(),
            ..row.clone()
        };
        let paid = money(currency, "2");
        let subscription = Subscription {
            scope: scope.clone(),
            period,
            plan: "sample".to_owned(),
            paid: Some(paid),
        };
        let result = subscription_savings(
            &subscription,
            &[row, unknown],
            currency,
            Capture::Complete,
            Some(paid),
        )
        .unwrap();
        assert_eq!(
            result.estimate.api_equivalent,
            Some(money(currency, if cn { "10.04" } else { "1.506" }))
        );
        assert_eq!(
            result.difference,
            SavingsDifference::Partial {
                covered_difference: money(currency, if cn { "8.04" } else { "-0.494" }),
                coverage: result.estimate.coverage,
            }
        );
        assert_eq!(
            result.estimate.coverage.observed_fraction(),
            Some((3_000_000, 6_000_000))
        );
        assert!(result.estimate.coverage.is_partial());
    }
}
