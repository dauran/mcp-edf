# EDF customer area API (suiviconso.edf.fr), reverse-engineered

There is no public documentation. These notes describe the HTTP API behind <https://suiviconso.edf.fr/comprendre> ("Votre suivi conso"), the page of the EDF residential customer area that charts electricity consumption in kWh and EUR per year, month, day and hour. They were written by watching the page work in a browser (network requests, `localStorage` / `sessionStorage`, and the public JavaScript bundles) on 2026-12-01, front-end version 3.62.6. The backend can change without notice.

✅ = called and checked against a real account (Linky meter, Tarif Bleu with the Tempo option, 2026-12-01). 🔍 = read in the front-end code or in another project, not exercised by this server.

All figures in the examples are made up; the shapes are the real ones.

## The pieces

| Host | Role |
|---|---|
| `suiviconso.edf.fr` | The web app (an Angular single-page app; its settings call it `equilibre` / `jedi`) and its API, same origin, under `/api/v1/` and `/api/v2/` |
| `espace-client.edf.fr/sso/oauth2/INTERNET/` | EDF's SSO: OAuth 2 / OpenID Connect endpoints (`authorize`, `access_token`) |
| `particulier.edf.fr` | The customer area's home, where the SSO sends users back |
| `api-edf.edelia.fr` | The same API as the EDF & Moi mobile app reaches it, with the SSO token as bearer ✅ (see "The mobile app's flow") |
| `api.plaasma.edf.fr`, `api-commerce.edf.fr`, `api-particuliers.edf.com` | Other back ends of the mobile app: customer and contracts, Tempo calendar, legacy XML services |

The app's public settings are in `https://suiviconso.edf.fr/jedi-env-settings-<version>.js` (`window.envSettings`). The useful ones:

| Key | Value |
|---|---|
| `offer_family` | `FO008` (sent to `peak-day-types`) |
| `sso.login_url` | `https://espace-client.edf.fr/sso/oauth2/INTERNET/authorize?%s` |
| `sso.token_url` | `https://espace-client.edf.fr/sso/oauth2/INTERNET/access_token` |
| `sso.openid` | `client_id: "equilibre-portal-v2"`, `response_type: "code"`, `scope: "b2c_business_process b2c_services"` |
| `sso.home_url` | `https://particulier.edf.fr/fr/accueil.html` |
| `client_id` | a long opaque string: the app's client id on its own backend (`oauth/token`), not reproduced here |
| `webservices.data` | path prefixes: `rest_suffix: /api/v1/`, `rest_suffix_v2: /api/v2/`, `auth_suffix: /api/v1/`, plus `/api-enrs/v1/`, `/api-with-external-id/v1/`, `/api-with-id-mapping/v1/` (not explored) |

## Authentication

### What the API wants ✅

Three request headers, on every call:

```http
GET /api/v2/sites/-/consumptions?… HTTP/1.1
Host: suiviconso.edf.fr
Accept: application/json
Authorization: Bearer 0a1b2c3d-1111-4222-8333-444455556666
person-ext-id: 0012345678
site-ext-id: 001234567890
```

- `Authorization`: an opaque token, a lowercase UUID v4. It is issued by the app's backend, not by the EDF SSO.
- `person-ext-id`: the customer number (10 digits on the test account).
- `site-ext-id`: the supply point of the contract (12 digits on the test account).
- All three are mandatory ✅: with the token alone, or with either id missing, the answer is `401`, with no hint about which header is wrong.
- Cookies play no part ✅: the app sends its XHRs with `withCredentials: false`, and a request carrying the site's cookies but no headers gets a `401`.
- `-` in `/sites/-/` stands for "the site of the session", i.e. the one named by `site-ext-id`.

The app keeps the three values in `localStorage`, each wrapped as `{"value":"…"}`, under the keys `access_token`, `person-ext-id` and `site-ext-id`. That is where `mcp-edf --login` takes them from:

```js
copy(['access_token','person-ext-id','site-ext-id'].map(k=>JSON.parse(localStorage.getItem(k)).value).join(':'))
```

**Lifetime of the web token: ~20–40 minutes** (measured: alive at 7 min, rejected by 44 min). The front-end holds no `expires_in` and no refresh token (neither string appears in its bundles): when a call answers 401 it sends the user back to the login. So the web flow needs a manual re-login; the app flow (below) avoids it with a refresh token.

### How the site obtains the token 🔍

