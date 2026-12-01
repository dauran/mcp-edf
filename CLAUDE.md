# mcp-edf

Local stdio MCP server (Rust, rmcp) for the undocumented API behind the EDF customer area (suiviconso.edf.fr).

- Docs, comments and commit messages in English. Conventional Commits (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `ci:`, `chore:`).
- Keep it light: single-threaded Tokio runtime, no background tasks, no new heavy dependencies (no chrono, no tz database: Europe/Paris is hand-rolled in `util.rs`).
- Tool outputs: compact JSON, one array per row, readable keys (`kwh`, `eur`, `eur_subscription`…), rounded numbers, no customer identifiers or credentials.
- API knowledge lives in `docs/edf-api.md`: update it whenever an endpoint or a behaviour is verified (🔍 → ✅, with the date). Examples there and test fixtures use made-up figures, never real consumption data.
- Read-only: only `GET`s on the consumption and contract endpoints.
- No headless login: the session comes from the user's browser through `--login` (see `session.rs`). Never replay the EDF SSO.
- Never log or return the access token, `person-ext-id` or `site-ext-id`; reqwest errors go through `without_url()`.
- Stay close to what the web page does: same parameters, same range sizes, no polling. New request shapes are tried by hand with `--call` first.
- Dates are Europe/Paris whatever the machine's time zone is.
- Before committing: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
