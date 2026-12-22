//! Reference tariff snapshot from v2.3.2. Integer milli-units per million tokens.
use super::Json;
use std::collections::{BTreeMap, BTreeSet};

// Cost stores quarter milli-units per million tokens.
const SUBUNITS_PER_MILLIONTH: u128 = 4_000;
const SUBUNITS_PER_CENT: u128 = 40_000_000;

fn millionths(subunits: u128) -> Json {
    let whole = subunits / SUBUNITS_PER_MILLIONTH;
    let fraction = (subunits % SUBUNITS_PER_MILLIONTH) * 25;
    format!("{whole}.{fraction:05}").into()
}

fn parse_millionths(value: &str) -> Option<u128> {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    let whole = whole.parse::<u128>().ok()?;
    let fraction = match fraction.len() {
        0 => 0,
        len @ 1..=5 => fraction.parse::<u128>().ok()? * 10u128.pow(5 - len as u32),
        _ => return None,
    };
    if fraction % 25 != 0 {
        return None;
    }
    whole
        .checked_mul(SUBUNITS_PER_MILLIONTH)?
        .checked_add(fraction / 25)
}

fn canonical(mut m: &str) -> &str {
    if let Some((base, date)) = m.rsplit_once('-') {
        if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) {
            m = base
        }
    }
    if let Some((base, "low" | "medium" | "high" | "max")) = m.rsplit_once('-') {
        m = base.strip_suffix("-tiered").unwrap_or(base)
    }
    match m {
        "deepseek-r1-w8a8" | "deepseek-r1-0528" => "deepseek-r1",
        _ => m,
    }
}
fn rates(m: &str) -> Option<(&'static str, u128, u128, u128)> {
    Some(match m {
        "claude-haiku-4-5" => ("USD", 1000, 100, 5000),
        "claude-haiku-5-5" => ("USD", 100, 10, 500),
        "claude-opus-4-5" => ("USD", 5000, 500, 25000),
        "claude-opus-4-6" => ("USD", 5000, 500, 25000),
        "claude-opus-4-7" => ("USD", 5000, 500, 25000),
        "claude-opus-4-8" => ("USD", 5000, 500, 25000),
        "claude-opus-5" => ("USD", 5000, 500, 25000),
        "claude-opus-5-5" => ("USD", 4000, 200, 20000),
        "claude-sonnet-4-5" => ("USD", 3000, 300, 15000),
        "claude-sonnet-4-6" => ("USD", 3000, 300, 15000),
        "claude-sonnet-5" => ("USD", 2000, 200, 10000),
        "claude-sonnet-5-5" => ("USD", 2000, 100, 10000),
        "gemini-3.1-flash-lite" => ("USD", 250, 25, 1500),
        "gemini-4-carbon" => ("USD", 4000, 200, 20000),
        "gemini-4-hydrogen" => ("USD", 1500, 75, 7500),
        "gemini-4-neon" => ("USD", 3000, 150, 15000),
        "glm-4.7" => ("USD", 600, 110, 2200),
        "glm-5" => ("USD", 1000, 200, 3200),
        "glm-5.1" => ("USD", 1400, 260, 4400),
        "glm-5.2" => ("USD", 1400, 260, 4400),
        "glm-5.3" => ("USD", 1400, 260, 4400),
        "glm-5.3-flash" => ("USD", 150, 30, 500),
        "glm-5.3-flashx" => ("USD", 370, 75, 1250),
        "glm-5.4" => ("USD", 1400, 260, 4400),
        "gpt-5.2" => ("USD", 1750, 175, 14000),
        "gpt-5.3-codex" => ("USD", 1750, 175, 14000),
        "gpt-5.4" => ("USD", 2500, 250, 15000),
        "gpt-5.4-mini" => ("USD", 750, 75, 4500),
        "gpt-5.6-sol" => ("USD", 2500, 250, 15000),
        "gpt-6-astra" => ("USD", 10000, 1000, 50000),
        "gpt-6-luna" => ("USD", 100, 10, 500),
        "gpt-6-sol" => ("USD", 1000, 100, 5000),
        "gpt-6.1-sol" => ("USD", 2000, 100, 10000),
        "gpt-6.1-terra" => ("USD", 1000, 50, 5000),
        "gpt-6.2-astra" => ("USD", 8000, 400, 40000),
        "gpt-6.2-sol" => ("USD", 2000, 100, 10000),
        "gpt-6.3-astra" => ("USD", 8000, 400, 40000),
        "deepseek-flash" => ("CNY", 2000, 40, 8000),
        "deepseek-r1" => ("CNY", 4000, 1000, 16000),
        "deepseek-v4-flash" => ("CNY", 2000, 40, 8000),
        "deepseek-v4-flash-vision-exp" => ("CNY", 2000, 40, 8000),
        "deepseek-v4-pro" => ("CNY", 9000, 300, 27000),
        "deepseek-v4.1-flash" => ("CNY", 2000, 40, 8000),
        "deepseek-v4.1-flash-1017" => ("CNY", 2000, 40, 8000),
        "kimi-k3" => ("CNY", 20000, 2000, 100000),
        "qwen3.8-27b" => ("CNY", 3000, 600, 12000),
        _ => return None,
    })
}
#[derive(Default)]
pub(super) struct Cost {
    by_currency: BTreeMap<&'static str, (u128, u128)>,
    missing: BTreeSet<String>,
}
impl Cost {
    pub(super) fn record(
        &mut self,
        label: &str,
        input: u128,
        cached: u128,
        output: u128,
        write: u128,
        hour: u128,
    ) {
        let m = canonical(label);
        let Some((unit, mut base, mut cache, mut out)) = rates(m) else {
            self.missing.insert(label.to_owned());
            return;
        };
        if m == "claude-haiku-5-5" && input + cached > 100000 {
            base = 500;
            cache = 50;
            out = 2500
        }
        if matches!(m, "gpt-6-astra" | "gpt-6.2-astra") && input + cached > 272000 {
            base *= 2;
            cache *= 2;
            out = out * 3 / 2
        }
        // Four subunits represent the quarter-rate increments exactly.
        let amount = 4 * (input * base + cached * cache + output * out) + (write + 3 * hour) * base;
        let divisor = if m == "deepseek-r1" {
            4
        } else if m.starts_with("deepseek-") {
            2
        } else {
            1
        };
        let pair = self.by_currency.entry(unit).or_default();
        pair.0 += amount / divisor;
        pair.1 += amount;
    }
    pub(super) fn merge(&mut self, other: &Self) {
        for (unit, (lo, hi)) in &other.by_currency {
            let pair = self.by_currency.entry(unit).or_default();
            pair.0 += lo;
            pair.1 += hi;
        }
        self.missing.extend(other.missing.iter().cloned());
    }
    pub(super) fn add_report_entry(&mut self, row: &Json) {
        self.missing.extend(
            row.get("unpriced_models")
                .and_then(Json::as_array)
                .unwrap_or_default()
                .iter()
                .filter_map(Json::as_str)
                .map(str::to_owned),
        );
        let currency = match row.str_at("currency") {
            Some("USD") => "USD",
            Some("CNY") => "CNY",
            _ => return,
        };
        // Fall back to cents for caches written before exact amounts were stored.
        let amount = |field| {
            let (units, cents) = row.str_at(field)?.split_once('.')?;
            if cents.len() != 2 {
                return None;
            }
            let cents = u128::from(units.parse::<u64>().ok()?) * 100
                + u128::from(cents.parse::<u8>().ok()?);
            Some(cents * SUBUNITS_PER_CENT)
        };
        let exact = |field| row.str_at(field).and_then(parse_millionths);
        if let Some(high) = exact("millionth_amount")
            .or_else(|| amount("amount_max"))
            .or_else(|| amount("amount"))
        {
            let low = exact("millionth_min")
                .or_else(|| amount("amount_min"))
                .unwrap_or(high);
            let pair = self.by_currency.entry(currency).or_default();
            pair.0 = pair.0.saturating_add(low);
            pair.1 = pair.1.saturating_add(high);
        }
    }
    pub(super) fn report(&self) -> Json {
        let money = |v: u128| {
            let cents =
                v / SUBUNITS_PER_CENT + u128::from(v % SUBUNITS_PER_CENT >= SUBUNITS_PER_CENT / 2);
            Json::from(format!("{}.{:02}", cents / 100, cents % 100))
        };
        let mut rows = vec![];
        for (&unit, &(lo, hi)) in &self.by_currency {
            rows.push(Json::object([
                ("currency", unit.into()),
                ("price_version", "2026-12-13".into()),
                ("millionth_amount", millionths(hi)),
                ("millionth_min", millionths(lo)),
                ("amount", money(hi)),
                ("amount_min", money(lo)),
                ("amount_max", money(hi)),
                ("unpriced_models", Json::Array(vec![])),
            ]));
        }
        if !self.missing.is_empty() {
            rows.push(Json::object([
                ("amount", Json::Null),
                (
                    "unpriced_models",
                    Json::Array(self.missing.iter().map(Json::from).collect()),
                ),
            ]))
        }
        Json::Array(rows)
    }
}
#[test]
fn tiered_and_discounted_costs_are_separate() {
    let mut cost = Cost::default();
    cost.record("deepseek-r1", 1000000, 0, 0, 0, 0);
    cost.record("gpt-6-astra-tiered-high", 300000, 0, 0, 0, 0);
    let report = cost.report();
    let a = report.as_array().unwrap();
    assert_eq!(a[0].str_at("amount_min"), Some("1.00"));
    assert_eq!(a[0].str_at("amount_max"), Some("4.00"));
    assert_eq!(a[1].str_at("amount"), Some("6.00"));
}