Read in the bundles (`postOpenidCode`, `getEdfSites`, `postIdToken` of the app's `DataProviderService`), not replayed:

1. The browser is sent to `sso.login_url` with `response_type=code`, `scope=b2c_business_process b2c_services`, `state=<random>`, `client_id=equilibre-portal-v2`, `redirect_uri=https://suiviconso.edf.fr/openid`. The user signs in on the EDF SSO (e-mail, password and/or one-time code).
2. Back on `/openid?code=…&state=…`, the app posts a form to `sso.token_url`: `code`, `grant_type`, `redirect_uri`, `client_id` (a public client: no secret, no PKCE). The SSO answers with an EDF `access_token`.
3. `GET /api/v1/client/sites` with `Authorization: Bearer <EDF access token>` lists the customer's sites (`personExternalId`, `siteExternalId`).
4. `POST /api/v1/oauth/token`, form-encoded: `grant_type`, `id_token` (the EDF token), `client_id` (the long `envSettings.client_id`), `offerFamily`, `person_external_id`, `site_external_id` → `{"access_token": "<uuid>"}`: the token of the section above.

Other entry points in the same code: `POST /api/v1/openid/sites` (`{idToken, personExtId, siteExtId, offerFamily}`), `POST /api/v1/authentication/auth-by-code` (`{code}`, for users arriving from the customer area with a code in the URL; answers `access_token`, `site_ext_id`, `person_ext_id`), `POST /api/v1/saml/token-by-code`, and `POST /api/v1/oauth/token/revoke` on logout.

### Why this server does not log in by itself

Step 1 is a human login: a password or a one-time code, on a site protected by a bot manager (its `_abck` / `bm_sz` cookies are set on `.edf.fr` ✅). A headless client replaying it would be fragile and is the kind of traffic that gets an account flagged. So the server borrows the session of a browser the user signed in with, and asks for a new one when it is rejected.

### The mobile app's flow

The EDF & Moi app signs in on the same SSO but keeps a **refresh token**, and uses the SSO's access token directly as the API bearer. Captured with Proxyman on 2026-12-01 (EDF & Moi 16.16, iOS; the app does not pin its certificates). [droso-hass/edf-api](https://github.com/droso-hass/edf-api) (Python, archived in November 2022) described the same flow for the Android app; its README ends with the warning that the API "could get your account banned".

Seen in the capture ✅ (observed, not replayed by this server):

1. The login itself runs in the system browser sheet, outside the app's own traffic: `GET https://espace-client.edf.fr/sso/oauth2/INTERNET/authorize` with PKCE. Its exact parameters (scope, prompt…) were not in the capture 🔍.
2. The browser comes back on the custom scheme `edfetmoiauth:/oauthcallback?code=…`, and the app exchanges the code:

   ```http
   POST /sso/oauth2/INTERNET/access_token HTTP/1.1
   Host: espace-client.edf.fr
   Authorization: Basic base64("EDFETMOI_iPhone:")
   Content-Type: application/x-www-form-urlencoded; charset=UTF-8

   code=<uuid>&code_verifier=<43 chars>&redirect_uri=edfetmoiauth:/oauthcallback&grant_type=authorization_code
   ```

   The client is public: id `EDFETMOI_iPhone` (`EDFETMOI_Android` on Android), empty secret.

   ```json
   {"access_token": "<uuid>", "refresh_token": "<uuid>", "id_token": "<JWT>", "token_type": "Bearer",
    "expires_in": 1199, "nonce": "…",
    "scope": "edelia_elec_consumption:read edelia_detailed_consumption:read edelia_elec_tariff_changes:read edelia_home_profile:read openid profile email b2c_services b2c_business_process …"}
   ```

   **The access token lives 20 minutes** (`expires_in: 1199`). The id token is a ForgeRock JWT (`iss: https://espace-client.edf.fr:443/sso/oauth2/INTERNET`, `aud: EDFETMOI_iPhone`, `realm: /INTERNET`).
3. `GET https://api.plaasma.edf.fr/edfetmoi-digit-exp/rest/v1/espaces-client/individu` (bearer = the access token) returns the customer's contracts. The two header values come from there: `donneesRetour.accordCo[0].bp.numero` is `person-ext-id` (the "BP" number) and `donneesRetour.accordCo[0].numero` is `site-ext-id` (the commercial agreement number, not the meter's PDL).
4. The consumption API is called on `https://api-edf.edelia.fr`, with the **same three headers** as the web site, the bearer being the SSO access token itself:

   ```http
   GET /api/v2/sites/-/fluids/elec/consumptions?beginTs=2025-11-30T23:00:00Z&endTs=2026-11-30T23:00:00Z&stepUnit=MONTHS&stepValue=1&withEstimated=SURROUNDING_ESTIMATED&withLoadCurveCompletion=true HTTP/1.1
   Host: api-edf.edelia.fr
   Authorization: Bearer <access token>
   person-ext-id: <BP number>
   site-ext-id: <agreement number>
   User-Agent: edfetmoi/16.16/iOS
   ```

   The response has exactly the shape documented below for `consumptions`. `GET /api/v2/sites/-` returns the site (address, `pointsOfDelivery.elec[].meter` with `type: SMART_METER` and `firstCommunicationDate`), and the app posts to `/api/v2/sites/-/last-load-curve?ts=<today>` (204) at startup.

