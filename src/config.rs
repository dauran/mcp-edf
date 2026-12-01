//! Runtime configuration, read once from the environment.
//!
//! No secret is required in the MCP client config: on macOS the credentials captured by
//! `mcp-edf --login` (web) or `mcp-edf --login-app` (app) live in the login keychain
//! (see `session.rs`).

use std::env;

use crate::auth::{APP_CLIENT_ID, APP_USER_AGENT, SSO_TOKEN_URL};

pub const DEFAULT_KEYCHAIN_SERVICE: &str = "mcp-edf";
pub const DEFAULT_APP_KEYCHAIN_SERVICE: &str = "mcp-edf-app";
/// Where the user signs in for the web flow, and where its values come from.
pub const SITE_URL: &str = "https://suiviconso.edf.fr/comprendre";

#[derive(Debug, Clone)]
pub struct Config {
    /// `EDF_BASE_URL`: overrides the per-mode default host (used by tests and probes).
    pub base_url: Option<String>,

    // --- Web flow credentials (opaque token the browser holds) ---
    /// `EDF_ACCESS_TOKEN`: with the two ids below, the web session from the environment.
    pub access_token: Option<String>,
    pub person_ext_id: Option<String>,
    pub site_ext_id: Option<String>,
    pub keychain_service: String,

    // --- App flow credentials (the mobile app's refresh token) ---
    /// `EDF_REFRESH_TOKEN`: with the two ids above, the app session from the environment.
    pub refresh_token: Option<String>,
    pub app_keychain_service: String,

    // --- App flow knobs (sensible defaults; overridable if EDF changes them) ---
    pub sso_url: String,
    pub app_client_id: String,
    pub app_user_agent: String,

    /// User-Agent of the web flow's requests.
    pub user_agent: String,
    pub timeout_secs: u64,
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            base_url: var("EDF_BASE_URL").map(|v| v.trim_end_matches('/').to_owned()),
            access_token: var("EDF_ACCESS_TOKEN"),
            person_ext_id: var("EDF_PERSON_EXT_ID"),
            site_ext_id: var("EDF_SITE_EXT_ID"),
            keychain_service: var("EDF_KEYCHAIN_SERVICE")
                .unwrap_or_else(|| DEFAULT_KEYCHAIN_SERVICE.to_owned()),
            refresh_token: var("EDF_REFRESH_TOKEN"),
            app_keychain_service: var("EDF_APP_KEYCHAIN_SERVICE")
                .unwrap_or_else(|| DEFAULT_APP_KEYCHAIN_SERVICE.to_owned()),
            sso_url: var("EDF_SSO_URL").unwrap_or_else(|| SSO_TOKEN_URL.to_owned()),
            app_client_id: var("EDF_APP_CLIENT_ID").unwrap_or_else(|| APP_CLIENT_ID.to_owned()),
            app_user_agent: var("EDF_APP_USER_AGENT").unwrap_or_else(|| APP_USER_AGENT.to_owned()),
            user_agent: var("EDF_USER_AGENT")
                .unwrap_or_else(|| concat!("mcp-edf/", env!("CARGO_PKG_VERSION")).to_owned()),
            timeout_secs: var("EDF_TIMEOUT_SECS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(20),
        }
    }
}

fn var(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        // An unset optional field of a Claude Desktop extension may arrive as the raw
        // `${user_config.x}` placeholder: treat it as unset.
        .filter(|v| !v.is_empty() && !v.starts_with("${"))
}
