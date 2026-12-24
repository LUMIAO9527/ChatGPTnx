use crate::Json;

const MEMBERSHIP_DAYS: u32 = 30;

fn month_length(year: u32, month: u32) -> u32 {
    match month {
        2 => 28 + u32::from(year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)),
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => 0,
    }
}

fn parse_date(value: &str) -> Option<(u32, u32, u32)> {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || !bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 4 | 7) {
                *byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
    {
        return None;
    }
    let year = value[..4].parse().ok()?;
    let month = value[5..7].parse().ok()?;
    let day = value[8..].parse().ok()?;
    (year > 0 && (1..=month_length(year, month)).contains(&day)).then_some((year, month, day))
}

pub fn valid_date(value: &str) -> bool {
    parse_date(value).is_some()
}

pub fn created_at(meta: &Json) -> Option<f64> {
    meta.number_at("created_at")
        .filter(|value| *value > 0.0 && *value < 253_402_300_800.0)
}

pub fn membership_expiry(manual: Option<&str>, recorded_on: Option<&str>) -> Option<String> {
    if let Some(manual) = manual.filter(|value| valid_date(value)) {
        return Some(manual.to_owned());
    }
    let (mut year, mut month, mut day) = parse_date(recorded_on?)?;
    day += MEMBERSHIP_DAYS;
    while day > month_length(year, month) {
        day -= month_length(year, month);
        month += 1;
        if month == 13 {
            year += 1;
            month = 1;
        }
    }
    (year <= 9999).then(|| format!("{year:04}-{month:02}-{day:02}"))
}

pub fn day(timestamp: i64) -> String {
    // Proleptic Gregorian civil date, with the Unix epoch as day zero.
    let z = timestamp.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn local_day(seconds: i64) -> String {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn FileTimeToSystemTime(ft: *const u64, utc: *mut [u16; 8]) -> i32;
            fn SystemTimeToTzSpecificLocalTime(
                zone: *const std::ffi::c_void,
                utc: *const [u16; 8],
                local: *mut [u16; 8],
            ) -> i32;
        }
        if let Some(ft) = seconds
            .checked_add(11644473600)
            .and_then(|s| u64::try_from(s).ok())
            .and_then(|s| s.checked_mul(10_000_000))
        {
            let mut utc = [0; 8];
            let mut local = [0; 8];
            // Both SYSTEMTIME buffers have eight aligned WORDs. Null selects the host zone.
            if unsafe {
                FileTimeToSystemTime(&ft, &mut utc) != 0
                    && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
            } {
                return format!("{:04}-{:02}-{:02}", local[0], local[1], local[3]);
            }
        }
    }
    day(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn membership_expiry_uses_recorded_day_and_preserves_manual_override() {
        for (recorded, expected) in [
            ("2026-12-24", "2027-01-23"),
            ("2024-01-31", "2024-03-01"),
            ("2024-02-29", "2024-03-30"),
            ("2025-01-31", "2025-03-02"),
        ] {
            assert_eq!(
                membership_expiry(None, Some(recorded)).as_deref(),
                Some(expected)
            );
            assert_eq!(
                membership_expiry(Some(""), Some(recorded)).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(
            membership_expiry(Some("2027-01-18"), Some("2026-12-24")).as_deref(),
            Some("2027-01-18")
        );
        assert_eq!(
            membership_expiry(Some("2027-01-18"), None).as_deref(),
            Some("2027-01-18")
        );
        assert_eq!(membership_expiry(None, None), None);
    }
}
