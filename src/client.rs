//! Thin client for the (undocumented) API behind suiviconso.edf.fr.
//!
//! Quirks handled here so the tools don't have to:
//! - Every call needs three headers: `Authorization: Bearer <token>`, `person-ext-id` and
//!   `site-ext-id`. Any of them missing → HTTP 401, with no hint about which one.
//! - There is no refresh token: on a 401 the session is read again from the keychain (the
//!   user may have run `--login` since), and the call retried once.
//! - `beginTs` / `endTs` are UTC instants; the buckets of the response follow Europe/Paris.
//! - Hourly data only exists on the load-curve endpoint: `consumptions` with
//!   `stepUnit=HOURS` answers too, with meaningless index-based estimates.
//! - Responses are cached for a few minutes: an assistant tends to ask twice.

use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::config::{Config, SITE_URL};
use crate::session::{self, Session, Source};
use crate::util::{iso_utc, now_unix};

/// `offer_family` of the site's settings (`jedi-env-settings`): EDF's residential offers.
const OFFER_FAMILY: &str = "FO008";
const CACHE_TTL: Duration = Duration::from_secs(600);
const CACHE_MAX: usize = 64;

#[derive(Debug)]
pub enum ApiError {
    /// No session, or the API rejected it (expired, logged out).
    Auth(String),
    /// Anything else (network, bot protection, unexpected payload).
    Other(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Auth(m) => write!(f, "EDF session: {m}"),
            ApiError::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ApiError {}

pub type Result<T> = std::result::Result<T, ApiError>;

/// Bucket size of the `consumptions` endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Days,
    Months,
    Years,
}

impl Step {
    fn unit(self) -> &'static str {
        match self {
            Step::Days => "DAYS",
            Step::Months => "MONTHS",
            Step::Years => "YEARS",
        }
    }
}

pub struct Client {
    cfg: Config,
    http: reqwest::Client,
    session: Mutex<Option<(Session, Source)>>,
    cache: Mutex<HashMap<String, (Instant, Value)>>,
}

