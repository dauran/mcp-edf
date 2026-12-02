# mcp-edf

A small, local [MCP](https://modelcontextprotocol.io) server for the **EDF customer area**, built on the API behind <https://suiviconso.edf.fr/comprendre>.

An AI assistant (Claude Desktop, Claude Code, Cursor…) can read your electricity consumption **in kWh and in EUR, per hour, day, month and year**, with the split by tariff heading (peak / off-peak, Tempo colours), and your supply contract.

> ⚠️ This API is **undocumented** and meant for EDF's own web site. Everything known about it is in [`docs/edf-api.md`](docs/edf-api.md). It may break when EDF changes its site, and automated access is not something EDF offers: the server is read-only, makes no request on its own and stays close to what the web page does. Use it on your own account, at your own risk.

## Why it's light

- Single static Rust binary, no runtime to install.
- stdio transport: no open port, and the MCP client manages the process lifecycle.
- Single-threaded Tokio runtime, 0 % CPU while idle (it blocks on stdin).
- No background polling: a tool call makes one HTTPS request per chunk of the range (30 days of hours, a year of days), cached for 10 minutes.

## Install

Requires a Rust toolchain (`rustup`).

```sh
cargo install --git https://github.com/dauran/mcp-edf
# → ~/.cargo/bin/mcp-edf
```

Or from a clone: `cargo build --release` → `target/release/mcp-edf`.

## Authentication

There is no login / password of your own here: EDF signs you in through its SSO (password, one-time code, bot protection), which a headless program should not replay. There are two ways to borrow an existing session; the server uses the **app** flow when its refresh token is set up, otherwise the **web** flow.

| | App flow — `--login-app` | Web flow — `--login` |
|---|---|---|
| API host | `api-edf.edelia.fr` (the EDF & Moi app's) | `suiviconso.edf.fr` |
| Lifetime | stable refresh token; access tokens renewed silently | ~20 min, manual re-login |
| Setup | capture the app's OAuth once (a proxy) | a browser-console snippet |
| Risk | impersonates the mobile app (see below) | reuses your own browser session |

### App flow (recommended): the mobile app's refresh token

The EDF & Moi app keeps a long-lived **refresh token**. Give it to the server once and it mints short-lived SSO access tokens from it and renews them on its own, so you never re-authenticate. Those tokens are accepted on `api-edf.edelia.fr`, the app's own API host, which answers exactly like the web host.

Capture the app's traffic once (e.g. [Proxyman](https://proxyman.io); the app does not pin its certificates) and export it to a HAR. **Only an `authorization_code` token response carries a `refresh_token`** — the `refresh_token` grant's own response does not — so take it from the login response, not simply the latest `access_token` call:

```sh
RT=$(jq -r '[.log.entries[]
  | select(.request.url | endswith("/access_token"))
  | select((.request.postData.text // "") | contains("grant_type=authorization_code"))
  | .response.content
  | (if .encoding == "base64" then (.text | @base64d) else .text end)
  | fromjson.refresh_token] | last' capture.har)
# expect a 36-char UUID:  echo "${#RT}"  → 36
```

The `person-ext-id` (10 digits) and `site-ext-id` (12 digits) are request headers on any `api-edf.edelia.fr` call in the same capture. Then feed the three values:

```sh
printf '%s' "$RT:<person-ext-id>:<site-ext-id>" | mcp-edf --login-app
# ok: EDF accepted the app refresh token
# {"current":{"since":"2025-03-14","tariff":"TARIF_BLEU_V2","option":"TEMPO","subscribed_power_kva":9.0},…}
# ok: stored in the keychain (service 'mcp-edf-app'); the server renews access tokens by itself
```

`--login-app` mints an access token to check the refresh token before storing it (keychain service `mcp-edf-app`, account `session`). The refresh token does **not** rotate — the same one is reused for every refresh, so there is nothing to keep in sync. One caveat: if you later open the app and it performs a full login, that may revoke the server's token; capture a fresh one and re-run `--login-app`.

> ⚠️ The app flow presents your account as the EDF & Moi mobile app (OAuth client `EDFETMOI_iPhone`), which EDF does not sanction. No account ban has been reported for it, but the realistic failure mode is EDF's bot protection (Akamai) blocking the requests. The server keeps an app-like footprint — it refreshes only when a token expires and never polls. Your call, on your own account.

To forget it: `security delete-generic-password -s mcp-edf-app -a session`.

### Web flow: borrow the browser session

No mobile capture needed, but the token lives only ~20 minutes. The server borrows the session of a browser you signed in with: three values the site keeps in its `localStorage`.

1. Sign in on <https://suiviconso.edf.fr/comprendre>.
2. Open the browser console on that page (Chrome: `⌥⌘J`; it asks you to type `allow pasting` the first time) and run:

   ```js
   copy(['access_token','person-ext-id','site-ext-id'].map(k=>JSON.parse(localStorage.getItem(k)).value).join(':'))
   ```

3. Run `mcp-edf --login` (macOS reads the clipboard and clears it; elsewhere pipe the copied value to stdin).

`--login` checks the values against the API before storing them (keychain `mcp-edf`, account `session`). When the token expires the tools answer with an error; do the three steps again — no restart needed, the server re-reads the keychain.

**Faster re-login: a bookmarklet.** Doing the console step every time is tedious. This bookmark copies the session in one click, so re-login is just *open the page → click the bookmark → `mcp-edf --login`*, no console. Chrome drops the `javascript:` prefix when you paste it into the address bar, so add it from the bookmark manager (`⌥⌘B` → menu → *Add new bookmark*):

```
javascript:(function(){try{var v=['access_token','person-ext-id','site-ext-id'].map(function(k){return JSON.parse(localStorage.getItem(k)).value}).join(':');navigator.clipboard.writeText(v).then(function(){alert('EDF session copied ('+v.length+' chars). Now run: mcp-edf --login')},function(){prompt('Copy this, then run mcp-edf --login',v)})}catch(e){alert('Sign in on suiviconso.edf.fr first')}})();
```

It reads the three `localStorage` values, so it only works on a tab where you are signed in to suiviconso.edf.fr. Elsewhere than macOS, `--login` prints the three environment variables to set instead (`EDF_ACCESS_TOKEN`, `EDF_PERSON_EXT_ID`, `EDF_SITE_EXT_ID`).

To forget it: `security delete-generic-password -s mcp-edf -a session`.

### Check it

```sh
mcp-edf --check
# ok: accepted (app refresh token)        ← or: (web session, stored 2 h ago)
# {"current":{"since":"2025-03-14","tariff":"TARIF_BLEU_V2","option":"TEMPO",…},"tempo_days":{…}}
# # yesterday per hour
# {"granularity":"hour","from":"2026-11-30","to":"2026-11-30","columns":[…],"rows":[["2026-11-30 00:00",0.25,0.0917,0.0417,null],…]}
# # last 7 days
# {"granularity":"day",…}
```

## Client configuration

### Claude Code

```sh
claude mcp add edf --scope user -- ~/.cargo/bin/mcp-edf
```

### Claude Desktop: one-click extension (recommended)

```sh
./scripts/pack-mcpb.sh        # needs cargo + npx; builds target/mcp-edf.mcpb
open target/mcp-edf.mcpb
```

Claude Desktop shows an install dialog. There is nothing to fill in: the session comes from the keychain. Update the extension by re-running the script and opening the new bundle.

### Claude Desktop: manual config

Quit Claude Desktop first (⌘Q): it rewrites this file itself. Then edit `~/Library/Application Support/Claude/claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "edf": {
      "command": "/Users/you/.cargo/bin/mcp-edf"
    }
  }
}
```

Use an absolute path (no `~`).

## Tools

| Tool | What it returns |
|---|---|
| `get_consumption` | Electricity drawn from the grid, per `hour`, `day` (default), `month` or `year`. Rows are `[start, kwh, eur, eur_subscription, flag]`: `eur` is EDF's computed cost, standing charge included (`eur_subscription` is that share); `flag` is `null` for real data, else `estimated` / `incomplete`. `total` sums the rows and splits them by tariff heading (`HPJBLEU`, `HCJBLANC`…). Optional `from` / `to` (`YYYY-MM-DD`, `YYYY-MM` or `YYYY`, Europe/Paris, inclusive) and `breakdown` (the per-heading split on every row). Limits per call: 31 days of hours, 2 years of days |
| `get_contract` | Tariff, option (base, HP/HC, Tempo…), subscribed power (kVA) and start date; with Tempo, the colour of today and tomorrow |

Both are read-only.

Good to know:

- Data arrives the next day. Today is never there, and yesterday per day is first an **estimate** (flagged) until the meter index arrives, while yesterday per hour is already real.
- Hours come from the Linky load curve, which EDF only has if the collection of hourly data is enabled in your account.
- Only what the meter counted as drawn from the grid: with solar panels, production and self-consumption are not in these figures.
- Default ranges: yesterday and today (hour), the last 30 days (day), 12 months (month), 4 years (year).

## Reverse-engineering helper

```sh
mcp-edf --call v2/sites/-/consumptions/load-curve beginTs=2026-11-29T23:00:00Z endTs=2026-11-30T22:59:59Z stepUnit=MINUTES stepValue=30
```

Any `GET` under `/api/`, with the session's headers; prints the raw JSON. See "How to check or extend these notes" in [docs/edf-api.md](docs/edf-api.md).

## Environment

All optional; credentials default to the macOS keychain.

| Variable | Default | |
|---|---|---|
| `EDF_REFRESH_TOKEN` | keychain | App refresh token, with the two ids below (app flow) |
| `EDF_ACCESS_TOKEN` | keychain | Web session token, with the two ids below (web flow) |
| `EDF_PERSON_EXT_ID` | keychain | `person-ext-id` (with a token above) |
| `EDF_SITE_EXT_ID` | keychain | `site-ext-id` (with a token above) |
| `EDF_KEYCHAIN_SERVICE` | `mcp-edf` | Web keychain service |
| `EDF_APP_KEYCHAIN_SERVICE` | `mcp-edf-app` | App keychain service |
| `EDF_USER_AGENT` | `mcp-edf/<version>` | Web `User-Agent` |
| `EDF_APP_USER_AGENT` | `edfetmoi/16.16/iOS` | App `User-Agent` (required by Akamai on the refresh) |
| `EDF_SSO_URL` | EDF SSO token endpoint | Where the refresh grant is sent |
| `EDF_APP_CLIENT_ID` | `EDFETMOI_iPhone` | App OAuth client id |
| `EDF_BASE_URL` | per flow | Override the API host (tests, probes) |
| `EDF_TIMEOUT_SECS` | `20` | HTTP timeout |

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Commits follow [Conventional Commits](https://www.conventionalcommits.org).

## Roadmap

- Measure how long the app refresh token lives (the web token lasts ~20 min).
- Tariff headings of the base and HP/HC options (only Tempo has been observed).
- Maximum power (`pmax`), self-consumption / production (edelia exposes both), and the peak / off-peak hours of the contract.

## Credits

[droso-hass/edf-api](https://github.com/droso-hass/edf-api) for its notes on the mobile app's flow.

## License

MIT
