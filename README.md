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

## Session

There is no login / password here. EDF signs you in through its SSO (password, one-time code, bot protection), which a headless program should not replay. The server borrows the session of your browser instead: three values the site keeps in its `localStorage`.

1. Sign in on <https://suiviconso.edf.fr/comprendre>.
2. Open the browser console on that page (Chrome: `⌥⌘J`; it asks you to type `allow pasting` the first time) and run:

   ```js
   copy(['access_token','person-ext-id','site-ext-id'].map(k=>JSON.parse(localStorage.getItem(k)).value).join(':'))
   ```

   The session is now in the clipboard.
3. Run:

   ```sh
   mcp-edf --login
   # ok: EDF accepted the session
   # {"current":{"since":"2025-03-14","tariff":"TARIF_BLEU_V2","option":"TEMPO","subscribed_power_kva":9.0},…}
   # ok: stored in the keychain (service 'mcp-edf'); a running server picks it up by itself
   # ok: clipboard cleared
   ```

`--login` checks the session against the API before storing it in the macOS login keychain (service `mcp-edf`, account `session`). Nothing secret goes into any JSON config file.

**The session expires.** How long it lives is not known yet (see [docs/edf-api.md](docs/edf-api.md)). When EDF rejects it, the tools answer with an error saying so and how old the session was: do the three steps again. No need to restart the MCP client, the server reads the keychain again on its own.

**Faster re-login: a bookmarklet.** Doing the console step every time is tedious. This bookmark copies the session in one click, so re-login is just *open the page → click the bookmark → `mcp-edf --login`*, no console. Chrome drops the `javascript:` prefix when you paste it into the address bar, so add it from the bookmark manager (`⌥⌘B` → menu → *Add new bookmark*):

```
javascript:(function(){try{var v=['access_token','person-ext-id','site-ext-id'].map(function(k){return JSON.parse(localStorage.getItem(k)).value}).join(':');navigator.clipboard.writeText(v).then(function(){alert('EDF session copied ('+v.length+' chars). Now run: mcp-edf --login')},function(){prompt('Copy this, then run mcp-edf --login',v)})}catch(e){alert('Sign in on suiviconso.edf.fr first')}})();
```

It reads the three `localStorage` values, so it only works on a tab where you are signed in to suiviconso.edf.fr.

Elsewhere than macOS, pipe the copied value to `mcp-edf --login`: it checks it and prints the three environment variables to set (`EDF_ACCESS_TOKEN`, `EDF_PERSON_EXT_ID`, `EDF_SITE_EXT_ID`).

Check the setup from a terminal:

```sh
mcp-edf --check
# ok: session accepted (stored 2 h ago)
# {"current":{"since":"2025-03-14","tariff":"TARIF_BLEU_V2","option":"TEMPO",…},"tempo_days":{…}}
# # yesterday per hour
# {"granularity":"hour","from":"2026-11-30","to":"2026-11-30","columns":[…],"rows":[["2026-11-30 00:00",0.25,0.0917,0.0417,null],…]}
# # last 7 days
# {"granularity":"day",…}
```

To forget the session: `security delete-generic-password -s mcp-edf -a session`.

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

| Variable | Default | |
|---|---|---|
| `EDF_ACCESS_TOKEN` | keychain | Session token, with the two ids below (all three or none) |
| `EDF_PERSON_EXT_ID` | keychain | `person-ext-id` of the session |
| `EDF_SITE_EXT_ID` | keychain | `site-ext-id` of the session |
| `EDF_KEYCHAIN_SERVICE` | `mcp-edf` | Keychain service name |
| `EDF_USER_AGENT` | `mcp-edf/<version>` | `User-Agent` header |
| `EDF_BASE_URL` | `https://suiviconso.edf.fr` | Site base URL |
| `EDF_TIMEOUT_SECS` | `20` | HTTP timeout |

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Commits follow [Conventional Commits](https://www.conventionalcommits.org).

## Roadmap

- Measure how long a session lives, and find a renewal that does not need the console (see "Authentication" in the API notes).
- Tariff headings of the base and HP/HC options (only Tempo has been observed).
- Maximum power (`pmax`) and the peak / off-peak hours of the contract.

## Credits

[droso-hass/edf-api](https://github.com/droso-hass/edf-api) for its notes on the mobile app's flow.

## License

MIT
