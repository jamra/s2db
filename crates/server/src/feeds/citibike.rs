//! Citi Bike stations (and dockless e-bikes, when the feed has any) from the
//! public GBFS 2.3 feed. No key needed.
//!
//! - Discovery: `gbfs.json` (override with env `S2DB_CITIBIKE_GBFS`) names the
//!   `station_information`, `station_status` and `free_bike_status` URLs.
//! - `station_status` (and `free_bike_status`) are polled every feed `ttl`
//!   (60 s today) unless `--feed-interval citibike=N` is given;
//!   `station_information` (names, positions) is refetched hourly, or sooner
//!   when a status names a station we have not seen.
//! - Errors back off exponentially (up to 10 min); a malformed station is
//!   skipped, a malformed document fails that poll only.
//! - Stations or bikes that leave the feed are deleted; the 24 h TTL is a
//!   backstop for when the feeder is not running.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use serde::Deserialize;
use serde_json::Value;

use super::{BoxFuture, DatasetSpec, FeedContext, Feeder};
use crate::ingest::{self, DeleteRequest, IngestRow};

pub const DISCOVERY_URL: &str = "https://gbfs.citibikenyc.com/gbfs/2.3/gbfs.json";
pub const DATASET: &str = "citibike";
pub const TTL_S: u32 = 86_400;

pub const KIND_HAS_BIKES: &str = "station_has_bikes";
pub const KIND_EMPTY: &str = "station_empty";
pub const KIND_FULL: &str = "station_full";
pub const KIND_OFFLINE: &str = "station_offline";
pub const KIND_EBIKE: &str = "ebike";
/// Kinds where a bike can be picked up: `{"kinds": RENTABLE}` on `/api/knn`
/// is "nearest bike".
pub const RENTABLE: [&str; 3] = [KIND_HAS_BIKES, KIND_FULL, KIND_EBIKE];

const DEFAULT_INTERVAL: Duration = Duration::from_secs(60);
const INFO_EVERY: Duration = Duration::from_secs(3600);
/// Earliest refetch of station_information for an unknown station id.
const INFO_MIN_GAP: Duration = Duration::from_secs(300);
const MAX_BACKOFF: Duration = Duration::from_secs(600);
/// `last_reported` older than this (relative to the snapshot) is replaced by
/// the snapshot time, so stations that report rarely but are still in the
/// feed are never swept by the TTL.
const MAX_REPORT_AGE_S: u64 = 12 * 3600;
/// Citi Bike opened in 2013; earlier timestamps are placeholders (the feed
/// sends `86400` for uninstalled stations).
const MIN_PLAUSIBLE_TS: u64 = 1_356_998_400;

// ---------------------------------------------------------------- parsing

#[derive(Debug, Deserialize)]
struct Envelope {
    last_updated: Option<u64>,
    ttl: Option<u64>,
    data: Value,
}

/// URLs from `gbfs.json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Discovery {
    pub station_information: String,
    pub station_status: String,
    pub free_bike_status: Option<String>,
}

