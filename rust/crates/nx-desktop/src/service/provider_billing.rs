use super::{Json, Service, Store};
use nx_providers::{
    Account, Adapter, BalanceSnapshot, Connection, Currency, Decimal, Freshness, Money, Product,
    Provider, ProviderClient, Refresh, Region, Status,
};
use std::fs;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod savings;
#[cfg(all(test, windows))]
mod tests;

type Result<T> = std::result::Result<T, &'static str>;
const AUTO_INTERVAL: Duration = Duration::from_secs(300);
const MIN_INTERVAL: Duration = Duration::from_secs(5);
const MAX_ACCOUNTS: usize = 32;
const MAX_RUNNING: usize = 3;

struct Entry {
    id: String,
    connection: Connection,
    attempted: Option<Instant>,
    result: Option<Refresh>,
    job: Option<JoinHandle<Refresh>>,
}

pub(super) struct Billing {
    client: ProviderClient,
    entries: Vec<Entry>,
    retired: Vec<JoinHandle<Refresh>>,
}

fn index(store: &Store) -> Result<Vec<Json>> {
    let path = store.data_dir().join("provider-accounts.json");
    nx_vault::atomic::assert_safe_path(&path).map_err(|_| "vault")?;
    match fs::read(path) {
        Ok(bytes) => match Json::parse_bytes(&bytes) {
            Ok(Json::Array(rows)) if rows.len() <= MAX_ACCOUNTS => Ok(rows),
            _ => Err("vault"),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err("vault"),
    }
}

fn write_index(store: &Store, rows: Vec<Json>) -> Result<()> {
    let path = store.data_dir().join("provider-accounts.json");
    let bytes = Json::Array(rows).to_bytes().map_err(|_| "vault")?;
    store.write_raw_private(&path, &bytes).map_err(|_| "vault")
}

fn account(row: &Json) -> Result<Account> {
    let id = row.str_at("account").ok_or("invalid_account")?.trim();
    if id.is_empty() || id.len() > 64 || id.chars().any(char::is_control) {
        return Err("invalid_account");
    }
    let (provider, product, region) = match (row.str_at("provider"), row.str_at("region")) {
        (Some("deepseek"), _) => (Provider::DeepSeek, Product::Api, Region::International),
        (Some("moonshot"), Some("cn")) => (Provider::Moonshot, Product::Api, Region::China),
        (Some("moonshot"), Some("intl")) => {
            (Provider::Moonshot, Product::Api, Region::International)
        }
        (Some("copilot"), _) => (Provider::GitHub, Product::Copilot, Region::International),
        _ => return Err("invalid_account"),
    };
    let account_id = if provider == Provider::GitHub {
        id.to_ascii_lowercase()
    } else {
        id.into()
    };
    Ok(Account {
        provider,
        product,
        region,
        account_id,
    })
}

fn metadata(id: &str, account: &Account) -> Json {
    Json::object([
        ("id", id.into()),
        ("account", account.account_id.as_str().into()),
        (
            "provider",
            match account.provider {
                Provider::DeepSeek => "deepseek",
                Provider::Moonshot => "moonshot",
                _ => "copilot",
            }
            .into(),
        ),
        (
            "region",
            if account.region == Region::China {
                "cn"
            } else {
                "intl"
            }
            .into(),
        ),
    ])
}

fn code(status: Status) -> &'static str {
    match status {
        Status::Fresh => "fresh",
        Status::Disconnected | Status::BindingChanged => "disconnected",
        Status::Reauthorize => "reauthorize",
        Status::RateLimited { .. } => "rate_limited",
        Status::Forbidden => "forbidden",
        Status::IdentityMismatch => "identity_mismatch",
        Status::InvalidCredential => "invalid_credential",
        Status::UnsupportedAccount => "invalid_account",
        Status::UnsupportedPlatform => "unsupported_platform",
        Status::Vault => "vault",
        _ => "unavailable",
    }
}

fn success() -> Json {
    Json::object([("ok", true.into())])
}

