//! The credentials this server borrows, for either flow.
//!
//! Both flows carry the same shape — a secret plus `person-ext-id` and `site-ext-id` — so
//! one `Session` struct holds both; `token` is the opaque web token or the app's refresh
//! token depending on the flow.
//!
//! - **Web** (`--login`): the three values the site keeps in `localStorage`
//!   (`access_token`, `person-ext-id`, `site-ext-id`), stored under the keychain service
//!   `mcp-edf`. Short-lived; on a 401 the keychain is read again (the user may have re-run
//!   `--login`).
//! - **App** (`--login-app`): the EDF & Moi app's stable refresh token plus the two ids,
//!   stored under `mcp-edf-app`. The client mints access tokens from it (see `auth.rs`), so
//!   it renews silently.
//!
//! The client prefers the app session when one is configured, otherwise the web session.

use std::fmt;

use crate::config::Config;

/// Keychain account of the session item (the service is `Config::keychain_service`).
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "session";

/// Words of the site's `localStorage` that may come along when the values are pasted by hand.
const KEY_WORDS: &[&str] = &[
    "access_token",
    "person-ext-id",
    "site-ext-id",
    "value",
    "Bearer",
];

#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    /// Opaque bearer token (a UUID) issued by the site's backend after the SSO login.
    pub token: String,
    /// `person-ext-id` header: the customer ("business partner") number.
    pub person_ext_id: String,
    /// `site-ext-id` header: the supply point of the contract.
    pub site_ext_id: String,
    /// When `--login` stored it (Unix seconds): tells how long a session lives.
    pub saved_at: Option<i64>,
}

// Never print the token or the customer identifiers.
impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("saved_at", &self.saved_at)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Parse `token:person:site[:saved_at]`. Lenient on separators, so the three
    /// `localStorage` entries pasted as JSON work too.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut parts = text
            .split(|c: char| !(c.is_ascii_alphanumeric() || "._~-".contains(c)))
            .filter(|p| !p.is_empty() && !KEY_WORDS.contains(p));
        let (Some(token), Some(person), Some(site)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err("expected three values: access token, person-ext-id, site-ext-id".into());
        };
        if token.len() < 16 {
            return Err("the first value does not look like an access token".into());
        }
        if person.len() > 40 || site.len() > 40 || token.len() > 200 {
            return Err("values too long to be an EDF session".into());
        }
        let saved_at = parts.next().and_then(|p| p.parse().ok());
        if parts.next().is_some() {
            return Err(
                "too many values: expected access token, person-ext-id, site-ext-id".into(),
            );
        }
        Ok(Session {
            token: token.to_owned(),
            person_ext_id: person.to_owned(),
            site_ext_id: site.to_owned(),
            saved_at,
        })
    }

    /// The keychain representation. Only `[A-Za-z0-9._~:-]`, by construction of `parse`.
    fn encode(&self) -> String {
        let mut s = format!("{}:{}:{}", self.token, self.person_ext_id, self.site_ext_id);
        if let Some(t) = self.saved_at {
            s.push_str(&format!(":{t}"));
        }
        s
    }

    /// `"3 h"`, `"2 d"`: how long ago `--login` stored this session.
    pub fn age(&self, now: i64) -> Option<String> {
        let secs = (now - self.saved_at?).max(0);
        Some(match secs {
            s if s < 3600 => format!("{} min", s / 60),
            s if s < 48 * 3600 => format!("{} h", s / 3600),
            s => format!("{} d", s / 86_400),
        })
    }
}

/// Where a session came from: only a keychain session can change under a running server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Env,
    Keychain,
}

