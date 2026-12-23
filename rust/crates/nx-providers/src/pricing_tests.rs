use super::*;
use crate::{Account, Product, TokenCounts};

fn amount(value: &str) -> Money {
    Money {
        currency: Currency::Usd,
        amount: Decimal::parse(value).unwrap(),
    }
}

fn usage() -> UsageRecord {
    UsageRecord {
        scope: BillingScope::Personal(Account {
            provider: Provider::OpenAi,
            product: Product::Subscription,
            region: Region::International,
            account_id: "fixture".into(),
        }),
        funding: UsageFunding::Subscription,
        date: Date::new(2026, 12, 22).unwrap(),
        model_provider: Provider::OpenAi,
        model: "gpt-6.3-astra".into(),
        price_market: Region::International,
        currency: Currency::Usd,
        price_tier: Some(PriceTier::StandardUpTo272k),
        tokens: TokenCounts {
            cache_read: Some(1_000_000),
            cache_write_30m: Some(1_000_000),
            cache_write_12h: Some(1_000_000),
            output: Some(1_000_000),
            ..TokenCounts::ZERO
        },
    }
}

#[test]
fn ttl_and_context_tier_change_the_price() {
    let short = usage();
    let long = UsageRecord {
        price_tier: Some(PriceTier::StandardAbove272k),
        ..short.clone()
    };
    for (row, expected) in [(short, "70.4"), (long, "120.8")] {
        let result = estimate(&[row], Currency::Usd, Capture::Complete).unwrap();
        assert_eq!(result.api_equivalent, Some(amount(expected)));
        assert_eq!(
            result.coverage.observed_fraction(),
            Some((4_000_000, 4_000_000))
        );
        assert!(!result.coverage.is_partial());
    }
}

#[test]
fn missing_price_is_unvalued_and_future_rates_are_not_backfilled() {
    let row = usage();
    for row in [
        UsageRecord {
            date: Date::new(2026, 12, 20).unwrap(),
            ..row.clone()
        },
        UsageRecord {
            price_market: Region::China,
            ..row.clone()
        },
        UsageRecord {
            price_tier: None,
            ..row.clone()
        },
        UsageRecord {
            model: "unknown".into(),
            tokens: TokenCounts::ZERO,
            ..row.clone()
        },
    ] {
        let result = estimate(&[row], Currency::Usd, Capture::Complete).unwrap();
        assert_eq!(result.api_equivalent, None);
        assert_eq!(result.coverage.unmatched_records, 1);
        assert!(result.coverage.is_partial());
    }
    let partial = UsageRecord {
        tokens: TokenCounts {
            cache_write: Some(1_000_000),
            input: None,
            ..row.tokens
        },
        ..row
    };
    let result = estimate(&[partial], Currency::Usd, Capture::Sampled).unwrap();
    assert_eq!(result.api_equivalent, Some(amount("70.4")));
    assert_eq!(result.coverage.unknown_token_fields, 1);
    assert_eq!(
        result.coverage.observed_fraction(),
        Some((4_000_000, 5_000_000))
    );
    assert!(result.coverage.is_partial());
}

#[test]
fn gemini_cache_write_uses_rate_effective_on_usage_date() {
    for (day, total) in [(11, "3"), (12, "3.75")] {
        let row = UsageRecord {
            date: Date::new(2027, 1, day).unwrap(),
            model: "gemini-4-neon".into(),
            model_provider: Provider::Google,
            price_tier: Some(PriceTier::Standard),
            tokens: TokenCounts {
                cache_write_5m: Some(1_000_000),
                ..TokenCounts::ZERO
            },
            ..usage()
        };
        let result = estimate(&[row], Currency::Usd, Capture::Complete).unwrap();
        assert_eq!(result.api_equivalent, Some(amount(total)));
        assert!(!result.coverage.is_partial());
    }
}

