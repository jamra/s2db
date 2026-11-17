//! Live aircraft positions (ADS-B) over the NYC area from the OpenSky Network
//! REST API (`/api/states/all` with a bounding box around JFK, LGA and EWR).
//!
//! Auth is OpenSky's OAuth2 client-credentials flow when `OPENSKY_CLIENT_ID`
//! and `OPENSKY_CLIENT_SECRET` are set (token cached and refreshed shortly
//! before it expires), anonymous access otherwise. The default interval is
//! 15 s with credentials and 60 s without. One poll of this box costs one API
//! credit; the feeder reads `X-Rate-Limit-Remaining`, slows down when credits
//! run low, and on HTTP 429 waits `X-Rate-Limit-Retry-After-Seconds` (or backs
//! off exponentially when the header is missing).

use std::time::{Duration, Instant};

use anyhow::Context as _;
use reqwest::{header::HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::Value;

use super::{BoxFuture, DatasetSpec, FeedContext, Feeder};
use crate::ingest::IngestRow;

pub const API_URL: &str = "https://opensky-network.org/api";
pub const TOKEN_URL: &str =
    "https://auth.opensky-network.org/auth/realms/opensky-network/protocol/openid-connect/token";
pub const ID_VAR: &str = "OPENSKY_CLIENT_ID";
pub const SECRET_VAR: &str = "OPENSKY_CLIENT_SECRET";

/// NYC-area box covering JFK, LGA and EWR: (lamin, lomin, lamax, lomax).
pub const BBOX: (f64, f64, f64, f64) = (40.4, -74.5, 41.1, -73.4);

const AUTH_INTERVAL: Duration = Duration::from_secs(15);
const ANON_INTERVAL: Duration = Duration::from_secs(60);
/// Below this many remaining credits the feeder polls at most every [`LOW_CREDITS_INTERVAL`].
pub const LOW_CREDITS: u64 = 200;
pub const LOW_CREDITS_INTERVAL: Duration = Duration::from_secs(300);
/// Refresh the token when it expires within this margin.
const TOKEN_MARGIN: Duration = Duration::from_secs(60);
/// Backoff after a 429 without a retry-after header, or after failed polls.
const BACKOFF_MIN: Duration = Duration::from_secs(60);
const BACKOFF_MAX: Duration = Duration::from_secs(900);
/// Summary log line every this many successful polls.
const LOG_EVERY: u64 = 20;

#[derive(Clone)]
pub struct Credentials {
    pub client_id: String,
    pub client_secret: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credentials(***)")
    }
}

fn env_credentials(get: impl Fn(&str) -> Option<String>) -> Option<Credentials> {
    Some(Credentials {
        client_id: get(ID_VAR)?,
        client_secret: get(SECRET_VAR)?,
    })
}

struct Token {
    value: String,
    expires: Instant,
}

#[derive(Debug)]
pub struct OpenSky {
    api_url: String,
    token_url: String,
    /// `None` until [`Feeder::run`] reads the environment (or set by [`OpenSky::with_endpoints`]).
    creds: Option<Option<Credentials>>,
    token: Option<Token>,
    polls: u64,
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(***)")
    }
}

impl Default for OpenSky {
    fn default() -> Self {
        OpenSky {
            api_url: API_URL.into(),
            token_url: TOKEN_URL.into(),
            creds: None,
            token: None,
            polls: 0,
        }
    }
}

/// What one poll returned.
#[derive(Debug)]
pub enum Fetched {
    States {
        rows: Vec<IngestRow>,
        /// Malformed or position-less state vectors that were dropped.
        skipped: usize,
        /// `X-Rate-Limit-Remaining`, when sent.
        remaining: Option<u64>,
    },
    /// HTTP 429; `retry_after` from `X-Rate-Limit-Retry-After-Seconds` / `Retry-After`.
    RateLimited { retry_after: Option<Duration> },
}

impl OpenSky {
    /// A feeder against other endpoints (tests, mirrors) with fixed credentials.
    pub fn with_endpoints(api_url: &str, token_url: &str, creds: Option<Credentials>) -> Self {
        OpenSky {
            api_url: api_url.trim_end_matches('/').into(),
            token_url: token_url.into(),
            creds: Some(creds),
            ..OpenSky::default()
        }
    }

