//! Historical bulk loader for NYC Open Data (Socrata SODA API). Two datasets share it:
//!
//! | loader / dataset | resource    | id             | kind                               | route                           | updated_at          |
//! |------------------|-------------|----------------|------------------------------------|---------------------------------|---------------------|
//! | `nyc311`         | `erm2-nwe9` | `unique_key`   | `complaint_type`                   | `descriptor`, else `agency`     | `created_date`      |
//! | `collisions`     | `h9gi-nx95` | `collision_id` | `fatal` / `injury` / `property-only` | `contributing_factor_vehicle_1` | `crash_date` + `crash_time` |
//!
//! Pages come from a keyset cursor on `(date, id)` (`$where … $order … $limit`, with
//! `$select` for the needed columns only), so a page never rereads earlier rows and memory
//! holds at most two pages (the one being written and the next one being fetched). Rows
//! upsert by external id, so rerunning a window is idempotent. After each page is written,
//! a checkpoint file records the cursor, and a rerun with the same start resumes there.
//! Requests that fail (network, HTTP 429/5xx, a body that is not a JSON array) are retried
//! with exponential backoff. Rows without valid coordinates, or outside NYC, are skipped and
//! counted.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context as _};
use chrono::{Datelike, Months, NaiveDate, NaiveDateTime, NaiveTime, Utc, Weekday};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{LoadContext, Loader};
use crate::feeds::{BoxFuture, DatasetSpec};
use crate::ingest::IngestRow;

/// Socrata host for NYC Open Data.
pub const DEFAULT_BASE_URL: &str = "https://data.cityofnewyork.us";
/// Optional Socrata app token, sent as `X-App-Token` for higher rate limits.
pub const APP_TOKEN_ENV: &str = "SOCRATA_APP_TOKEN";
/// Rows per Socrata request (the SODA maximum for `$limit` paging is 50000).
const DEFAULT_PAGE: usize = 50_000;
const MAX_ATTEMPTS: u32 = 6;
/// Longest kind / route the engine accepts, in bytes.
const MAX_STR: usize = 128;

/// Rows outside this box are not in NYC (catches 0/0 and geocoder garbage).
pub const NYC_WEST: f64 = -74.30;
pub const NYC_EAST: f64 = -73.65;
pub const NYC_SOUTH: f64 = 40.45;
pub const NYC_NORTH: f64 = 40.95;

/// Static description of one Socrata dataset.
pub struct Spec {
    pub dataset: DatasetSpec,
    pub about: &'static str,
    /// Socrata resource id (`/resource/<id>.json`).
    pub resource: &'static str,
    /// Columns for `$select`.
    pub select: &'static [&'static str],
    /// Cursor column for the time window (a floating timestamp).
    pub date_col: &'static str,
    /// Unique id column (text), the cursor's tiebreaker.
    pub id_col: &'static str,
    pub map: fn(&Map<String, Value>) -> Result<IngestRow, Skip>,
}

pub static NYC311: Spec = Spec {
    dataset: DatasetSpec {
        name: "nyc311",
        label: "NYC 311 service requests",
        ttl_s: None,
        attrs: ["", ""],
    },
    about: "NYC 311 Service Requests from NYC Open Data (Socrata erm2-nwe9)",
    resource: "erm2-nwe9",
    select: &[
        "unique_key",
        "created_date",
        "complaint_type",
        "descriptor",
        "agency",
        "latitude",
        "longitude",
    ],
    date_col: "created_date",
    id_col: "unique_key",
    map: map_311,
};

pub static COLLISIONS: Spec = Spec {
    dataset: DatasetSpec {
        name: "collisions",
        label: "NYC motor vehicle collisions",
        ttl_s: None,
        attrs: ["persons injured", "persons killed"],
    },
    about: "NYC Motor Vehicle Collisions - Crashes from NYC Open Data (Socrata h9gi-nx95)",
    resource: "h9gi-nx95",
    select: &[
        "collision_id",
        "crash_date",
        "crash_time",
        "latitude",
        "longitude",
        "number_of_persons_killed",
        "number_of_persons_injured",
        "contributing_factor_vehicle_1",
    ],
    date_col: "crash_date",
    id_col: "collision_id",
    map: map_collision,
};