pub fn parse_discovery(body: &[u8]) -> anyhow::Result<Discovery> {
    let env: Envelope = serde_json::from_slice(body).context("gbfs.json")?;
    let langs = env
        .data
        .as_object()
        .context("gbfs.json: data is not an object")?;
    let lang = langs
        .get("en")
        .or_else(|| langs.values().next())
        .context("gbfs.json: no languages")?;
    #[derive(Deserialize)]
    struct Feed {
        name: String,
        url: String,
    }
    #[derive(Deserialize)]
    struct Lang {
        feeds: Vec<Feed>,
    }
    let lang: Lang = serde_json::from_value(lang.clone()).context("gbfs.json: feeds")?;
    let url = |n: &str| {
        lang.feeds
            .iter()
            .find(|f| f.name == n)
            .map(|f| f.url.clone())
    };
    Ok(Discovery {
        station_information: url("station_information")
            .context("gbfs.json: no station_information")?,
        station_status: url("station_status").context("gbfs.json: no station_status")?,
        free_bike_status: url("free_bike_status"),
    })
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct StationInfo {
    pub station_id: String,
    pub name: String,
    pub lon: f64,
    pub lat: f64,
    #[serde(default)]
    pub capacity: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct StationStatus {
    pub station_id: String,
    pub num_bikes_available: u32,
    #[serde(default)]
    pub num_docks_available: Option<u32>,
    #[serde(default = "yes")]
    pub is_installed: Flag,
    #[serde(default = "yes")]
    pub is_renting: Flag,
    #[serde(default = "yes")]
    pub is_returning: Flag,
    pub last_reported: u64,
    #[serde(default)]
    pub num_ebikes_available: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct FreeBike {
    pub bike_id: String,
    pub lat: f64,
    pub lon: f64,
    #[serde(default)]
    pub is_reserved: Flag,
    #[serde(default)]
    pub is_disabled: Flag,
    #[serde(default)]
    pub station_id: Option<String>,
    #[serde(default)]
    pub last_reported: Option<u64>,
}

/// GBFS booleans: `true`/`false` in 2.x, `0`/`1` in older feeds (Citi Bike sends numbers).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "Value")]
pub struct Flag(pub bool);

impl From<Value> for Flag {
    fn from(v: Value) -> Self {
        Flag(match v {
            Value::Bool(b) => b,
            Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
            _ => false,
        })
    }
}

fn yes() -> Flag {
    Flag(true)
}

/// A parsed feed document: records plus snapshot metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct Doc<T> {
    pub last_updated: Option<u64>,
    pub ttl: Option<u64>,
    pub items: Vec<T>,
    /// Records that did not parse (skipped).
    pub skipped: usize,
}

/// Parses `data.<key>` as a list of `T`, skipping records that do not parse.
fn parse_list<T: for<'de> Deserialize<'de>>(body: &[u8], key: &str) -> anyhow::Result<Doc<T>> {
    let env: Envelope = serde_json::from_slice(body)?;
    let list = env
        .data
        .get(key)
        .and_then(Value::as_array)
        .with_context(|| format!("data.{key} is not an array"))?;
    let mut items = Vec::with_capacity(list.len());
    let mut skipped = 0;
    for v in list {
        match T::deserialize(v) {
            Ok(t) => items.push(t),
            Err(_) => skipped += 1,
        }
    }
    Ok(Doc {
        last_updated: env.last_updated,
        ttl: env.ttl,
        items,
        skipped,
    })
}

pub fn parse_station_information(body: &[u8]) -> anyhow::Result<Doc<StationInfo>> {
    parse_list(body, "stations").context("station_information")
}

pub fn parse_station_status(body: &[u8]) -> anyhow::Result<Doc<StationStatus>> {
    parse_list(body, "stations").context("station_status")
}

pub fn parse_free_bike_status(body: &[u8]) -> anyhow::Result<Doc<FreeBike>> {
    parse_list(body, "bikes").context("free_bike_status")
}

// ---------------------------------------------------------------- mapping

pub fn kind(s: &StationStatus) -> &'static str {
    let docks = s.num_docks_available.unwrap_or(0);
    if !s.is_installed.0 || !s.is_renting.0 {
        KIND_OFFLINE
    } else if s.num_bikes_available == 0 {
        KIND_EMPTY
    } else if docks == 0 || !s.is_returning.0 {
        KIND_FULL
    } else {
        KIND_HAS_BIKES
    }
}

/// `last_reported`, unless it is a placeholder, in the future or more than
/// [`MAX_REPORT_AGE_S`] older than the snapshot; then the snapshot time.
pub fn observed_at(last_reported: Option<u64>, snapshot: u64) -> u64 {
    match last_reported {
        Some(t)
            if t >= MIN_PLAUSIBLE_TS && t <= snapshot + 300 && t + MAX_REPORT_AGE_S >= snapshot =>
        {
            t
        }
        _ => snapshot,
    }
}

/// Joins status with information. Stations without information are left out
/// and their ids returned (so the caller can refetch information).
pub fn station_rows(
    info: &HashMap<String, StationInfo>,
    status: &[StationStatus],
    snapshot: u64,
) -> (Vec<IngestRow>, Vec<String>) {
    let mut rows = Vec::with_capacity(status.len());
    let mut unknown = Vec::new();
    for s in status {
        let Some(i) = info.get(&s.station_id) else {
            unknown.push(s.station_id.clone());
            continue;
        };
        rows.push(IngestRow {
            id: s.station_id.clone(),
            lng: i.lon,
            lat: i.lat,
            kind: Some(kind(s).into()),
            route: Some(i.name.clone()),
            ts: Some(observed_at(Some(s.last_reported), snapshot) as f64),
            attr1: Some(s.num_bikes_available as f64),
            attr2: Some(s.num_docks_available.unwrap_or(0) as f64),
            ..IngestRow::default()
        });
    }
    (rows, unknown)
}

/// Dockless bikes that can be rented (not reserved, not disabled, not docked).
/// Ids are `bike:<bike_id>` so they never collide with station ids.
pub fn bike_rows(bikes: &[FreeBike], snapshot: u64) -> Vec<IngestRow> {
    bikes
        .iter()
        .filter(|b| !b.is_reserved.0 && !b.is_disabled.0 && b.station_id.is_none())
        .map(|b| IngestRow {
            id: format!("bike:{}", b.bike_id),
            lng: b.lon,
            lat: b.lat,
            kind: Some(KIND_EBIKE.into()),
            route: Some("Dockless e-bike".into()),
            ts: Some(observed_at(b.last_reported, snapshot) as f64),
            attr1: Some(1.0),
            attr2: Some(0.0),
            ..IngestRow::default()
        })
        .collect()
}

// ---------------------------------------------------------------- feeder

pub struct Citibike {
    discovery_url: String,
    urls: Option<Discovery>,
    info: HashMap<String, StationInfo>,
    info_at: Option<Instant>,
    /// External ids written by the last successful poll.
    seen: HashSet<String>,
    /// The feed's `ttl` from the last status document.
    feed_ttl: Option<Duration>,
    failures: u32,
}

impl Default for Citibike {
    fn default() -> Self {
        let url = std::env::var("S2DB_CITIBIKE_GBFS")
            .ok()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| DISCOVERY_URL.to_string());
        Citibike::new(url)
    }
}

