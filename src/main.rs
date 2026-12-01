//! mcp-edf: a small local MCP server (stdio) for the EDF customer area (suiviconso.edf.fr).

mod auth;
mod client;
mod config;
mod consumption;
mod server;
mod session;
mod util;

use std::io::{IsTerminal, Read};

use rmcp::{ServiceExt, transport::stdio};

use crate::{
    client::{ApiError, Client},
    config::{Config, SITE_URL},
    consumption::Granularity,
    server::{ConsumptionParams, EdfServer},
    session::Session,
};

const HELP: &str = concat!(
    "mcp-edf ",
    env!("CARGO_PKG_VERSION"),
    "\n\n",
    "Local MCP server (stdio) for the EDF customer area (suiviconso.edf.fr).\n",
    "Meant to be launched by an MCP client (Claude Desktop, Claude Code, Cursor…).\n\n",
    "Two flows (auto-selected: app if its refresh token is set up, else web):\n",
    "  app  a stable refresh token mints access tokens; renews silently (api-edf.edelia.fr)\n",
    "  web  the browser session; short-lived, re-login every ~20 min (suiviconso.edf.fr)\n\n",
    "Options:\n",
    "  --login                store the web browser session (see below), after checking it\n",
    "  --login-app            store the app refresh token (see below), after checking it\n",
    "  --check                print the contract, yesterday per hour and the last 7 days\n",
    "  --call <path> [k=v]…   raw GET /api/<path>, prints the JSON (reverse-engineering aid)\n",
    "  --version              print version\n\n",
    "Environment (all optional; credentials default to the macOS keychain):\n",
    "  EDF_ACCESS_TOKEN       web session token, with the two ids below\n",
    "  EDF_REFRESH_TOKEN      app refresh token, with the two ids below\n",
    "  EDF_PERSON_EXT_ID      person-ext-id (with a token above)\n",
    "  EDF_SITE_EXT_ID        site-ext-id (with a token above)\n",
    "  EDF_KEYCHAIN_SERVICE   web keychain service (default: mcp-edf)\n",
    "  EDF_APP_KEYCHAIN_SERVICE  app keychain service (default: mcp-edf-app)\n",
    "  EDF_USER_AGENT         web User-Agent (default: mcp-edf/<version>)\n",
    "  EDF_BASE_URL           override the API host (default: per flow)\n",
    "  EDF_TIMEOUT_SECS       HTTP timeout (default: 20)\n\n",
);

/// What `--login` needs, shown by `--help` and when the input is not a session.
const LOGIN_HELP: &str = concat!(
    "Web session (--login):\n",
    "  1. Sign in on https://suiviconso.edf.fr/comprendre\n",
    "  2. In the browser console of that page, run:\n",
    "     copy(['access_token','person-ext-id','site-ext-id']",
    ".map(k=>JSON.parse(localStorage.getItem(k)).value).join(':'))\n",
    "  3. Run `mcp-edf --login`: on macOS it reads the clipboard (and clears it),\n",
    "     elsewhere pipe the copied value to its stdin.\n",
);

/// What `--login-app` needs, shown by `--help` and when the input is not an app session.
const APP_LOGIN_HELP: &str = concat!(
    "App session (--login-app):\n",
    "  Capture the EDF & Moi app's OAuth with a proxy, then feed `refresh:person:site` —\n",
    "  the refresh token from an `authorization_code` response, plus the person-ext-id and\n",
    "  site-ext-id headers — to `mcp-edf --login-app` (clipboard on macOS, else stdin).\n",
    "  The refresh token does not rotate; keep using the same one.\n",
);