/// A [`Loader`] for one Socrata dataset.
pub struct Socrata(pub &'static Spec);

impl Loader for Socrata {
    fn name(&self) -> &'static str {
        self.0.dataset.name
    }

    fn about(&self) -> &'static str {
        self.0.about
    }

    fn dataset(&self) -> DatasetSpec {
        self.0.dataset.clone()
    }

    fn options(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("start", "first day, YYYY-MM-DD (default: 12 months before today)"),
            ("end", "day after the last, YYYY-MM-DD (default: tomorrow)"),
            ("page", "rows per Socrata request (default 50000)"),
            (
                "checkpoint",
                "resume file (default .s2db-load/<dataset>.json; `none` disables)",
            ),
            ("restart", "1 = ignore the checkpoint and start at `start`"),
            ("base_url", "Socrata host (default https://data.cityofnewyork.us)"),
            ("backoff_ms", "first retry delay in ms, doubling (default 1000)"),
        ]
    }

    fn run<'a>(&'a mut self, ctx: &'a mut LoadContext) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(load(self.0, ctx))
    }
}

/// Why a row was skipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    MissingCoords,
    OutOfBounds,
    Malformed(&'static str),
}

fn text<'a>(row: &'a Map<String, Value>, col: &str) -> Option<&'a str> {
    match row.get(col) {
        Some(Value::String(s)) => Some(s.trim()).filter(|s| !s.is_empty()),
        _ => None,
    }
}

/// Socrata sends numbers as JSON strings; accept real numbers too.
fn number(row: &Map<String, Value>, col: &str) -> Option<f64> {
    match row.get(col)? {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
    .filter(|v: &f64| v.is_finite())
}

/// Cuts `s` to at most [`MAX_STR`] bytes on a char boundary.
fn clip(s: &str) -> String {
    let mut end = s.len().min(MAX_STR);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn coords(row: &Map<String, Value>) -> Result<(f64, f64), Skip> {
    let (Some(lat), Some(lng)) = (number(row, "latitude"), number(row, "longitude")) else {
        return Err(Skip::MissingCoords);
    };
    if lat == 0.0 && lng == 0.0 {
        return Err(Skip::MissingCoords);
    }
    if !(NYC_WEST..=NYC_EAST).contains(&lng) || !(NYC_SOUTH..=NYC_NORTH).contains(&lat) {
        return Err(Skip::OutOfBounds);
    }
    Ok((lng, lat))
}

pub fn map_311(row: &Map<String, Value>) -> Result<IngestRow, Skip> {
    let id = text(row, "unique_key").ok_or(Skip::Malformed("unique_key"))?;
    let created = text(row, "created_date")
        .and_then(parse_floating)
        .ok_or(Skip::Malformed("created_date"))?;
    let (lng, lat) = coords(row)?;
    Ok(IngestRow {
        id: clip(id),
        lng,
        lat,
        kind: Some(clip(text(row, "complaint_type").unwrap_or("Unknown"))),
        route: Some(clip(
            text(row, "descriptor")
                .or_else(|| text(row, "agency"))
                .unwrap_or(""),
        )),
        ts: Some(nyc_local_to_epoch_s(created) as f64),
        ..IngestRow::default()
    })
}

/// Severity bucket from the person counts.
pub fn severity(killed: f64, injured: f64) -> &'static str {
    if killed > 0.0 {
        "fatal"
    } else if injured > 0.0 {
        "injury"
    } else {
        "property-only"
    }
}

pub fn map_collision(row: &Map<String, Value>) -> Result<IngestRow, Skip> {
    let id = text(row, "collision_id").ok_or(Skip::Malformed("collision_id"))?;
    let date = text(row, "crash_date")
        .and_then(parse_floating)
        .ok_or(Skip::Malformed("crash_date"))?;
    // crash_time is "H:MM" text; a bad or missing time keeps midnight.
    let time = text(row, "crash_time")
        .and_then(|t| NaiveTime::parse_from_str(t, "%H:%M").ok())
        .unwrap_or(NaiveTime::MIN);
    let (lng, lat) = coords(row)?;
    let killed = number(row, "number_of_persons_killed").unwrap_or(0.0);
    let injured = number(row, "number_of_persons_injured").unwrap_or(0.0);
    Ok(IngestRow {
        id: clip(id),
        lng,
        lat,
        kind: Some(severity(killed, injured).to_string()),
        route: Some(clip(
            text(row, "contributing_factor_vehicle_1").unwrap_or("Unspecified"),
        )),
        ts: Some(nyc_local_to_epoch_s(date.date().and_time(time)) as f64),
        attr1: Some(injured),
        attr2: Some(killed),
        ..IngestRow::default()
    })
}

/// Parses a Socrata floating timestamp (`2026-10-01T00:02:28.000`, no zone) or a plain date.
pub fn parse_floating(s: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .ok()
                .map(|d| d.and_time(NaiveTime::MIN))
        })
}

