//! MCP tools. Outputs are compact JSON shaped for an LLM: readable key names,
//! one array per row, numbers rounded, no customer identifiers or credentials.

use std::sync::Arc;

use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::client::{ApiError, Client, Step};
use crate::consumption::{Granularity, Range, parse_rows, shape};
use crate::util::{compact, now_unix, num, paris_from_unix};

type ToolResult = Result<String, String>;

const INSTRUCTIONS: &str = "Electricity consumption of the user's home as shown in their EDF \
customer area (suiviconso.edf.fr): energy drawn from the grid in kWh and its cost in EUR, per \
hour, day, month or year (get_consumption), and the supply contract (get_contract). \
`eur` is the cost computed by EDF from the contract's prices, standing charge included \
(`eur_subscription` is that share). Only grid consumption: solar production and \
self-consumption are not in these figures. Data arrives the next day: today is always missing \
and the last days may be flagged `estimated`. Dates are Europe/Paris. \
The server authenticates with EDF and can renew on its own, but a session can still expire: \
when a tool reports a rejected or missing session, tell the user to re-authenticate as the \
error and the README explain, then retry. Read-only.";

#[derive(Clone)]
pub struct EdfServer {
    client: Arc<Client>,
    tool_router: ToolRouter<Self>,
}

impl EdfServer {
    pub fn new(client: Client) -> Self {
        Self {
            client: Arc::new(client),
            tool_router: Self::tools(),
        }
    }
}

