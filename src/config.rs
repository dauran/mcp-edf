//! Runtime configuration, read once from the environment.
//!
//! No secret is required in the MCP client config: on macOS the session captured by
//! `mcp-edf --login` lives in the login keychain (see `session.rs`).

use std::env;

pub const DEFAULT_BASE_URL: &str = "https://suiviconso.edf.fr";
pub const DEFAULT_KEYCHAIN_SERVICE: &str = "mcp-edf";
/// Where the user signs in, and where the session values come from.
pub const SITE_URL: &str = "https://suiviconso.edf.fr/comprendre";

#[derive(Debug, Clone)]
pub struct Config {
    pub base_url: String,
    /// Session from the environment (all three, or none): takes precedence over the keychain.
    pub access_token: Option<String>,
    pub person_ext_id: Option<String>,
    pub site_ext_id: Option<String>,
    pub keychain_service: String,
    pub user_agent: String,
    pub timeout_secs: u64,
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            base_url: var("EDF_BASE_URL")
                .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned())
                .trim_end_matches('/')
                .to_owned(),
            access_token: var("EDF_ACCESS_TOKEN"),
            person_ext_id: var("EDF_PERSON_EXT_ID"),
            site_ext_id: var("EDF_SITE_EXT_ID"),
            keychain_service: var("EDF_KEYCHAIN_SERVICE")
                .unwrap_or_else(|| DEFAULT_KEYCHAIN_SERVICE.to_owned()),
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