    fn credentials(&self) -> Option<&Credentials> {
        self.creds.as_ref().and_then(Option::as_ref)
    }

    /// Text with the client id, secret and current token replaced by `***`.
    fn redact(&self, text: &str) -> String {
        let mut secrets = Vec::new();
        if let Some(c) = self.credentials() {
            secrets.push(c.client_id.clone());
            secrets.push(c.client_secret.clone());
        }
        if let Some(t) = &self.token {
            secrets.push(t.value.clone());
        }
        super::redact(text, &secrets)
    }

    /// A valid bearer token, fetching a new one when missing or about to expire.
    async fn bearer(&mut self, http: &reqwest::Client) -> anyhow::Result<Option<String>> {
        let Some(creds) = self.credentials().cloned() else {
            return Ok(None);
        };
        if let Some(t) = &self.token {
            if t.expires > Instant::now() + TOKEN_MARGIN {
                return Ok(Some(t.value.clone()));
            }
        }
        #[derive(Deserialize)]
        struct TokenReply {
            access_token: String,
            expires_in: Option<u64>,
        }
        let resp = http
            .post(&self.token_url)
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", creds.client_id.as_str()),
                ("client_secret", creds.client_secret.as_str()),
            ])
            .send()
            .await
            .context("token request")?;
        let status = resp.status();
        if !status.is_success() {
            // The body may echo the client id; callers redact, but keep it short.
            let body: String = resp
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect();
            anyhow::bail!("token endpoint returned {status}: {body}");
        }
        let reply: TokenReply = resp.json().await.context("token response")?;
        let ttl = Duration::from_secs(reply.expires_in.unwrap_or(300));
        tracing::debug!("opensky: new access token, valid {ttl:?}");
        self.token = Some(Token {
            value: reply.access_token.clone(),
            expires: Instant::now() + ttl,
        });
        Ok(Some(reply.access_token))
    }

    /// One `/states/all` request over [`BBOX`]. A 401 drops the cached token
    /// and retries once with a fresh one.
    pub async fn fetch(&mut self, http: &reqwest::Client) -> anyhow::Result<Fetched> {
        let (lamin, lomin, lamax, lomax) = BBOX;
        let url = format!(
            "{}/states/all?lamin={lamin}&lomin={lomin}&lamax={lamax}&lomax={lomax}&extended=1",
            self.api_url
        );
        let mut retried = false;
        let resp = loop {
            let mut req = http.get(&url);
            if let Some(token) = self.bearer(http).await? {
                req = req.bearer_auth(token);
            }
            let resp = req.send().await.context("states request")?;
            if resp.status() == StatusCode::UNAUTHORIZED && self.token.is_some() && !retried {
                self.token = None;
                retried = true;
                continue;
            }
            break resp;
        };
        let status = resp.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Ok(Fetched::RateLimited {
                retry_after: retry_after(resp.headers()),
            });
        }
        if !status.is_success() {
            anyhow::bail!("states/all returned {status}");
        }
        let remaining = header_u64(resp.headers(), "x-rate-limit-remaining");
        let body = resp.bytes().await.context("states body")?;
        let (rows, skipped) = parse_states(&body)?;
        Ok(Fetched::States {
            rows,
            skipped,
            remaining,
        })
    }

    /// How long to wait after a successful poll given the remaining credits.
    pub fn paced(interval: Duration, remaining: Option<u64>) -> Duration {
        match remaining {
            Some(r) if r < LOW_CREDITS => interval.max(LOW_CREDITS_INTERVAL),
            _ => interval,
        }
    }
}

fn header_u64(h: &HeaderMap, name: &str) -> Option<u64> {
    h.get(name)?.to_str().ok()?.trim().parse().ok()
}

/// `X-Rate-Limit-Retry-After-Seconds`, else a numeric `Retry-After`.
pub fn retry_after(h: &HeaderMap) -> Option<Duration> {
    header_u64(h, "x-rate-limit-retry-after-seconds")
        .or_else(|| header_u64(h, "retry-after"))
        .map(Duration::from_secs)
}

