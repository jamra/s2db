//! MTA Bus Time: live positions of every NYC bus, from the GTFS-Realtime
//! VehiclePositions feed (<https://bustime.mta.info/wiki/Developers/GTFSRt>).
//!
//! Needs `MTA_BUSTIME_API_KEY` (free, from <https://register.developer.obanyc.com/>).
//! The key travels as the documented `key` query parameter, so request URLs
//! are never logged and errors are stripped of them before they are
//! formatted (and redacted again by the supervisor).
//!
//! The feed is decoded with hand-written `prost` messages covering the few
//! GTFS-RT fields used here (unknown fields, such as MTA's extensions, are
//! skipped), so building needs no `protoc`.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use prost::Message;

use super::{BoxFuture, DatasetSpec, FeedContext, Feeder};
use crate::ingest::IngestRow;

pub const DATASET: &str = "mta_bus";
pub const KEY_ENV: &str = "MTA_BUSTIME_API_KEY";
pub const FEED_URL: &str = "https://gtfsrt.prod.obanyc.com/vehiclePositions";
/// Bus Time asks clients not to poll more often than every 30 s, which is
/// also about how often buses report.
pub const POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Buses that stop reporting disappear after this long.
pub const TTL_S: u32 = 180;
/// Two buses on the same route and direction closer than this are bunched.
pub const BUNCHING_M: f64 = 200.0;
/// Longest wait between retries after failed polls.
const MAX_BACKOFF: Duration = Duration::from_secs(600);