/// NYC local time (Socrata timestamps are floating) → UTC epoch seconds, by US Eastern
/// rules: DST from the second Sunday of March 02:00 to the first Sunday of November 02:00.
pub fn nyc_local_to_epoch_s(local: NaiveDateTime) -> i64 {
    let y = local.year();
    let sunday = |month: u32, n: u8| {
        NaiveDate::from_weekday_of_month_opt(y, month, Weekday::Sun, n)
            .expect("every month has a first and second Sunday")
            .and_time(NaiveTime::from_hms_opt(2, 0, 0).unwrap())
    };
    let dst = local >= sunday(3, 2) && local < sunday(11, 1);
    let offset_h = if dst { 4 } else { 5 };
    (local + chrono::Duration::hours(offset_h))
        .and_utc()
        .timestamp()
}

/// Keyset cursor: the last `(date, id)` written.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub date: String,
    pub id: String,
}

/// Escapes a SoQL string literal.
fn soql_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Query parameters for one page: rows with `start <= date < end` after `cursor`, ordered
/// by `(date, id)`.
pub fn page_query(
    spec: &Spec,
    start: &str,
    end: &str,
    cursor: Option<&Cursor>,
    limit: usize,
) -> Vec<(&'static str, String)> {
    let (d, id) = (spec.date_col, spec.id_col);
    let mut wh = format!("{d} >= {} AND {d} < {}", soql_str(start), soql_str(end));
    if let Some(c) = cursor {
        let cd = soql_str(&c.date);
        wh.push_str(&format!(
            " AND ({d} > {cd} OR ({d} = {cd} AND {id} > {}))",
            soql_str(&c.id)
        ));
    }
    vec![
        ("$select", spec.select.join(",")),
        ("$where", wh),
        ("$order", format!("{d},{id}")),
        ("$limit", limit.to_string()),
    ]
}

/// One mapped page.
#[derive(Debug, Default)]
pub struct Page {
    pub records: Vec<IngestRow>,
    /// Cursor after the last row of the page (None if no row had a date and id).
    pub cursor: Option<Cursor>,
    /// Rows in the page, including skipped ones.
    pub rows: usize,
    pub missing_coords: usize,
    pub out_of_bounds: usize,
    pub malformed: usize,
}

/// Parses one page body (a JSON array of row objects) and maps every row. A body that is
/// not a JSON array is an error; bad rows are counted and skipped.
pub fn parse_page(spec: &Spec, body: &[u8]) -> Result<Page, serde_json::Error> {
    let rows: Vec<Value> = serde_json::from_slice(body)?;
    let mut page = Page {
        rows: rows.len(),
        records: Vec::with_capacity(rows.len()),
        ..Page::default()
    };
    for row in &rows {
        let Some(obj) = row.as_object() else {
            page.malformed += 1;
            continue;
        };
        // The cursor follows every keyed row, skipped or not, so none is fetched twice.
        if let (Some(date), Some(id)) = (text(obj, spec.date_col), text(obj, spec.id_col)) {
            page.cursor = Some(Cursor {
                date: date.to_string(),
                id: id.to_string(),
            });
        }
        match (spec.map)(obj) {
            Ok(r) => page.records.push(r),
            Err(Skip::MissingCoords) => page.missing_coords += 1,
            Err(Skip::OutOfBounds) => page.out_of_bounds += 1,
            Err(Skip::Malformed(_)) => page.malformed += 1,
        }
    }
    Ok(page)
}

