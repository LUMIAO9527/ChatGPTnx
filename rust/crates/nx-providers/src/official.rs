use crate::http::Route;
use crate::{
    Account, AiCreditReport, AiCreditUsage, BalanceSnapshot, BillingScope, Currency, Date, Decimal,
    Freshness, Money, Period, Product, Provider, Region, ReportedCreditTokens, Status,
    WalletBalance,
};
use nx_vault::Json;
use std::time::{SystemTime, UNIX_EPOCH};

const DEEPSEEK_DOCS: &str = "https://api-docs.deepseek.com/api/get-user-balance/";
const MOONSHOT_CN_DOCS: &str = "https://platform.kimi.com/docs/api/balance";
const MOONSHOT_INTL_DOCS: &str = "https://platform.kimi.ai/docs/api/balance";
const GITHUB_DOCS: &str =
    "https://docs.github.com/en/rest/billing/usage#get-billing-ai-credit-usage-report-for-a-user";

pub(crate) struct Request {
    pub(crate) route: Route,
    pub(crate) scope: BillingScope,
    source: &'static str,
    period: Option<BillingMonth>,
}

pub(crate) fn request(account: &Account, now: SystemTime) -> Result<Request, Status> {
    let id = &account.account_id;
    if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
        return Err(Status::UnsupportedAccount);
    }
    let (host, path, source, period) = match (account.provider, account.product, account.region) {
        (Provider::DeepSeek, Product::Api, _) => (
            "api.deepseek.com",
            "/user/balance".to_owned(),
            DEEPSEEK_DOCS,
            None,
        ),
        (Provider::Moonshot, Product::Api, region) => {
            let (host, source) = match region {
                Region::China => ("api.moonshot.cn", MOONSHOT_CN_DOCS),
                Region::International => ("api.moonshot.ai", MOONSHOT_INTL_DOCS),
            };
            (host, "/v1/users/me/balance".to_owned(), source, None)
        }
        (Provider::GitHub, Product::Copilot, Region::International) if github_login(id) => {
            let period = BillingMonth::current(now).ok_or(Status::UnsupportedAccount)?;
            let path = format!(
                "/users/{id}/settings/billing/ai_credit/usage?year={}&month={}",
                period.year, period.month,
            );
            ("api.github.com", path, GITHUB_DOCS, Some(period))
        }
        _ => return Err(Status::UnsupportedAccount),
    };
    let scope = if period.is_some() {
        BillingScope::Personal(account.clone())
    } else {
        BillingScope::KeyWallet(account.clone())
    };
    Ok(Request {
        route: Route {
            host,
            path,
            github: period.is_some(),
        },
        scope,
        source,
        period,
    })
}

fn github_login(id: &str) -> bool {
    id.len() <= 39
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
}

#[derive(Clone, Copy)]
struct BillingMonth {
    year: u16,
    month: u8,
}

impl BillingMonth {
    fn current(now: SystemTime) -> Option<Self> {
        let mut days = now.duration_since(UNIX_EPOCH).ok()?.as_secs() / 86_400;
        for year in 1970..=9999 {
            for month in 1..=12 {
                let count = u64::from(Date::days_in_month(year, month));
                if days < count {
                    return Some(Self { year, month });
                }
                days -= count;
            }
        }
        None
    }

    fn dates(self) -> Option<Period> {
        let (next_year, next_month) = if self.month == 12 {
            (self.year + 1, 1)
        } else {
            (self.year, self.month + 1)
        };
        Some(Period {
            start: Date::new(self.year, self.month, 1)?,
            end: Date::new(next_year, next_month, 1)?,
        })
    }
}

pub(crate) fn decode(
    account: &Account,
    request: Request,
    body: &[u8],
    now: SystemTime,
) -> Result<BalanceSnapshot, Status> {
    let doc = nx_vault::json::parse_bytes_with_exact_decimals(body)
        .map_err(|_| Status::InvalidResponse)?;
    let mut snapshot = BalanceSnapshot {
        scope: request.scope,
        captured_at: now,
        source: request.source,
        freshness: Freshness::WalletAtFetch,
        stale: false,
        available_for_api: None,
        wallets: Vec::new(),
        quota_windows: Vec::new(),
        ai_credit_usage: None,
    };
    match account.provider {
        Provider::DeepSeek => {
            snapshot.available_for_api = Some(
                doc.get("is_available")
                    .and_then(Json::as_bool)
                    .ok_or(Status::InvalidResponse)?,
            );
            let wallets = array(&doc, "balance_infos")?;
            for row in wallets {
                let currency = match row.str_at("currency") {
                    Some("CNY") => Currency::Cny,
                    Some("USD") => Currency::Usd,
                    _ => return Err(Status::InvalidResponse),
                };
                if snapshot
                    .wallets
                    .iter()
                    .any(|wallet| wallet.available.currency == currency)
                {
                    return Err(Status::InvalidResponse);
                }
                snapshot.wallets.push(wallet(
                    row,
                    currency,
                    "total_balance",
                    "topped_up_balance",
                    "granted_balance",
                )?);
            }
        }
        Provider::Moonshot => {
            if doc.int_at("code") != Some(0)
                || doc.get("status").and_then(Json::as_bool) != Some(true)
            {
                return Err(Status::InvalidResponse);
            }
            let data = doc.get("data").ok_or(Status::InvalidResponse)?;
            let currency = match account.region {
                Region::China => Currency::Cny,
                Region::International => Currency::Usd,
            };
            let wallet = wallet(
                data,
                currency,
                "available_balance",
                "cash_balance",
                "voucher_balance",
            )?;
            snapshot.available_for_api = Some(wallet.available.amount > Decimal::ZERO);
            snapshot.wallets.push(wallet);
        }
        Provider::GitHub => {
            snapshot.freshness = Freshness::DelayedBilling {
                provider_data_at: None,
            };
            snapshot.ai_credit_usage = Some(github_report(
                &doc,
                &account.account_id,
                request.period.ok_or(Status::InvalidResponse)?,
            )?);
        }
        _ => return Err(Status::UnsupportedAccount),
    }
    Ok(snapshot)
}