const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// The subset of `gtfs-realtime.proto` this feeder reads (same field tags).
pub mod gtfs_rt {
    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct FeedMessage {
        #[prost(message, required, tag = "1")]
        pub header: FeedHeader,
        #[prost(message, repeated, tag = "2")]
        pub entity: Vec<FeedEntity>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct FeedHeader {
        #[prost(string, required, tag = "1")]
        pub gtfs_realtime_version: String,
        #[prost(uint64, optional, tag = "3")]
        pub timestamp: Option<u64>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct FeedEntity {
        #[prost(string, required, tag = "1")]
        pub id: String,
        #[prost(bool, optional, tag = "2")]
        pub is_deleted: Option<bool>,
        #[prost(message, optional, tag = "4")]
        pub vehicle: Option<VehiclePosition>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct VehiclePosition {
        #[prost(message, optional, tag = "1")]
        pub trip: Option<TripDescriptor>,
        #[prost(message, optional, tag = "2")]
        pub position: Option<Position>,
        #[prost(uint64, optional, tag = "5")]
        pub timestamp: Option<u64>,
        #[prost(message, optional, tag = "8")]
        pub vehicle: Option<VehicleDescriptor>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct Position {
        #[prost(float, required, tag = "1")]
        pub latitude: f32,
        #[prost(float, required, tag = "2")]
        pub longitude: f32,
        #[prost(float, optional, tag = "3")]
        pub bearing: Option<f32>,
        #[prost(float, optional, tag = "5")]
        pub speed: Option<f32>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct TripDescriptor {
        #[prost(string, optional, tag = "1")]
        pub trip_id: Option<String>,
        #[prost(string, optional, tag = "5")]
        pub route_id: Option<String>,
        #[prost(uint32, optional, tag = "6")]
        pub direction_id: Option<u32>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct VehicleDescriptor {
        #[prost(string, optional, tag = "1")]
        pub id: Option<String>,
    }
}

/// One bus, decoded from a feed entity.
#[derive(Clone, Debug, PartialEq)]
pub struct BusPosition {
    pub vehicle_id: String,
    /// GTFS route id (e.g. `M15`, `M14D+`, `BXM7`); empty when the bus has no trip.
    pub route: String,
    pub direction: Option<u32>,
    pub lng: f64,
    pub lat: f64,
    /// Degrees clockwise from north, in [0, 360).
    pub heading: f32,
    /// Metres per second; 0 when the feed omits it (MTA does).
    pub speed: f32,
    /// Epoch seconds of the vehicle's report.
    pub updated_at: u32,
}

/// What a decode kept and dropped, for the poll log line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeStats {
    pub entities: usize,
    pub kept: usize,
    pub no_position: usize,
    pub bad_position: usize,
    pub stale: usize,
}

/// Decodes a VehiclePositions feed. Entities without a usable position, or
/// whose report is older than `max_age_s` at `now`, are dropped; other
/// entity types (trip updates, alerts) and deleted entities are ignored.
pub fn decode(
    bytes: &[u8],
    now: u32,
    max_age_s: u32,
) -> Result<(Vec<BusPosition>, DecodeStats), prost::DecodeError> {
    let feed = gtfs_rt::FeedMessage::decode(bytes)?;
    let header_ts = feed.header.timestamp.map(clamp_ts);
    let mut stats = DecodeStats::default();
    let mut out = Vec::with_capacity(feed.entity.len());
    for e in feed.entity {
        if e.is_deleted == Some(true) {
            continue;
        }
        let Some(v) = e.vehicle else { continue };
        stats.entities += 1;
        let Some(pos) = v.position else {
            stats.no_position += 1;
            continue;
        };
        let (lat, lng) = (pos.latitude as f64, pos.longitude as f64);
        let valid = lat.is_finite()
            && lng.is_finite()
            && (-90.0..=90.0).contains(&lat)
            && (-180.0..=180.0).contains(&lng)
            && !(lat == 0.0 && lng == 0.0);
        if !valid {
            stats.bad_position += 1;
            continue;
        }
        let updated_at = v.timestamp.map(clamp_ts).or(header_ts).unwrap_or(now);
        if now.saturating_sub(updated_at) > max_age_s {
            stats.stale += 1;
            continue;
        }
        let vehicle_id = v
            .vehicle
            .and_then(|d| d.id)
            .filter(|id| !id.is_empty())
            .unwrap_or(e.id);
        if vehicle_id.is_empty() || vehicle_id.len() > 128 {
            stats.bad_position += 1;
            continue;
        }
        let trip = v.trip.unwrap_or_default();
        out.push(BusPosition {
            vehicle_id,
            route: trip.route_id.unwrap_or_default(),
            direction: trip.direction_id,
            lng,
            lat,
            heading: pos
                .bearing
                .filter(|b| b.is_finite())
                .map(|b| b.rem_euclid(360.0))
                .unwrap_or(0.0),
            speed: pos
                .speed
                .filter(|s| s.is_finite() && *s >= 0.0)
                .unwrap_or(0.0),
            updated_at,
        });
    }
    stats.kept = out.len();
    Ok((out, stats))
}

fn clamp_ts(t: u64) -> u32 {
    t.min(u32::MAX as u64) as u32
}

/// Service type from the GTFS route id: `sbs` (Select Bus Service, ids
/// ending in `+`), `express` (`X…`, `BM…`, `BXM…`, `QM…`, `SIM…`),
/// `shuttle` (`T` + digits, subway replacement shuttles), `local`
/// otherwise, and `bus` when the bus has no route.
pub fn kind(route: &str) -> &'static str {
    let r = route.to_ascii_uppercase();
    let after = |p: &str| r.strip_prefix(p).and_then(|s| s.chars().next());
    let digit_after = |p: &str| after(p).is_some_and(|c| c.is_ascii_digit());
    if r.is_empty() {
        "bus"
    } else if r.ends_with('+') {
        "sbs"
    } else if ["X", "BM", "BXM", "QM", "SIM"]
        .iter()
        .any(|p| digit_after(p))
    {
        "express"
    } else if digit_after("T") && r[1..].chars().all(|c| c.is_ascii_digit()) {
        "shuttle"
    } else {
        "local"
    }
}

/// Two buses on the same route and direction within [`BUNCHING_M`].
#[derive(Clone, Debug, PartialEq)]
pub struct Bunch {
    pub route: String,
    pub direction: u32,
    pub a: String,
    pub b: String,
    pub distance_m: f64,
}

/// Bunched pairs among `buses`, sorted by route, direction and vehicle ids.
/// Buses without a route or direction are not compared.
pub fn bunching(buses: &[BusPosition], within_m: f64) -> Vec<Bunch> {
    let mut groups: HashMap<(&str, u32), Vec<&BusPosition>> = HashMap::new();
    for b in buses {
        if let (false, Some(d)) = (b.route.is_empty(), b.direction) {
            groups.entry((&b.route, d)).or_default().push(b);
        }
    }
    let mut out = Vec::new();
    for ((route, direction), mut group) in groups {
        group.sort_by(|x, y| x.vehicle_id.cmp(&y.vehicle_id));
        // A route has at most a few dozen buses per direction, so pairwise is fine.
        for (i, x) in group.iter().enumerate() {
            for y in &group[i + 1..] {
                let d = haversine_m(x.lng, x.lat, y.lng, y.lat);
                if d <= within_m {
                    out.push(Bunch {
                        route: route.to_string(),
                        direction,
                        a: x.vehicle_id.clone(),
                        b: y.vehicle_id.clone(),
                        distance_m: d,
                    });
                }
            }
        }
    }
    out.sort_by(|x, y| {
        (&x.route, x.direction, &x.a, &x.b).cmp(&(&y.route, y.direction, &y.a, &y.b))
    });
    out
}

fn haversine_m(lng1: f64, lat1: f64, lng2: f64, lat2: f64) -> f64 {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = p2 - p1;
    let dl = (lng2 - lng1).to_radians();
    let h = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_M * h.sqrt().min(1.0).asin()
}

/// Ingest rows for `buses`; `attr1` is 1 for buses in a bunched pair.
pub fn rows(buses: &[BusPosition], bunches: &[Bunch]) -> Vec<IngestRow> {
    let bunched: std::collections::HashSet<&str> = bunches
        .iter()
        .flat_map(|b| [b.a.as_str(), b.b.as_str()])
        .collect();
    buses
        .iter()
        .map(|b| IngestRow {
            id: b.vehicle_id.clone(),
            lng: b.lng,
            lat: b.lat,
            heading: Some(b.heading as f64),
            speed: Some(b.speed as f64),
            kind: Some(kind(&b.route).to_string()),
            route: Some(b.route.clone()),
            ts: Some(b.updated_at as f64),
            attr1: Some(if bunched.contains(b.vehicle_id.as_str()) {
                1.0
            } else {
                0.0
            }),
            attr2: None,
        })
        .collect()
}

/// Fetches one feed snapshot from `url` with the key as the `key` query
/// parameter. Errors never contain the URL (and so the key).
pub async fn fetch(client: &reqwest::Client, url: &str, key: &str) -> Result<bytes::Bytes, String> {
    let scrub = |e: reqwest::Error| e.without_url().to_string();
    let resp = client
        .get(url)
        .query(&[("key", key)])
        .send()
        .await
        .map_err(scrub)?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    resp.bytes().await.map_err(scrub)
}

fn now_s() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| clamp_ts(d.as_secs()))
        .unwrap_or(0)
}

/// Delay before the next poll after `failures` consecutive failed polls.
pub fn backoff(interval: Duration, failures: u32) -> Duration {
    if failures == 0 {
        return interval;
    }
    interval
        .saturating_mul(1u32 << failures.min(10))
        .min(MAX_BACKOFF.max(interval))
}

/// The `mta_bus` feeder.
#[derive(Debug)]
pub struct MtaBus {
    url: String,
    failures: u32,
}

impl Default for MtaBus {
    fn default() -> Self {
        MtaBus::with_url(FEED_URL)
    }
}

impl MtaBus {
    /// A feeder polling another endpoint (tests use a local mock server).
    pub fn with_url(url: impl Into<String>) -> Self {
        MtaBus {
            url: url.into(),
            failures: 0,
        }
    }

    /// One poll: fetch, decode, flag bunching, write. Returns `Ok(None)` if
    /// shutdown interrupted the fetch.
    async fn poll_once(&mut self, ctx: &FeedContext) -> anyhow::Result<Option<()>> {
        let started = Instant::now();
        let fetched = tokio::select! {
            r = fetch(&ctx.http, &self.url, ctx.secret(KEY_ENV)) => r,
            _ = ctx.shutdown() => return Ok(None),
        };
        let body = fetched.map_err(|e| anyhow::anyhow!("fetch: {e}"))?;
        let fetch_ms = started.elapsed().as_millis();
        let (buses, stats) = decode(&body, now_s(), TTL_S).context("decode feed")?;
        let bunches = bunching(&buses, BUNCHING_M);
        for b in &bunches {
            tracing::debug!(
                "feed {}: bunched {} dir {}: {} / {} {:.0} m apart",
                ctx.name(),
                b.route,
                b.direction,
                b.a,
                b.b,
                b.distance_m
            );
        }
        let r = ctx.ingest(rows(&buses, &bunches)).await?;
        tracing::info!(
            "feed {}: {} buses ({} bytes, fetch {fetch_ms} ms, total {} ms): {} rows written, \
             {} new, {} rejected; skipped {} without position, {} bad, {} stale; {} bunched pairs",
            ctx.name(),
            stats.kept,
            body.len(),
            started.elapsed().as_millis(),
            r.upserted,
            r.inserted,
            r.rejected,
            stats.no_position,
            stats.bad_position,
            stats.stale,
            bunches.len()
        );
        Ok(Some(()))
    }
}

impl Feeder for MtaBus {
    fn name(&self) -> &'static str {
        DATASET
    }

    fn dataset(&self) -> DatasetSpec {
        DatasetSpec {
            name: DATASET,
            label: "MTA buses",
            ttl_s: Some(TTL_S),
            attrs: ["bunched", ""],
        }
    }

    fn required_env(&self) -> &'static [&'static str] {
        &[KEY_ENV]
    }