/// The result of one poll: rows to upsert and ids that left the feed.
#[derive(Debug, Default)]
pub struct Snapshot {
    pub rows: Vec<IngestRow>,
    pub gone: Vec<String>,
    /// The ids to remember once `rows` and `gone` are written.
    pub seen: HashSet<String>,
}

/// Ids in `prev` but not in `rows` (gone), and the ids to remember next. When
/// the dockless feed failed (`bikes_ok == false`) previous bikes are neither
/// gone nor forgotten.
pub fn diff_seen(
    prev: &HashSet<String>,
    rows: &[IngestRow],
    bikes_ok: bool,
) -> (Vec<String>, HashSet<String>) {
    let mut seen: HashSet<String> = rows.iter().map(|r| r.id.clone()).collect();
    let mut gone = Vec::new();
    for id in prev.iter().filter(|id| !seen.contains(*id)) {
        if bikes_ok || !id.starts_with("bike:") {
            gone.push(id.clone());
        }
    }
    if !bikes_ok {
        seen.extend(prev.iter().filter(|id| id.starts_with("bike:")).cloned());
    }
    gone.sort();
    (gone, seen)
}

impl Citibike {
    pub fn new(discovery_url: impl Into<String>) -> Self {
        Citibike {
            discovery_url: discovery_url.into(),
            urls: None,
            info: HashMap::new(),
            info_at: None,
            seen: HashSet::new(),
            feed_ttl: None,
            failures: 0,
        }
    }

