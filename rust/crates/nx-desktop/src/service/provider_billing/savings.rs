use super::{money, Json, Result, Store};
use nx_providers::{
    subscription_savings, Account, BillingScope, Capture, Currency, Date, Decimal, Money, Period,
    PriceTier, Product, Provider, Region, SavingsDifference, Subscription, TokenCounts,
    UsageFunding, UsageRecord,
};
use std::path::PathBuf;

fn date(text: Option<&str>) -> Result<Date> {
    let text = text.ok_or("invalid_period")?;
    let mut parts = text.split('-');
    let (Some(year), Some(month), Some(day), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("invalid_period");
    };
    if (year.len(), month.len(), day.len()) != (4, 2, 2) {
        return Err("invalid_period");
    }
    Date::new(
        year.parse().map_err(|_| "invalid_period")?,
        month.parse().map_err(|_| "invalid_period")?,
        day.parse().map_err(|_| "invalid_period")?,
    )
    .ok_or("invalid_period")
}

pub(super) fn date_text(date: Date) -> String {
    let (year, month, day) = date.year_month_day();
    format!("{year:04}-{month:02}-{day:02}")
}

fn provider(value: Option<&str>) -> Result<Provider> {
    match value {
        Some("openai") => Ok(Provider::OpenAi),
        Some("anthropic") => Ok(Provider::Anthropic),
        Some("google") => Ok(Provider::Google),
        Some("deepseek") => Ok(Provider::DeepSeek),
        Some("moonshot") => Ok(Provider::Moonshot),
        Some("zhipu") => Ok(Provider::Zhipu),
        Some("github") => Ok(Provider::GitHub),
        _ => Err("invalid_provider"),
    }
}

fn region(value: Option<&str>) -> Result<Region> {
    match value {
        Some("cn") => Ok(Region::China),
        Some("intl") => Ok(Region::International),
        _ => Err("invalid_region"),
    }
}

fn amount(input: &Json, field: &str, currency: Currency) -> Result<Option<Money>> {
    match input.get(field) {
        None | Some(Json::Null) => Ok(None),
        Some(value) => {
            let amount = value
                .as_str()
                .and_then(Decimal::parse)
                .filter(|n| *n >= Decimal::ZERO)
                .ok_or("invalid_amount")?;
            Ok(Some(Money { amount, currency }))
        }
    }
}

fn tokens(row: &Json, field: &str) -> Result<Option<u64>> {
    match row.get_path(&["tokens", field]) {
        None | Some(Json::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .and_then(|n| n.try_into().ok())
            .or_else(|| value.as_str()?.parse().ok())
            .map(Some)
            .ok_or("invalid_tokens"),
    }
}

fn usage(row: &Json, scope: &BillingScope, currency: Currency) -> Result<UsageRecord> {
    let model = row
        .str_at("model")
        .filter(|m| !m.is_empty() && m.len() <= 128)
        .ok_or("invalid_model")?;
    Ok(UsageRecord {
        scope: scope.clone(),
        funding: match row.str_at("funding") {
            Some("subscription") => UsageFunding::Subscription,
            Some("overage") => UsageFunding::SubscriptionOverage,
            Some("api") => UsageFunding::Api,
            Some("unknown") => UsageFunding::Unknown,
            _ => return Err("invalid_funding"),
        },
        date: date(row.str_at("date"))?,
        model_provider: provider(row.str_at("model_provider"))?,
        model: model.into(),
        price_market: region(row.str_at("market"))?,
        currency,
        price_tier: match row.str_at("tier") {
            None => None,
            Some("standard") => Some(PriceTier::Standard),
            Some("standard_up_to_272k") => Some(PriceTier::StandardUpTo272k),
            Some("standard_above_272k") => Some(PriceTier::StandardAbove272k),
            Some("peak") => Some(PriceTier::Peak),
            Some("off_peak") => Some(PriceTier::OffPeak),
            _ => return Err("invalid_tier"),
        },
        tokens: TokenCounts {
            input: tokens(row, "input")?,
            output: tokens(row, "output")?,
            cache_read: tokens(row, "cache_read")?,
            cache_write: tokens(row, "cache_write")?,
            cache_write_5m: tokens(row, "cache_write_5m")?,
            cache_write_30m: tokens(row, "cache_write_30m")?,
            cache_write_1h: tokens(row, "cache_write_1h")?,
            cache_write_12h: tokens(row, "cache_write_12h")?,
        },
    })
}

fn path(store: &Store, account: &str) -> PathBuf {
    let id = nx_vault::sha256::digest_hex(account.as_bytes());
    store
        .data_dir()
        .join("provider-savings")
        .join(format!("{id}.json"))
}

pub(super) fn summary(store: &Store, account: &str) -> Json {
    nx_vault::atomic::assert_safe_path(&path(store, account))
        .ok()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|raw| Json::parse_bytes(&raw).ok())
        .unwrap_or(Json::Null)
}