#### The refresh grant ✅

Confirmed 2026-12-01 (a later Proxyman capture, and replayed from a standalone `curl`). To renew, the app re-posts to the **same** SSO token endpoint:

```http
POST /sso/oauth2/INTERNET/access_token HTTP/1.1
Host: espace-client.edf.fr
Authorization: Basic base64("EDFETMOI_iPhone:")
User-Agent: edfetmoi/16.16/iOS
Content-Type: application/x-www-form-urlencoded
Accept: application/json

grant_type=refresh_token&refresh_token=<uuid>
```

- **No cookies.** The refresh request carries no Akamai cookie (no `bm_sz`, no `akacd`); the only non-standard header is `x-dynatrace` (telemetry, ignorable).
- **The User-Agent is what gates it** ✅. A bare `curl` (default UA) gets `403 Access Denied` (HTML) from Akamai; with `User-Agent: edfetmoi/16.16/iOS` the same request reaches the SSO, which answers clean OAuth JSON (a wrong token → `400 {"error":"invalid_grant"}`). So the earlier 403 was the UA, not a fundamental wall: the flow is replicable from a non-app client, no cookie and no TLS impersonation needed.
- **The refresh token does not rotate** ✅. A `refresh_token` grant's response holds `access_token`, `expires_in` (1199), `id_token`, `scope` — and **no** `refresh_token`. The same one is reused for every refresh; only the `authorization_code` login returns a refresh token. Observed working from 15:38 to 18:19 (2 h 41) across several refreshes.
- **Lifetime**: at least ~3 h, not fully measured. Whether a fresh `authorization_code` login (the app re-logging in) revokes earlier refresh tokens is unconfirmed 🔍.

This is the server's **app mode** (`mcp-edf --login-app`): it stores the refresh token once (no rotation to track) and mints a 20-minute access token on demand, renewing on a 401, against `api-edf.edelia.fr`. The `v2/sites/-/consumptions`, `.../consumptions/load-curve`, `.../elec-contracts` and `v1/peak-day-types` endpoints all answer there with the SSO access token, identically to the web host ✅ (checked 2026-12-01). Still 🔍: the hourly screens, and the exact refresh-token TTL.

The app downloads its endpoint list from `https://particulier.edf.fr/content/EDF-et-Moi/administration-technique/configuration/webservices/jcr:content.mobile.json` (no authentication). On `api-edf.edelia.fr` it names, among others 🔍:

| Path under `/api/` | |
|---|---|
| `v2/sites/-/consumptions`, `v2/sites/-/consumptions/load-curve` | the two endpoints this server uses on the web host |
| `v2/sites/-/fluids/elec/consumptions`, `v2/sites/-/fluids/gas/consumptions` | per-fluid variant (the one captured) |
| `v2/sites/-/load-curves/days`, `v2/sites/-/last-load-curve` | load-curve availability |
| `v2/sites/-/compositions/consumption-autoconsumption-production`, `v1/sites/-/daily-auto-consumptions` | consumption / self-consumption / production, for homes with solar panels |
| `v2/sites/-/forecast-consumptions`, `v1/sites/-/usage-breakdowns`, `v1/sites/-/indoor-temperatures`, `v2/sites/-/iot-status` | forecasts, breakdown by usage, connected devices |
| `v1/sites/-/load-curve`, `v1/sites/-/smart-daily-elec-consumptions`, `v1/sites/-/smart-monthly-elec-consumptions` | the older v1 endpoints droso-hass used |