/// Exponential backoff for the `n`th consecutive failure (n ≥ 1).
pub fn backoff(interval: Duration, n: u32) -> Duration {
    let base = interval.max(BACKOFF_MIN);
    base.saturating_mul(1 << n.saturating_sub(1).min(8))
        .min(BACKOFF_MAX)
}

/// Parses a `/states/all` body into rows. State vectors without an icao24 or
/// a position, or with the wrong shape, are skipped and counted. A body that
/// is not a states object at all is an error; `"states": null` is no aircraft.
pub fn parse_states(body: &[u8]) -> anyhow::Result<(Vec<IngestRow>, usize)> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default)]
        states: Option<Vec<Value>>,
    }
    let reply: Reply = serde_json::from_slice(body).context("states/all JSON")?;
    let states = reply.states.unwrap_or_default();
    let rows: Vec<IngestRow> = states.iter().filter_map(state_row).collect();
    let skipped = states.len() - rows.len();
    Ok((rows, skipped))
}

/// The ADS-B emitter category (state index 17, sent with `extended=1`) as a
/// short name. 0/1 (no information), parachutists, space vehicles and
/// obstacles are `unknown`.
pub fn category_name(code: Option<u64>) -> &'static str {
    match code {
        Some(2 | 12) => "light", // 12: ultralight / hang-glider
        Some(3) => "small",
        Some(4) => "large",
        Some(5) => "high_vortex",
        Some(6) => "heavy",
        Some(7) => "high_performance",
        Some(8) => "rotorcraft",
        Some(9) => "glider",
        Some(10) => "lighter_than_air",
        Some(14) => "uav",
        Some(16 | 17) => "ground_vehicle", // surface emergency / service vehicle
        _ => "unknown",
    }
}

/// One state vector (`[icao24, callsign, origin_country, time_position,
/// last_contact, longitude, latitude, baro_altitude, on_ground, velocity,
/// true_track, vertical_rate, sensors, geo_altitude, squawk, spi,
/// position_source, category]`) as a row.
fn state_row(v: &Value) -> Option<IngestRow> {
    let s = v.as_array()?;
    let num = |i: usize| s.get(i).and_then(Value::as_f64).filter(|x| x.is_finite());
    let icao = s.first()?.as_str()?.trim().to_ascii_lowercase();
    if icao.is_empty() {
        return None;
    }
    let (lng, lat) = (num(5)?, num(6)?);
    let on_ground = s.get(8).and_then(Value::as_bool).unwrap_or(false);
    let callsign = s
        .get(1)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string);
    Some(IngestRow {
        id: icao,
        lng,
        lat,
        heading: num(10),
        speed: num(9),
        kind: Some(category_name(s.get(17).and_then(Value::as_u64)).into()),
        route: callsign,
        ts: num(3).or(num(4)),
        attr1: num(7).or(num(13)),
        attr2: Some(if on_ground { 1.0 } else { 0.0 }),
    })
}