impl Billing {
    pub(super) fn diagnostic_summary(&self) -> Json {
        Json::Array(
            self.entries
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    let provider = match entry.connection.account().provider {
                        Provider::DeepSeek => "deepseek",
                        Provider::Moonshot => "moonshot",
                        Provider::GitHub => "copilot",
                        _ => "unsupported",
                    };
                    Json::object([
                        ("account", format!("#{}", index + 1).into()),
                        ("provider", provider.into()),
                        ("refreshing", entry.job.is_some().into()),
                        (
                            "status",
                            entry
                                .result
                                .as_ref()
                                .map_or("not_checked", |result| code(result.status))
                                .into(),
                        ),
                        (
                            "cached",
                            entry
                                .result
                                .as_ref()
                                .is_some_and(|result| result.snapshot.is_some())
                                .into(),
                        ),
                    ])
                })
                .collect(),
        )
    }

    pub(super) fn open(store: &Store) -> Result<Self> {
        let client = ProviderClient::new(store.data_dir()).map_err(code)?;
        Self::load(store, client)
    }

    fn load(store: &Store, client: ProviderClient) -> Result<Self> {
        let mut entries = Vec::new();
        for row in index(store)? {
            let id = row
                .str_at("id")
                .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or("vault")?;
            if let Some(connection) = client.resume(account(&row)?).map_err(code)? {
                entries.push(Entry {
                    id: id.to_owned(),
                    connection,
                    attempted: None,
                    result: None,
                    job: None,
                });
            }
        }
        Ok(Self {
            client,
            entries,
            retired: Vec::new(),
        })
    }

    fn bind(&mut self, store: &Store, args: &Json) -> Result<Json> {
        let credential = args.str_at("credential").ok_or("invalid_credential")?;
        let account = account(args)?;
        if credential.len() > 4096 || account.account_id.eq_ignore_ascii_case(credential) {
            return Err("invalid_credential");
        }
        // Journal the public identifier first. After a failed bind, resume
        // omits the unused index entry. A committed grant is always discoverable.
        let _lock = nx_vault::exclusive_file_lock(&store.data_dir().join("provider-accounts.lock"))
            .map_err(|_| "busy")?;
        let mut rows = index(store)?;
        let prior = rows
            .iter()
            .find(|row| self::account(row).ok().as_ref() == Some(&account))
            .and_then(|row| row.str_at("id"))
            .map(str::to_owned);
        let id = match &prior {
            Some(id) => id.clone(),
            None if rows.len() < MAX_ACCOUNTS => {
                let id = nx_vault::random_hex(16);
                rows.push(metadata(&id, &account));
                write_index(store, rows)?;
                id
            }
            None => return Err("account_limit"),
        };
        let connection = match self.client.bind(account, credential) {
            Ok(grant) => grant,
            Err(status) => {
                if prior.is_none() {
                    let _ = remove_index(store, &id);
                }
                return Err(code(status));
            }
        };
        if let Some(position) = self.entries.iter().position(|entry| entry.id == id) {
            self.retire(position);
        }
        self.entries.push(Entry {
            id: id.clone(),
            connection,
            attempted: None,
            result: None,
            job: None,
        });
        Ok(Json::object([("ok", true.into()), ("id", id.into())]))
    }

    fn unbind(&mut self, store: &Store, id: &str) -> Result<Json> {
        let _lock = nx_vault::exclusive_file_lock(&store.data_dir().join("provider-accounts.lock"))
            .map_err(|_| "busy")?;
        let position = self
            .entries
            .iter()
            .position(|entry| entry.id == id)
            .ok_or("invalid_account")?;
        self.client
            .disconnect(&self.entries[position].connection)
            .map_err(code)?;
        self.retire(position);
        remove_index(store, id)?;
        Ok(success())
    }

    fn retire(&mut self, position: usize) {
        if let Some(job) = self.entries.remove(position).job {
            self.retired.push(job);
        }
    }

    fn drain(&mut self) {
        self.retired.retain(|job| !job.is_finished());
        for entry in &mut self.entries {
            if entry.job.as_ref().is_some_and(JoinHandle::is_finished) {
                entry.result = Some(entry.job.take().unwrap().join().unwrap_or(Refresh {
                    status: Status::Network,
                    snapshot: None,
                }));
            }
        }
    }

    fn refresh(&mut self, id: Option<&str>) -> Result<Json> {
        self.drain();
        let running = self.entries.iter().filter(|e| e.job.is_some()).count() + self.retired.len();
        let entry = match id {
            Some(id) => Some(
                self.entries
                    .iter_mut()
                    .find(|e| e.id == id)
                    .ok_or("invalid_account")?,
            ),
            None => self
                .entries
                .iter_mut()
                .filter(|e| {
                    e.job.is_none() && e.attempted.is_none_or(|t| t.elapsed() >= AUTO_INTERVAL)
                })
                .filter(|e| {
                    !matches!(
                        e.result.as_ref().map(|r| r.status),
                        Some(
                            Status::Reauthorize
                                | Status::IdentityMismatch
                                | Status::BindingChanged
                                | Status::Disconnected
                        )
                    )
                })
                .min_by_key(|e| e.attempted),
        };
        if let Some(entry) = entry {
            if entry.job.is_none() && entry.attempted.is_none_or(|t| t.elapsed() >= MIN_INTERVAL) {
                if running == MAX_RUNNING {
                    return Err("refresh_in_progress");
                }
                let client = self.client.clone();
                let connection = entry.connection.clone();
                entry.job = Some(std::thread::spawn(move || {
                    client.read_snapshot(&connection)
                }));
                entry.attempted = Some(Instant::now());
            }
        }
        Ok(success())
    }

    fn accounts(&self) -> Json {
        let now = SystemTime::now();
        Json::Array(
            self.entries
                .iter()
                .map(|entry| {
                    let mut row = metadata(&entry.id, entry.connection.account());
                    let result = entry.result.as_ref();
                    row.set("refreshing", entry.job.is_some().into());
                    row.set(
                        "status",
                        result.map_or("pending", |r| code(r.status)).into(),
                    );
                    if let Some(Status::RateLimited { retry_at }) = result.map(|r| r.status) {
                        row.set("retry_at", stamp(retry_at));
                    }
                    row.set(
                        "snapshot",
                        result
                            .and_then(|result| result.snapshot.as_deref())
                            .map(|value| snapshot(value, now))
                            .unwrap_or(Json::Null),
                    );
                    row
                })
                .collect(),
        )
    }
}