Tempo days come from another API in the app: `GET https://api-commerce.edf.fr/commerce-activet/api/v1/calendrier-jours-effacement?option=…&dateApplicationBorneInf=…&dateApplicationBorneSup=…&identifiantConsommateur=…` → `content.options[].calendrier[]: {dateApplication, statut}` (a date range, unlike `peak-day-types`), and `…/saisons/search?dateReference=…&option=…` for the season's counters (`typeJourEff`, `nombreJours`, `nombreJoursTires`). Neither request carries the bearer ✅.

## Endpoints

| | Endpoint | What |
|---|---|---|
| ✅ | `GET /api/v2/sites/-/consumptions` | kWh and cost per day, month or year (from the meter indexes) |
| ✅ | `GET /api/v2/sites/-/consumptions/load-curve` | kWh and cost per 30 minutes or per hour (from the Linky load curve) |
| ✅ | `GET /api/v2/sites/-/elec-contracts` | supply contracts: tariff, option, subscribed power |
| ✅ | `GET /api/v1/peak-day-types` | colour of today and tomorrow for peak-day options (Tempo) |
| 🔍 | `GET /api/v1/sites/-/subscriptions-status?ts=<now>` | called by the page; answered `{"subscriptionsStatus": []}` |
| 🔍 | `GET /api/v1/sites/-/iot/id-token` | token for the connected-devices widget |

The page caches every answer in `sessionStorage` under `datacache:<name>{param}{param}…`, as `{"value": {"expirationDate": <ms>, "data": <response>}}`. Names seen besides the ones above: `sites` (address, `parameters.firstCommunicationDate`, `parameters.ELEC_METER_TYPE`, meter id), `persons` (name, address, e-mail, phone), `profil`, `pmax` (maximum power), `iot-status`, `last-load-curve`, `challenge-conso`, `display-settings`. Their URLs were not captured.

### `consumptions` ✅

| Parameter | Value |
|---|---|
| `beginTs` | start, a UTC instant: `2026-10-31T23:00:00.000Z` (= November 1st, 00:00 in Paris) |
| `endTs` | end, exclusive: `2026-11-30T23:00:00.000Z` |
| `stepUnit` | `DAYS`, `MONTHS`, `YEARS` (`HOURS` answers too, see below) |
| `stepValue` | `1` |
| `withEstimated` | `SURROUNDING_ESTIMATED` (the only value the page sends) |
| `withLoadCurveCompletion` | `true` |
| `isGlobalConsumptionWanted` | `true` adds a `globalConsumption` bucket covering the whole period |

What the page asks, tab by tab:

| Tab | `stepUnit` | Range |
|---|---|---|
| ANNÉE | `YEARS` | four calendar years, `endTs` one millisecond before the boundary (`…T22:59:59.999Z`) |
| MOIS | `MONTHS` | January 1st to January 1st of the next year |
| JOUR | `DAYS` | the 1st of the month to tomorrow 00:00, `isGlobalConsumptionWanted=true` |

Response:

```json
{
  "period": {"startTime": "2026-11-01T00:00:00+01:00", "endTime": "2026-12-02T00:00:00+01:00"},
  "computationPeriod": {"startTime": "2026-11-01T00:00:00+01:00", "endTime": "2026-12-01T00:00:00+01:00"},
  "step": "P1D",
  "units": {"cost": "EUR", "energyMeter": "KWH"},
  "consumptions": [
    {
      "period": {"startTime": "2026-11-29T00:00:00+01:00", "endTime": "2026-11-30T00:00:00+01:00"},
      "energyMeter": {
        "total": 12.5,
        "byTariffHeading": {"HCJROUGE": 0, "HPJROUGE": 0, "HPJBLANC": 0, "HPJBLEU": 10.0, "HCJBLEU": 2.0, "HCJBLANC": 0.5}
      },
      "cost": {
        "total": 3.0534,
        "standingCharge": 1.0,
        "standingChargeByComponents": {},
        "byTariffHeading": {"HCJROUGE": 0, "HPJROUGE": 0, "HPJBLANC": 0, "HPJBLEU": 1.7254, "HCJBLEU": 0.2568, "HCJBLANC": 0.0712}
      },
      "quality": 1,
      "errorFlags": [],
      "indexNatures": ["MKT_SMART_DISTRIBUTOR"],
      "status": "COMPLETE",
      "nature": "REAL",
      "aggregated": false,
      "usingLoadCurve": false
    }
  ],
  "globalConsumption": {"…": "one bucket of the same shape for the whole period"}
}
```

