//! Consumption series: date ranges, request chunks, parsing and shaping.
//!
//! Both endpoints (`consumptions` and `consumptions/load-curve`) answer with the same
//! shape (see `docs/edf-api.md`):
//!
//! ```json
//! {"period": {…}, "step": "P1D", "units": {"cost": "EUR", "energyMeter": "KWH"},
//!  "consumptions": [{
//!    "period": {"startTime": "2026-11-29T00:00:00+01:00", "endTime": "2026-11-30T00:00:00+01:00"},
//!    "energyMeter": {"total": 12.5, "byTariffHeading": {"HPJBLEU": 10.0, "HCJBLEU": 2.5}},
//!    "cost": {"total": 3.0534, "standingCharge": 1.0, "byTariffHeading": {"HPJBLEU": 1.7254}},
//!    "status": "COMPLETE", "nature": "REAL", "quality": 1, …}]}
//! ```

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::util::{Date, parse_date, parse_datetime, round};

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Granularity {
    /// Per hour, from the Linky load curve. At most 31 days per call.
    Hour,
    /// Per day. At most 2 years per call.
    Day,
    /// Per calendar month.
    Month,
    /// Per calendar year.
    Year,
}

impl Granularity {
    /// Longest range of one HTTP request, in buckets of `advance`.
    /// These are the sizes checked against the real API (the site itself asks for less).
    fn chunk(self) -> i64 {
        match self {
            Granularity::Hour => 30,  // days
            Granularity::Day => 365,  // days
            Granularity::Month => 12, // months
            Granularity::Year => 4,   // years
        }
    }

    /// Longest range of one tool call, in the same unit.
    fn max_span(self) -> i64 {
        match self {
            Granularity::Hour => 31,
            Granularity::Day => 731,
            Granularity::Month => 120,
            Granularity::Year => 20,
        }
    }

    fn unit(self) -> &'static str {
        match self {
            Granularity::Hour | Granularity::Day => "days",
            Granularity::Month => "months",
            Granularity::Year => "years",
        }
    }

    /// `date` moved by `n` chunk units.
    fn advance(self, date: Date, n: i64) -> Date {
        match self {
            Granularity::Hour | Granularity::Day => date.add_days(n),
            Granularity::Month => date.add_months(n),
            Granularity::Year => date.add_months(12 * n),
        }
    }

    /// Number of chunk units in `[begin, end)`.
    fn span(self, begin: Date, end: Date) -> i64 {
        let months = (end.year - begin.year) * 12 + i64::from(end.month) - i64::from(begin.month);
        match self {
            Granularity::Hour | Granularity::Day => end.days() - begin.days(),
            Granularity::Month => months,
            Granularity::Year => months / 12,
        }
    }

    /// Label of a bucket, cut from its `startTime` (already Europe/Paris wall-clock time).
    fn label(self, start_time: &str) -> String {
        let cut = |n: usize| start_time.get(..n).unwrap_or(start_time).to_owned();
        match self {
            Granularity::Hour => cut(16).replace('T', " "),
            Granularity::Day => cut(10),
            Granularity::Month => cut(7),
            Granularity::Year => cut(4),
        }
    }

    /// Decimals worth keeping on a cost: an hour costs a few cents.
    fn cost_digits(self) -> i32 {
        if self == Granularity::Hour { 4 } else { 2 }
    }
}

/// A resolved request: `[begin, end)`, both Europe/Paris midnights on bucket boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub begin: Date,
    pub end: Date,
}