fn array<'a>(doc: &'a Json, field: &str) -> Result<&'a [Json], Status> {
    doc.get(field)
        .and_then(Json::as_array)
        .ok_or(Status::InvalidResponse)
}

fn decimal(item: &Json, field: &str) -> Result<Decimal, Status> {
    let value = match item.get(field) {
        Some(Json::Str(text)) => Decimal::parse(text),
        Some(Json::Int(number)) => Some(Decimal(i128::from(*number) * Decimal::SCALE)),
        _ => None,
    };
    value.ok_or(Status::InvalidResponse)
}

fn money(item: &Json, field: &str, currency: Currency) -> Result<Money, Status> {
    Ok(Money {
        currency,
        amount: decimal(item, field)?,
    })
}

fn wallet(
    item: &Json,
    currency: Currency,
    available: &str,
    purchased: &str,
    granted: &str,
) -> Result<WalletBalance, Status> {
    Ok(WalletBalance {
        available: money(item, available, currency)?,
        purchased: Some(money(item, purchased, currency)?),
        granted: Some(money(item, granted, currency)?),
    })
}

fn token(item: &Json, field: &str) -> Result<Option<u64>, Status> {
    match item.get(field) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Int(value)) => u64::try_from(*value)
            .map(Some)
            .map_err(|_| Status::InvalidResponse),
        _ => Err(Status::InvalidResponse),
    }
}

fn github_report(
    doc: &Json,
    expected_user: &str,
    month: BillingMonth,
) -> Result<AiCreditReport, Status> {
    let username = doc.str_at("user").ok_or(Status::InvalidResponse)?;
    if !username.eq_ignore_ascii_case(expected_user) {
        return Err(Status::IdentityMismatch);
    }
    let time_period = doc.get("timePeriod").ok_or(Status::InvalidResponse)?;
    if time_period.int_at("year") != Some(i64::from(month.year))
        || time_period
            .get("month")
            .is_some_and(|value| value.as_i64() != Some(i64::from(month.month)))
    {
        return Err(Status::InvalidResponse);
    }
    let mut items = Vec::new();
    for row in array(doc, "usageItems")? {
        let product = row.str_at("product").ok_or(Status::InvalidResponse)?;
        if !product.eq_ignore_ascii_case("Copilot AI Credits")
            && !product.eq_ignore_ascii_case("Copilot")
        {
            continue;
        }
        if !matches!(row.str_at("unitType"), Some("ai-credits" | "credits")) {
            return Err(Status::InvalidResponse);
        }
        items.push(AiCreditUsage {
            product: product.to_owned(),
            sku: row.str_at("sku").ok_or(Status::InvalidResponse)?.to_owned(),
            model: row.str_at("model").map(str::to_owned),
            gross_credits: decimal(row, "grossQuantity")?,
            discounted_credits: decimal(row, "discountQuantity")?,
            net_credits: decimal(row, "netQuantity")?,
            price_per_credit: row
                .get("pricePerUnit")
                .filter(|value| !matches!(value, Json::Null))
                .map(|_| money(row, "pricePerUnit", Currency::Usd))
                .transpose()?,
            gross_amount: money(row, "grossAmount", Currency::Usd)?,
            discount_amount: money(row, "discountAmount", Currency::Usd)?,
            net_amount: money(row, "netAmount", Currency::Usd)?,
            reported_tokens: ReportedCreditTokens {
                input: token(row, "tokenInput")?,
                output: token(row, "tokenOutput")?,
                cache_read: token(row, "tokenCacheRead")?,
                cache_write: token(row, "tokenCacheWrite")?,
                image_input_tokens: token(row, "tokenImageInput")?,
                image_output_tokens: token(row, "tokenImageOutput")?,
            },
        });
    }
    Ok(AiCreditReport {
        username: username.to_owned(),
        period: month.dates().ok_or(Status::InvalidResponse)?,
        items,
    })
}
