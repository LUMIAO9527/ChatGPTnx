use crate::{
    BillingScope, Currency, Date, Decimal, Money, Period, PriceTier, Provider, Region,
    Subscription, UsageFunding, UsageRecord,
};
use std::sync::LazyLock;

#[cfg(test)]
#[path = "pricing_tests.rs"]
mod tests;

pub const OFFICIAL_PRICE_VERSION: &str = "2026-12-22.1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenPrices {
    pub input: Option<Decimal>,
    pub cache_read: Option<Decimal>,
    pub cache_write: Option<Decimal>,
    pub cache_write_5m: Option<Decimal>,
    pub cache_write_30m: Option<Decimal>,
    pub cache_write_1h: Option<Decimal>,
    pub cache_write_12h: Option<Decimal>,
    pub output: Option<Decimal>,
}

impl TokenPrices {
    fn values(self) -> [Option<Decimal>; 8] {
        [
            self.input,
            self.cache_read,
            self.cache_write,
            self.cache_write_5m,
            self.cache_write_30m,
            self.cache_write_1h,
            self.cache_write_12h,
            self.output,
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriceRate {
    pub provider: Provider,
    pub model: &'static str,
    pub market: Region,
    pub currency: Currency,
    pub tier: PriceTier,
    pub source: &'static str,
    /// First date for which this table applies the verified rate.
    pub effective_from: Date,
    pub effective_until: Option<Date>,
    pub per_million: TokenPrices,
}

static RATES: LazyLock<Vec<PriceRate>> = LazyLock::new(|| {
    crate::official_prices::TABLE
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .map(|line| parse_rate(line).expect("invalid built-in price row"))
        .collect()
});

pub fn official_rates() -> &'static [PriceRate] {
    &RATES
}

fn parse_rate(line: &'static str) -> Option<PriceRate> {
    let [provider, model, market, currency, tier, from, until, input, read, write, write_5m, write_30m, write_1h, write_12h, output, source] =
        line.split('\t').collect::<Vec<_>>()[..]
    else {
        return None;
    };
    let optional_price = |text| {
        if text == "-" {
            Some(None)
        } else {
            let value = Decimal::parse(text)?;
            // Six fractional digits per million are exact at pico-unit/token precision.
            (value.0 >= 0 && value.0 % 1_000_000 == 0).then_some(Some(value))
        }
    };
    Some(PriceRate {
        provider: match provider {
            "openai" => Provider::OpenAi,
            "claude" => Provider::Anthropic,
            "gemini" => Provider::Google,
            "deepseek" => Provider::DeepSeek,
            "kimi" => Provider::Moonshot,
            "glm" => Provider::Zhipu,
            _ => return None,
        },
        model,
        market: match market {
            "intl" => Region::International,
            "cn" => Region::China,
            _ => return None,
        },
        currency: match currency {
            "USD" => Currency::Usd,
            "CNY" => Currency::Cny,
            _ => return None,
        },
        tier: match tier {
            "standard" => PriceTier::Standard,
            "<=272k" => PriceTier::StandardUpTo272k,
            ">272k" => PriceTier::StandardAbove272k,
            "peak" => PriceTier::Peak,
            "off-peak" => PriceTier::OffPeak,
            _ => return None,
        },
        effective_from: Date::parse(from)?,
        effective_until: if until == "-" {
            None
        } else {
            Some(Date::parse(until)?)
        },
        source,
        per_million: TokenPrices {
            input: optional_price(input)?,
            cache_read: optional_price(read)?,
            cache_write: optional_price(write)?,
            cache_write_5m: optional_price(write_5m)?,
            cache_write_30m: optional_price(write_30m)?,
            cache_write_1h: optional_price(write_1h)?,
            cache_write_12h: optional_price(write_12h)?,
            output: optional_price(output)?,
        },
    })
}

fn lookup(usage: &UsageRecord) -> Option<&'static PriceRate> {
    official_rates()
        .iter()
        .filter(|rate| {
            rate.provider == usage.model_provider
                && rate.model == usage.model
                && rate.market == usage.price_market
                && rate.currency == usage.currency
                && Some(rate.tier) == usage.price_tier
                && rate.effective_from <= usage.date
                && rate.effective_until.is_none_or(|end| usage.date < end)
        })
        .max_by_key(|rate| rate.effective_from)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capture {
    Complete,
    Sampled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Coverage {
    pub capture: Capture,
    pub priced_tokens: u128,
    pub observed_tokens: u128,
    pub unattributed_tokens: u128,
    pub unattributed_records: usize,
    pub unknown_token_fields: usize,
    pub unmatched_records: usize,
}

impl Coverage {
    /// Share of observed tokens priced. Missing token counts and sample coverage
    /// are separate because their denominators are unknown.
    pub fn observed_fraction(self) -> Option<(u128, u128)> {
        (self.observed_tokens > 0).then_some((self.priced_tokens, self.observed_tokens))
    }

    pub fn is_partial(self) -> bool {
        self.capture == Capture::Sampled
            || self.unknown_token_fields > 0
            || self.unmatched_records > 0
            || self.unattributed_records > 0
            || self.priced_tokens < self.observed_tokens
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Estimate {
    pub table_version: &'static str,
    pub api_equivalent: Option<Money>,
    pub coverage: Coverage,
    /// Models with no matching price or a known nonzero token class without a rate.
    pub unpriced_models: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateError {
    CurrencyMismatch,
    InvalidAllocation,
    InvalidPeriod,
    Overflow,
}

pub fn estimate(
    usage: &[UsageRecord],
    currency: Currency,
    capture: Capture,
) -> Result<Estimate, EstimateError> {
    estimate_records(usage.iter().map(|row| (row, true)), currency, capture)
}

fn estimate_records<'a>(
    usage: impl Iterator<Item = (&'a UsageRecord, bool)>,
    currency: Currency,
    capture: Capture,
) -> Result<Estimate, EstimateError> {
    let mut coverage = Coverage {
        capture,
        priced_tokens: 0,
        observed_tokens: 0,
        unattributed_tokens: 0,
        unattributed_records: 0,
        unknown_token_fields: 0,
        unmatched_records: 0,
    };
    let mut amount = 0_i128;
    let mut complete_zero = false;
    let mut unpriced_models = std::collections::BTreeSet::new();
    for (record, priceable) in usage {
        let counts = record.tokens.values();
        if !priceable {
            let known = counts.into_iter().flatten().map(u128::from).sum::<u128>();
            coverage.observed_tokens += known;
            coverage.unattributed_tokens += known;
            coverage.unattributed_records += 1;
            coverage.unknown_token_fields += counts.into_iter().filter(Option::is_none).count();
            continue;
        }
        if record.currency != currency {
            return Err(EstimateError::CurrencyMismatch);
        }
        let matched = lookup(record);
        if matched.is_none() {
            coverage.unmatched_records += 1;
            unpriced_models.insert(record.model.clone());
        }
        let rates = matched.map_or([None; 8], |rate| rate.per_million.values());
        complete_zero |= matched.is_some() && counts == [Some(0); 8];
        for (count, rate) in counts.into_iter().zip(rates) {
            let Some(count) = count else {
                coverage.unknown_token_fields += 1;
                continue;
            };
            coverage.observed_tokens += u128::from(count);
            if let Some(rate) = rate {
                coverage.priced_tokens += u128::from(count);
                let part = (rate.0 / 1_000_000)
                    .checked_mul(i128::from(count))
                    .ok_or(EstimateError::Overflow)?;
                amount = amount.checked_add(part).ok_or(EstimateError::Overflow)?;
            } else if count > 0 {
                unpriced_models.insert(record.model.clone());
            }
        }
    }
    let known_zero = complete_zero && coverage.observed_tokens == 0 && !coverage.is_partial();
    Ok(Estimate {
        table_version: OFFICIAL_PRICE_VERSION,
        api_equivalent: (coverage.priced_tokens > 0 || known_zero).then_some(Money {
            currency,
            amount: Decimal(amount),
        }),
        coverage,
        unpriced_models: unpriced_models.into_iter().collect(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Savings {
    pub scope: BillingScope,
    pub period: Period,
    pub estimate: Estimate,
    pub allocated_subscription_paid: Option<Money>,
    pub difference: SavingsDifference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavingsDifference {
    Complete(Money),
    /// Priced usage minus the supplied subscription allocation.
    Partial {
        covered_difference: Money,
        coverage: Coverage,
    },
    Unavailable,
}

pub fn subscription_savings(
    subscription: &Subscription,
    usage: &[UsageRecord],
    currency: Currency,
    capture: Capture,
    allocated_paid: Option<Money>,
) -> Result<Savings, EstimateError> {
    let period = subscription.period;
    if period.start >= period.end {
        return Err(EstimateError::InvalidPeriod);
    }
    if let Some(allocation) = allocated_paid {
        let paid = subscription.paid.ok_or(EstimateError::InvalidAllocation)?;
        if allocation.currency != currency || allocation.currency != paid.currency {
            return Err(EstimateError::CurrencyMismatch);
        }
        if allocation.amount < Decimal::ZERO || allocation.amount > paid.amount {
            return Err(EstimateError::InvalidAllocation);
        }
    }
    let included = usage
        .iter()
        .filter(|row| {
            row.scope == subscription.scope
                && matches!(
                    row.funding,
                    UsageFunding::Subscription | UsageFunding::Unknown
                )
                && period.start <= row.date
                && row.date < period.end
        })
        .map(|row| (row, row.funding == UsageFunding::Subscription));
    let estimate = estimate_records(included, currency, capture)?;
    let difference = estimate.api_equivalent.zip(allocated_paid).map_or(
        SavingsDifference::Unavailable,
        |(api, paid)| {
            let amount = Money {
                currency,
                amount: Decimal(api.amount.0 - paid.amount.0),
            };
            if estimate.coverage.is_partial() {
                SavingsDifference::Partial {
                    covered_difference: amount,
                    coverage: estimate.coverage,
                }
            } else {
                SavingsDifference::Complete(amount)
            }
        },
    );
    Ok(Savings {
        scope: subscription.scope.clone(),
        period,
        estimate,
        allocated_subscription_paid: allocated_paid,
        difference,
    })
}