/// The session to use: `EDF_ACCESS_TOKEN` + `EDF_PERSON_EXT_ID` + `EDF_SITE_EXT_ID` when
/// set, the keychain otherwise.
pub fn load(cfg: &Config) -> Result<(Session, Source), String> {
    match (&cfg.access_token, &cfg.person_ext_id, &cfg.site_ext_id) {
        (Some(t), Some(p), Some(s)) => {
            let session = Session::parse(&format!("{t}:{p}:{s}")).map_err(|e| {
                format!("EDF_ACCESS_TOKEN / EDF_PERSON_EXT_ID / EDF_SITE_EXT_ID: {e}")
            })?;
            Ok((session, Source::Env))
        }
        (None, None, None) => {
            let raw = keychain_read(&cfg.keychain_service)?;
            let session = Session::parse(&raw)
                .map_err(|e| format!("keychain item '{}': {e}", cfg.keychain_service))?;
            Ok((session, Source::Keychain))
        }
        _ => Err(
            "set EDF_ACCESS_TOKEN, EDF_PERSON_EXT_ID and EDF_SITE_EXT_ID together, or none of them"
                .into(),
        ),
    }
}

/// The app session, if one is configured: `EDF_REFRESH_TOKEN` + the two ids when set,
/// otherwise the `mcp-edf-app` keychain item. `Ok(None)` means no app session is set up
/// (so the client falls back to the web flow); `Err` means one is set up but malformed.
pub fn load_app(cfg: &Config) -> Result<Option<(Session, Source)>, String> {
    if let Some(t) = &cfg.refresh_token {
        let (Some(p), Some(s)) = (&cfg.person_ext_id, &cfg.site_ext_id) else {
            return Err("EDF_REFRESH_TOKEN needs EDF_PERSON_EXT_ID and EDF_SITE_EXT_ID".into());
        };
        let session = Session::parse(&format!("{t}:{p}:{s}"))
            .map_err(|e| format!("EDF_REFRESH_TOKEN / EDF_PERSON_EXT_ID / EDF_SITE_EXT_ID: {e}"))?;
        return Ok(Some((session, Source::Env)));
    }
    match keychain_read(&cfg.app_keychain_service) {
        Ok(raw) => {
            let session = Session::parse(&raw)
                .map_err(|e| format!("keychain item '{}': {e}", cfg.app_keychain_service))?;
            Ok(Some((session, Source::Keychain)))
        }
        // No app keychain item: not an error, the web flow is used instead.
        Err(_) => Ok(None),
    }
}

/// Store a web session in the `mcp-edf` keychain service.
pub fn store(cfg: &Config, session: &Session) -> Result<(), String> {
    store_service(&cfg.keychain_service, session)
}

/// Store an app session (refresh token) in the `mcp-edf-app` keychain service.
pub fn store_app(cfg: &Config, session: &Session) -> Result<(), String> {
    store_service(&cfg.app_keychain_service, session)
}

/// Write a session to a keychain service (replacing the previous one) and read it back.
fn store_service(service: &str, session: &Session) -> Result<(), String> {
    if !service
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        return Err(format!(
            "keychain service '{service}': only letters, digits, '.', '_' and '-'"
        ));
    }
    keychain_write(service, &session.encode())?;
    match keychain_read(service) {
        Ok(back) if Session::parse(&back).as_ref() == Ok(session) => Ok(()),
        Ok(_) => Err("the keychain item does not hold the session that was just written".into()),
        Err(e) => Err(e),
    }
}

#[cfg(target_os = "macos")]
const SECURITY: &str = "/usr/bin/security";

#[cfg(target_os = "macos")]
fn keychain_read(service: &str) -> Result<String, String> {
    let out = std::process::Command::new(SECURITY)
        .args([
            "find-generic-password",
            "-s",
            service,
            "-a",
            KEYCHAIN_ACCOUNT,
            "-w",
        ])
        .output()
        .map_err(|e| format!("cannot run {SECURITY}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "no EDF session in the keychain (service '{service}'). Sign in on {} and run \
             `mcp-edf --login`",
            crate::config::SITE_URL
        ));
    }
    let value = String::from_utf8(out.stdout).map_err(|_| "keychain item is not UTF-8")?;
    Ok(value.trim_end_matches(['\n', '\r']).to_owned())
}

