//! App-mode authentication: the EDF & Moi mobile app's OAuth refresh flow.
//!
//! The app signs in once through the EDF SSO (password and bot protection — not replayed
//! here) and keeps a long-lived **refresh token**. From it the server mints a ~20-minute
//! SSO access token and renews it silently, so the user never re-logs in. Those access
//! tokens are accepted directly as `Bearer` on `api-edf.edelia.fr`, the app's API host,
//! with the same `person-ext-id` / `site-ext-id` headers as the web flow.
//!
//! Two things make the refresh request go through:
//! - the app's `User-Agent` — without it Akamai answers `403 Access Denied` (HTML);
//! - the app's public OAuth client id (`EDFETMOI_iPhone`) with an empty secret, as HTTP
//!   Basic auth.
//!
//! The refresh token does **not** rotate: the same one is reused for every refresh, and the
//! response of a `refresh_token` grant carries no new refresh token.

use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde_json::Value;

use crate::client::{ApiError, Result};

/// Web flow: the site the browser session belongs to.
pub const WEB_BASE_URL: &str = "https://suiviconso.edf.fr";
/// App flow: the mobile app's API host (accepts the SSO access token directly).
pub const APP_BASE_URL: &str = "https://api-edf.edelia.fr";
/// The SSO token endpoint (OAuth 2, ForgeRock).
pub const SSO_TOKEN_URL: &str = "https://espace-client.edf.fr/sso/oauth2/INTERNET/access_token";
/// The app's public OAuth client id (empty secret). `EDFETMOI_Android` on Android.
pub const APP_CLIENT_ID: &str = "EDFETMOI_iPhone";
/// The app's User-Agent. Required: Akamai blocks clients without it.
pub const APP_USER_AGENT: &str = "edfetmoi/16.16/iOS";

/// Renew a bit before the real expiry, to avoid a 401 round-trip on a just-stale token.
const EARLY_RENEW_SECS: u64 = 60;

/// A minted SSO access token and when it should be treated as stale.
#[derive(Clone)]
pub struct Access {
    pub token: String,
    stale_at: Instant,
}

// Never print the access token.
impl std::fmt::Debug for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Access")
            .field("fresh", &self.fresh())
            .finish_non_exhaustive()
    }
}

impl Access {
    pub fn fresh(&self) -> bool {
        Instant::now() < self.stale_at
    }
}

/// POST the `refresh_token` grant to the SSO and return a fresh access token. The refresh
/// token itself is unchanged (no rotation), so the caller keeps reusing it.
pub async fn refresh(
    http: &reqwest::Client,
    sso_url: &str,
    client_id: &str,
    user_agent: &str,
    refresh_token: &str,
) -> Result<Access> {
    // The refresh token is URL-safe (a UUID), so no encoding is needed.
    let body = format!("grant_type=refresh_token&refresh_token={refresh_token}");
    let resp = http
        .post(sso_url)
        .basic_auth(client_id, Some(""))
        .header("User-Agent", user_agent)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|e| ApiError::Other(format!("SSO refresh: {}", e.without_url())))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| ApiError::Other(format!("SSO refresh: {}", e.without_url())))?;
    interpret_refresh(status, &text)
}

fn interpret_refresh(status: StatusCode, text: &str) -> Result<Access> {
    let body: Option<Value> = serde_json::from_str(text).ok();
    if let Some(at) = body
        .as_ref()
        .and_then(|b| b.get("access_token"))
        .and_then(Value::as_str)
    {
        let ttl = body
            .as_ref()
            .and_then(|b| b.get("expires_in"))
            .and_then(Value::as_u64)
            .unwrap_or(1199);
        return Ok(Access {
            token: at.to_owned(),
            stale_at: Instant::now()
                + Duration::from_secs(ttl.saturating_sub(EARLY_RENEW_SECS).max(30)),
        });
    }
    // A clean OAuth error means the refresh token itself is bad → re-login. Only this case
    // tells the user to capture a fresh one.
    if let Some(desc) = body
        .as_ref()
        .and_then(|b| b.get("error_description").or_else(|| b.get("error")))
        .and_then(Value::as_str)
    {
        return Err(ApiError::Auth(format!(
            "the refresh token was rejected ({desc}): capture a fresh one and run \
             `mcp-edf --login-app`"
        )));
    }
    // No token and no OAuth error: an infrastructure problem, not a dead token. Report it as
    // transient so the server does not send the user off to re-authenticate.
    if status == StatusCode::FORBIDDEN {
        return Err(ApiError::Other(
            "the SSO refused the refresh (HTTP 403): EDF's bot protection is blocking this \
             client (check EDF_APP_USER_AGENT)"
                .into(),
        ));
    }
    if status.is_server_error() {
        return Err(ApiError::Other(format!(
            "EDF's SSO is temporarily unavailable (HTTP {}): retry in a few minutes — the \
             refresh token is probably still valid",
            status.as_u16()
        )));
    }
    Err(ApiError::Other(format!(
        "unexpected response from the SSO (HTTP {}): no access token and no error",
        status.as_u16()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_minted_token() {
        let a = interpret_refresh(
            StatusCode::OK,
            r#"{"access_token":"abc","expires_in":1199,"token_type":"Bearer","scope":"…"}"#,
        )
        .unwrap();
        assert_eq!(a.token, "abc");
        assert!(a.fresh());
    }

    #[test]
    fn minted_token_without_expiry_still_parses() {
        let a = interpret_refresh(StatusCode::OK, r#"{"access_token":"abc"}"#).unwrap();
        assert!(a.fresh());
    }

    #[test]
    fn invalid_grant_is_an_auth_error_pointing_at_login_app() {
        let e = interpret_refresh(
            StatusCode::BAD_REQUEST,
            r#"{"error":"invalid_grant","error_description":"grant is invalid"}"#,
        )
        .unwrap_err();
        assert!(
            matches!(e, ApiError::Auth(m) if m.contains("--login-app") && m.contains("grant is invalid"))
        );
    }

    #[test]
    fn akamai_block_is_transient_not_a_dead_token() {
        let e = interpret_refresh(StatusCode::FORBIDDEN, "<html>Access Denied</html>").unwrap_err();
        // Other, not Auth: a bot block is not fixed by re-capturing a token.
        assert!(matches!(e, ApiError::Other(m) if m.contains("bot protection")));
    }

    #[test]
    fn sso_5xx_says_retry_not_relogin() {
        // EDF's SSO timing out behind Akamai (observed as 504 text/html).
        let e = interpret_refresh(StatusCode::GATEWAY_TIMEOUT, "<html></html>").unwrap_err();
        assert!(
            matches!(&e, ApiError::Other(m) if m.contains("temporarily unavailable") && m.contains("504"))
        );
        assert!(
            !e.to_string().contains("--login-app"),
            "must not tell the user to re-login"
        );
        let e = interpret_refresh(StatusCode::BAD_GATEWAY, "{}").unwrap_err();
        assert!(matches!(e, ApiError::Other(_)));
    }

    #[test]
    fn unexpected_body_is_other() {
        let e = interpret_refresh(StatusCode::OK, r#"{"foo":"bar"}"#).unwrap_err();
        assert!(matches!(e, ApiError::Other(m) if m.contains("unexpected")));
    }
}
