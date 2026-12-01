//! Small helpers: lenient number parsing, JSON compaction and Europe/Paris time
//! arithmetic (no chrono and no tz database, on purpose).
//!
//! EDF's customer area only serves metropolitan France, so every date a user gives is a
//! Europe/Paris wall-clock date whatever the machine's own time zone is. The EU rule is
//! hard-coded: CEST (UTC+2) from the last Sunday of March 01:00 UTC to the last Sunday of
//! October 01:00 UTC, CET (UTC+1) otherwise.

use serde_json::{Map, Value};

/// Parse a JSON value that the API may send either as a number or as a
/// numeric string (`"9"`). Returns `None` for anything else.
pub fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Round to `digits` decimals, so the LLM does not get `3.0534000000000003`.
pub fn round(x: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (x * p).round() / p
}

/// Recursively drop nulls, empty strings, empty arrays/objects and the given keys.
pub fn compact(v: Value, drop_keys: &[&str]) -> Value {
    match v {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if drop_keys.contains(&k.as_str()) {
                    continue;
                }
                let v = compact(v, drop_keys);
                if !is_empty(&v) {
                    out.insert(k, v);
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| compact(v, drop_keys))
                .filter(|v| !is_empty(v))
                .collect(),
        ),
        other => other,
    }
}

fn is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// Seconds since the Unix epoch.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// A calendar date (proleptic Gregorian).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date {
    pub year: i64,
    pub month: u32,
    pub day: u32,
}

impl Date {
    pub fn new(year: i64, month: u32, day: u32) -> Option<Self> {
        let d = Date { year, month, day };
        ((1..=12).contains(&month) && day >= 1 && Date::from_days(d.days()) == d).then_some(d)
    }

