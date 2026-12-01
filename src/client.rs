//! Thin client for the (undocumented) EDF consumption API, in either flow.
//!
//! Two ways to authenticate (see `auth.rs`), picked automatically:
//! - **App**: a stable refresh token mints ~20-minute SSO access tokens, used as `Bearer`
//!   on `api-edf.edelia.fr`. Renews silently; no manual re-login.
//! - **Web**: the opaque token the browser holds, used on `suiviconso.edf.fr`. Short-lived;
//!   on a 401 the keychain is read again (the user may have re-run `--login`).
//!
//! Either way every call needs three headers (`Authorization: Bearer …`, `person-ext-id`,
//! `site-ext-id`) and the app's User-Agent in app mode. Quirks handled here:
//! - `beginTs` / `endTs` are UTC instants; the buckets of the response follow Europe/Paris.
//! - Hourly data only exists on the load-curve endpoint.
//! - Responses are cached for a few minutes: an assistant tends to ask twice.

use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::auth::{self, APP_BASE_URL, WEB_BASE_URL};
use crate::config::{Config, SITE_URL};
use crate::session::{self, Session, Source};
use crate::util::{iso_utc, now_unix};

/// `offer_family` of the site's settings (`jedi-env-settings`): EDF's residential offers.
const OFFER_FAMILY: &str = "FO008";
const CACHE_TTL: Duration = Duration::from_secs(600);
const CACHE_MAX: usize = 64;

#[derive(Debug)]
pub enum ApiError {
    /// No credentials, or the API rejected them (expired, logged out).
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

/// Which flow the client authenticates with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Web,
    App,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Web => "web session",
            Mode::App => "app refresh token",
        }
    }
}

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

/// A resolved authentication context: the flow, the credentials, and the host / UA to use.
#[derive(Clone)]
struct Resolved {
    mode: Mode,
    /// Web: the opaque token. App: the refresh token.
    session: Session,
    source: Source,
    base_url: String,
    user_agent: String,
}

pub struct Client {
    cfg: Config,
    http: reqwest::Client,
    /// Resolved on first use (or set eagerly by the `--login*` constructors).
    resolved: Mutex<Option<Resolved>>,
    /// App mode: the minted SSO access token in use.
    access: Mutex<Option<auth::Access>>,
    cache: Mutex<HashMap<String, (Instant, Value)>>,
}

