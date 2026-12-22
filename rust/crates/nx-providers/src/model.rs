use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    OpenAi,
    Anthropic,
    Google,
    DeepSeek,
    Moonshot,
    Zhipu,
    GitHub,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Product {
    Api,
    Subscription,
    Copilot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Region {
    China,
    International,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Account {
    pub provider: Provider,
    pub product: Product,
    pub region: Region,
    /// Application-assigned account identifier. Copilot uses the lowercase GitHub login.
    pub account_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BillingScope {
    /// Wallet observed using the bound key. No provider wallet ID was returned.
    KeyWallet(Account),
    Personal(Account),
    Organization {
        provider: Provider,
        id: String,
    },
    Project {
        provider: Provider,
        id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date {
    year: u16,
    month: u8,
    day: u8,
}

impl Date {
    pub const fn year_month_day(self) -> (u16, u8, u8) {
        (self.year, self.month, self.day)
    }

    pub(crate) const fn days_in_month(year: u16, month: u8) -> u8 {
        match month {
            4 | 6 | 9 | 11 => 30,
            2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
            2 => 28,
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            _ => 0,
        }
    }

    pub const fn new(year: u16, month: u8, day: u8) -> Option<Self> {
        if year == 0 || day == 0 || day > Self::days_in_month(year, month) {
            return None;
        }
        Some(Self { year, month, day })
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (year, rest) = text.split_once('-')?;
        let (month, day) = rest.split_once('-')?;
        Self::new(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub start: Date,
    /// Exclusive.
    pub end: Date,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Currency {
    Usd,
    Cny,
}

/// Decimal with twelve fractional digits, also used for fractional AI credits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Decimal(pub i128);

impl Decimal {
    pub const SCALE: i128 = 1_000_000_000_000;
    pub const ZERO: Self = Self(0);

    pub fn parse(text: &str) -> Option<Self> {
        let (negative, unsigned) = text.strip_prefix('-').map_or((false, text), |s| (true, s));
        let (significand, exponent) = match unsigned.split_once(['e', 'E']) {
            Some((significand, exponent)) => (significand, exponent.parse::<i32>().ok()?),
            None => (unsigned, 0),
        };
        let (whole, fraction) = significand.split_once('.').unwrap_or((significand, ""));
        if whole.is_empty()
            || !whole.bytes().all(|b| b.is_ascii_digit())
            || !fraction.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let digits = format!("{whole}{fraction}");
        let significant = digits.trim_start_matches('0').trim_end_matches('0');
        if significant.is_empty() {
            return Some(Self::ZERO);
        }
        let trailing_zeros = digits.len() - digits.trim_end_matches('0').len();
        let scale = 12 + i64::from(exponent) + trailing_zeros as i64 - fraction.len() as i64;
        let multiplier = 10_i128.checked_pow(u32::try_from(scale).ok()?)?;
        let signed = if negative {
            format!("-{significant}")
        } else {
            significant.to_owned()
        };
        Some(Self(signed.parse::<i128>().ok()?.checked_mul(multiplier)?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Money {
    pub currency: Currency,
    pub amount: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    pub scope: BillingScope,
    pub period: Period,
    pub plan: String,
    /// Amount actually paid, from a receipt or account billing.
    pub paid: Option<Money>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaUnit {
    Tokens,
    Requests,
    AiCredits,
    Percent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaWindow {
    pub scope: BillingScope,
    pub unit: QuotaUnit,
    pub used: Option<Decimal>,
    pub limit: Option<Decimal>,
    pub starts_at: Option<SystemTime>,
    pub resets_at: Option<SystemTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletBalance {
    pub available: Money,
    pub purchased: Option<Money>,
    pub granted: Option<Money>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    WalletAtFetch,
    DelayedBilling {
        provider_data_at: Option<SystemTime>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceSnapshot {
    pub scope: BillingScope,
    pub captured_at: SystemTime,
    pub source: &'static str,
    pub freshness: Freshness,
    pub stale: bool,
    pub available_for_api: Option<bool>,
    pub wallets: Vec<WalletBalance>,
    pub quota_windows: Vec<QuotaWindow>,
    pub ai_credit_usage: Option<AiCreditReport>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiCreditReport {
    pub username: String,
    pub period: Period,
    pub items: Vec<AiCreditUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiCreditUsage {
    pub product: String,
    pub sku: String,
    pub model: Option<String>,
    pub gross_credits: Decimal,
    pub discounted_credits: Decimal,
    pub net_credits: Decimal,
    pub price_per_credit: Option<Money>,
    pub gross_amount: Money,
    pub discount_amount: Money,
    /// Metered additional usage as reported by the billing system.
    pub net_amount: Money,
    pub reported_tokens: ReportedCreditTokens,
}

/// GitHub's report dimensions, without assumptions about token overlap or cache TTL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportedCreditTokens {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub image_input_tokens: Option<u64>,
    pub image_output_tokens: Option<u64>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TokenCounts {
    /// Text input excluding cache hits and writes.
    pub input: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub cache_write_5m: Option<u64>,
    pub cache_write_30m: Option<u64>,
    pub cache_write_1h: Option<u64>,
    pub cache_write_12h: Option<u64>,
    pub output: Option<u64>,
}

impl TokenCounts {
    pub const ZERO: Self = Self {
        input: Some(0),
        cache_read: Some(0),
        cache_write: Some(0),
        cache_write_5m: Some(0),
        cache_write_30m: Some(0),
        cache_write_1h: Some(0),
        cache_write_12h: Some(0),
        output: Some(0),
    };

    pub(crate) fn values(self) -> [Option<u64>; 8] {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageFunding {
    Subscription,
    SubscriptionOverage,
    Api,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceTier {
    Standard,
    StandardUpTo272k,
    StandardAbove272k,
    Peak,
    OffPeak,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRecord {
    pub scope: BillingScope,
    pub funding: UsageFunding,
    pub date: Date,
    /// Original model vendor, which can differ from the subscription vendor.
    pub model_provider: Provider,
    pub model: String,
    pub price_market: Region,
    pub currency: Currency,
    pub price_tier: Option<PriceTier>,
    pub tokens: TokenCounts,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CostRecord {
    SubscriptionPaid {
        scope: BillingScope,
        period: Period,
        actual: Money,
    },
    OverageBilled {
        scope: BillingScope,
        period: Period,
        actual: Money,
    },
    ApiDebited {
        scope: BillingScope,
        period: Period,
        actual: Money,
    },
    ApiEquivalent {
        scope: BillingScope,
        period: Period,
        estimate: crate::Estimate,
    },
}