pub(super) fn query(store: &Store, input: &Json) -> Result<Json> {
    let id = input
        .str_at("account")
        .filter(|id| !id.is_empty() && id.len() <= 256)
        .ok_or("invalid_account")?;
    let Some(rows) = input.get("usage") else {
        return Ok(summary(store, id));
    };
    let rows = rows
        .as_array()
        .filter(|rows| rows.len() <= 4096)
        .ok_or("invalid_usage")?;
    let currency = match input.str_at("currency") {
        Some("USD") => Currency::Usd,
        Some("CNY") => Currency::Cny,
        _ => return Err("invalid_currency"),
    };
    let scope = BillingScope::Personal(Account {
        provider: provider(input.str_at("provider"))?,
        product: Product::Subscription,
        region: region(input.str_at("region"))?,
        account_id: id.into(),
    });
    let subscription = Subscription {
        scope: scope.clone(),
        period: Period {
            start: date(input.str_at("start"))?,
            end: date(input.str_at("end"))?,
        },
        plan: String::new(),
        paid: amount(input, "paid", currency)?,
    };
    let rows = rows
        .iter()
        .map(|row| usage(row, &scope, currency))
        .collect::<Result<Vec<_>>>()?;
    let capture = match input.str_at("capture") {
        Some("complete") => Capture::Complete,
        Some("sampled") => Capture::Sampled,
        _ => return Err("invalid_capture"),
    };
    let allocated = amount(input, "allocated_paid", currency)?;
    let estimate = subscription_savings(&subscription, &rows, currency, capture, allocated)
        .map_err(|_| "invalid_estimate")?;
    let coverage = estimate.estimate.coverage;
    // A complete bill may be used in full only for a complete valuation.
    let estimate = if allocated.is_none() && !coverage.is_partial() {
        subscription_savings(&subscription, &rows, currency, capture, subscription.paid)
            .map_err(|_| "invalid_estimate")?
    } else {
        estimate
    };
    let (difference_scope, difference) = match estimate.difference {
        SavingsDifference::Complete(value)
            if estimate.allocated_subscription_paid == subscription.paid =>
        {
            ("complete", Some(value))
        }
        SavingsDifference::Complete(value)
        | SavingsDifference::Partial {
            covered_difference: value,
            ..
        } => ("covered", Some(value)),
        SavingsDifference::Unavailable => ("unavailable", None),
    };
    let status = if estimate.estimate.api_equivalent.is_none() {
        "unavailable"
    } else if coverage.is_partial() {
        "partial"
    } else {
        "complete"
    };
    let optional_money = |value: Option<Money>| value.map(money).unwrap_or(Json::Null);
    // Priced usage is a floor on API cost. Compare it against the whole
    // subscription payment before claiming even a minimum saving.
    let minimum_savings = estimate
        .estimate
        .api_equivalent
        .zip(subscription.paid)
        .filter(|(api, paid)| {
            coverage.is_partial() && api.currency == paid.currency && api.amount > paid.amount
        })
        .map(|(api, paid)| Money {
            currency: api.currency,
            amount: Decimal(api.amount.0 - paid.amount.0),
        });
    let result = Json::object([
        ("ok", true.into()),
        ("start", date_text(subscription.period.start).into()),
        ("end", date_text(subscription.period.end).into()),
        ("status", status.into()),
        ("price_table", estimate.estimate.table_version.into()),
        (
            "api_equivalent",
            optional_money(estimate.estimate.api_equivalent),
        ),
        ("paid", optional_money(subscription.paid)),
        (
            "allocated_paid",
            optional_money(estimate.allocated_subscription_paid),
        ),
        ("difference", optional_money(difference)),
        ("difference_scope", difference_scope.into()),
        ("minimum_savings", optional_money(minimum_savings)),
        ("priced_tokens", coverage.priced_tokens.to_string().into()),
        (
            "observed_tokens",
            coverage.observed_tokens.to_string().into(),
        ),
        (
            "unattributed_tokens",
            coverage.unattributed_tokens.to_string().into(),
        ),
        ("unattributed_records", coverage.unattributed_records.into()),
        ("unknown_token_fields", coverage.unknown_token_fields.into()),
        ("unmatched_records", coverage.unmatched_records.into()),
        (
            "unpriced_models",
            Json::Array(
                estimate
                    .estimate
                    .unpriced_models
                    .into_iter()
                    .map(Json::from)
                    .collect(),
            ),
        ),
        ("sampled", (capture == Capture::Sampled).into()),
    ]);
    if input.bool_at("save") == Some(true) {
        let bytes = result.to_bytes().map_err(|_| "vault")?;
        let path = path(store, id);
        nx_vault::atomic::assert_safe_path(&path).map_err(|_| "vault")?;
        std::fs::create_dir_all(path.parent().ok_or("vault")?).map_err(|_| "vault")?;
        store
            .write_raw_private(&path, &bytes)
            .map_err(|_| "vault")?;
    }
    Ok(result)
}