    /// Days since 1970-01-01.
    pub fn days(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    pub fn from_days(days: i64) -> Self {
        let (year, month, day) = civil_from_days(days);
        Date { year, month, day }
    }

    pub fn add_days(&self, n: i64) -> Self {
        Date::from_days(self.days() + n)
    }

    /// First day of the month `n` months away (`n` may be negative).
    pub fn add_months(&self, n: i64) -> Self {
        let m = self.year * 12 + i64::from(self.month) - 1 + n;
        Date {
            year: m.div_euclid(12),
            month: m.rem_euclid(12) as u32 + 1,
            day: 1,
        }
    }

    /// Unix seconds of this date's midnight in Europe/Paris.
    pub fn paris_midnight(&self) -> i64 {
        paris_to_unix(*self, 0, 0)
    }
}

impl std::fmt::Display for Date {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// Europe/Paris offset from UTC, in seconds, at the UTC instant `t`.
pub fn paris_offset(t: i64) -> i64 {
    let year = Date::from_days(t.div_euclid(86_400)).year;
    // Both switches happen at 01:00 UTC.
    let switch = |month| last_sunday(year, month).days() * 86_400 + 3600;
    if t >= switch(3) && t < switch(10) {
        7200
    } else {
        3600
    }
}

/// Last Sunday of a 31-day month (March, October).
fn last_sunday(year: i64, month: u32) -> Date {
    let last = Date {
        year,
        month,
        day: 31,
    };
    // 1970-01-01 was a Thursday: (days + 4) % 7 == 0 on Sundays.
    last.add_days(-(last.days() + 4).rem_euclid(7))
}

/// Europe/Paris wall-clock time → Unix seconds. An hour repeated in October maps to its
/// first occurrence (CEST), one skipped in March to the instant right after the switch.
pub fn paris_to_unix(date: Date, hour: u32, minute: u32) -> i64 {
    let naive = date.days() * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60;
    [7200, 3600]
        .into_iter()
        .find(|off| paris_offset(naive - off) == *off)
        .map_or(naive - 3600, |off| naive - off)
}

/// Unix seconds → Europe/Paris date and time of day (hour, minute).
pub fn paris_from_unix(t: i64) -> (Date, u32, u32) {
    let local = t + paris_offset(t);
    let secs = local.rem_euclid(86_400) as u32;
    (
        Date::from_days(local.div_euclid(86_400)),
        secs / 3600,
        secs / 60 % 60,
    )
}

/// Unix seconds → `2026-11-29T23:00:00Z`, the format of the API's `beginTs` / `endTs`.
pub fn iso_utc(t: i64) -> String {
    let d = Date::from_days(t.div_euclid(86_400));
    let secs = t.rem_euclid(86_400);
    format!(
        "{d}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// Parse `2026-11-30T07:00:00+01:00` (or `Z`, `+0100`, a space instead of `T`) into Unix
/// seconds: the format of the API's `startTime` / `endTime`.
pub fn parse_datetime(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, rest) = s.split_once([' ', 'T'])?;
    let date = parse_date(date)?;
    let split = rest.find(['+', '-', 'Z']).unwrap_or(rest.len());
    let (time, tz) = rest.split_at(split);
    let mut t = time.splitn(3, ':');
    let h: i64 = t.next()?.parse().ok()?;
    let m: i64 = t.next()?.parse().ok()?;
    // Seconds may carry a fraction (`59.999`).
    let sec: f64 = t.next().unwrap_or("0").parse().ok()?;
    let offset = match tz {
        "" | "Z" => 0,
        _ => {
            let sign = if tz.starts_with('-') { -1 } else { 1 };
            let digits: String = tz[1..].chars().filter(char::is_ascii_digit).collect();
            if digits.len() != 4 {
                return None;
            }
            let oh: i64 = digits[..2].parse().ok()?;
            let om: i64 = digits[2..].parse().ok()?;
            sign * (oh * 3600 + om * 60)
        }
    };
    Some(date.days() * 86_400 + h * 3600 + m * 60 + sec as i64 - offset)
}

/// `YYYY-MM-DD` → date, `None` when malformed or not a real day.
pub fn parse_date(s: &str) -> Option<Date> {
    let mut d = s.trim().splitn(3, '-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    Date::new(year, month, day)
}

/// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn date(y: i64, m: u32, d: u32) -> Date {
        Date::new(y, m, d).unwrap()
    }

    #[test]
    fn parses_numbers_and_numeric_strings() {
        assert_eq!(num(&json!(3.5)), Some(3.5));
        assert_eq!(num(&json!("9")), Some(9.0));
        assert_eq!(num(&json!("n/a")), None);
        assert_eq!(round(3.0534, 2), 3.05);
    }

    #[test]
    fn compacts_noise_away() {
        let v = json!({"a": null, "b": "", "c": [], "d": {"e": null}, "token": "x", "f": 0});
        assert_eq!(compact(v, &["token"]), json!({"f": 0}));
    }

    #[test]
    fn dates_are_validated_and_shifted() {
        assert!(Date::new(2026, 2, 29).is_none());
        assert!(Date::new(2028, 2, 29).is_some());
        assert!(Date::new(2026, 13, 1).is_none());
        assert!(parse_date("2026-11-31").is_none());
        assert_eq!(parse_date("2026-11-30"), Some(date(2026, 11, 30)));
        assert_eq!(date(2026, 12, 31).add_days(1), date(2027, 1, 1));
        assert_eq!(date(2026, 3, 1).add_days(-1), date(2026, 2, 28));
        assert_eq!(date(2026, 11, 30).add_months(1), date(2026, 12, 1));
        assert_eq!(date(2026, 1, 15).add_months(-1), date(2025, 12, 1));
        assert_eq!(date(2026, 11, 30).add_months(-11), date(2025, 12, 1));
        assert_eq!(date(2026, 11, 30).to_string(), "2026-11-30");
    }

    #[test]
    fn paris_follows_the_eu_dst_rule() {
        // Captured from the site: local midnights and their UTC instants.
        let utc = |s: &str| parse_datetime(s).unwrap();
        assert_eq!(
            date(2026, 11, 30).paris_midnight(),
            utc("2026-11-29T23:00:00Z")
        );
        assert_eq!(
            date(2026, 1, 1).paris_midnight(),
            utc("2025-12-31T23:00:00Z")
        );
        assert_eq!(
            date(2026, 7, 1).paris_midnight(),
            utc("2026-06-30T22:00:00Z")
        );
        // 2026 switches: March 29 and October 25.
        assert_eq!(last_sunday(2026, 3), date(2026, 3, 29));
        assert_eq!(last_sunday(2026, 10), date(2026, 10, 25));
        assert_eq!(paris_offset(utc("2026-03-29T00:59:59Z")), 3600);
        assert_eq!(paris_offset(utc("2026-03-29T01:00:00Z")), 7200);
        assert_eq!(paris_offset(utc("2026-10-25T00:59:59Z")), 7200);
        assert_eq!(paris_offset(utc("2026-10-25T01:00:00Z")), 3600);
        // The 23-hour and 25-hour days.
        let len = |d: Date| d.add_days(1).paris_midnight() - d.paris_midnight();
        assert_eq!(len(date(2026, 3, 29)), 23 * 3600);
        assert_eq!(len(date(2026, 10, 25)), 25 * 3600);
        assert_eq!(len(date(2026, 11, 30)), 24 * 3600);
        // 02:30 is skipped in March and repeated in October.
        assert_eq!(
            paris_to_unix(date(2026, 3, 29), 2, 30),
            utc("2026-03-29T01:30:00Z")
        );
        assert_eq!(
            paris_to_unix(date(2026, 10, 25), 2, 30),
            utc("2026-10-25T00:30:00Z")
        );
    }

    #[test]
    fn paris_roundtrip_and_iso() {
        let t = paris_to_unix(date(2026, 12, 1), 15, 41);
        assert_eq!(paris_from_unix(t), (date(2026, 12, 1), 15, 41));
        assert_eq!(iso_utc(t), "2026-12-01T14:41:00Z");
        let summer = paris_to_unix(date(2026, 8, 15), 0, 0);
        assert_eq!(iso_utc(summer), "2026-08-14T22:00:00Z");
        assert_eq!(paris_from_unix(summer), (date(2026, 8, 15), 0, 0));
    }

    #[test]
    fn parses_api_timestamps() {
        let utc = parse_datetime("2026-11-30T06:00:00Z").unwrap();
        assert_eq!(parse_datetime("2026-11-30T07:00:00+01:00"), Some(utc));
        assert_eq!(parse_datetime("2026-11-30 08:00:00+0200"), Some(utc));
        assert_eq!(parse_datetime("2026-11-30T01:00:00-05:00"), Some(utc));
        assert_eq!(
            parse_datetime("2026-11-30T22:59:59.999Z"),
            Some(utc + 17 * 3600 - 1)
        );
        assert!(parse_datetime("nope").is_none());
        assert!(parse_datetime("2026-11-30").is_none());
    }
}