impl Range {
    /// Resolve the user's `from` / `to` (inclusive; `YYYY-MM-DD`, `YYYY-MM` or `YYYY`).
    /// Defaults: `to` = today; `from` = yesterday (hour), 30 days (day), 12 months (month)
    /// or 4 years (year) ending at `to`.
    pub fn resolve(
        g: Granularity,
        from: Option<&str>,
        to: Option<&str>,
        today: Date,
    ) -> Result<Self, String> {
        let to = match to {
            // The future holds no data: stop at today.
            Some(s) => parse_bound(s, true)?.min(today),
            None => today,
        };
        let from = match from {
            Some(s) => parse_bound(s, false)?,
            None => match g {
                Granularity::Hour => to.add_days(-1),
                Granularity::Day => to.add_days(-29),
                Granularity::Month => to.add_months(-11),
                Granularity::Year => to.add_months(-36),
            },
        };
        if from > to {
            return Err(if from > today {
                format!("`from` ({from}) is in the future")
            } else {
                format!("`from` ({from}) is after `to` ({to})")
            });
        }
        let (begin, end) = match g {
            Granularity::Hour | Granularity::Day => (from, to.add_days(1)),
            Granularity::Month => (from.add_months(0), to.add_months(1)),
            Granularity::Year => (
                Date {
                    month: 1,
                    day: 1,
                    ..from
                },
                Date {
                    year: to.year + 1,
                    month: 1,
                    day: 1,
                },
            ),
        };
        if g.span(begin, end) > g.max_span() {
            return Err(format!(
                "range too long for granularity {}: at most {} {} per call",
                serde_json::to_string(&g)
                    .unwrap_or_default()
                    .trim_matches('"'),
                g.max_span(),
                g.unit()
            ));
        }
        Ok(Range { begin, end })
    }

    /// The HTTP requests that cover the range.
    pub fn chunks(&self, g: Granularity) -> Vec<Range> {
        let mut out = Vec::new();
        let mut begin = self.begin;
        while begin < self.end {
            let end = g.advance(begin, g.chunk()).min(self.end);
            out.push(Range { begin, end });
            begin = end;
        }
        out
    }

    /// Last day of the range (inclusive), for display.
    pub fn last_day(&self) -> Date {
        self.end.add_days(-1)
    }
}

/// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`. As an end bound, a year or a month means its last day.
fn parse_bound(s: &str, end: bool) -> Result<Date, String> {
    let s = s.trim();
    let bad = || format!("invalid date '{s}' (YYYY-MM-DD, YYYY-MM or YYYY)");
    let digits = |p: &str, n: usize| p.len() == n && p.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<&str> = s.split('-').collect();
    let first = match parts.as_slice() {
        [y] if digits(y, 4) => parse_date(&format!("{y}-01-01")),
        [y, m] if digits(y, 4) && digits(m, 2) => parse_date(&format!("{y}-{m}-01")),
        [y, m, d] if digits(y, 4) && digits(m, 2) && digits(d, 2) => parse_date(s),
        _ => None,
    }
    .ok_or_else(bad)?;
    Ok(match (end, parts.len()) {
        (true, 1) => first.add_months(12).add_days(-1),
        (true, 2) => first.add_months(1).add_days(-1),
        _ => first,
    })
}

/// One bucket of a response.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Unix seconds of the bucket start.
    pub start: i64,
    pub label: String,
    pub kwh: f64,
    /// Total cost, standing charge included.
    pub eur: f64,
    /// Share of the standing charge (subscription) in `eur`.
    pub subscription: f64,
    /// No data for this bucket (not received yet, or in the future).
    pub empty: bool,
    /// `estimated`, `incomplete` or both: anything other than complete, real data.
    pub flag: Option<String>,
    /// Tariff heading → (kWh, EUR), zero headings left out.
    pub by_tariff: BTreeMap<String, (f64, f64)>,
}

/// Parse the `consumptions` array of a response. Malformed entries are skipped.
pub fn parse_rows(v: &Value, g: Granularity) -> Vec<Row> {
    let Some(items) = v.get("consumptions").and_then(Value::as_array) else {
        return Vec::new();
    };
    items.iter().filter_map(|c| parse_row(c, g)).collect()
}