/// `security -i` reads its command from stdin, which keeps the token out of the process
/// list. The value needs no quoting (see `Session::encode`).
#[cfg(target_os = "macos")]
fn keychain_write(service: &str, value: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let interactive = Command::new(SECURITY)
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = interactive {
        if let Some(mut stdin) = child.stdin.take() {
            let command =
                format!("add-generic-password -U -s {service} -a {KEYCHAIN_ACCOUNT} -w {value}\n");
            // A failure here shows up in the read-back below.
            let _ = stdin.write_all(command.as_bytes());
        }
        let _ = child.wait();
    }
    // The interactive mode reports nothing useful: read the item back.
    if keychain_read(service).ok().as_deref() == Some(value) {
        return Ok(());
    }
    // Fallback: the plain command line. The value is visible in the process list for a
    // few milliseconds, on the user's own machine.
    let status = Command::new(SECURITY)
        .args([
            "add-generic-password",
            "-U",
            "-s",
            service,
            "-a",
            KEYCHAIN_ACCOUNT,
            "-w",
            value,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("cannot run {SECURITY}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{SECURITY} add-generic-password failed ({status})"))
    }
}

#[cfg(not(target_os = "macos"))]
fn keychain_read(_service: &str) -> Result<String, String> {
    Err(
        "no EDF session: set EDF_ACCESS_TOKEN, EDF_PERSON_EXT_ID and EDF_SITE_EXT_ID \
         (the keychain is only available on macOS)"
            .to_owned(),
    )
}

#[cfg(not(target_os = "macos"))]
fn keychain_write(_service: &str, _value: &str) -> Result<(), String> {
    Err(
        "storing the session needs the macOS keychain: on this platform, set \
         EDF_ACCESS_TOKEN, EDF_PERSON_EXT_ID and EDF_SITE_EXT_ID instead"
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0a1b2c3d-1111-4222-8333-444455556666";

    #[test]
    fn parses_the_snippet_output() {
        let s = Session::parse(&format!("{TOKEN}:0012345678:001234567890\n")).unwrap();
        assert_eq!(s.token, TOKEN);
        assert_eq!(s.person_ext_id, "0012345678");
        assert_eq!(s.site_ext_id, "001234567890");
        assert_eq!(s.saved_at, None);
    }

    #[test]
    fn parses_pasted_local_storage_entries() {
        let pasted = format!(
            "access_token {{\"value\":\"{TOKEN}\"}}\n\
             person-ext-id {{\"value\":\"0012345678\"}}\n\
             site-ext-id {{\"value\":\"001234567890\"}}"
        );
        let s = Session::parse(&pasted).unwrap();
        assert_eq!(
            (s.token.as_str(), s.site_ext_id.as_str()),
            (TOKEN, "001234567890")
        );
        assert!(Session::parse(&format!("Bearer {TOKEN} 1 2")).is_ok());
    }

    #[test]
    fn rejects_what_is_not_a_session() {
        assert!(Session::parse("").is_err());
        assert!(Session::parse("hello world").is_err());
        assert!(Session::parse(&format!("{TOKEN}:1")).is_err());
        assert!(Session::parse("short:1:2").is_err());
        assert!(Session::parse(&format!("{TOKEN}:1:2:3:4")).is_err());
    }

    #[test]
    fn keychain_value_roundtrips() {
        let mut s = Session::parse(&format!("{TOKEN}:1:2")).unwrap();
        s.saved_at = Some(1_796_136_000);
        let encoded = s.encode();
        assert!(
            encoded
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._~:-".contains(c))
        );
        assert_eq!(Session::parse(&encoded).unwrap(), s);
    }

    #[test]
    fn age_is_readable_and_debug_is_silent() {
        let mut s = Session::parse(&format!("{TOKEN}:0012345678:2")).unwrap();
        assert_eq!(s.age(100), None);
        s.saved_at = Some(1000);
        assert_eq!(s.age(1000 + 59 * 60).as_deref(), Some("59 min"));
        assert_eq!(s.age(1000 + 5 * 3600).as_deref(), Some("5 h"));
        assert_eq!(s.age(1000 + 3 * 86_400).as_deref(), Some("3 d"));
        let dbg = format!("{s:?}");
        assert!(!dbg.contains(TOKEN) && !dbg.contains("0012345678"));
    }
}