impl Client {
    pub fn new(cfg: Config) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs))
            .user_agent(&cfg.user_agent)
            .build()
            .map_err(|e| ApiError::Other(format!("cannot build HTTP client: {e}")))?;
        Ok(Self {
            cfg,
            http,
            session: Mutex::new(None),
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// A client bound to a session that is not stored yet (`--login` validates it first).
    pub fn with_session(cfg: Config, session: Session) -> Result<Self> {
        let client = Self::new(cfg)?;
        // `Env`: never replaced by whatever the keychain holds.
        *client.session.try_lock().expect("fresh mutex") = Some((session, Source::Env));
        Ok(client)
    }

    /// The session in use, loading it on first call.
    pub async fn session(&self) -> Result<Session> {
        Ok(self.ensure_session().await?.0)
    }

    async fn ensure_session(&self) -> Result<(Session, Source)> {
        let mut guard = self.session.lock().await;
        if let Some(s) = guard.as_ref() {
            return Ok(s.clone());
        }
        let s = session::load(&self.cfg).map_err(ApiError::Auth)?;
        *guard = Some(s.clone());
        Ok(s)
    }

    /// `GET {base}/api/{path}?{params}`, authenticated, cached.
    pub async fn get(&self, path: &str, params: &[(&str, String)]) -> Result<Value> {
        let key = cache_key(path, params);
        if let Some(hit) = self.cached(&key).await {
            return Ok(hit);
        }
        let mut retried = false;
        loop {
            let (session, source) = self.ensure_session().await?;
            match self.send(path, params, &session).await {
                Err(ApiError::Auth(_)) => {
                    // Rejected. A keychain session may have been renewed by `--login`
                    // while this server was running: read it again, once.
                    if !retried && source == Source::Keychain {
                        retried = true;
                        if let Ok(fresh) = session::load(&self.cfg) {
                            if fresh.0.token != session.token {
                                *self.session.lock().await = Some(fresh);
                                continue;
                            }
                        }
                    }
                    return Err(expired(&session, source));
                }
                Ok(v) => {
                    self.remember(key, &v).await;
                    return Ok(v);
                }
                other => return other,
            }
        }
    }

    async fn cached(&self, key: &str) -> Option<Value> {
        let cache = self.cache.lock().await;
        cache
            .get(key)
            .filter(|(at, _)| at.elapsed() < CACHE_TTL)
            .map(|(_, v)| v.clone())
    }

    async fn remember(&self, key: String, v: &Value) {
        let mut cache = self.cache.lock().await;
        if cache.len() >= CACHE_MAX {
            cache.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
            if cache.len() >= CACHE_MAX {
                cache.clear();
            }
        }
        cache.insert(key, (Instant::now(), v.clone()));
    }

    async fn send(&self, path: &str, params: &[(&str, String)], s: &Session) -> Result<Value> {
        let url = format!("{}/api/{}", self.cfg.base_url, path.trim_start_matches('/'));
        let resp = self
            .http
            .get(&url)
            .query(params)
            .header("Accept", "application/json")
            .header("Authorization", format!("Bearer {}", s.token))
            .header("person-ext-id", &s.person_ext_id)
            .header("site-ext-id", &s.site_ext_id)
            .send()
            .await
            .map_err(|e| ApiError::Other(format!("{path}: {}", e.without_url())))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| ApiError::Other(format!("{path}: {}", e.without_url())))?;
        interpret(path, status, &text)
    }

    /// Consumption per day, month or year over `[begin, end)` (Unix seconds, both on
    /// Europe/Paris bucket boundaries). kWh from the meter indexes, cost from the contract.
    pub async fn consumptions(&self, step: Step, begin: i64, end: i64) -> Result<Value> {
        // Same bounds as the site: an exclusive `.000Z` end, except in the yearly view
        // which stops one millisecond before.
        let end_ts = match step {
            Step::Years => format!("{}.999Z", iso_utc(end - 1).trim_end_matches('Z')),
            _ => millis(end),
        };
        self.get(
            "v2/sites/-/consumptions",
            &[
                ("beginTs", millis(begin)),
                ("endTs", end_ts),
                ("stepUnit", step.unit().into()),
                ("stepValue", "1".into()),
                ("withEstimated", "SURROUNDING_ESTIMATED".into()),
                ("withLoadCurveCompletion", "true".into()),
                ("isGlobalConsumptionWanted", "false".into()),
            ],
        )
        .await
    }

    /// Hourly consumption from the Linky load curve over `[begin, end)`.
    pub async fn load_curve(&self, begin: i64, end: i64) -> Result<Value> {
        self.get(
            "v2/sites/-/consumptions/load-curve",
            &[
                ("beginTs", iso_utc(begin)),
                // The site asks up to the last second of the last day.
                ("endTs", iso_utc(end - 1)),
                ("stepUnit", "HOURS".into()),
                ("stepValue", "1".into()),
            ],
        )
        .await
    }

    /// Supply contracts in force today (tariff, option, subscribed power).
    pub async fn contracts(&self) -> Result<Value> {
        let now = now_unix();
        // Same window as the site: from now to the end of the (UTC) day.
        let end_of_day = now - now.rem_euclid(86_400) + 86_399;
        self.get(
            "v2/sites/-/elec-contracts",
            &[
                ("beginDate", iso_utc(now)),
                ("endDate", iso_utc(end_of_day)),
                ("withTariffCalendars", "false".into()),
            ],
        )
        .await
    }

    /// Colour of today and tomorrow for a peak-day option (Tempo: BLEU / BLANC / ROUGE).
    pub async fn peak_days(&self, tariff: &str, option: &str) -> Result<Value> {
        self.get(
            "v1/peak-day-types",
            &[
                ("offer-family", OFFER_FAMILY.into()),
                ("tariff", tariff.into()),
                ("tariff-option", option.into()),
            ],
        )
        .await
    }
}

/// `2026-11-29T23:00:00.000Z`
fn millis(t: i64) -> String {
    format!("{}.000Z", iso_utc(t).trim_end_matches('Z'))
}

fn cache_key(path: &str, params: &[(&str, String)]) -> String {
    let mut key = path.to_owned();
    for (k, v) in params {
        // The contract window starts "now": keep the day, so that it can be cached.
        let v = if *k == "beginDate" {
            &v[..v.len().min(10)]
        } else {
            v
        };
        key.push_str(&format!("|{k}={v}"));
    }
    key
}