fn main() {
    if let Err(e) = run() {
        eprintln!("mcp-edf: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("-h" | "--help") => {
            print!("{HELP}{LOGIN_HELP}\n{APP_LOGIN_HELP}");
            return Ok(());
        }
        Some("-V" | "--version") => {
            println!("mcp-edf {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some(a)
            if a.starts_with('-')
                && !matches!(a, "--login" | "--login-app" | "--check" | "--call") =>
        {
            return Err(format!("unknown option {a} (see --help)").into());
        }
        _ => {}
    }

    if args.first().is_some_and(|a| a.starts_with("--")) {
        // CLI modes: die quietly on a closed pipe (`… | head`) like any Unix tool, instead of
        // panicking in println! (which aborts with panic = "abort"). Server mode keeps Rust's
        // default (SIGPIPE ignored, write errors handled).
        // SAFETY: called before any thread is spawned; only resets a signal disposition.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }

    // Single-threaded runtime: the server mostly waits on stdin and on EDF.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let cfg = Config::from_env();
        match args.first().map(String::as_str) {
            Some("--login") => login(cfg).await,
            Some("--login-app") => login_app(cfg).await,
            Some("--check") => check(&Client::new(cfg)?).await,
            Some("--call") => call(&Client::new(cfg)?, &args[1..]).await,
            _ => {
                let service = EdfServer::new(Client::new(cfg)?).serve(stdio()).await?;
                service.waiting().await?;
                Ok(())
            }
        }
    })
}

type CliResult = Result<(), Box<dyn std::error::Error>>;

/// `--login`: take the session copied from the browser, check it against the API, store it.
async fn login(cfg: Config) -> CliResult {
    let (text, from_clipboard) = login_input()?;
    let mut session = Session::parse(&text).map_err(|e| format!("{e}\n\n{LOGIN_HELP}"))?;
    session.saved_at = Some(util::now_unix());

    let client = Client::with_web_session(cfg.clone(), session.clone())?;
    // Typed error first; `server::contract` then reuses the cached response.
    match client.contracts().await {
        Ok(_) => {}
        Err(ApiError::Auth(_)) => {
            return Err(format!(
                "EDF rejected this session (HTTP 401): it has expired, or the values are not \
                 the current ones. Reload {SITE_URL}, copy them again and retry."
            )
            .into());
        }
        Err(e) => return Err(e.into()),
    }
    let contract = server::contract(&client).await?;
    eprintln!("ok: EDF accepted the web session");
    println!("{contract}");

    match session::store(&cfg, &session) {
        Ok(()) => {
            eprintln!(
                "ok: stored in the keychain (service '{}'); a running server picks it up by itself",
                cfg.keychain_service
            );
            if from_clipboard {
                clear_clipboard();
            }
            Ok(())
        }
        Err(e) if cfg!(target_os = "macos") => Err(e.into()),
        Err(_) => {
            // No keychain here: the session goes through the environment.
            eprintln!("no keychain on this platform: put these in the MCP client's env");
            println!("EDF_ACCESS_TOKEN={}", session.token);
            println!("EDF_PERSON_EXT_ID={}", session.person_ext_id);
            println!("EDF_SITE_EXT_ID={}", session.site_ext_id);
            Ok(())
        }
    }
}

/// `--login-app`: take the app refresh token (`refresh:person:site`), check it against the
/// API by minting an access token, and store it. The refresh token does not rotate.
async fn login_app(cfg: Config) -> CliResult {
    let (text, from_clipboard) = login_input()?;
    let mut session = Session::parse(&text).map_err(|e| format!("{e}\n\n{APP_LOGIN_HELP}"))?;
    session.saved_at = Some(util::now_unix());

    let client = Client::with_app_session(cfg.clone(), session.clone())?;
    // Minting the access token from the refresh token is the real test; `contract` reuses it.
    let contract = server::contract(&client).await?;
    eprintln!("ok: EDF accepted the app refresh token");
    println!("{contract}");

    match session::store_app(&cfg, &session) {
        Ok(()) => {
            eprintln!(
                "ok: stored in the keychain (service '{}'); the server renews access tokens by itself",
                cfg.app_keychain_service
            );
            if from_clipboard {
                clear_clipboard();
            }
            Ok(())
        }
        Err(e) if cfg!(target_os = "macos") => Err(e.into()),
        Err(_) => {
            eprintln!("no keychain on this platform: put these in the MCP client's env");
            println!("EDF_REFRESH_TOKEN={}", session.token);
            println!("EDF_PERSON_EXT_ID={}", session.person_ext_id);
            println!("EDF_SITE_EXT_ID={}", session.site_ext_id);
            Ok(())
        }
    }
}

/// The pasted session: stdin when piped, otherwise the clipboard (macOS).
fn login_input() -> Result<(String, bool), Box<dyn std::error::Error>> {
    if !std::io::stdin().is_terminal() {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        return Ok((text, false));
    }
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("/usr/bin/pbpaste").output()?;
        return Ok((String::from_utf8_lossy(&out.stdout).into_owned(), true));
    }
    Err(format!("nothing on stdin\n\n{LOGIN_HELP}").into())
}

/// The clipboard held the token: do not leave it there.
fn clear_clipboard() {
    let cleared = std::process::Command::new("/usr/bin/pbcopy")
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if cleared {
        eprintln!("ok: clipboard cleared");
    }
}

/// `--check`: sanity test from a terminal, before wiring the server into a client.
async fn check(client: &Client) -> CliResult {
    let mode = client.mode().await?;
    let session = client.session().await?;
    let now = util::now_unix();
    let (today, _, _) = util::paris_from_unix(now);
    let contract = server::contract(client).await?;
    match session.age(now) {
        Some(age) => eprintln!("ok: accepted ({}, stored {age} ago)", mode.label()),
        None => eprintln!("ok: accepted ({})", mode.label()),
    }
    println!("{contract}");

    let yesterday = today.add_days(-1).to_string();
    let series = [
        ("yesterday per hour", Granularity::Hour, yesterday.clone()),
        (
            "last 7 days",
            Granularity::Day,
            today.add_days(-7).to_string(),
        ),
    ];
    for (title, granularity, from) in series {
        eprintln!("\n# {title}");
        let params = ConsumptionParams {
            granularity: Some(granularity),
            from: Some(from),
            to: Some(yesterday.clone()),
            breakdown: None,
        };
        match server::consumption(client, &params, today).await {
            Ok(v) => println!("{v}"),
            Err(e) => eprintln!("failed: {e}"),
        }
    }
    Ok(())
}

/// `--call <path> k=v…`: any GET under `/api/`, e.g. `--call v1/peak-day-types
/// offer-family=FO008 tariff=TARIF_BLEU_V2 tariff-option=TEMPO`.
async fn call(client: &Client, args: &[String]) -> CliResult {
    let path = args.first().ok_or("usage: --call <path> [key=value]…")?;
    let mut params = Vec::new();
    for a in &args[1..] {
        let (k, v) = a
            .split_once('=')
            .ok_or_else(|| format!("expected key=value, got '{a}'"))?;
        params.push((k, v.to_owned()));
    }
    let v = client.get(path, &params).await?;
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}