/// Delay before retry `attempt` (0-based): `base`, 2×, 4× … capped at 60 s.
pub fn backoff(base: Duration, attempt: u32) -> Duration {
    (base * (1u32 << attempt.min(16))).min(Duration::from_secs(60))
}

/// What a resumable run stores between pages.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Checkpoint {
    dataset: String,
    start: String,
    cursor: Cursor,
}

fn read_checkpoint(path: &Path, dataset: &str, start: &str) -> Option<Cursor> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<Checkpoint>(&text) {
        Ok(c) if c.dataset == dataset && c.start == start => Some(c.cursor),
        Ok(_) => None,
        Err(e) => {
            tracing::warn!("{}: ignoring unreadable checkpoint: {e}", path.display());
            None
        }
    }
}

fn write_checkpoint(path: &Path, c: &Checkpoint) -> anyhow::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(c)?)?;
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

/// Everything a page fetch needs; cloned into the prefetch task.
#[derive(Clone)]
struct Fetcher {
    http: reqwest::Client,
    url: String,
    token: Option<String>,
    backoff: Duration,
    spec: &'static Spec,
}

impl Fetcher {
    /// Fetches and parses one page, retrying transient failures with backoff.
    async fn page(self, query: Vec<(&'static str, String)>) -> anyhow::Result<Page> {
        for attempt in 0..MAX_ATTEMPTS {
            let mut req = self
                .http
                .get(&self.url)
                .query(&query)
                .timeout(Duration::from_secs(300));
            if let Some(t) = &self.token {
                req = req.header("X-App-Token", t);
            }
            let failure = match req.send().await {
                Ok(r) if r.status().is_success() => match r.bytes().await {
                    Ok(body) => match parse_page(self.spec, &body) {
                        Ok(page) => return Ok(page),
                        Err(e) => format!("bad page body: {e}"),
                    },
                    Err(e) => format!("reading body: {e}"),
                },
                Ok(r) if r.status().as_u16() == 429 || r.status().is_server_error() => {
                    format!("HTTP {}", r.status())
                }
                Ok(r) => {
                    let status = r.status();
                    let body = r.text().await.unwrap_or_default();
                    bail!(
                        "{}: HTTP {status}: {}",
                        self.url,
                        body.chars().take(300).collect::<String>()
                    );
                }
                Err(e) => e.without_url().to_string(),
            };
            if attempt + 1 == MAX_ATTEMPTS {
                bail!("{}: {failure} (gave up after {MAX_ATTEMPTS} attempts)", self.url);
            }
            let wait = backoff(self.backoff, attempt);
            tracing::warn!("{}: {failure}; retrying in {wait:?}", self.url);
            tokio::time::sleep(wait).await;
        }
        unreachable!()
    }
}

/// The `[start, end)` window as `YYYY-MM-DD`: options, else the last 12 months.
fn window(ctx: &LoadContext, today: NaiveDate) -> anyhow::Result<(String, String)> {
    let day = |key: &str, default: NaiveDate| -> anyhow::Result<NaiveDate> {
        match ctx.opt(key) {
            None => Ok(default),
            Some(v) => NaiveDate::parse_from_str(v, "%Y-%m-%d")
                .with_context(|| format!("--opt {key}={v}: expected YYYY-MM-DD")),
        }
    };
    let start = day("start", today.checked_sub_months(Months::new(12)).unwrap())?;
    let end = day("end", today.succ_opt().unwrap())?;
    if start >= end {
        bail!("empty window: start {start} is not before end {end}");
    }
    Ok((start.to_string(), end.to_string()))
}

async fn load(spec: &'static Spec, ctx: &mut LoadContext) -> anyhow::Result<()> {
    let name = spec.dataset.name;
    let (start, end) = window(ctx, Utc::now().date_naive())?;
    let page_size = ctx.opt_or("page", DEFAULT_PAGE)?.clamp(1, DEFAULT_PAGE);
    let base = ctx.opt("base_url").unwrap_or(DEFAULT_BASE_URL);
    let checkpoint: Option<PathBuf> = match ctx.opt("checkpoint") {
        Some("none") => None,
        Some(p) => Some(p.into()),
        None => Some(PathBuf::from(".s2db-load").join(format!("{name}.json"))),
    };
    let fetch = Fetcher {
        http: ctx.http.clone(),
        url: format!(
            "{}/resource/{}.json",
            base.trim_end_matches('/'),
            spec.resource
        ),
        token: ctx.env(APP_TOKEN_ENV),
        backoff: Duration::from_millis(ctx.opt_or("backoff_ms", 1000)?),
        spec,
    };

    let mut cursor = match (&checkpoint, ctx.opt_or("restart", 0u8)?) {
        (Some(path), 0) => read_checkpoint(path, name, &start),
        _ => None,
    };
    match &cursor {
        Some(c) => tracing::info!("{name}: resuming {start}..{end} after {} / {}", c.date, c.id),
        None => tracing::info!("{name}: loading {start}..{end}"),
    }
    if fetch.token.is_none() {
        tracing::info!("{name}: {APP_TOKEN_ENV} not set; using anonymous Socrata rate limits");
    }

    let started = Instant::now();
    let (mut rows, mut written, mut no_coords, mut outside, mut malformed) = (0, 0, 0, 0, 0);
    let mut next = Some(tokio::spawn(fetch.clone().page(page_query(
        spec,
        &start,
        &end,
        cursor.as_ref(),
        page_size,
    ))));
    while let Some(task) = next.take() {
        let page = task.await??;
        let more = page.rows >= page_size;
        if more {
            // A full page with no keyed rows, or one that doesn't move the cursor, would loop.
            match &page.cursor {
                Some(c) if Some(c) != cursor.as_ref() => {
                    // Fetch the next page while this one is written.
                    let q = page_query(spec, &start, &end, Some(c), page_size);
                    next = Some(tokio::spawn(fetch.clone().page(q)));
                }
                _ => bail!("{name}: page of {} rows did not advance the cursor", page.rows),
            }
        }
        rows += page.rows;
        no_coords += page.missing_coords;
        outside += page.out_of_bounds;
        malformed += page.malformed;
        for r in page.records {
            if ctx.done() {
                break;
            }
            ctx.push(r).await?;
            written += 1;
        }
        if ctx.done() {
            // Stopped mid-page by --limit: keep the previous checkpoint.
            if let Some(t) = next.take() {
                t.abort();
            }
            break;
        }
        ctx.flush().await?;
        if let (Some(path), Some(c)) = (&checkpoint, &page.cursor) {
            write_checkpoint(
                path,
                &Checkpoint {
                    dataset: name.into(),
                    start: start.clone(),
                    cursor: c.clone(),
                },
            )?;
        }
        cursor = page.cursor;
        let secs = started.elapsed().as_secs_f64().max(1e-3);
        tracing::info!(
            "{name}: {rows} rows fetched, {written} written ({:.0} rows/s); skipped {no_coords} \
             without coordinates, {outside} outside NYC, {malformed} malformed; at {}",
            rows as f64 / secs,
            cursor.as_ref().map_or("", |c| c.date.as_str()),
        );
    }
    tracing::info!(
        "{name}: window {start}..{end} done: {rows} rows fetched, {written} written, \
         {no_coords} without coordinates, {outside} outside NYC, {malformed} malformed, in {:.1?}",
        started.elapsed()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const P311: &[u8] = include_bytes!("../../tests/fixtures/nyc_open_data/nyc311_page.json");
    const PCOL: &[u8] =
        include_bytes!("../../tests/fixtures/nyc_open_data/collisions_page.json");

    fn epoch(s: &str) -> f64 {
        parse_floating(s).unwrap().and_utc().timestamp() as f64
    }

    #[test]
    fn parses_311_fixture() {
        let page = parse_page(&NYC311, P311).unwrap();
        assert_eq!(page.rows, 14);
        assert_eq!(page.missing_coords, 2);
        assert_eq!(page.malformed + page.out_of_bounds, 0);
        assert_eq!(page.records.len(), 12);
        let r = page
            .records
            .iter()
            .find(|r| r.id == "70593835")
            .unwrap();
        assert_eq!(r.kind.as_deref(), Some("Noise - Commercial"));
        assert_eq!(r.route.as_deref(), Some("Loud Talking"));
        // 2026-10-01T00:02:28 EDT (UTC-4).
        assert_eq!(r.ts, Some(epoch("2026-10-01T04:02:28")));
        assert!((r.lat - 40.802218972733094).abs() < 1e-12);
        assert!((r.lng + 73.96442550781637).abs() < 1e-12);
        assert_eq!(page.cursor.as_ref().unwrap().id, "70592855");
    }

    #[test]
    fn parses_collisions_fixture() {
        let page = parse_page(&COLLISIONS, PCOL).unwrap();
        assert_eq!(page.rows, 15);
        assert_eq!(page.missing_coords, 2, "one 0/0 and one null");
        assert_eq!(page.records.len(), 13);
        let by_id = |id: &str| page.records.iter().find(|r| r.id == id).unwrap();
        let fatal = by_id("3c12b551867aa16731d0060e8c00cbb4");
        assert_eq!(fatal.kind.as_deref(), Some("fatal"));
        assert_eq!(fatal.route.as_deref(), Some("Unsafe Speed"));
        assert_eq!((fatal.attr1, fatal.attr2), (Some(2.0), Some(2.0)));
        // 2026-01-02 09:57 EST = 14:57Z.
        assert_eq!(fatal.ts, Some(epoch("2026-01-02T14:57:00")));
        let injury = by_id("10996c97b1e67df2e1aed57ff9256b48");
        assert_eq!(injury.kind.as_deref(), Some("injury"));
        let no_factor = by_id("57fa5c86de35e6b54d4e341d02d46392");
        assert_eq!(no_factor.route.as_deref(), Some("Unspecified"));
        assert!(page
            .records
            .iter()
            .any(|r| r.kind.as_deref() == Some("property-only")));
    }

    #[test]
    fn malformed_rows_are_skipped_not_fatal() {
        let body = br#"[
            {"unique_key":"1","created_date":"2026-01-01T00:00:00.000","complaint_type":"Noise","latitude":"40.7","longitude":"-73.9"},
            {"unique_key":"2","created_date":"not a date","latitude":"40.7","longitude":"-73.9"},
            {"created_date":"2026-01-01T00:00:00.000","latitude":"40.7","longitude":"-73.9"},
            {"unique_key":"4","created_date":"2026-01-01T00:00:00.000","latitude":"abc","longitude":"-73.9"},
            {"unique_key":"5","created_date":"2026-01-01T00:00:00.000","latitude":"34.05","longitude":"-118.24"},
            {"unique_key":"6","created_date":"2026-01-01T00:00:00.000","latitude":40.71,"longitude":-74.0},
            {"unique_key":7,"created_date":"2026-01-01T00:00:00.000","latitude":"40.7","longitude":"-73.9"},
            "garbage",
            null
        ]"#;
        let page = parse_page(&NYC311, body).unwrap();
        assert_eq!(page.rows, 9);
        let ids: Vec<_> = page.records.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["1", "6"]);
        assert_eq!(page.records[0].kind.as_deref(), Some("Noise"));
        assert_eq!(page.records[0].route.as_deref(), Some(""));
        assert_eq!(page.records[1].kind.as_deref(), Some("Unknown"));
        assert_eq!(page.missing_coords, 1);
        assert_eq!(page.out_of_bounds, 1);
        assert_eq!(page.malformed, 5);
        assert_eq!(page.cursor.unwrap().id, "6");
    }