fn parse_row(c: &Value, g: Granularity) -> Option<Row> {
    let start_time = c.pointer("/period/startTime")?.as_str()?;
    let start = parse_datetime(start_time)?;
    let f = |p: &str| c.pointer(p).and_then(Value::as_f64).unwrap_or(0.0);
    let text = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("");
    let (status, nature) = (text("status"), text("nature"));

    let mut by_tariff: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for (ptr, is_cost) in [
        ("/energyMeter/byTariffHeading", false),
        ("/cost/byTariffHeading", true),
    ] {
        let headings = c.pointer(ptr).and_then(Value::as_object);
        for (name, x) in headings.into_iter().flatten() {
            let x = x.as_f64().unwrap_or(0.0);
            if x != 0.0 {
                let slot = by_tariff.entry(name.clone()).or_default();
                if is_cost { slot.1 = x } else { slot.0 = x }
            }
        }
    }

    let mut flags = Vec::new();
    if !matches!(nature, "REAL" | "EMPTY" | "") {
        flags.push(nature.to_lowercase());
    }
    if !matches!(status, "COMPLETE" | "EMPTY" | "") {
        flags.push(status.to_lowercase());
    }
    Some(Row {
        start,
        label: g.label(start_time),
        kwh: f("/energyMeter/total"),
        eur: f("/cost/total"),
        subscription: f("/cost/standingCharge"),
        empty: status == "EMPTY" || nature == "EMPTY",
        flag: (!flags.is_empty()).then(|| flags.join("+")),
        by_tariff,
    })
}