| Field | Meaning |
|---|---|
| `step` | ISO 8601 duration of a bucket: `P1D`, `P1M`, `P1Y` (`PT1H`, `PT30M` on the load curve) |
| `period` | bucket bounds, Europe/Paris wall-clock time with its UTC offset; `endTime` exclusive |
| `computationPeriod` | the part of the requested period EDF has data for |
| `energyMeter.total` | kWh drawn from the grid |
| `energyMeter.byTariffHeading` | the same, per tariff heading (see below) |
| `cost.total` | EUR, **standing charge included**: `standingCharge` + the sum of `cost.byTariffHeading` ✅. It is the figure the page displays ✅ |
| `cost.standingCharge` | the bucket's share of the subscription (a day's share is constant; an hour gets a 24th of it) |
| `cost.standingChargeByComponents` | always `{}` |
| `status` | `COMPLETE`, `INCOMPLETE` (seen on the current year and on the first year of data) or `EMPTY` |
| `nature` | `REAL`, `ESTIMATED` or `EMPTY` |
| `quality` | 1 for real data, 0 for an estimate, in between for a bucket mixing both (a year: 0.63) |
| `errorFlags` | `BAD_INDEX_INFORMATION_OR_CONTRACT_CHANGE_MISSING` on estimated buckets, otherwise empty |
| `indexNatures` | where the indexes came from: `LINKY_OK`, `DISTRIBUTEUR`, `MKT_SMART_DISTRIBUTOR`, several for an aggregate |
| `aggregated`, `usingLoadCurve` | `false` here, `true` on hourly load-curve buckets |

Tariff headings seen (Tempo): `HPJBLEU`, `HCJBLEU`, `HPJBLANC`, `HCJBLANC`, `HPJROUGE`, `HCJROUGE` (HP = peak hours, HC = off-peak, then the colour of the day). A heading with nothing on it is present with `0`. The headings of the other options (base, HP/HC) have not been observed 🔍.

Behaviour ✅:

- One request can cover a year of days (365 buckets). Longer has not been tried. Twelve months need not be a calendar year (March to February works), and four years fit in one request.
- Percent-encoded timestamps (`beginTs=2026-11-29T23%3A00%3A00.000Z`) are accepted, like the raw colons the page sends.
- A bucket with no data yet (today, the days to come, a month not started) is there, with zeros and `status` / `nature` `EMPTY`. Today was `EMPTY` at 15:40.
- **The last day is first an estimate.** Yesterday shows up as `nature: ESTIMATED`, `quality: 0`, with a `BAD_INDEX…` flag and a kWh figure that can be far from the load curve's, until the meter index arrives; it then becomes `REAL`. Month and year buckets containing such a day are `ESTIMATED` too. Confirmed on real data ✅: for a recent day the estimated daily total can be several times below the sum of that same day's load curve, so prefer the hourly endpoint for the last day or two.
- `stepUnit=HOURS` is accepted (24 buckets of `PT1H` per day) but the hours are index-based estimates (`quality: 0`) that do not match the load curve. Hourly data must come from `load-curve`.
- The cost is computed by EDF from the contract's prices. Whether it reproduces the bill to the cent (taxes, price changes during a period) has not been checked 🔍.
- These figures are what the meter counted as drawn from the grid. A home with solar panels sees its self-consumption nowhere here.

### `consumptions/load-curve` ✅

| Parameter | Value |
|---|---|
| `beginTs` | start, UTC, no milliseconds: `2026-11-29T23:00:00Z` |
| `endTs` | last second wanted: `2026-11-30T22:59:59Z` |
| `stepUnit` / `stepValue` | `MINUTES` / `30` (what the HEURE tab asks, one day at a time), `HOURS` / `1` or `MINUTES` / `60` (both answer `PT1H`) |

Same response shape as `consumptions`, without `computationPeriod` and `globalConsumption`; `period.endTime` is the last second (`…T23:59:59+01:00`); in hourly buckets `indexNatures` is `[]`, `aggregated` and `usingLoadCurve` are `true`, and `byTariffHeading` only lists the heading in force during that hour.

- Ranges checked in one request: 7 days at 30 minutes (336 buckets), 30 days per hour (720 buckets).
- A range that includes today is fine: the hours without data come back as `EMPTY` buckets (all of today, at 16:00).
- For days whose daily bucket is `REAL`, the sum of the load curve equals the daily `consumptions` figure, kWh and EUR ✅.
- The load curve of a day is there the next morning, **before** that day's index: yesterday per hour is real while yesterday per day is still an estimate.
- It only exists if the customer has enabled the collection of the load curve (the "données horaires" consent of the EDF / Enedis accounts). What the endpoint answers otherwise is unknown 🔍.