fn remove_index(store: &Store, id: &str) -> Result<()> {
    let mut rows = index(store)?;
    rows.retain(|row| row.str_at("id") != Some(id));
    write_index(store, rows)
}

fn stamp(time: SystemTime) -> Json {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|t| i64::try_from(t.as_secs()).ok())
        .map_or(Json::Null, Json::Int)
}

fn decimal(value: Decimal) -> String {
    let raw = value.0.unsigned_abs();
    let scale = Decimal::SCALE as u128;
    let sign = if value.0 < 0 { "-" } else { "" };
    let amount = format!("{sign}{}.{:012}", raw / scale, raw % scale);
    amount
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

fn money(value: Money) -> Json {
    Json::object([
        (
            "currency",
            match value.currency {
                Currency::Usd => "USD",
                Currency::Cny => "CNY",
            }
            .into(),
        ),
        ("amount", decimal(value.amount).into()),
    ])
}

fn snapshot(value: &BalanceSnapshot, now: SystemTime) -> Json {
    let billing = value.ai_credit_usage.as_ref().map(|report| {
        let start = savings::date_text(report.period.start);
        let end = savings::date_text(report.period.end);
        // The official Copilot adapter requests the current UTC billing month.
        let current_period = now
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|duration| i64::try_from(duration.as_secs()).ok())
            .map(super::operations::usage::day)
            .is_some_and(|day| start <= day && day < end);
        let totals = report
            .items
            .iter()
            .try_fold((0_i128, 0_i128), |(credits, amount), item| {
                Some((
                    credits.checked_add(item.net_credits.0)?,
                    amount.checked_add(item.net_amount.amount.0)?,
                ))
            });
        Json::object([
            ("start", start.into()),
            ("end", end.into()),
            ("current_period", current_period.into()),
            (
                "net_credits",
                totals.map(|(c, _)| decimal(Decimal(c))).into(),
            ),
            (
                "net_amount",
                totals
                    .map(|(_, a)| {
                        money(Money {
                            currency: Currency::Usd,
                            amount: Decimal(a),
                        })
                    })
                    .unwrap_or(Json::Null),
            ),
        ])
    });
    Json::object([
        ("captured_at", stamp(value.captured_at)),
        (
            "delayed",
            matches!(value.freshness, Freshness::DelayedBilling { .. }).into(),
        ),
        ("stale", value.stale.into()),
        (
            "available_for_api",
            value.available_for_api.map_or(Json::Null, Json::Bool),
        ),
        (
            "wallets",
            Json::Array(
                value
                    .wallets
                    .iter()
                    .map(|wallet| {
                        Json::object([
                            ("available", money(wallet.available)),
                            (
                                "purchased",
                                wallet.purchased.map(money).unwrap_or(Json::Null),
                            ),
                            ("granted", wallet.granted.map(money).unwrap_or(Json::Null)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("billing", billing.unwrap_or(Json::Null)),
    ])
}

impl Service {
    pub(super) fn billing_accounts(&self) -> Json {
        self.provider_billing
            .as_ref()
            .map(Billing::accounts)
            .unwrap_or_else(|| Json::Array(vec![]))
    }

    pub(super) fn drain_provider_billing(&mut self) {
        if let Some(billing) = &mut self.provider_billing {
            billing.drain();
        }
    }

    pub(super) fn poll_provider_billing(&mut self) {
        if let Some(billing) = &mut self.provider_billing {
            let _ = billing.refresh(None);
        }
    }

    pub(super) fn provider_operation(&mut self, method: &str, args: &[Json]) -> Json {
        self.provider_result(method, args)
            .unwrap_or_else(|e| super::error_result_with_method(e, method))
    }

    fn provider_result(&mut self, method: &str, args: &[Json]) -> Result<Json> {
        let store = self.store.as_ref().ok_or("store_unavailable")?;
        let first = args.first().unwrap_or(&Json::Null);
        if method == "provider_savings" {
            return savings::query(store, first);
        }
        let billing = self.provider_billing.as_mut().ok_or("vault")?;
        match method {
            "provider_bind" => billing.bind(store, first),
            "provider_unbind" => billing.unbind(store, first.as_str().ok_or("invalid_account")?),
            "provider_refresh" => billing.refresh(first.as_str()),
            _ => Err("unknown_method"),
        }
    }

    pub(super) fn billing_savings(&self, account: &str) -> Json {
        self.store
            .as_ref()
            .map(|store| savings::summary(store, account))
            .unwrap_or(Json::Null)
    }
}