/// The tool output: one compact row per bucket, totals, and what is missing.
pub fn shape(
    g: Granularity,
    range: Range,
    rows: &[Row],
    breakdown: bool,
    requests: usize,
) -> Value {
    let (lo, hi) = (range.begin.paris_midnight(), range.end.paris_midnight());
    let digits = g.cost_digits();
    let mut out_rows = Vec::new();
    let mut no_data = Vec::new();
    let (mut kwh, mut eur, mut sub) = (0.0, 0.0, 0.0);
    let mut tariffs: BTreeMap<&str, (f64, f64)> = BTreeMap::new();
    let mut flagged = false;

    for r in rows.iter().filter(|r| r.start >= lo && r.start < hi) {
        if r.empty {
            no_data.push(r.label.as_str());
            continue;
        }
        kwh += r.kwh;
        eur += r.eur;
        sub += r.subscription;
        for (name, (k, e)) in &r.by_tariff {
            let slot = tariffs.entry(name).or_default();
            slot.0 += k;
            slot.1 += e;
        }
        flagged |= r.flag.is_some();
        let mut row = vec![
            json!(r.label),
            json!(round(r.kwh, 3)),
            json!(round(r.eur, digits)),
            json!(round(r.subscription, digits)),
            json!(r.flag),
        ];
        if breakdown {
            let split: Map<String, Value> = r
                .by_tariff
                .iter()
                .map(|(n, (k, e))| (n.clone(), json!([round(*k, 3), round(*e, digits)])))
                .collect();
            row.push(Value::Object(split));
        }
        out_rows.push(Value::Array(row));
    }

    let mut columns = vec!["start", "kwh", "eur", "eur_subscription", "flag"];
    if breakdown {
        columns.push("by_tariff");
    }
    let mut out = json!({
        "granularity": g,
        "from": range.begin.to_string(),
        "to": range.last_day().to_string(),
        "columns": columns,
        "rows": out_rows,
        "total": {
            "kwh": round(kwh, 3),
            "eur": round(eur, 2),
            "eur_subscription": round(sub, 2),
            "periods": out_rows.len(),
        },
        "requests": requests,
    });
    if !tariffs.is_empty() {
        let split: Map<String, Value> = tariffs
            .into_iter()
            .map(|(n, (k, e))| {
                (
                    n.to_owned(),
                    json!({"kwh": round(k, 3), "eur": round(e, 2)}),
                )
            })
            .collect();
        out["total"]["by_tariff"] = Value::Object(split);
    }
    if !no_data.is_empty() {
        // A year of missing hours is not worth listing.
        out["no_data"] = json!({
            "periods": no_data.len(),
            "first": no_data.first(),
            "last": no_data.last(),
        });
    }
    let mut notes = Vec::new();
    if flagged {
        notes.push(
            "flag: estimated = computed by EDF without a meter reading (typical for the last \
             days: values change once the reading arrives); incomplete = part of the period \
             is missing",
        );
    }
    if out_rows.is_empty() {
        notes.push(match g {
            Granularity::Hour => {
                "no hourly data: the load curve arrives the next day, and only when the \
                 collection of hourly data is enabled in the EDF / Enedis account"
            }
            _ => "no data for this range",
        });
    }
    if !notes.is_empty() {
        out["notes"] = json!(notes);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(y: i64, m: u32, d: u32) -> Date {
        Date::new(y, m, d).unwrap()
    }

    const TODAY: (i64, u32, u32) = (2026, 12, 1);

    fn resolve(g: Granularity, from: Option<&str>, to: Option<&str>) -> Result<Range, String> {
        Range::resolve(g, from, to, date(TODAY.0, TODAY.1, TODAY.2))
    }

    fn range(b: (i64, u32, u32), e: (i64, u32, u32)) -> Range {
        Range {
            begin: date(b.0, b.1, b.2),
            end: date(e.0, e.1, e.2),
        }
    }

    #[test]
    fn default_ranges() {
        use Granularity::*;
        assert_eq!(
            resolve(Hour, None, None),
            Ok(range((2026, 11, 30), (2026, 12, 2)))
        );
        assert_eq!(
            resolve(Day, None, None),
            Ok(range((2026, 11, 2), (2026, 12, 2)))
        );
        assert_eq!(
            resolve(Month, None, None),
            Ok(range((2026, 1, 1), (2027, 1, 1)))
        );
        assert_eq!(
            resolve(Year, None, None),
            Ok(range((2023, 1, 1), (2027, 1, 1)))
        );
    }

    #[test]
    fn bounds_snap_to_buckets() {
        use Granularity::*;
        assert_eq!(
            resolve(Day, Some("2026-11"), Some("2026-11")),
            Ok(range((2026, 11, 1), (2026, 12, 1)))
        );
        assert_eq!(
            resolve(Day, Some("2025"), Some("2025")),
            Ok(range((2025, 1, 1), (2026, 1, 1)))
        );
        assert_eq!(
            resolve(Month, Some("2026-03-17"), Some("2026-05-02")),
            Ok(range((2026, 3, 1), (2026, 6, 1)))
        );
        assert_eq!(
            resolve(Year, Some("2024-06"), Some("2025-02-01")),
            Ok(range((2024, 1, 1), (2026, 1, 1)))
        );
        assert_eq!(
            resolve(Hour, Some("2026-11-30"), Some("2026-11-30")),
            Ok(range((2026, 11, 30), (2026, 12, 1)))
        );
        // The future is cut at today.
        assert_eq!(
            resolve(Day, Some("2026-11-25"), Some("2027-01-15")),
            Ok(range((2026, 11, 25), (2026, 12, 2)))
        );
    }

    #[test]
    fn bad_ranges_are_refused() {
        use Granularity::*;
        assert!(resolve(Day, Some("nope"), None).is_err());
        assert!(resolve(Day, Some("2026-2-1"), None).is_err());
        assert!(resolve(Day, Some("2026-02-30"), None).is_err());
        assert!(resolve(Day, Some("2026-11-30"), Some("2026-11-01")).is_err());
        let future = resolve(Day, Some("2027-03-01"), None).unwrap_err();
        assert!(future.contains("future"));
        let long = resolve(Hour, Some("2026-10-01"), Some("2026-11-30")).unwrap_err();
        assert!(long.contains("hour") && long.contains("31 days"), "{long}");
        assert!(resolve(Hour, Some("2026-11-01"), Some("2026-12-01")).is_ok());
        assert!(resolve(Day, Some("2024-01-01"), None).is_err());
        assert!(resolve(Day, Some("2024-12-01"), Some("2026-11-30")).is_ok());
    }

    #[test]
    fn ranges_are_chunked() {
        use Granularity::*;
        let hours = range((2026, 11, 1), (2026, 12, 2));
        assert_eq!(
            hours.chunks(Hour),
            vec![
                range((2026, 11, 1), (2026, 12, 1)),
                range((2026, 12, 1), (2026, 12, 2))
            ]
        );
        assert_eq!(range((2025, 12, 1), (2026, 12, 1)).chunks(Day).len(), 1);
        assert_eq!(range((2024, 12, 1), (2026, 12, 1)).chunks(Day).len(), 2);
        let months = range((2025, 3, 1), (2026, 6, 1));
        assert_eq!(
            months.chunks(Month),
            vec![
                range((2025, 3, 1), (2026, 3, 1)),
                range((2026, 3, 1), (2026, 6, 1))
            ]
        );
        assert_eq!(range((2023, 1, 1), (2027, 1, 1)).chunks(Year).len(), 1);
        assert_eq!(range((2020, 1, 1), (2027, 1, 1)).chunks(Year).len(), 2);
        assert_eq!(hours.last_day(), date(2026, 12, 1));
    }

    /// The shape of real responses (captured 2026-12-01) with made-up figures: a day with
    /// every Tempo heading, an estimated day, and a day without data.
    fn days() -> Value {
        json!({
            "period": {"startTime": "2026-11-29T00:00:00+01:00", "endTime": "2026-12-02T00:00:00+01:00"},
            "step": "P1D",
            "units": {"cost": "EUR", "energyMeter": "KWH"},
            "consumptions": [
                {"period": {"startTime": "2026-11-29T00:00:00+01:00", "endTime": "2026-11-30T00:00:00+01:00"},
                 "energyMeter": {"total": 12.5, "byTariffHeading": {"HCJROUGE": 0, "HPJROUGE": 0, "HPJBLANC": 0, "HPJBLEU": 10.0, "HCJBLEU": 2.0, "HCJBLANC": 0.5}},
                 "cost": {"total": 3.0534, "standingCharge": 1.0, "standingChargeByComponents": {}, "byTariffHeading": {"HCJROUGE": 0, "HPJROUGE": 0, "HPJBLANC": 0, "HPJBLEU": 1.7254, "HCJBLEU": 0.2568, "HCJBLANC": 0.0712}},
                 "quality": 1, "errorFlags": [], "indexNatures": ["MKT_SMART_DISTRIBUTOR"], "status": "COMPLETE", "nature": "REAL", "aggregated": false, "usingLoadCurve": false},
                {"period": {"startTime": "2026-11-30T00:00:00+01:00", "endTime": "2026-12-01T00:00:00+01:00"},
                 "energyMeter": {"total": 0.8, "byTariffHeading": {"HPJROUGE": 0.8}},
                 "cost": {"total": 1.55, "standingCharge": 1.0, "standingChargeByComponents": {}, "byTariffHeading": {"HPJROUGE": 0.55}},
                 "quality": 0, "errorFlags": ["BAD_INDEX_INFORMATION_OR_CONTRACT_CHANGE_MISSING"], "indexNatures": ["MKT_SMART_DISTRIBUTOR"], "status": "COMPLETE", "nature": "ESTIMATED", "aggregated": false, "usingLoadCurve": false},
                {"period": {"startTime": "2026-12-01T00:00:00+01:00", "endTime": "2026-12-02T00:00:00+01:00"},
                 "energyMeter": {"total": 0, "byTariffHeading": {}},
                 "cost": {"total": 0, "standingCharge": 0, "standingChargeByComponents": {}, "byTariffHeading": {}},
                 "quality": 0, "errorFlags": [], "indexNatures": [], "status": "EMPTY", "nature": "EMPTY", "aggregated": false, "usingLoadCurve": false}
            ]
        })
    }

    #[test]
    fn rows_are_parsed() {
        let rows = parse_rows(&days(), Granularity::Day);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].label, "2026-11-29");
        assert_eq!(rows[0].start, date(2026, 11, 29).paris_midnight());
        assert_eq!((rows[0].kwh, rows[0].subscription), (12.5, 1.0));
        assert_eq!(rows[0].flag, None);
        assert_eq!(rows[0].by_tariff.len(), 3, "zero headings are dropped");
        assert_eq!(rows[0].by_tariff["HPJBLEU"], (10.0, 1.7254));
        assert_eq!(rows[1].flag.as_deref(), Some("estimated"));
        assert!(rows[2].empty && rows[2].flag.is_none());
        assert!(
            parse_rows(&json!({"consumptions": [{"period": {}}]}), Granularity::Day).is_empty()
        );
        assert!(parse_rows(&json!({}), Granularity::Day).is_empty());
    }

    #[test]
    fn labels_follow_the_granularity() {
        let t = "2026-11-30T07:00:00+01:00";
        assert_eq!(Granularity::Hour.label(t), "2026-11-30 07:00");
        assert_eq!(Granularity::Day.label(t), "2026-11-30");
        assert_eq!(Granularity::Month.label(t), "2026-11");
        assert_eq!(Granularity::Year.label(t), "2026");
        let row = json!({"consumptions": [{
            "period": {"startTime": "2026-01-01T00:00:00+01:00", "endTime": "2026-12-31T00:00:00+01:00"},
            "energyMeter": {"total": 3600.5}, "cost": {"total": 800.25, "standingCharge": 150.0},
            "status": "INCOMPLETE", "nature": "ESTIMATED"}]});
        let rows = parse_rows(&row, Granularity::Year);
        assert_eq!(rows[0].label, "2026");
        assert_eq!(rows[0].flag.as_deref(), Some("estimated+incomplete"));
    }

    #[test]
    fn output_is_compact_and_totalled() {
        let rows = parse_rows(&days(), Granularity::Day);
        let r = range((2026, 11, 29), (2026, 12, 2));
        let v = shape(Granularity::Day, r, &rows, false, 1);
        assert_eq!(v["granularity"], "day");
        assert_eq!(
            (&v["from"], &v["to"]),
            (&json!("2026-11-29"), &json!("2026-12-01"))
        );
        assert_eq!(
            v["columns"],
            json!(["start", "kwh", "eur", "eur_subscription", "flag"])
        );
        assert_eq!(v["rows"][0], json!(["2026-11-29", 12.5, 3.05, 1.0, null]));
        assert_eq!(
            v["rows"][1],
            json!(["2026-11-30", 0.8, 1.55, 1.0, "estimated"])
        );
        assert_eq!(
            v["rows"].as_array().unwrap().len(),
            2,
            "the empty day is not a row"
        );
        assert_eq!(v["total"]["kwh"], 13.3);
        assert_eq!(v["total"]["eur"], 4.6);
        assert_eq!(v["total"]["eur_subscription"], 2.0);
        assert_eq!(v["total"]["periods"], 2);
        assert_eq!(
            v["total"]["by_tariff"]["HPJBLEU"],
            json!({"kwh": 10.0, "eur": 1.73})
        );
        assert_eq!(v["total"]["by_tariff"]["HPJROUGE"]["kwh"], 0.8);
        assert_eq!(
            v["no_data"],
            json!({"periods": 1, "first": "2026-12-01", "last": "2026-12-01"})
        );
        assert!(v["notes"][0].as_str().unwrap().starts_with("flag:"));
    }

    #[test]
    fn breakdown_and_range_filter() {
        let rows = parse_rows(&days(), Granularity::Day);
        // Only the 29th is asked for: the API's extra buckets are dropped.
        let r = range((2026, 11, 29), (2026, 11, 30));
        let v = shape(Granularity::Day, r, &rows, true, 1);
        assert_eq!(v["columns"][5], "by_tariff");
        assert_eq!(v["rows"].as_array().unwrap().len(), 1);
        assert_eq!(
            v["rows"][0][5],
            json!({"HCJBLANC": [0.5, 0.07], "HCJBLEU": [2.0, 0.26], "HPJBLEU": [10.0, 1.73]})
        );
        assert!(v.get("no_data").is_none() && v.get("notes").is_none());
    }

    #[test]
    fn hours_keep_four_decimals_and_explain_emptiness() {
        let hour = json!({"step": "PT1H", "consumptions": [{
            "period": {"startTime": "2026-11-30T07:00:00+01:00", "endTime": "2026-11-30T08:00:00+01:00"},
            "energyMeter": {"total": 0.25, "byTariffHeading": {"HPJROUGE": 0.25}},
            "cost": {"total": 0.091667, "standingCharge": 0.041667, "byTariffHeading": {"HPJROUGE": 0.05}},
            "quality": 1, "status": "COMPLETE", "nature": "REAL", "aggregated": true, "usingLoadCurve": true}]});
        let rows = parse_rows(&hour, Granularity::Hour);
        let r = range((2026, 11, 30), (2026, 12, 1));
        let v = shape(Granularity::Hour, r, &rows, false, 1);
        assert_eq!(
            v["rows"][0],
            json!(["2026-11-30 07:00", 0.25, 0.0917, 0.0417, null])
        );
        let none = shape(Granularity::Hour, r, &[], false, 1);
        assert_eq!(none["total"]["periods"], 0);
        assert!(none["notes"][0].as_str().unwrap().contains("load curve"));
    }
}
