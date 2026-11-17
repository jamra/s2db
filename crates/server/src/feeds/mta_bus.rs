//! MTA Bus Time: live positions of every NYC bus, from the GTFS-Realtime
//! VehiclePositions feed (<https://bustime.mta.info/wiki/Developers/GTFSRt>).
//!
//! Needs `MTA_BUSTIME_API_KEY` (free, from <https://register.developer.obanyc.com/>).
//! The key travels in the request URL, so the URL is never logged and errors
//! are stripped of it before they are formatted.

use std::collections::HashMap;
use std::time::Duration;

use gtfs_realtime::FeedMessage;
use prost::Message;

pub const DATASET: &str = "mta_bus";
pub const KIND: &str = "bus";
pub const KEY_ENV: &str = "MTA_BUSTIME_API_KEY";
pub const FEED_URL: &str = "https://gtfsrt.prod.obanyc.com/vehiclePositions";
pub const POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Buses that stop reporting disappear after this long.
pub const TTL_S: u32 = 180;
/// Two buses on the same route and direction closer than this are bunched.
pub const BUNCHING_M: f64 = 200.0;

const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// One bus, decoded from a feed entity.
#[derive(Clone, Debug, PartialEq)]
pub struct BusPosition {
    pub vehicle_id: String,
    /// GTFS route id (e.g. `M15`, `Bx12+`); empty when the bus has no trip.
    pub route: String,
    pub direction: Option<u32>,
    pub lng: f64,
    pub lat: f64,
    /// Degrees clockwise from north, in [0, 360).
    pub heading: f32,
    /// Metres per second; 0 when the feed omits it (MTA usually does).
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
/// whose report is older than [`TTL_S`] at `now`, are dropped; other entity
/// types (trip updates, alerts) are ignored.
pub fn decode(
    bytes: &[u8],
    now: u32,
) -> Result<(Vec<BusPosition>, DecodeStats), prost::DecodeError> {
    let feed = FeedMessage::decode(bytes)?;
    let header_ts = feed.header.timestamp.map(clamp_ts);
    let mut stats = DecodeStats::default();
    let mut out = Vec::with_capacity(feed.entity.len());
    for e in feed.entity {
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
        if now.saturating_sub(updated_at) > TTL_S {
            stats.stale += 1;
            continue;
        }
        let vehicle_id = v
            .vehicle
            .and_then(|d| d.id)
            .filter(|id| !id.is_empty())
            .unwrap_or(e.id);
        if vehicle_id.is_empty() {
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

/// The request URL. Contains the key: never log it.
fn feed_url(key: &str) -> String {
    format!("{FEED_URL}?key={key}")
}

/// Fetches one feed snapshot. Errors never contain the URL (and so the key).
pub async fn fetch(client: &reqwest::Client, key: &str) -> Result<bytes::Bytes, String> {
    fetch_url(client, &feed_url(key)).await
}

async fn fetch_url(client: &reqwest::Client, url: &str) -> Result<bytes::Bytes, String> {
    let scrub = |e: reqwest::Error| e.without_url().to_string();
    let resp = client.get(url).send().await.map_err(scrub)?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    resp.bytes().await.map_err(scrub)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/mta_bus/vehicle_positions.pb");
    /// Ten seconds after the fixture's header timestamp.
    const NOW: u32 = 1_794_927_610;

    fn by_id<'a>(buses: &'a [BusPosition], id: &str) -> &'a BusPosition {
        buses.iter().find(|b| b.vehicle_id == id).unwrap()
    }

    #[test]
    fn decodes_fixture() {
        let (buses, stats) = decode(FIXTURE, NOW).unwrap();
        assert_eq!(
            stats,
            DecodeStats {
                entities: 11,
                kept: 8,
                no_position: 1,
                bad_position: 1,
                stale: 1,
            }
        );
        let m15 = by_id(&buses, "MTA NYCT_7582");
        assert_eq!(m15.route, "M15");
        assert_eq!(m15.direction, Some(0));
        assert!((m15.lat - 40.7505).abs() < 1e-5 && (m15.lng + 73.9701).abs() < 1e-5);
        assert_eq!(m15.heading, 29.0);
        assert_eq!(m15.speed, 0.0);
        assert_eq!(m15.updated_at, 1_794_927_590);

        // Speed when present; negative bearing normalised.
        let qm2 = by_id(&buses, "MTABC_3876");
        assert_eq!((qm2.speed, qm2.heading), (11.5, 270.0));
        // No trip: kept with no route.
        let layover = by_id(&buses, "MTA NYCT_1201");
        assert_eq!((layover.route.as_str(), layover.direction), ("", None));
        // No vehicle timestamp: header time.
        assert_eq!(by_id(&buses, "MTA NYCT_6110").updated_at, 1_794_927_600);
        for skipped in ["MTA NYCT_9001", "MTA NYCT_9002", "MTA NYCT_9003", "alert-1"] {
            assert!(buses.iter().all(|b| b.vehicle_id != skipped), "{skipped}");
        }
    }

    #[test]
    fn falls_back_to_entity_id_and_now() {
        use gtfs_realtime::{FeedEntity, FeedHeader, Position, VehiclePosition};
        let feed = FeedMessage {
            header: FeedHeader {
                gtfs_realtime_version: "2.0".into(),
                ..Default::default()
            },
            entity: vec![FeedEntity {
                id: "entity-7".into(),
                vehicle: Some(VehiclePosition {
                    position: Some(Position {
                        latitude: 40.7,
                        longitude: -74.0,
                        bearing: Some(f32::NAN),
                        speed: Some(-3.0),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }],
        };
        let (buses, _) = decode(&feed.encode_to_vec(), NOW).unwrap();
        assert_eq!(buses.len(), 1);
        let b = &buses[0];
        assert_eq!(b.vehicle_id, "entity-7");
        assert_eq!((b.updated_at, b.heading, b.speed), (NOW, 0.0, 0.0));
    }

    #[test]
    fn rejects_malformed_payloads() {
        // An HTML error page, and a feed cut off mid-message.
        assert!(decode(b"<html>Forbidden</html>", NOW).is_err());
        assert!(decode(&FIXTURE[..FIXTURE.len() / 2], NOW).is_err());
        // Empty body: a valid (if useless) message with no entities.
        let (buses, stats) = decode(b"", NOW).unwrap();
        assert!(buses.is_empty());
        assert_eq!(stats, DecodeStats::default());
    }

    #[test]
    fn flags_bunching_on_fixture() {
        let (buses, _) = decode(FIXTURE, NOW).unwrap();
        let bunches = bunching(&buses, BUNCHING_M);
        assert_eq!(bunches.len(), 1, "{bunches:?}");
        let b = &bunches[0];
        assert_eq!((b.route.as_str(), b.direction), ("M15", 0));
        assert_eq!(
            (b.a.as_str(), b.b.as_str()),
            ("MTA NYCT_7582", "MTA NYCT_7590")
        );
        assert!((100.0..130.0).contains(&b.distance_m), "{}", b.distance_m);
        // The southbound M15 is ~150 m away but in the other direction, and the
        // B46 pair is ~550 m apart; a wider threshold catches the B46 pair only.
        let wide = bunching(&buses, 600.0);
        assert_eq!(wide.len(), 2);
        assert_eq!(wide[0].route, "B46");
    }

    #[test]
    fn haversine_matches_known_distance() {
        // One degree of latitude.
        let d = haversine_m(-74.0, 40.0, -74.0, 41.0);
        assert!((d - 111_195.0).abs() < 1.0, "{d}");
    }

    #[tokio::test]
    async fn url_holds_key_but_errors_do_not() {
        assert_eq!(
            feed_url("k"),
            "https://gtfsrt.prod.obanyc.com/vehiclePositions?key=k"
        );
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
        let msg = fetch_url(
            &client,
            &format!("http://{addr}/vehiclePositions?key=SECRET123"),
        )
        .await
        .unwrap_err();
        assert_eq!(msg, "HTTP 403 Forbidden");

        // Connection refused: reqwest errors normally quote the URL.
        let msg = fetch_url(&client, "http://127.0.0.1:9/vehiclePositions?key=SECRET123")
            .await
            .unwrap_err();
        assert!(!msg.contains("SECRET123"), "{msg}");
    }
}