### `elec-contracts` ✅

`GET /api/v2/sites/-/elec-contracts?beginDate=<now, UTC>&endDate=<today>T23:59:59Z&withTariffCalendars=false`

```json
{"contracts": [{
  "date": "2025-03-14T00:00:00+01:00",
  "generationDate": "2025-03-17T09:30:00+01:00",
  "modificationDate": "2025-03-17T09:30:00+01:00",
  "supplyContractParameters": {
    "TARIFF": "TARIF_BLEU_V2",
    "TARIFF_OPTION": "TEMPO",
    "SUBSCRIBED_POWER": "9",
    "PEAK_LOAD_GROUP": "NO_PEAK_LOAD_GROUP",
    "TPN_CATEGORY": null,
    "MILLESIME": "0"
  },
  "tariffCalendars": []
}]}
```

`date` is the start of the contract (or of its current terms), `SUBSCRIBED_POWER` is in kVA, as a string. With another date window the page asks for the contracts in force during a past period. `withTariffCalendars=true` probably returns the peak / off-peak hours 🔍.

### `peak-day-types` ✅

`GET /api/v1/peak-day-types?offer-family=FO008&tariff=TARIF_BLEU_V2&tariff-option=TEMPO` (the last two come from the contract)

```json
{"offerFamily": "FO008", "tariff": "TARIF_BLEU_V2", "tariffOption": "TEMPO",
 "types": [{"day": "2026-12-01", "value": "BLANC"}, {"day": "2026-12-02", "value": "BLEU"}]}
```

Today and tomorrow only. `value`: `BLEU`, `BLANC`, `ROUGE`. Whether it accepts a date range is unknown 🔍.

## Time

- Requests take UTC instants; the API cuts buckets on Europe/Paris boundaries and answers in Paris wall-clock time with the offset (`+01:00` / `+02:00`).
- A range must therefore start and end on a Paris midnight converted to UTC (`23:00Z` in winter, `22:00Z` in summer). This server computes it with the EU rule (last Sundays of March and October, 01:00 UTC) rather than with the machine's time zone.
- The days of the clock changes have 23 and 25 hourly buckets. Checked on 2026-10-25 ✅: 25 buckets, two of them starting at `02:00`, with offsets `+02:00` then `+01:00` (this server labels both rows `02:00`). A range of days across the change gives one bucket per calendar day, the offset switching in between ✅.

## Errors

```json
{"timestamp": 1796130000000, "path": "/api/v2/sites/-/consumptions", "status": 401, "error": "Unauthorized", "requestId": "0a1b2c3d-12345678"}
```

Only the 401 has been seen from the API ✅. The `edf.fr` hosts sit behind Akamai Bot Manager (the browser carries its `_abck` / `bm_sz` cookies), and a bare client is blocked on the SSO host `espace-client.edf.fr` (`403 Access Denied`, HTML) ✅. But the authenticated `/api` calls on `suiviconso.edf.fr` go through **from a standalone client with only the three headers and no Akamai cookie** ✅ (checked 2026-12-01 with the Rust binary: `--login` and `--check` against the live API). So a `403` with an HTML body, if it ever shows up, is the bot protection and not the API. The server sends an honest `User-Agent` (`mcp-edf/<version>`); `EDF_USER_AGENT` overrides it if that ever becomes a problem.

## Footprint

This is a customer web site, not an API offered to third parties: stay close to what a person browsing it would cause. The server makes no request on its own (no polling, no background refresh), sends one request per chunk of a range (30 days of hours, a year of days, 12 months, 4 years), and caches every answer for 10 minutes.

For kWh without EDF's prices there is an official route: Enedis Data Connect, for instance through [bokub/conso-api](https://github.com/bokub/conso-api).

## How to check or extend these notes

- In the browser: open the page with the developer tools on the Network tab, filtered on `/api/`. The page only calls the API for what its `sessionStorage` cache lacks: switch tabs (ANNÉE / MOIS / JOUR / HEURE) and move to another period to trigger requests.
- From a terminal, with a stored session:

```sh
mcp-edf --call v2/sites/-/consumptions/load-curve beginTs=2026-11-29T23:00:00Z endTs=2026-11-30T22:59:59Z stepUnit=MINUTES stepValue=30
mcp-edf --call v1/peak-day-types offer-family=FO008 tariff=TARIF_BLEU_V2 tariff-option=TEMPO
```

Turn a 🔍 into a ✅ when it has been checked, with the date.