impl Client {
    pub fn new(cfg: Config) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs))
            .build()
            .map_err(|e| ApiError::Other(format!("cannot build HTTP client: {e}")))?;
        Ok(Self {
            cfg,
            http,
            resolved: Mutex::new(None),
            access: Mutex::new(None),
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// A client bound to a web session that is not stored yet (`--login` validates first).
    pub fn with_web_session(cfg: Config, session: Session) -> Result<Self> {
        let base_url = cfg
            .base_url
            .clone()
            .unwrap_or_else(|| WEB_BASE_URL.to_owned());
        let user_agent = cfg.user_agent.clone();
        let client = Self::new(cfg)?;
        *client.resolved.try_lock().expect("fresh mutex") = Some(Resolved {
            mode: Mode::Web,
            session,
            source: Source::Env,
            base_url,
            user_agent,
        });
        Ok(client)
    }

    /// A client bound to an app refresh token that is not stored yet (`--login-app`).
    pub fn with_app_session(cfg: Config, session: Session) -> Result<Self> {
        let base_url = cfg
            .base_url
            .clone()
            .unwrap_or_else(|| APP_BASE_URL.to_owned());
        let user_agent = cfg.app_user_agent.clone();
        let client = Self::new(cfg)?;
        *client.resolved.try_lock().expect("fresh mutex") = Some(Resolved {
            mode: Mode::App,
            session,
            source: Source::Env,
            base_url,
            user_agent,
        });
        Ok(client)
    }

    /// The credentials in use, loading them on first call.
    pub async fn session(&self) -> Result<Session> {
        Ok(self.ensure().await?.session)
    }

    /// The flow in use, resolving it on first call.
    pub async fn mode(&self) -> Result<Mode> {
        Ok(self.ensure().await?.mode)
    }

    async fn ensure(&self) -> Result<Resolved> {
        let mut guard = self.resolved.lock().await;
        if let Some(r) = guard.as_ref() {
            return Ok(r.clone());
        }
        let r = resolve(&self.cfg).map_err(ApiError::Auth)?;
        *guard = Some(r.clone());
        Ok(r)
    }

    /// The bearer to send: the web token, or a minted (cached) app access token.
    async fn bearer(&self, r: &Resolved) -> Result<String> {
        match r.mode {
            Mode::Web => Ok(r.session.token.clone()),
            Mode::App => {
                {
                    let cached = self.access.lock().await;
                    if let Some(a) = cached.as_ref() {
                        if a.fresh() {
                            return Ok(a.token.clone());
                        }
                    }
                }
                self.mint(r).await
            }
        }
    }

    /// Mint a fresh app access token from the refresh token and cache it.
    async fn mint(&self, r: &Resolved) -> Result<String> {
        let access = auth::refresh(
            &self.http,
            &self.cfg.sso_url,
            &self.cfg.app_client_id,
            &r.user_agent,
            &r.session.token,
        )
        .await?;
        let token = access.token.clone();
        *self.access.lock().await = Some(access);
        Ok(token)
    }

    /// `GET {base}/api/{path}?{params}`, authenticated, cached.
    pub async fn get(&self, path: &str, params: &[(&str, String)]) -> Result<Value> {
        let key = cache_key(path, params);
        if let Some(hit) = self.cached(&key).await {
            return Ok(hit);
        }
        let mut r = self.ensure().await?;
        let mut retried = false;
        loop {
            let bearer = self.bearer(&r).await?;
            match self.send(&r, &bearer, path, params).await {
                Ok(v) => {
                    self.remember(key, &v).await;
                    return Ok(v);
                }
                Err(ApiError::Auth(_)) if !retried => {
                    retried = true;
                    match r.mode {
                        // Drop the stale access token; the next bearer() re-mints (and
                        // surfaces a dead refresh token as a helpful error).
                        Mode::App => *self.access.lock().await = None,
                        // The keychain may hold a newer session (`--login` was re-run).
                        Mode::Web => {
                            let fresh = (r.source == Source::Keychain)
                                .then(|| session::load(&self.cfg).ok())
                                .flatten();
                            match fresh {
                                Some((s, src)) if s.token != r.session.token => {
                                    r = Resolved {
                                        session: s,
                                        source: src,
                                        ..r.clone()
                                    };
                                    *self.resolved.lock().await = Some(r.clone());
                                }
                                _ => return Err(give_up(r.mode, &r.session, r.source)),
                            }
                        }
                    }
                }
                Err(ApiError::Auth(_)) => return Err(give_up(r.mode, &r.session, r.source)),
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

    async fn send(
        &self,
        r: &Resolved,
        bearer: &str,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<Value> {
        let url = format!("{}/api/{}", r.base_url, path.trim_start_matches('/'));
        let resp = self
            .http
            .get(&url)
            .query(params)
            .header("Accept", "application/json")
            .header("User-Agent", &r.user_agent)
            .header("Authorization", format!("Bearer {bearer}"))
            .header("person-ext-id", &r.session.person_ext_id)
            .header("site-ext-id", &r.session.site_ext_id)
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

/// Resolve the flow and credentials: the app session when one is configured, else the web
/// session. The base URL defaults per flow unless `EDF_BASE_URL` overrides it.
fn resolve(cfg: &Config) -> std::result::Result<Resolved, String> {
    if let Some((session, source)) = session::load_app(cfg)? {
        return Ok(Resolved {
            mode: Mode::App,
            session,
            source,
            base_url: cfg
                .base_url
                .clone()
                .unwrap_or_else(|| APP_BASE_URL.to_owned()),
            user_agent: cfg.app_user_agent.clone(),
        });
    }
    let (session, source) = session::load(cfg)?;
    Ok(Resolved {
        mode: Mode::Web,
        session,
        source,
        base_url: cfg
            .base_url
            .clone()
            .unwrap_or_else(|| WEB_BASE_URL.to_owned()),
        user_agent: cfg.user_agent.clone(),
    })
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

/// The user-facing error when a 401 could not be recovered.
fn give_up(mode: Mode, session: &Session, source: Source) -> ApiError {
    match mode {
        Mode::App => ApiError::Auth(
            "rejected by EDF (HTTP 401) even after renewing the access token. If this \
             persists the refresh token is probably dead — capture a fresh one and run \
             `mcp-edf --login-app`."
                .into(),
        ),
        Mode::Web => {
            let age = session
                .age(now_unix())
                .map(|a| format!(" (stored {a} ago)"))
                .unwrap_or_default();
            let fix = match source {
                Source::Keychain => "run `mcp-edf --login` (no restart needed)",
                Source::Env => "update EDF_ACCESS_TOKEN and restart the MCP client",
            };
            ApiError::Auth(format!(
                "rejected by EDF (HTTP 401){age}: it has expired or was signed out. \
                 Sign in again on {SITE_URL}, then {fix}"
            ))
        }
    }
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
    fn give_up_messages_fit_the_mode() {
        let mut s = Session::parse("0a1b2c3d-1111-4222-8333-444455556666:1:2").unwrap();
        s.saved_at = Some(now_unix() - 7200);
        let web = give_up(Mode::Web, &s, Source::Keychain).to_string();
        assert!(web.contains("stored 2 h ago") && web.contains("--login"));
        assert!(!web.contains("0a1b2c3d"), "no token in errors");
        assert!(
            give_up(Mode::Web, &s, Source::Env)
                .to_string()
                .contains("EDF_ACCESS_TOKEN")
        );
        let app = give_up(Mode::App, &s, Source::Keychain).to_string();
        assert!(app.contains("--login-app") && !app.contains("0a1b2c3d"));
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