    #[test]
    fn long_strings_are_clipped_on_a_char_boundary() {
        let long = "é".repeat(100); // 200 bytes
        let body = serde_json::to_vec(&serde_json::json!([{
            "unique_key": "1", "created_date": "2026-01-01T00:00:00.000",
            "complaint_type": long, "latitude": "40.7", "longitude": "-73.9"
        }]))
        .unwrap();
        let page = parse_page(&NYC311, &body).unwrap();
        assert_eq!(page.records[0].kind.as_ref().unwrap().len(), 128);
    }

    #[test]
    fn non_array_body_is_an_error() {
        let err = include_bytes!("../../tests/fixtures/nyc_open_data/error_400.json");
        assert!(parse_page(&NYC311, err).is_err());
        assert!(parse_page(&NYC311, b"<html>").is_err());
        assert!(parse_page(&NYC311, b"[{\"unique_key\":").is_err());
    }

    #[test]
    fn eastern_time_conversion() {
        let t = |s| nyc_local_to_epoch_s(parse_floating(s).unwrap()) as f64;
        assert_eq!(t("2026-01-15T12:00:00.000"), epoch("2026-01-15T17:00:00"));
        assert_eq!(t("2026-07-04T12:00:00.000"), epoch("2026-07-04T16:00:00"));
        // 2026 DST runs from Mar 8 to Nov 1.
        assert_eq!(t("2026-03-08T01:59:00"), epoch("2026-03-08T06:59:00"));
        assert_eq!(t("2026-03-08T03:00:00"), epoch("2026-03-08T07:00:00"));
        assert_eq!(t("2026-11-01T02:00:00"), epoch("2026-11-01T07:00:00"));
        assert_eq!(t("2026-10-31"), epoch("2026-10-31T04:00:00"));
    }