impl Feeder for OpenSky {
    fn name(&self) -> &'static str {
        "aircraft"
    }

    fn dataset(&self) -> DatasetSpec {
        DatasetSpec {
            name: "aircraft",
            label: "Aircraft (OpenSky ADS-B)",
            ttl_s: Some(120),
            attrs: ["altitude (m)", "on ground (1/0)"],
        }
    }

    fn default_interval(&self) -> Duration {
        let set = |v: &str| std::env::var(v).is_ok_and(|x| !x.is_empty());
        if set(ID_VAR) && set(SECRET_VAR) {
            AUTH_INTERVAL
        } else {
            ANON_INTERVAL
        }
    }

    fn run<'a>(&'a mut self, ctx: &'a FeedContext) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            if self.creds.is_none() {
                self.creds = Some(env_credentials(|v| ctx.env(v)));
            }
            tracing::info!(
                "feed {}: OpenSky {} access",
                ctx.name(),
                if self.credentials().is_some() {
                    "authenticated (OAuth2 client credentials)"
                } else {
                    "anonymous"
                }
            );
            let mut failures = 0u32;
            let mut low = false;
            loop {
                let wait = match self.fetch(&ctx.http).await {
                    Ok(Fetched::States {
                        rows,
                        skipped,
                        remaining,
                    }) => {
                        failures = 0;
                        self.polls += 1;
                        let n = rows.len();
                        let typed = rows
                            .iter()
                            .filter(|r| r.kind.as_deref() != Some("unknown"))
                            .count();
                        let r = ctx.ingest(rows).await?;
                        let credits = remaining.map_or("?".into(), |r| r.to_string());
                        tracing::debug!(
                            "feed {}: poll {}: {n} aircraft, {typed} with a category ({skipped} skipped, {} rejected), {credits} credits left",
                            ctx.name(),
                            self.polls,
                            r.rejected
                        );
                        if self.polls == 1 || self.polls.is_multiple_of(LOG_EVERY) {
                            tracing::info!(
                                "feed {}: poll {}: {n} aircraft, {credits} credits left",
                                ctx.name(),
                                self.polls
                            );
                        }
                        let wait = OpenSky::paced(ctx.interval(), remaining);
                        if (wait > ctx.interval()) != low {
                            low = !low;
                            tracing::warn!(
                                "feed {}: {credits} credits left, polling every {wait:?}",
                                ctx.name()
                            );
                        }
                        wait
                    }
                    Ok(Fetched::RateLimited { retry_after }) => {
                        failures += 1;
                        let wait = retry_after
                            .map(|d| d.max(ctx.interval()))
                            .unwrap_or_else(|| backoff(ctx.interval(), failures));
                        tracing::warn!(
                            "feed {}: rate limited (429), next poll in {wait:?}",
                            ctx.name()
                        );
                        wait
                    }
                    Err(e) => {
                        failures += 1;
                        let wait = backoff(ctx.interval(), failures);
                        tracing::warn!(
                            "feed {}: poll failed: {}; retrying in {wait:?}",
                            ctx.name(),
                            ctx.redact(&self.redact(&format!("{e:#}")))
                        );
                        wait
                    }
                };
                if !ctx.sleep(wait).await {
                    return Ok(());
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use axum::extract::{RawQuery, State};
    use axum::http::{HeaderMap as AxHeaders, StatusCode as AxStatus};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use axum::{Form, Router};
    use s2db_engine::{DatasetUpdate, Engine, EngineOptions};
    use tokio::sync::watch;

    use super::*;

    const FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/aircraft/states_nyc.json"
    ));
    /// Recorded with `extended=1` (18 fields per state, index 17 = category).
    const FIXTURE_EXTENDED: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/aircraft/states_nyc_extended.json"
    ));

    #[test]
    fn parses_recorded_response() {
        let (rows, skipped) = parse_states(FIXTURE.as_bytes()).unwrap();
        assert_eq!((rows.len(), skipped), (27, 0));
        let ual = rows.iter().find(|r| r.id == "aa07f9").unwrap();
        assert_eq!(ual.route.as_deref(), Some("UAL2613"), "callsign trimmed");
        assert_eq!(
            ual.kind.as_deref(),
            Some("unknown"),
            "no category without extended=1"
        );
        assert_eq!(ual.attr2, Some(1.0), "on ground");
        assert_eq!((ual.lng, ual.lat), (-74.1746, 40.6856));
        assert_eq!((ual.speed, ual.heading), (Some(9.77), Some(205.31)));
        assert_eq!(ual.ts, Some(1794892514.0));
        assert_eq!(ual.attr1, None, "no altitude on the ground");

        let jbu = rows.iter().find(|r| r.id == "ad3581").unwrap();
        assert_eq!(
            jbu.ts,
            Some(1794892422.0),
            "time_position, not last_contact"
        );
        assert_eq!(jbu.attr1, Some(-76.2), "baro altitude preferred");
        assert_eq!(jbu.attr2, Some(0.0), "airborne");

        let (la, lo, ha, ho) = BBOX;
        assert!(rows
            .iter()
            .all(|r| (la..=ha).contains(&r.lat) && (lo..=ho).contains(&r.lng)));
        assert!(rows.iter().any(|r| r.attr2 == Some(0.0)));
    }

    #[test]
    fn parses_recorded_extended_response() {
        let (rows, skipped) = parse_states(FIXTURE_EXTENDED.as_bytes()).unwrap();
        assert_eq!((rows.len(), skipped), (7, 0));
        // Recorded overnight: every aircraft reported category 0 (no information).
        assert!(rows.iter().all(|r| r.kind.as_deref() == Some("unknown")));
        assert_eq!(rows.iter().filter(|r| r.attr2 == Some(1.0)).count(), 4);
    }

    #[test]
    fn emitter_categories() {
        let row = |cat: &str| {
            let body = format!(
                r#"{{"states": [["abc123", "X", "US", 1, 1, -73.9, 40.7, 100, false, 50, 90, 0, null, 120, null, false, 0, {cat}]]}}"#
            );
            parse_states(body.as_bytes()).unwrap().0[0]
                .kind
                .clone()
                .unwrap()
        };
        assert_eq!(row("4"), "large");
        assert_eq!(row("6"), "heavy");
        assert_eq!(row("8"), "rotorcraft");
        assert_eq!(row("0"), "unknown");
        assert_eq!(row("null"), "unknown");
        assert_eq!(row("\"3\""), "unknown", "non-numeric");
        let names: Vec<_> = (0..=21).map(|c| category_name(Some(c))).collect();
        assert_eq!(
            names,
            [
                "unknown",
                "unknown",
                "light",
                "small",
                "large",
                "high_vortex",
                "heavy",
                "high_performance",
                "rotorcraft",
                "glider",
                "lighter_than_air",
                "unknown",
                "light",
                "unknown",
                "uav",
                "unknown",
                "ground_vehicle",
                "ground_vehicle",
                "unknown",
                "unknown",
                "unknown",
                "unknown"
            ]
        );
    }

    #[test]
    fn partial_and_malformed_states() {
        let body = br#"{"time": 1, "states": [
            ["abc123", null, "US", null, 1700000000, -73.9, 40.7, null, false, null, null, null, null, 1500.5, null, false, 0],
            ["ABC124", "  ", "US", 1700000001, 1700000002, -73.8, 40.6, 100, true, 3, 90],
            ["abc125", "X", "US", 1, 1, null, 40.6, 0, false, 0, 0],
            ["", "X", "US", 1, 1, -73.8, 40.6],
            ["abc126", "X"],
            "not an array",
            {"icao24": "abc127"}
        ]}"#;
        let (rows, skipped) = parse_states(body).unwrap();
        assert_eq!((rows.len(), skipped), (2, 5));
        assert_eq!(rows[0].ts, Some(1700000000.0), "falls back to last_contact");
        assert_eq!(rows[0].attr1, Some(1500.5), "falls back to geo altitude");
        assert_eq!(rows[0].route, None);
        assert_eq!((rows[0].speed, rows[0].heading), (None, None));
        assert_eq!(rows[1].id, "abc124", "icao24 lowercased");
        assert_eq!(rows[1].route, None, "blank callsign");

        assert_eq!(
            parse_states(br#"{"time": 1, "states": null}"#)
                .unwrap()
                .0
                .len(),
            0
        );
        assert_eq!(parse_states(br#"{"time": 1}"#).unwrap().0.len(), 0);
        assert!(parse_states(b"<html>busy</html>").is_err());
        assert!(parse_states(br#"{"states": 5}"#).is_err());
    }

    #[test]
    fn pacing_and_backoff() {
        let i = Duration::from_secs(15);
        assert_eq!(OpenSky::paced(i, None), i);
        assert_eq!(OpenSky::paced(i, Some(3999)), i);
        assert_eq!(
            OpenSky::paced(i, Some(LOW_CREDITS - 1)),
            LOW_CREDITS_INTERVAL
        );
        assert_eq!(backoff(i, 1), Duration::from_secs(60));
        assert_eq!(backoff(i, 2), Duration::from_secs(120));
        assert_eq!(backoff(i, 30), BACKOFF_MAX);

        let mut h = HeaderMap::new();
        assert_eq!(retry_after(&h), None);
        h.insert("retry-after", "7".parse().unwrap());
        assert_eq!(retry_after(&h), Some(Duration::from_secs(7)));
        h.insert("x-rate-limit-retry-after-seconds", "42".parse().unwrap());
        assert_eq!(retry_after(&h), Some(Duration::from_secs(42)));
    }

    #[test]
    fn debug_hides_secrets() {
        let f = OpenSky::with_endpoints("http://x", "http://y", Some(creds()));
        let s = format!("{f:?}");
        assert!(!s.contains("s3cret") && !s.contains("test-client"), "{s}");
        assert_eq!(f.redact("id test-client key s3cret"), "id *** key ***");
    }

    fn creds() -> Credentials {
        Credentials {
            client_id: "test-client".into(),
            client_secret: "s3cret".into(),
        }
    }

    /// A mock of the OpenSky token endpoint and `/states/all`.
    #[derive(Clone, Default)]
    struct Mock {
        token_calls: Arc<AtomicU32>,
        state_calls: Arc<AtomicU32>,
        /// Respond 429 to this many state requests first.
        limited: Arc<AtomicU32>,
        /// Expire tokens immediately (`expires_in: 0`).
        short_tokens: bool,
        /// Authorization headers seen by `/states/all`.
        auth: Arc<Mutex<Vec<Option<String>>>>,
        /// Token generation the API currently accepts (0 = any).
        valid_token: Arc<AtomicU32>,
    }

    async fn token(State(m): State<Mock>, Form(f): Form<HashMap<String, String>>) -> Response {
        if f.get("grant_type").map(String::as_str) != Some("client_credentials")
            || f.get("client_id").map(String::as_str) != Some("test-client")
            || f.get("client_secret").map(String::as_str) != Some("s3cret")
        {
            return (AxStatus::UNAUTHORIZED, "invalid_client").into_response();
        }
        let n = m.token_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let expires = if m.short_tokens { 0 } else { 1800 };
        axum::Json(serde_json::json!({
            "access_token": format!("tok-{n}"), "expires_in": expires, "token_type": "Bearer"
        }))
        .into_response()
    }

    async fn states(State(m): State<Mock>, RawQuery(q): RawQuery, h: AxHeaders) -> Response {
        m.state_calls.fetch_add(1, Ordering::SeqCst);
        let q = q.unwrap_or_default();
        if !q.split('&').any(|p| p == "extended=1") || !q.contains("lamin=40.4") {
            return (
                AxStatus::BAD_REQUEST,
                "expected the NYC box with extended=1",
            )
                .into_response();
        }
        let auth = h
            .get("authorization")
            .map(|v| v.to_str().unwrap().to_string());
        m.auth.lock().unwrap().push(auth.clone());
        let want = m.valid_token.load(Ordering::SeqCst);
        if want > 0 && auth.as_deref() != Some(&format!("Bearer tok-{want}")) {
            return AxStatus::UNAUTHORIZED.into_response();
        }
        if m.limited.load(Ordering::SeqCst) > 0 {
            m.limited.fetch_sub(1, Ordering::SeqCst);
            return (
                AxStatus::TOO_MANY_REQUESTS,
                [("x-rate-limit-retry-after-seconds", "2")],
                "Too many requests",
            )
                .into_response();
        }
        (
            [
                ("content-type", "application/json"),
                ("x-rate-limit-remaining", "3998"),
            ],
            FIXTURE,
        )
            .into_response()
    }

    async fn serve(m: Mock) -> String {
        let app = Router::new()
            .route("/token", post(token))
            .route("/api/states/all", get(states))
            .with_state(m);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn feeder(base: &str, creds: Option<Credentials>) -> OpenSky {
        OpenSky::with_endpoints(&format!("{base}/api"), &format!("{base}/token"), creds)
    }

    #[tokio::test]
    async fn token_is_fetched_cached_and_refreshed() {
        let m = Mock::default();
        let base = serve(m.clone()).await;
        let http = super::super::http_client();
        let mut f = feeder(&base, Some(creds()));
        for _ in 0..3 {
            match f.fetch(&http).await.unwrap() {
                Fetched::States {
                    rows, remaining, ..
                } => assert_eq!((rows.len(), remaining), (27, Some(3998))),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(m.token_calls.load(Ordering::SeqCst), 1, "token cached");
        assert!(m
            .auth
            .lock()
            .unwrap()
            .iter()
            .all(|a| a.as_deref() == Some("Bearer tok-1")));

        // A token near expiry is refreshed before use.
        let short = Mock {
            short_tokens: true,
            ..Mock::default()
        };
        let base = serve(short.clone()).await;
        let mut f = feeder(&base, Some(creds()));
        f.fetch(&http).await.unwrap();
        f.fetch(&http).await.unwrap();
        assert_eq!(short.token_calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            short.auth.lock().unwrap().last().unwrap().as_deref(),
            Some("Bearer tok-2")
        );
    }

    #[tokio::test]
    async fn revoked_token_is_replaced_and_bad_credentials_fail() {
        let m = Mock::default();
        let base = serve(m.clone()).await;
        let http = super::super::http_client();
        let mut f = feeder(&base, Some(creds()));
        f.fetch(&http).await.unwrap();
        // The server stops accepting tok-1: one 401, a new token, success.
        m.valid_token.store(2, Ordering::SeqCst);
        assert!(matches!(
            f.fetch(&http).await.unwrap(),
            Fetched::States { .. }
        ));
        assert_eq!(m.token_calls.load(Ordering::SeqCst), 2);

        let mut bad = feeder(
            &base,
            Some(Credentials {
                client_id: "test-client".into(),
                client_secret: "wrong".into(),
            }),
        );
        let e = format!("{:#}", bad.fetch(&http).await.unwrap_err());
        assert!(e.contains("401"), "{e}");
        assert!(!bad.redact(&e).contains("wrong"));
    }

    #[tokio::test]
    async fn anonymous_without_credentials() {
        let m = Mock::default();
        let base = serve(m.clone()).await;
        let mut f = feeder(&base, None);
        assert!(matches!(
            f.fetch(&super::super::http_client()).await.unwrap(),
            Fetched::States { .. }
        ));
        assert_eq!(m.token_calls.load(Ordering::SeqCst), 0);
        assert_eq!(m.auth.lock().unwrap()[0], None);
    }

    #[tokio::test]
    async fn rate_limit_reports_retry_after() {
        let m = Mock::default();
        m.limited.store(1, Ordering::SeqCst);
        let base = serve(m.clone()).await;
        let http = super::super::http_client();
        let mut f = feeder(&base, Some(creds()));
        match f.fetch(&http).await.unwrap() {
            Fetched::RateLimited { retry_after } => {
                assert_eq!(retry_after, Some(Duration::from_secs(2)))
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            f.fetch(&http).await.unwrap(),
            Fetched::States { .. }
        ));
    }

    fn engine() -> (tempfile::TempDir, Arc<Engine>) {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(
            dir.path().join("db"),
            EngineOptions {
                fresh: true,
                disable_wal: true,
            },
        )
        .unwrap();
        (dir, Arc::new(e))
    }

    /// The run loop ingests rows and, after a 429, waits the retry-after
    /// (2 s) instead of the 1 s interval before polling again.
    #[tokio::test]
    async fn run_ingests_and_honours_429() {
        let m = Mock::default();
        m.limited.store(1, Ordering::SeqCst);
        let base = serve(m.clone()).await;
        let (_d, engine) = engine();
        let mut f = feeder(&base, Some(creds()));
        let spec = f.dataset();
        engine
            .register_dataset(
                spec.name,
                DatasetUpdate {
                    label: Some(spec.label.into()),
                    // No TTL: the fixture's timestamps are fixed in the past.
                    ttl_s: Some(None),
                    attrs: Some(spec.attrs.map(str::to_string)),
                },
            )
            .unwrap();
        let (stop, shutdown) = watch::channel(false);
        let ctx = FeedContext {
            engine: engine.clone(),
            name: "aircraft",
            dataset: "aircraft",
            interval: Duration::from_secs(1),
            secrets: HashMap::new(),
            shutdown,
            http: super::super::http_client(),
        };
        let task = tokio::spawn(async move { f.run(&ctx).await });

        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            m.state_calls.load(Ordering::SeqCst),
            1,
            "waiting out the 429"
        );
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(m.state_calls.load(Ordering::SeqCst), 2);
        stop.send(true).unwrap();
        task.await.unwrap().unwrap();

        let ds = engine.datasets();
        let a = ds.iter().find(|d| d.name == "aircraft").unwrap();
        assert_eq!(a.count, 27);
        assert_eq!(a.attrs, ["altitude (m)", "on ground (1/0)"]);
        assert_eq!(m.token_calls.load(Ordering::SeqCst), 1);
    }
}