    /// Delay before the next poll: the feed's ttl (unless `--feed-interval`
    /// overrides it), doubled per consecutive failure up to [`MAX_BACKOFF`].
    pub fn next_delay(&self, configured: Duration) -> Duration {
        let base = match self.feed_ttl {
            Some(t) if configured == DEFAULT_INTERVAL => {
                t.clamp(Duration::from_secs(10), MAX_BACKOFF)
            }
            _ => configured,
        };
        if self.failures == 0 {
            base
        } else {
            (base * 2u32.saturating_pow(self.failures.min(10))).min(MAX_BACKOFF.max(base))
        }
    }

    async fn get(ctx: &FeedContext, url: &str) -> anyhow::Result<Vec<u8>> {
        let resp = ctx.http.get(url).send().await?.error_for_status()?;
        Ok(resp.bytes().await?.to_vec())
    }

    async fn refresh_info(&mut self, ctx: &FeedContext) -> anyhow::Result<()> {
        // Re-discover alongside station information; keep old URLs on failure.
        match Self::get(ctx, &self.discovery_url)
            .await
            .and_then(|b| parse_discovery(&b))
        {
            Ok(d) => self.urls = Some(d),
            Err(e) if self.urls.is_some() => {
                tracing::warn!("feed citibike: discovery failed, keeping old URLs: {e:#}")
            }
            Err(e) => return Err(e.context("discovery")),
        }
        let url = self.urls.as_ref().unwrap().station_information.clone();
        let doc = parse_station_information(&Self::get(ctx, &url).await?)?;
        if doc.items.is_empty() {
            anyhow::bail!("station_information has no stations");
        }
        if doc.skipped > 0 {
            tracing::warn!(
                "feed citibike: skipped {} malformed stations in station_information",
                doc.skipped
            );
        }
        self.info = doc
            .items
            .into_iter()
            .map(|s| (s.station_id.clone(), s))
            .collect();
        self.info_at = Some(Instant::now());
        Ok(())
    }

    /// One fetch: all current stations (and dockless bikes) as rows, plus
    /// the ids that were in the previous poll but are gone now.
    pub async fn fetch(&mut self, ctx: &FeedContext) -> anyhow::Result<Snapshot> {
        if self.info_at.is_none_or(|t| t.elapsed() >= INFO_EVERY) {
            self.refresh_info(ctx).await?;
        }
        let urls = self.urls.clone().context("no feed URLs")?;
        let status = parse_station_status(&Self::get(ctx, &urls.station_status).await?)?;
        self.feed_ttl = status.ttl.filter(|&t| t > 0).map(Duration::from_secs);
        let snapshot = status
            .last_updated
            .unwrap_or_else(|| ingest::now_s() as u64);
        let (mut rows, unknown) = station_rows(&self.info, &status.items, snapshot);
        if !unknown.is_empty() && self.info_at.is_none_or(|t| t.elapsed() >= INFO_MIN_GAP) {
            tracing::info!(
                "feed citibike: {} unknown stations, refetching information",
                unknown.len()
            );
            self.refresh_info(ctx).await?;
            rows = station_rows(&self.info, &status.items, snapshot).0;
        }
        if status.skipped > 0 {
            tracing::warn!(
                "feed citibike: skipped {} malformed stations in station_status",
                status.skipped
            );
        }

        // Dockless bikes are optional: a failure here does not fail the poll,
        // and the previous bikes are kept rather than deleted.
        let mut bikes_ok = true;
        if let Some(url) = &urls.free_bike_status {
            match Self::get(ctx, url)
                .await
                .and_then(|b| parse_free_bike_status(&b))
            {
                Ok(doc) => rows.extend(bike_rows(&doc.items, doc.last_updated.unwrap_or(snapshot))),
                Err(e) => {
                    bikes_ok = false;
                    tracing::warn!("feed citibike: free_bike_status: {e:#}");
                }
            }
        }
        if rows.is_empty() {
            // An empty status is an upstream glitch, not "every station closed".
            anyhow::bail!("station_status produced no rows");
        }

        let (gone, seen) = diff_seen(&self.seen, &rows, bikes_ok);
        Ok(Snapshot { rows, gone, seen })
    }