    #[test]
    fn page_query_uses_keyset_cursor() {
        let get = |q: &[(&str, String)], k| q.iter().find(|(n, _)| *n == k).unwrap().1.clone();
        let q = page_query(&COLLISIONS, "2025-11-17", "2026-11-18", None, 1000);
        assert_eq!(
            get(&q, "$where"),
            "crash_date >= '2025-11-17' AND crash_date < '2026-11-18'"
        );
        assert_eq!(get(&q, "$order"), "crash_date,collision_id");
        assert!(get(&q, "$select").starts_with("collision_id,crash_date"));
        let c = Cursor {
            date: "2026-01-02T00:00:00.000".into(),
            id: "o'brien".into(),
        };
        let q = page_query(&NYC311, "a", "b", Some(&c), 5);
        assert!(get(&q, "$where").ends_with(
            "AND (created_date > '2026-01-02T00:00:00.000' OR \
             (created_date = '2026-01-02T00:00:00.000' AND unique_key > 'o''brien'))"
        ));
        assert_eq!(get(&q, "$limit"), "5");
    }

    #[test]
    fn backoff_grows_and_caps() {
        let s = Duration::from_secs(1);
        assert_eq!(backoff(s, 0), s);
        assert_eq!(backoff(s, 3), Duration::from_secs(8));
        assert_eq!(backoff(s, 20), Duration::from_secs(60));
    }

    #[test]
    fn checkpoint_round_trip_matches_dataset_and_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/nyc311.json");
        let cursor = Cursor {
            date: "2026-01-01T00:00:00.000".into(),
            id: "42".into(),
        };
        let c = Checkpoint {
            dataset: "nyc311".into(),
            start: "2025-11-17".into(),
            cursor: cursor.clone(),
        };
        write_checkpoint(&path, &c).unwrap();
        assert_eq!(read_checkpoint(&path, "nyc311", "2025-11-17"), Some(cursor));
        assert_eq!(read_checkpoint(&path, "nyc311", "2025-11-18"), None);
        assert_eq!(read_checkpoint(&path, "collisions", "2025-11-17"), None);
        std::fs::write(&path, "{").unwrap();
        assert_eq!(read_checkpoint(&path, "nyc311", "2025-11-17"), None);
    }
}