    fn default_interval(&self) -> Duration {
        POLL_INTERVAL
    }

    /// Polls every interval; after failures, waits interval × 2ⁿ (capped at
    /// 10 minutes) so a down or rejecting upstream is not hammered.
    fn run<'a>(&'a mut self, ctx: &'a FeedContext) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            loop {
                match self.poll_once(ctx).await {
                    Ok(None) => return Ok(()),
                    Ok(Some(())) => self.failures = 0,
                    Err(e) => {
                        self.failures += 1;
                        tracing::warn!(
                            "feed {}: poll failed ({} in a row, next try in {:?}): {}",
                            ctx.name(),
                            self.failures,
                            backoff(ctx.interval(), self.failures),
                            ctx.redact(&format!("{e:#}"))
                        );
                    }
                }
                if !ctx.sleep(backoff(ctx.interval(), self.failures)).await {
                    return Ok(());
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::gtfs_rt::*;
    use super::*;

    /// A real capture: 22 of the 759 vehicles in one Bus Time response
    /// (header timestamp 1794892727, 2026-11-17 00:18 NYC), requested without
    /// a key and trimmed at the wire level; nothing else was changed.
    pub const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/mta_bus/vehicle_positions.pb");
    const HEADER_TS: u32 = 1_794_892_727;
    const NOW: u32 = HEADER_TS + 5;

    fn by_id<'a>(buses: &'a [BusPosition], id: &str) -> &'a BusPosition {
        buses.iter().find(|b| b.vehicle_id == id).unwrap()
    }

    fn entity(id: &str, vehicle: VehiclePosition) -> FeedEntity {
        FeedEntity {
            id: id.into(),
            is_deleted: None,
            vehicle: Some(vehicle),
        }
    }

    fn feed(ts: Option<u64>, entity: Vec<FeedEntity>) -> Vec<u8> {
        FeedMessage {
            header: FeedHeader {
                gtfs_realtime_version: "2.0".into(),
                timestamp: ts,
            },
            entity,
        }
        .encode_to_vec()
    }

    fn at(lat: f32, lng: f32) -> Option<Position> {
        Some(Position {
            latitude: lat,
            longitude: lng,
            ..Default::default()
        })
    }

    #[test]
    fn decodes_real_capture() {
        let (buses, stats) = decode(FIXTURE, NOW, TTL_S).unwrap();
        assert_eq!(
            stats,
            DecodeStats {
                entities: 22,
                kept: 22,
                ..Default::default()
            }
        );
        let mut ids: Vec<&str> = buses.iter().map(|b| b.vehicle_id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 22, "vehicle ids are unique");
        for b in &buses {
            assert!(b.vehicle_id.starts_with("MTA"), "{}", b.vehicle_id);
            assert!(!b.route.is_empty() && b.direction.is_some());
            assert!((40.4..41.0).contains(&b.lat) && (-74.3..-73.6).contains(&b.lng));
            assert!((0.0..360.0).contains(&b.heading));
            assert_eq!(b.speed, 0.0, "Bus Time sends no speed");
            assert!((HEADER_TS - 120..=HEADER_TS).contains(&b.updated_at));
        }
        let mut kinds: Vec<&str> = buses.iter().map(|b| kind(&b.route)).collect();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!(kinds, ["express", "local", "sbs", "shuttle"]);
        assert_eq!(buses.iter().filter(|b| b.route == "M15").count(), 9);
        // Everything is stale an hour later.
        let (late, stats) = decode(FIXTURE, NOW + 3600, TTL_S).unwrap();
        assert!(late.is_empty());
        assert_eq!(stats.stale, 22);
    }

    #[test]
    fn skips_bad_entities_and_falls_back() {
        let bytes = feed(
            Some(NOW as u64 - 10),
            vec![
                // No vehicle descriptor or timestamp: entity id, header time.
                entity(
                    "entity-7",
                    VehiclePosition {
                        position: Some(Position {
                            latitude: 40.7,
                            longitude: -74.0,
                            bearing: Some(-90.0),
                            speed: Some(11.5),
                        }),
                        ..Default::default()
                    },
                ),
                entity(
                    "nan-bearing",
                    VehiclePosition {
                        position: Some(Position {
                            latitude: 40.7,
                            longitude: -74.0,
                            bearing: Some(f32::NAN),
                            speed: Some(-3.0),
                        }),
                        timestamp: Some(NOW as u64),
                        ..Default::default()
                    },
                ),
                entity("no-position", VehiclePosition::default()),
                entity(
                    "null-island",
                    VehiclePosition {
                        position: at(0.0, 0.0),
                        ..Default::default()
                    },
                ),
                entity(
                    "off-earth",
                    VehiclePosition {
                        position: at(95.0, -74.0),
                        ..Default::default()
                    },
                ),
                entity(
                    "stale",
                    VehiclePosition {
                        position: at(40.7, -74.0),
                        timestamp: Some(NOW as u64 - TTL_S as u64 - 1),
                        ..Default::default()
                    },
                ),
                FeedEntity {
                    is_deleted: Some(true),
                    ..entity(
                        "deleted",
                        VehiclePosition {
                            position: at(40.7, -74.0),
                            ..Default::default()
                        },
                    )
                },
                FeedEntity {
                    id: "alert".into(),
                    is_deleted: None,
                    vehicle: None,
                },
            ],
        );
        let (buses, stats) = decode(&bytes, NOW, TTL_S).unwrap();
        assert_eq!(
            stats,
            DecodeStats {
                entities: 6,
                kept: 2,
                no_position: 1,
                bad_position: 2,
                stale: 1,
            }
        );
        let a = by_id(&buses, "entity-7");
        assert_eq!((a.updated_at, a.heading, a.speed), (NOW - 10, 270.0, 11.5));
        assert_eq!((a.route.as_str(), a.direction), ("", None));
        let b = by_id(&buses, "nan-bearing");
        assert_eq!((b.updated_at, b.heading, b.speed), (NOW, 0.0, 0.0));
        // No header or vehicle time: now.
        let (buses, _) = decode(
            &feed(
                None,
                vec![entity(
                    "x",
                    VehiclePosition {
                        position: at(40.7, -74.0),
                        ..Default::default()
                    },
                )],
            ),
            NOW,
            TTL_S,
        )
        .unwrap();
        assert_eq!(buses[0].updated_at, NOW);
    }

    #[test]
    fn rejects_malformed_payloads() {
        // An HTML error page, and a feed cut off mid-message.
        assert!(decode(b"<html>Forbidden</html>", NOW, TTL_S).is_err());
        assert!(decode(&FIXTURE[..FIXTURE.len() / 2], NOW, TTL_S).is_err());
        // Empty body: a valid (if useless) message with no entities.
        let (buses, stats) = decode(b"", NOW, TTL_S).unwrap();
        assert!(buses.is_empty());
        assert_eq!(stats, DecodeStats::default());
    }

    #[test]
    fn kinds_from_route_ids() {
        for (route, k) in [
            ("M15", "local"),
            ("BX12", "local"),
            ("Bx12", "local"),
            ("B46", "local"),
            ("Q06", "local"),
            ("BX18A", "local"),
            ("M14D+", "sbs"),
            ("BX12+", "sbs"),
            ("S79+", "sbs"),
            ("X27", "express"),
            ("BXM7", "express"),
            ("BxM7", "express"),
            ("BM1", "express"),
            ("QM15", "express"),
            ("SIM1C", "express"),
            ("T440", "shuttle"),
            ("", "bus"),
            ("X", "local"),
            ("TX1", "local"),
        ] {
            assert_eq!(kind(route), k, "{route}");
        }
    }

    fn bus(id: &str, route: &str, dir: Option<u32>, lng: f64, lat: f64) -> BusPosition {
        BusPosition {
            vehicle_id: id.into(),
            route: route.into(),
            direction: dir,
            lng,
            lat,
            heading: 0.0,
            speed: 0.0,
            updated_at: NOW,
        }
    }

    #[test]
    fn flags_bunching() {
        // 0.001° of latitude ≈ 111 m.
        let buses = [
            bus("a", "M15", Some(0), -73.97, 40.750),
            bus("b", "M15", Some(0), -73.97, 40.751),
            bus("c", "M15", Some(1), -73.97, 40.7505), // other direction
            bus("d", "B46", Some(0), -73.93, 40.680),
            bus("e", "B46", Some(0), -73.93, 40.685), // ~555 m
            bus("f", "", None, -73.97, 40.750),       // no trip
        ];
        let bunches = bunching(&buses, BUNCHING_M);
        assert_eq!(bunches.len(), 1, "{bunches:?}");
        let b = &bunches[0];
        assert_eq!((b.route.as_str(), b.direction), ("M15", 0));
        assert_eq!((b.a.as_str(), b.b.as_str()), ("a", "b"));
        assert!((100.0..120.0).contains(&b.distance_m), "{}", b.distance_m);
        let wide = bunching(&buses, 600.0);
        assert_eq!(wide.len(), 2);
        assert_eq!(wide[0].route, "B46");

        let rows = rows(&buses, &bunches);
        let flagged: Vec<&str> = rows
            .iter()
            .filter(|r| r.attr1 == Some(1.0))
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(flagged, ["a", "b"]);
        let f = rows.iter().find(|r| r.id == "f").unwrap();
        assert_eq!(
            (f.kind.as_deref(), f.route.as_deref()),
            (Some("bus"), Some(""))
        );
    }

    #[test]
    fn rows_carry_route_kind_heading_and_time() {
        let (buses, _) = decode(FIXTURE, NOW, TTL_S).unwrap();
        let rows = rows(&buses, &bunching(&buses, BUNCHING_M));
        assert_eq!(rows.len(), buses.len());
        for (r, b) in rows.iter().zip(&buses) {
            assert_eq!(r.id, b.vehicle_id);
            assert_eq!(r.route.as_deref(), Some(b.route.as_str()));
            assert_eq!(r.kind.as_deref(), Some(kind(&b.route)));
            assert_eq!(r.heading, Some(b.heading as f64));
            assert_eq!(r.ts, Some(b.updated_at as f64));
        }
    }

    #[test]
    fn haversine_matches_known_distance() {
        // One degree of latitude.
        let d = haversine_m(-74.0, 40.0, -74.0, 41.0);
        assert!((d - 111_195.0).abs() < 1.0, "{d}");
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let i = POLL_INTERVAL;
        assert_eq!(backoff(i, 0), i);
        assert_eq!(backoff(i, 1), i * 2);
        assert_eq!(backoff(i, 3), i * 8);
        assert_eq!(backoff(i, 50), MAX_BACKOFF);
        // An interval longer than the cap is never shortened.
        let long = Duration::from_secs(3600);
        assert_eq!(backoff(long, 2), long);
    }

    #[tokio::test]
    async fn errors_never_contain_the_key() {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        // An upstream that rejects the key, like Bus Time does.
        let app = axum::Router::new()
            .fallback(|| async { (axum::http::StatusCode::FORBIDDEN, "invalid key") });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let msg = fetch(
            &client,
            &format!("http://{addr}/vehiclePositions"),
            "SECRET123",
        )
        .await
        .unwrap_err();
        assert_eq!(msg, "HTTP 403 Forbidden");

        // Connection refused: reqwest errors normally quote the URL.
        let msg = fetch(&client, "http://127.0.0.1:9/vehiclePositions", "SECRET123")
            .await
            .unwrap_err();
        assert!(!msg.contains("SECRET123"), "{msg}");
    }
}