    async fn delete(ctx: &FeedContext, ids: Vec<String>) -> anyhow::Result<u64> {
        let engine = ctx.engine().clone();
        let req = DeleteRequest {
            dataset: ctx.dataset().to_string(),
            ids: Some(ids),
            ..DeleteRequest::default()
        };
        Ok(tokio::task::spawn_blocking(move || ingest::delete(&engine, &req)).await??)
    }
}

impl Feeder for Citibike {
    fn name(&self) -> &'static str {
        DATASET
    }

    fn dataset(&self) -> DatasetSpec {
        DatasetSpec {
            name: DATASET,
            label: "Citi Bike stations",
            ttl_s: Some(TTL_S),
            attrs: ["bikes available", "docks available"],
        }
    }

    fn default_interval(&self) -> Duration {
        DEFAULT_INTERVAL
    }

    fn poll<'a>(
        &'a mut self,
        ctx: &'a FeedContext,
    ) -> BoxFuture<'a, anyhow::Result<Vec<IngestRow>>> {
        Box::pin(async move {
            let snap = self.fetch(ctx).await?;
            self.seen = snap.seen;
            Ok(snap.rows)
        })
    }

    fn run<'a>(&'a mut self, ctx: &'a FeedContext) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            loop {
                let fetched = tokio::select! {
                    r = self.fetch(ctx) => r,
                    _ = ctx.shutdown() => return Ok(()),
                };
                match fetched {
                    Ok(snap) => {
                        self.failures = 0;
                        let r = ctx.ingest(snap.rows).await?;
                        let deleted = if snap.gone.is_empty() {
                            0
                        } else {
                            Self::delete(ctx, snap.gone).await?
                        };
                        // Only now: if a write fails, the next poll (after a
                        // restart) still sees the departed ids as gone.
                        self.seen = snap.seen;
                        tracing::debug!(
                            "feed citibike: {} rows ({} new, {} rejected, {} deleted)",
                            r.upserted,
                            r.inserted,
                            r.rejected,
                            deleted
                        );
                    }
                    Err(e) => {
                        self.failures += 1;
                        tracing::warn!(
                            "feed citibike: poll failed ({} in a row), retrying in {:?}: {e:#}",
                            self.failures,
                            self.next_delay(ctx.interval())
                        );
                    }
                }
                if !ctx.sleep(self.next_delay(ctx.interval())).await {
                    return Ok(());
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/citibike");

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!("{FIX}/{name}")).unwrap()
    }

    #[test]
    fn discovery_fixture() {
        let d = parse_discovery(&fixture("gbfs.json")).unwrap();
        assert!(d
            .station_information
            .ends_with("/en/station_information.json"));
        assert!(d.station_status.ends_with("/en/station_status.json"));
        assert!(d
            .free_bike_status
            .unwrap()
            .ends_with("/en/free_bike_status.json"));
    }

    #[test]
    fn status_fixture_maps_every_station_and_kind() {
        let info = parse_station_information(&fixture("station_information.json")).unwrap();
        let status = parse_station_status(&fixture("station_status.json")).unwrap();
        assert_eq!((info.items.len(), info.skipped), (40, 0));
        assert_eq!((status.items.len(), status.skipped), (40, 0));
        assert_eq!(status.ttl, Some(60));
        let snapshot = status.last_updated.unwrap();
        let map: HashMap<_, _> = info
            .items
            .into_iter()
            .map(|s| (s.station_id.clone(), s))
            .collect();
        let (rows, unknown) = station_rows(&map, &status.items, snapshot);
        assert!(unknown.is_empty());
        assert_eq!(rows.len(), 40);
        let count = |k: &str| rows.iter().filter(|r| r.kind.as_deref() == Some(k)).count();
        for k in [KIND_OFFLINE, KIND_EMPTY, KIND_FULL, KIND_HAS_BIKES] {
            assert!(count(k) > 0, "fixture has no {k}");
        }
        for r in &rows {
            assert!(
                (-74.3..-73.6).contains(&r.lng) && (40.4..41.0).contains(&r.lat),
                "{r:?}"
            );
            assert!(!r.route.as_deref().unwrap().is_empty());
            let ts = r.ts.unwrap() as u64;
            assert!(ts >= MIN_PLAUSIBLE_TS && ts <= snapshot + 300, "{r:?}");
        }
        // The first fixture station: Broadway & W 41 St, uninstalled, last_reported 86400.
        let first = rows
            .iter()
            .find(|r| r.route.as_deref() == Some("Broadway & W 41 St"))
            .unwrap();
        assert_eq!(first.kind.as_deref(), Some(KIND_OFFLINE));
        assert_eq!(
            first.ts,
            Some(snapshot as f64),
            "placeholder timestamp replaced"
        );
        // Stations with bikes carry their counts.
        let s = status
            .items
            .iter()
            .find(|s| kind(s) == KIND_HAS_BIKES)
            .unwrap();
        let r = rows.iter().find(|r| r.id == s.station_id).unwrap();
        assert_eq!(r.attr1, Some(s.num_bikes_available as f64));
        assert_eq!(r.attr2, Some(s.num_docks_available.unwrap() as f64));
        assert_eq!(r.ts, Some(s.last_reported as f64));
    }

    #[test]
    fn free_bike_fixture_is_empty_today() {
        let d = parse_free_bike_status(&fixture("free_bike_status.json")).unwrap();
        assert!(d.items.is_empty());
        assert!(bike_rows(&d.items, 0).is_empty());
    }

    #[test]
    fn dockless_bikes_filtered_and_prefixed() {
        // GBFS 2.3 shape (the live feed currently publishes none).
        let body = br#"{"last_updated":1794890456,"ttl":60,"version":"2.3","data":{"bikes":[
            {"bike_id":"a","lat":40.7,"lon":-73.9,"is_reserved":false,"is_disabled":false,"vehicle_type_id":"2","last_reported":1794890400},
            {"bike_id":"b","lat":40.7,"lon":-73.9,"is_reserved":true,"is_disabled":false},
            {"bike_id":"c","lat":40.7,"lon":-73.9,"is_reserved":0,"is_disabled":1},
            {"bike_id":"d","lat":40.7,"lon":-73.9,"is_reserved":0,"is_disabled":0,"station_id":"x"},
            {"bike_id":"e","lat":"bad","lon":-73.9}
        ]}}"#;
        let d = parse_free_bike_status(body).unwrap();
        assert_eq!((d.items.len(), d.skipped), (4, 1));
        let rows = bike_rows(&d.items, 1794890456);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "bike:a");
        assert_eq!(rows[0].kind.as_deref(), Some(KIND_EBIKE));
        assert_eq!(rows[0].ts, Some(1794890400.0));
    }

    #[test]
    fn kinds() {
        let s = |bikes, docks, inst, rent, ret| StationStatus {
            station_id: "1".into(),
            num_bikes_available: bikes,
            num_docks_available: Some(docks),
            is_installed: Flag(inst),
            is_renting: Flag(rent),
            is_returning: Flag(ret),
            last_reported: 0,
            num_ebikes_available: None,
        };
        assert_eq!(kind(&s(5, 5, true, true, true)), KIND_HAS_BIKES);
        assert_eq!(kind(&s(0, 5, true, true, true)), KIND_EMPTY);
        assert_eq!(kind(&s(5, 0, true, true, true)), KIND_FULL);
        assert_eq!(kind(&s(5, 5, true, true, false)), KIND_FULL);
        assert_eq!(kind(&s(5, 5, true, false, true)), KIND_OFFLINE);
        assert_eq!(kind(&s(5, 5, false, true, true)), KIND_OFFLINE);
    }

    #[test]
    fn observed_at_rules() {
        let snap = 1_794_890_459;
        assert_eq!(observed_at(Some(snap - 50), snap), snap - 50);
        assert_eq!(observed_at(Some(86_400), snap), snap);
        assert_eq!(observed_at(Some(snap - 13 * 3600), snap), snap);
        assert_eq!(observed_at(Some(snap + 3600), snap), snap);
        assert_eq!(observed_at(None, snap), snap);
    }

    #[test]
    fn malformed_payloads() {
        assert!(parse_station_status(b"").is_err());
        assert!(parse_station_status(b"<html>502 Bad Gateway</html>").is_err());
        assert!(parse_station_status(br#"{"data":{}}"#).is_err());
        assert!(parse_station_status(br#"{"data":{"stations":{}}}"#).is_err());
        assert!(parse_discovery(br#"{"data":{"en":{"feeds":[]}}}"#).is_err());
        // Partial: bad records are skipped, good ones kept.
        let d = parse_station_status(
            br#"{"data":{"stations":[
                {"station_id":"1","num_bikes_available":3,"num_docks_available":2,"is_installed":1,"is_renting":1,"is_returning":1,"last_reported":1794890400},
                {"station_id":"2","num_bikes_available":-1,"last_reported":1},
                {"station_id":"3"},
                null
            ]}}"#,
        )
        .unwrap();
        assert_eq!((d.items.len(), d.skipped), (1, 3));
        assert_eq!((d.ttl, d.last_updated), (None, None));
        // Status for a station without information is reported, not mapped.
        let (rows, unknown) = station_rows(&HashMap::new(), &d.items, 1794890459);
        assert!(rows.is_empty());
        assert_eq!(unknown, vec!["1".to_string()]);
    }

    #[test]
    fn departed_ids_are_gone_unless_their_feed_failed() {
        let row = |id: &str| IngestRow {
            id: id.into(),
            ..IngestRow::default()
        };
        let prev: HashSet<String> = ["1", "2", "bike:a", "bike:b"].map(String::from).into();
        let rows = [row("1"), row("3"), row("bike:a")];
        let (gone, seen) = diff_seen(&prev, &rows, true);
        assert_eq!(gone, ["2", "bike:b"]);
        assert_eq!(seen, ["1", "3", "bike:a"].map(String::from).into());
        // free_bike_status failed: stations still diff, bikes are kept.
        let (gone, seen) = diff_seen(&prev, &rows[..2], false);
        assert_eq!(gone, ["2"]);
        assert_eq!(
            seen,
            ["1", "3", "bike:a", "bike:b"].map(String::from).into()
        );
    }

    #[test]
    fn delay_follows_ttl_and_backs_off() {
        let mut c = Citibike::new("http://x");
        assert_eq!(c.next_delay(DEFAULT_INTERVAL), DEFAULT_INTERVAL);
        c.feed_ttl = Some(Duration::from_secs(30));
        assert_eq!(c.next_delay(DEFAULT_INTERVAL), Duration::from_secs(30));
        assert_eq!(
            c.next_delay(Duration::from_secs(5)),
            Duration::from_secs(5),
            "override wins"
        );
        c.failures = 1;
        assert_eq!(c.next_delay(DEFAULT_INTERVAL), Duration::from_secs(60));
        c.failures = 30;
        assert_eq!(c.next_delay(DEFAULT_INTERVAL), MAX_BACKOFF);
    }
}