fn to_json(v: &Value) -> ToolResult {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

fn err(e: ApiError) -> String {
    e.to_string()
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ConsumptionParams {
    /// hour, day, month or year. Default: day.
    #[serde(default)]
    pub granularity: Option<Granularity>,
    /// First period, Europe/Paris: "YYYY-MM-DD", "YYYY-MM" or "YYYY". Default: yesterday
    /// (hour), 30 days (day), 12 months (month) or 4 years (year) up to `to`.
    #[serde(default)]
    pub from: Option<String>,
    /// Last period, inclusive, same formats ("2026-11" = until the end of November).
    /// Default: today.
    #[serde(default)]
    pub to: Option<String>,
    /// Add to every row its split by tariff heading (peak / off-peak, Tempo colour) as
    /// {heading: [kwh, eur]}. The totals always carry that split. Default: false.
    #[serde(default)]
    pub breakdown: Option<bool>,
}

#[tool_router(router = tools, vis = "pub")]
impl EdfServer {
    /// Electricity drawn from the grid, in kWh and EUR, per hour, day, month or year.
    /// Rows are [start, kwh, eur, eur_subscription, flag]: `eur` includes the standing
    /// charge share `eur_subscription`; `flag` is null for real, complete data, otherwise
    /// "estimated" and/or "incomplete". `total` sums the rows and splits them by tariff
    /// heading (HP = peak hours, HC = off-peak; Tempo adds the day colour: HPJBLEU,
    /// HCJBLANC, HPJROUGE…). Periods without data are counted in `no_data`, not listed as
    /// rows. Hours come from the Linky load curve (at most 31 days per call), the rest
    /// from the meter indexes (day: at most 2 years per call). Today is not available yet.
    #[tool(annotations(
        title = "Electricity consumption (kWh, EUR)",
        read_only_hint = true,
        open_world_hint = true
    ))]
    async fn get_consumption(&self, Parameters(p): Parameters<ConsumptionParams>) -> ToolResult {
        let (today, _, _) = paris_from_unix(now_unix());
        consumption(&self.client, &p, today)
            .await
            .and_then(|v| to_json(&v))
    }

    /// The electricity supply contract: tariff, option (BASE, HP/HC, TEMPO…), subscribed
    /// power in kVA and start date. With a peak-day option such as Tempo, also the colour
    /// of today and tomorrow (BLEU / BLANC / ROUGE), which sets the price of the kWh.
    #[tool(annotations(
        title = "Electricity contract",
        read_only_hint = true,
        open_world_hint = true
    ))]
    async fn get_contract(&self) -> ToolResult {
        contract(&self.client).await.and_then(|v| to_json(&v))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for EdfServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("mcp-edf", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}

/// `get_consumption`, also used by `--check`.
pub async fn consumption(
    client: &Client,
    p: &ConsumptionParams,
    today: crate::util::Date,
) -> Result<Value, String> {
    let g = p.granularity.unwrap_or(Granularity::Day);
    let range = Range::resolve(g, p.from.as_deref(), p.to.as_deref(), today)?;
    let chunks = range.chunks(g);
    let mut rows = Vec::new();
    for c in &chunks {
        let (begin, end) = (c.begin.paris_midnight(), c.end.paris_midnight());
        let body = match g {
            Granularity::Hour => client.load_curve(begin, end).await,
            Granularity::Day => client.consumptions(Step::Days, begin, end).await,
            Granularity::Month => client.consumptions(Step::Months, begin, end).await,
            Granularity::Year => client.consumptions(Step::Years, begin, end).await,
        }
        .map_err(err)?;
        rows.extend(parse_rows(&body, g));
    }
    Ok(shape(
        g,
        range,
        &rows,
        p.breakdown.unwrap_or(false),
        chunks.len(),
    ))
}

/// `get_contract`, also used by `--check` and `--login`.
pub async fn contract(client: &Client) -> Result<Value, String> {
    let body = client.contracts().await.map_err(err)?;
    let mut out = shape_contracts(&body);
    // The colour of the day only exists for peak-day options; never fail the tool for it.
    if let (Some(tariff), Some(option)) = (
        out.pointer("/current/tariff").and_then(Value::as_str),
        out.pointer("/current/option").and_then(Value::as_str),
    ) {
        if option.eq_ignore_ascii_case("TEMPO") {
            if let Ok(days) = client.peak_days(tariff, option).await {
                let colours = shape_peak_days(&days);
                if !colours.is_empty() {
                    out["tempo_days"] = Value::Object(colours);
                }
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Shaping (pure functions, unit-tested)
// ---------------------------------------------------------------------------

/// `{"contracts": [{date, supplyContractParameters: {TARIFF, TARIFF_OPTION, SUBSCRIBED_POWER…}}]}`
/// → the contract in force (the most recent one) and, if any, the earlier ones.
pub fn shape_contracts(body: &Value) -> Value {
    let mut all: Vec<Value> = body
        .get("contracts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| {
            let p = |k: &str| c.pointer(&format!("/supplyContractParameters/{k}"));
            let peak = p("PEAK_LOAD_GROUP")
                .and_then(Value::as_str)
                .filter(|g| *g != "NO_PEAK_LOAD_GROUP");
            compact(
                json!({
                    "since": c.get("date").and_then(Value::as_str).map(|d| d.get(..10).unwrap_or(d)),
                    "tariff": p("TARIFF"),
                    "option": p("TARIFF_OPTION"),
                    "subscribed_power_kva": p("SUBSCRIBED_POWER").and_then(num),
                    "peak_load_group": peak,
                }),
                &[],
            )
        })
        .collect();
    // ISO dates sort as text.
    all.sort_by(|a, b| a["since"].as_str().cmp(&b["since"].as_str()));
    let current = all.pop().unwrap_or(Value::Null);
    compact(json!({"current": current, "previous": all}), &[])
}

/// `{"types": [{"day": "2026-12-01", "value": "BLANC"}, …]}` → `{"2026-12-01": "BLANC"}`.
pub fn shape_peak_days(body: &Value) -> Map<String, Value> {
    body.get("types")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let day = t.get("day")?.as_str()?;
            let value = t.get("value")?.as_str()?;
            Some((day.to_owned(), json!(value)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_is_readable() {
        // The shape captured on 2026-12-01, with made-up values.
        let body = json!({"contracts": [{
            "date": "2025-03-14T00:00:00+01:00",
            "generationDate": "2025-03-17T09:30:00+01:00",
            "modificationDate": "2025-03-17T09:30:00+01:00",
            "supplyContractParameters": {
                "TARIFF_OPTION": "TEMPO", "PEAK_LOAD_GROUP": "NO_PEAK_LOAD_GROUP",
                "TARIFF": "TARIF_BLEU_V2", "SUBSCRIBED_POWER": "9",
                "TPN_CATEGORY": null, "MILLESIME": "0"},
            "tariffCalendars": []}]});
        assert_eq!(
            shape_contracts(&body),
            json!({"current": {"since": "2025-03-14", "tariff": "TARIF_BLEU_V2",
                               "option": "TEMPO", "subscribed_power_kva": 9.0}})
        );
        assert_eq!(shape_contracts(&json!({"contracts": []})), json!({}));
    }

    #[test]
    fn latest_contract_is_the_current_one() {
        let c = |date: &str, option: &str| {
            json!({"date": date, "supplyContractParameters": {
                "TARIFF": "TARIF_BLEU_V2", "TARIFF_OPTION": option, "SUBSCRIBED_POWER": "12"}})
        };
        let body = json!({"contracts": [
            c("2025-03-14T00:00:00+01:00", "TEMPO"),
            c("2021-09-01T00:00:00+02:00", "HPHC"),
        ]});
        let v = shape_contracts(&body);
        assert_eq!(v["current"]["option"], "TEMPO");
        assert_eq!(v["previous"][0]["since"], "2021-09-01");
    }

    #[test]
    fn tempo_colours_are_keyed_by_day() {
        let body = json!({"offerFamily": "FO008", "tariff": "TARIF_BLEU_V2", "tariffOption": "TEMPO",
            "types": [{"day": "2026-12-01", "value": "BLANC"}, {"day": "2026-12-02", "value": "ROUGE"}]});
        let m = shape_peak_days(&body);
        assert_eq!(
            Value::Object(m),
            json!({"2026-12-01": "BLANC", "2026-12-02": "ROUGE"})
        );
        assert!(shape_peak_days(&json!({})).is_empty());
    }

    #[test]
    fn params_are_all_optional() {
        let p: ConsumptionParams = serde_json::from_value(json!({})).unwrap();
        assert!(p.granularity.is_none() && p.from.is_none() && p.breakdown.is_none());
        let p: ConsumptionParams =
            serde_json::from_value(json!({"granularity": "hour", "from": "2026-11-30"})).unwrap();
        assert_eq!(p.granularity, Some(Granularity::Hour));
        assert!(
            serde_json::from_value::<ConsumptionParams>(json!({"granularity": "week"})).is_err()
        );
    }
}