fn expired(session: &Session, source: Source) -> ApiError {
    let age = session
        .age(now_unix())
        .map(|a| format!(" (stored {a} ago)"))
        .unwrap_or_default();
    let fix = match source {
        Source::Keychain => "run `mcp-edf --login` (no restart needed)".to_owned(),
        Source::Env => "update EDF_ACCESS_TOKEN and restart the MCP client".to_owned(),
    };
    ApiError::Auth(format!(
        "rejected by EDF (HTTP 401){age}: it has expired or was signed out. \
         Sign in again on {SITE_URL}, then {fix}"
    ))
}

/// Map an HTTP status + body to a JSON payload or a typed error.
fn interpret(path: &str, status: StatusCode, text: &str) -> Result<Value> {
    let body: Option<Value> = serde_json::from_str(text).ok();
    if status == StatusCode::UNAUTHORIZED {
        return Err(ApiError::Auth(format!("{path}: HTTP 401")));
    }
    if status.is_success() {
        return body
            .filter(|b| b.is_object() || b.is_array())
            .ok_or_else(|| ApiError::Other(format!("{path}: HTTP {status} without JSON")));
    }
    // Error bodies look like {"timestamp":…,"path":…,"status":…,"error":"…","requestId":"…"}.
    let detail = body
        .as_ref()
        .and_then(|b| b.get("message").or_else(|| b.get("error")))
        .and_then(Value::as_str)
        .unwrap_or("");
    let hint = if status == StatusCode::FORBIDDEN && body.is_none() {
        " (not from the API: probably EDF's bot protection refusing a non-browser client)"
    } else {
        ""
    };
    Err(ApiError::Other(format!(
        "{path}: HTTP {} {detail}{hint}",
        status.as_u16()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn success_needs_json() {
        let ok = interpret("x", StatusCode::OK, r#"{"step":"P1D","consumptions":[]}"#).unwrap();
        assert_eq!(ok["step"], "P1D");
        let html = interpret("x", StatusCode::OK, "<html>login</html>").unwrap_err();
        assert!(matches!(html, ApiError::Other(m) if m.contains("without JSON")));
    }

    #[test]
    fn errors_are_typed() {
        let body = json!({"timestamp": 1, "path": "/api/v2/x", "status": 401,
                          "error": "Unauthorized", "requestId": "r"})
        .to_string();
        let auth = interpret("x", StatusCode::UNAUTHORIZED, &body).unwrap_err();
        assert!(matches!(auth, ApiError::Auth(_)));
        let bad = interpret(
            "x",
            StatusCode::BAD_REQUEST,
            r#"{"status":400,"error":"Bad Request"}"#,
        )
        .unwrap_err();
        assert!(matches!(bad, ApiError::Other(m) if m.contains("HTTP 400 Bad Request")));
        let blocked =
            interpret("x", StatusCode::FORBIDDEN, "<html>Access Denied</html>").unwrap_err();
        assert!(matches!(blocked, ApiError::Other(m) if m.contains("bot protection")));
    }

    #[test]
    fn expired_sessions_say_what_to_do() {
        let mut s = Session::parse("0a1b2c3d-1111-4222-8333-444455556666:1:2").unwrap();
        s.saved_at = Some(now_unix() - 7200);
        let msg = expired(&s, Source::Keychain).to_string();
        assert!(msg.contains("stored 2 h ago") && msg.contains("--login"));
        assert!(!msg.contains("0a1b2c3d"), "no token in errors");
        let env = expired(&s, Source::Env).to_string();
        assert!(env.contains("EDF_ACCESS_TOKEN"));
    }

    #[test]
    fn timestamps_and_cache_keys() {
        let t = crate::util::parse_datetime("2026-11-29T23:00:00Z").unwrap();
        assert_eq!(millis(t), "2026-11-29T23:00:00.000Z");
        let a = cache_key("p", &[("beginDate", "2026-12-01T14:38:33Z".into())]);
        let b = cache_key("p", &[("beginDate", "2026-12-01T14:40:02Z".into())]);
        assert_eq!(a, b);
        assert_ne!(
            a,
            cache_key("p", &[("beginDate", "2026-12-02T00:00:01Z".into())])
        );
    }
}