#[test]
fn savings_uses_only_matching_subscription_usage_and_actual_allocation() {
    let included = usage();
    let period = Period {
        start: included.date,
        end: Date::new(2027, 1, 1).unwrap(),
    };
    let subscription = Subscription {
        scope: included.scope.clone(),
        period,
        plan: "sample".into(),
        paid: Some(amount("20")),
    };
    let records = [
        included.clone(),
        UsageRecord {
            funding: UsageFunding::SubscriptionOverage,
            ..included.clone()
        },
        UsageRecord {
            funding: UsageFunding::Api,
            ..included.clone()
        },
        UsageRecord {
            funding: UsageFunding::Unknown,
            ..included.clone()
        },
        UsageRecord {
            date: period.end,
            ..included.clone()
        },
        UsageRecord {
            scope: BillingScope::Organization {
                provider: Provider::OpenAi,
                id: "other".into(),
            },
            ..included.clone()
        },
    ];
    let savings = subscription_savings(
        &subscription,
        &records,
        Currency::Usd,
        Capture::Complete,
        Some(amount("10")),
    )
    .unwrap();
    assert_eq!(savings.estimate.api_equivalent, Some(amount("70.4")));
    let coverage = savings.estimate.coverage;
    assert_eq!(coverage.observed_fraction(), Some((4_000_000, 8_000_000)));
    assert_eq!(coverage.unattributed_tokens, 4_000_000);
    assert_eq!(coverage.unattributed_records, 1);
    assert_eq!(
        savings.difference,
        SavingsDifference::Partial {
            covered_difference: amount("60.4"),
            coverage: savings.estimate.coverage,
        }
    );
    assert!(savings.estimate.coverage.is_partial());
    assert_eq!(
        subscription_savings(
            &subscription,
            &records,
            Currency::Usd,
            Capture::Sampled,
            Some(amount("21"))
        ),
        Err(EstimateError::InvalidAllocation),
    );
    assert_eq!(
        subscription_savings(
            &subscription,
            &records,
            Currency::Cny,
            Capture::Sampled,
            None
        ),
        Err(EstimateError::CurrencyMismatch),
    );
    let unknown_paid = Subscription {
        paid: None,
        ..subscription
    };
    let savings = subscription_savings(
        &unknown_paid,
        &records,
        Currency::Usd,
        Capture::Sampled,
        None,
    )
    .unwrap();
    assert_eq!(savings.difference, SavingsDifference::Unavailable);
}

#[test]
fn only_fully_priced_complete_usage_yields_a_complete_difference() {
    let row = usage();
    let subscription = Subscription {
        scope: row.scope.clone(),
        period: Period {
            start: row.date,
            end: Date::new(2027, 1, 1).unwrap(),
        },
        plan: "sample".into(),
        paid: Some(amount("100")),
    };
    let savings = subscription_savings(
        &subscription,
        std::slice::from_ref(&row),
        Currency::Usd,
        Capture::Complete,
        subscription.paid,
    )
    .unwrap();
    assert_eq!(
        savings.difference,
        SavingsDifference::Complete(amount("-29.6"))
    );

    let unpriced = UsageRecord {
        model: "unpriced".into(),
        ..row
    };
    let savings = subscription_savings(
        &subscription,
        &[unpriced],
        Currency::Usd,
        Capture::Complete,
        subscription.paid,
    )
    .unwrap();
    assert_eq!(savings.difference, SavingsDifference::Unavailable);
}

#[test]
fn all_six_vendor_price_sources_are_bundled() {
    let rates = official_rates();
    for provider in [
        Provider::OpenAi,
        Provider::Anthropic,
        Provider::Google,
        Provider::DeepSeek,
        Provider::Moonshot,
        Provider::Zhipu,
    ] {
        assert!(rates.iter().any(|rate| rate.provider == provider));
    }
    for rate in rates {
        assert!(rate.source.starts_with("https://"));
        assert!(rate
            .effective_until
            .is_none_or(|end| end > rate.effective_from));
    }
}
