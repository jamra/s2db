//! aisstream.io AIS vessels in NY Harbor (dataset `ais`).
//!
//! One websocket to `wss://stream.aisstream.io/v0/stream`. The subscription (which holds
//! the API key) must be sent within 3 s of connecting and is never logged. Position reports
//! become rows keyed by MMSI; static reports (ShipStaticData, StaticDataReport, and the
//! name/type in ExtendedClassBPositionReport) are cached per MMSI to fill `kind` (vessel
//! type bucket) and `route` (vessel name). Rows are coalesced per MMSI and flushed every
//! second. Dropped connections and upstream errors reconnect with exponential backoff.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use super::{BoxFuture, DatasetSpec, FeedContext, Feeder};
use crate::ingest::{now_s, IngestRow};

pub const DATASET: &str = "ais";
pub const KEY_ENV: &str = "AISSTREAM_API_KEY";
pub const URL: &str = "wss://stream.aisstream.io/v0/stream";
/// Vessels that stop reporting disappear after this long. Class A ships at anchor report
/// every 3 min, class B every 3 min when slow, so 15 min tolerates a few lost reports.
pub const TTL_S: u32 = 900;
/// NY Harbor and approaches: (south, west, north, east).
pub const BBOX: (f64, f64, f64, f64) = (40.45, -74.30, 40.95, -73.70);
const MESSAGE_TYPES: [&str; 5] = [
    "PositionReport",
    "StandardClassBPositionReport",
    "ExtendedClassBPositionReport",
    "ShipStaticData",
    "StaticDataReport",
];
const KNOTS_TO_MS: f32 = 1852.0 / 3600.0;
/// Static data is rebroadcast every 6 min; forget vessels not heard from for an hour.
const STATIC_KEEP_S: u32 = 3600;
/// How often the connection logs its counters and prunes the tracker.
const STATS_EVERY: Duration = Duration::from_secs(60);

/// The subscription frame. It holds the API key: serialised straight onto the socket,
/// never logged, and deliberately not `Debug`.
#[derive(Serialize)]
struct Subscription<'a> {
    #[serde(rename = "APIKey")]
    api_key: &'a str,
    /// `[[[lat, lng], [lat, lng]]]`: aisstream puts latitude first.
    #[serde(rename = "BoundingBoxes")]
    bounding_boxes: [[[f64; 2]; 2]; 1],
    #[serde(rename = "FilterMessageTypes")]
    message_types: &'a [&'a str],
}

fn subscription_json(key: &str) -> String {
    let (south, west, north, east) = BBOX;
    serde_json::to_string(&Subscription {
        api_key: key,
        bounding_boxes: [[[south, west], [north, east]]],
        message_types: &MESSAGE_TYPES,
    })
    .expect("subscription serialises")
}

/// One vessel position, ready for the ingest path.
#[derive(Debug, Clone, PartialEq)]
pub struct VesselRow {
    /// External id: the MMSI as a decimal string.
    pub id: String,
    pub lng: f64,
    pub lat: f64,
    /// Degrees clockwise from north: TrueHeading, else Cog, else 0.
    pub heading: f32,
    /// Metres/second (from Sog knots), 0 when not available.
    pub speed: f32,
    /// Vessel type bucket, `""` until static data is seen.
    pub kind: &'static str,
    /// Vessel name, `""` when unknown.
    pub route: String,
    /// Epoch seconds from `MetaData.time_utc`.
    pub ts: u32,
}

/// AIS ship-type code (ITU-R M.1371 table 53) to a coarse bucket. 0 means "not available".
pub fn kind_for_ship_type(code: u32) -> &'static str {
    match code {
        0 => "",
        31 | 32 | 52 => "tug",
        36 | 37 => "pleasure",
        60..=69 => "passenger",
        70..=79 => "cargo",
        80..=89 => "tanker",
        _ => "other",
    }
}

// ---- wire format (github.com/aisstream/ais-message-models) ----
// Every field is optional so one odd field drops a value, not the whole frame.

#[derive(Deserialize)]
struct Envelope {
    #[serde(rename = "MessageType")]
    message_type: Option<String>,
    #[serde(rename = "MetaData")]
    meta: Option<Meta>,
    #[serde(rename = "Message")]
    message: Option<serde_json::Map<String, serde_json::Value>>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Meta {
    #[serde(rename = "MMSI")]
    mmsi: Option<u32>,
    #[serde(rename = "ShipName")]
    ship_name: Option<String>,
    time_utc: Option<String>,
}

/// PositionReport (1/2/3), StandardClassBPositionReport (18), ExtendedClassBPositionReport (19).
#[derive(Deserialize)]
struct PositionMsg {
    #[serde(rename = "UserID")]
    user_id: Option<u32>,
    #[serde(rename = "Latitude")]
    lat: f64,
    #[serde(rename = "Longitude")]
    lng: f64,
    #[serde(rename = "Cog")]
    cog: Option<f64>,
    #[serde(rename = "Sog")]
    sog: Option<f64>,
    #[serde(rename = "TrueHeading")]
    true_heading: Option<u32>,
    /// Only in ExtendedClassBPositionReport.
    #[serde(rename = "Name")]
    name: Option<String>,
    /// Only in ExtendedClassBPositionReport.
    #[serde(rename = "Type")]
    ship_type: Option<u32>,
}

#[derive(Deserialize)]
struct ShipStaticMsg {
    #[serde(rename = "UserID")]
    user_id: Option<u32>,
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "Type")]
    ship_type: Option<u32>,
}

#[derive(Deserialize)]
struct StaticReportMsg {
    #[serde(rename = "UserID")]
    user_id: Option<u32>,
    #[serde(rename = "ReportA")]
    report_a: Option<StaticReportA>,
    #[serde(rename = "ReportB")]
    report_b: Option<StaticReportB>,
}

#[derive(Deserialize)]
struct StaticReportA {
    #[serde(rename = "Valid")]
    valid: Option<bool>,
    #[serde(rename = "Name")]
    name: Option<String>,
}

#[derive(Deserialize)]
struct StaticReportB {
    #[serde(rename = "Valid")]
    valid: Option<bool>,
    #[serde(rename = "ShipType")]
    ship_type: Option<u32>,
}

/// What one websocket frame means to the feeder.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Position(Position),
    Static(StaticInfo),
    /// `{"error": "..."}`: aisstream rejected the subscription and will close.
    Error(String),
    /// A valid frame of a type we don't use, or a report without a position fix.
    Ignored,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Position {
    pub mmsi: u32,
    pub lng: f64,
    pub lat: f64,
    pub heading: f32,
    pub speed: f32,
    /// Name from `MetaData.ShipName`, cleaned.
    pub name: Option<String>,
    /// `None` when `time_utc` is missing or unparseable (the caller uses receive time).
    pub ts: Option<u32>,
    /// Static data carried in the same frame (ExtendedClassBPositionReport).
    pub statics: Option<StaticInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StaticInfo {
    pub mmsi: u32,
    pub name: Option<String>,
    pub ship_type: Option<u32>,
}

/// Parses one websocket frame. Errors are malformed frames: count and skip them.
pub fn parse_frame(bytes: &[u8]) -> Result<Frame, String> {
    let env: Envelope = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if let Some(error) = env.error {
        return Ok(Frame::Error(error));
    }
    let message_type = env.message_type.ok_or("no MessageType")?;
    let mut message = env.message.ok_or("no Message")?;
    let meta = env.meta.unwrap_or(Meta {
        mmsi: None,
        ship_name: None,
        time_utc: None,
    });
    let mut body = || {
        message
            .remove(&message_type)
            .ok_or_else(|| format!("Message has no {message_type} body"))
    };
    match message_type.as_str() {
        "PositionReport" | "StandardClassBPositionReport" | "ExtendedClassBPositionReport" => {
            let msg: PositionMsg = serde_json::from_value(body()?).map_err(|e| e.to_string())?;
            let mmsi = meta.mmsi.or(msg.user_id).ok_or("no MMSI")?;
            if !position_available(msg.lat, msg.lng) {
                return Ok(Frame::Ignored);
            }
            let statics = (msg.name.is_some() || msg.ship_type.is_some()).then(|| StaticInfo {
                mmsi,
                name: msg.name.as_deref().and_then(clean_name),
                ship_type: msg.ship_type,
            });
            Ok(Frame::Position(Position {
                mmsi,
                lng: msg.lng,
                lat: msg.lat,
                heading: heading(msg.true_heading, msg.cog),
                speed: speed_ms(msg.sog),
                name: meta.ship_name.as_deref().and_then(clean_name),
                ts: meta.time_utc.as_deref().and_then(parse_time_utc),
                statics,
            }))
        }
        "ShipStaticData" => {
            let msg: ShipStaticMsg = serde_json::from_value(body()?).map_err(|e| e.to_string())?;
            let mmsi = meta.mmsi.or(msg.user_id).ok_or("no MMSI")?;
            Ok(Frame::Static(StaticInfo {
                mmsi,
                name: msg.name.as_deref().and_then(clean_name),
                ship_type: msg.ship_type,
            }))
        }
        "StaticDataReport" => {
            let msg: StaticReportMsg =
                serde_json::from_value(body()?).map_err(|e| e.to_string())?;
            let mmsi = meta.mmsi.or(msg.user_id).ok_or("no MMSI")?;
            // Message 24 comes in two parts: A carries the name, B the ship type.
            let name = msg
                .report_a
                .filter(|a| a.valid.unwrap_or(false))
                .and_then(|a| a.name.as_deref().and_then(clean_name));
            let ship_type = msg
                .report_b
                .filter(|b| b.valid.unwrap_or(false))
                .and_then(|b| b.ship_type);
            if name.is_none() && ship_type.is_none() {
                return Ok(Frame::Ignored);
            }
            Ok(Frame::Static(StaticInfo {
                mmsi,
                name,
                ship_type,
            }))
        }
        _ => Ok(Frame::Ignored),
    }
}

/// Latitude 91 / longitude 181 mean "not available".
fn position_available(lat: f64, lng: f64) -> bool {
    lat.is_finite() && lng.is_finite() && lat.abs() <= 90.0 && lng.abs() <= 180.0
}

/// TrueHeading (0–359, 511 = n/a), falling back to course over ground (0–359.9, 360 = n/a).
fn heading(true_heading: Option<u32>, cog: Option<f64>) -> f32 {
    match (true_heading, cog) {
        (Some(h), _) if h < 360 => h as f32,
        (_, Some(c)) if (0.0..360.0).contains(&c) => c as f32,
        _ => 0.0,
    }
}

/// Speed over ground in knots (102.3 = n/a, 102.2 means "102.2 or more") to m/s.
fn speed_ms(sog: Option<f64>) -> f32 {
    match sog {
        Some(s) if (0.0..102.25).contains(&s) => s as f32 * KNOTS_TO_MS,
        _ => 0.0,
    }
}

/// AIS text is 6-bit with `@` as padding; trim it and whitespace.
fn clean_name(raw: &str) -> Option<String> {
    let name = raw
        .trim_end_matches(|c: char| c == '@' || c.is_whitespace())
        .trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// `2026-11-16 14:02:11.523117981 +0000 UTC` → epoch seconds.
pub fn parse_time_utc(s: &str) -> Option<u32> {
    let mut parts = s.split_whitespace();
    let date = parts.next()?;
    let clock = parts.next()?;
    let offset = parts.next().unwrap_or("+0000");

    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, mo, da) = (d.next()??, d.next()??, d.next()??);
    let clock = clock.split('.').next()?;
    let mut c = clock.split(':').map(|p| p.parse::<i64>().ok());
    let (h, mi, se) = (c.next()??, c.next()??, c.next()??);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&da) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let offset_s = match offset.as_bytes() {
        [sign @ (b'+' | b'-'), ..] if offset.len() == 5 => {
            let oh: i64 = offset[1..3].parse().ok()?;
            let om: i64 = offset[3..5].parse().ok()?;
            let v = oh * 3600 + om * 60;
            if *sign == b'-' {
                -v
            } else {
                v
            }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, da) * 86_400 + h * 3600 + mi * 60 + se - offset_s;
    u32::try_from(secs).ok()
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[derive(Debug, Clone, Default)]
struct KnownStatic {
    name: Option<String>,
    ship_type: Option<u32>,
    seen: u32,
}

/// Per-MMSI state between frames: cached static data, the last row written, and the rows
/// waiting for the next flush (latest wins per MMSI).
#[derive(Debug, Default)]
pub struct Tracker {
    statics: HashMap<u32, KnownStatic>,
    last: HashMap<u32, VesselRow>,
    pending: HashMap<u32, VesselRow>,
}

impl Tracker {
    /// Applies a frame received at `now` (epoch seconds).
    pub fn apply(&mut self, frame: Frame, now: u32) {
        match frame {
            Frame::Position(p) => {
                if let Some(s) = &p.statics {
                    self.merge_static(s, now);
                }
                let known = self.statics.get(&p.mmsi);
                let route = known
                    .and_then(|s| s.name.clone())
                    .or(p.name)
                    .unwrap_or_default();
                let kind = known
                    .and_then(|s| s.ship_type)
                    .map(kind_for_ship_type)
                    .unwrap_or("");
                // Station clocks can run ahead; never store a time in the future.
                let ts = p.ts.unwrap_or(now).min(now);
                let row = VesselRow {
                    id: p.mmsi.to_string(),
                    lng: p.lng,
                    lat: p.lat,
                    heading: p.heading,
                    speed: p.speed,
                    kind,
                    route,
                    ts,
                };
                // Out-of-order delivery: keep the newer report.
                if self.last.get(&p.mmsi).is_some_and(|l| l.ts > row.ts) {
                    return;
                }
                self.last.insert(p.mmsi, row.clone());
                self.pending.insert(p.mmsi, row);
            }
            Frame::Static(s) => {
                self.merge_static(&s, now);
                // A vessel already on the map gets its new name/type without waiting
                // for its next position report.
                let Some(known) = self.statics.get(&s.mmsi) else {
                    return;
                };
                let Some(last) = self.last.get_mut(&s.mmsi) else {
                    return;
                };
                let kind = known.ship_type.map(kind_for_ship_type).unwrap_or(last.kind);
                let route = known.name.clone().unwrap_or_else(|| last.route.clone());
                if kind != last.kind || route != last.route {
                    last.kind = kind;
                    last.route = route;
                    self.pending.insert(s.mmsi, last.clone());
                }
            }
            Frame::Error(_) | Frame::Ignored => {}
        }
    }

    fn merge_static(&mut self, s: &StaticInfo, now: u32) {
        let e = self.statics.entry(s.mmsi).or_default();
        if s.name.is_some() {
            e.name = s.name.clone();
        }
        // Type 0 is "not available": don't let it erase a known type.
        if let Some(t) = s.ship_type.filter(|&t| t != 0) {
            e.ship_type = Some(t);
        }
        e.seen = now;
    }

    /// Rows to write since the last call.
    pub fn take_pending(&mut self) -> Vec<VesselRow> {
        let mut rows: Vec<_> = self.pending.drain().map(|(_, r)| r).collect();
        rows.sort_by(|a, b| a.id.cmp(&b.id));
        rows
    }

    /// Forgets vessels the TTL sweep will have removed, and stale static data.
    pub fn prune(&mut self, now: u32) {
        self.last.retain(|_, r| r.ts + TTL_S >= now);
        self.statics.retain(|_, s| s.seen + STATIC_KEEP_S >= now);
    }

    pub fn vessels(&self) -> usize {
        self.last.len()
    }
}

impl From<VesselRow> for IngestRow {
    fn from(r: VesselRow) -> Self {
        IngestRow {
            id: r.id,
            lng: r.lng,
            lat: r.lat,
            heading: Some(r.heading as f64),
            speed: Some(r.speed as f64),
            kind: Some(r.kind.to_string()),
            route: Some(r.route),
            ts: Some(r.ts as f64),
            attr1: None,
            attr2: None,
        }
    }
}

/// Connection and pacing settings. `Default` is the production setup; tests shrink it.
#[derive(Debug, Clone)]
pub struct Options {
    pub url: String,
    pub flush_every: Duration,
    pub connect_timeout: Duration,
    /// aisstream drops connections that haven't subscribed within 3 s.
    pub subscribe_timeout: Duration,
    /// Reconnect when nothing (not even a ping) arrives for this long.
    pub idle_timeout: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// A connection that stayed up this long resets the backoff.
    pub healthy_after: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            url: URL.to_string(),
            flush_every: Duration::from_secs(1),
            connect_timeout: Duration::from_secs(10),
            subscribe_timeout: Duration::from_secs(2),
            idle_timeout: Duration::from_secs(90),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(120),
            healthy_after: Duration::from_secs(60),
        }
    }
}

/// Counters for the periodic log line and for tests.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Counters {
    pub connects: u64,
    pub frames: u64,
    pub positions: u64,
    pub malformed: u64,
    pub upstream_errors: u64,
    pub rows_written: u64,
    pub write_errors: u64,
}

/// The aisstream.io feeder. It keeps its own reconnect loop (fast first retry, backoff
/// reset after a healthy connection) and only returns when shutdown is requested.
#[derive(Debug, Default)]
pub struct Ais {
    pub opts: Options,
    pub counters: Counters,
    tracker: Tracker,
}

impl Feeder for Ais {
    fn name(&self) -> &'static str {
        DATASET
    }

    fn dataset(&self) -> DatasetSpec {
        DatasetSpec {
            name: DATASET,
            label: "Ships (AIS)",
            ttl_s: Some(TTL_S),
            attrs: ["", ""],
        }
    }

    fn required_env(&self) -> &'static [&'static str] {
        &[KEY_ENV]
    }

    fn run<'a>(&'a mut self, ctx: &'a FeedContext) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            self.stream(ctx).await;
            Ok(())
        })
    }
}

/// Why a connection ended.
#[derive(Debug)]
enum End {
    Shutdown,
    Closed,
    Failed(String),
}

impl Ais {
    /// Connect, subscribe, read, flush, reconnect, until shutdown.
    async fn stream(&mut self, ctx: &FeedContext) {
        let mut backoff = self.opts.backoff_min;
        while !ctx.is_shutdown() {
            let started = tokio::time::Instant::now();
            let end = self.connection(ctx).await;
            // Whatever was buffered when the socket dropped is still good data.
            self.flush(ctx).await;
            match end {
                End::Shutdown => break,
                End::Closed => tracing::warn!("feed ais: connection closed by aisstream.io"),
                End::Failed(e) => tracing::warn!("feed ais: {}", ctx.redact(&e)),
            }
            if started.elapsed() >= self.opts.healthy_after {
                backoff = self.opts.backoff_min;
            }
            let wait = jitter(backoff);
            tracing::info!("feed ais: reconnecting in {:.1}s", wait.as_secs_f32());
            if !ctx.sleep(wait).await {
                break;
            }
            backoff = (backoff * 2).min(self.opts.backoff_max);
        }
    }

    async fn connection(&mut self, ctx: &FeedContext) -> End {
        let opts = self.opts.clone();
        let connect = tokio_tungstenite::connect_async_tls_with_config(
            opts.url.as_str(),
            None,
            false,
            Some(tls_connector()),
        );
        let mut ws = tokio::select! {
            _ = ctx.shutdown() => return End::Shutdown,
            r = tokio::time::timeout(opts.connect_timeout, connect) => match r {
                Err(_) => return End::Failed("connect timed out".into()),
                Ok(Err(e)) => return End::Failed(format!("connect failed: {e}")),
                Ok(Ok((ws, _))) => ws,
            },
        };
        self.counters.connects += 1;
        // Sent at once: aisstream closes sockets that haven't subscribed within 3 s.
        let sub = WsMessage::text(subscription_json(ctx.secret(KEY_ENV)));
        match tokio::time::timeout(opts.subscribe_timeout, ws.send(sub)).await {
            Err(_) => return End::Failed("sending subscription timed out".into()),
            Ok(Err(e)) => return End::Failed(format!("sending subscription failed: {e}")),
            Ok(Ok(())) => {}
        }
        tracing::info!(
            "feed ais: subscribed (lat {}..{}, lng {}..{})",
            BBOX.0,
            BBOX.2,
            BBOX.1,
            BBOX.3
        );

        let mut flush_tick = tokio::time::interval(opts.flush_every);
        flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_stats = tokio::time::Instant::now();
        loop {
            tokio::select! {
                _ = ctx.shutdown() => {
                    let _ = ws.close(None).await;
                    return End::Shutdown;
                }
                _ = flush_tick.tick() => {
                    self.flush(ctx).await;
                    if last_stats.elapsed() >= STATS_EVERY {
                        last_stats = tokio::time::Instant::now();
                        self.tracker.prune(now_s());
                        let c = &self.counters;
                        tracing::info!(
                            "feed ais: {} vessels, {} frames, {} positions, {} malformed, {} rows written, \
                             {} connects, {} upstream errors, {} write errors",
                            self.tracker.vessels(), c.frames, c.positions, c.malformed, c.rows_written,
                            c.connects, c.upstream_errors, c.write_errors
                        );
                    }
                }
                msg = tokio::time::timeout(opts.idle_timeout, ws.next()) => {
                    let bytes = match msg {
                        Err(_) => return End::Failed(format!("no data for {:?}", opts.idle_timeout)),
                        Ok(None) | Ok(Some(Ok(WsMessage::Close(_)))) => return End::Closed,
                        Ok(Some(Err(e))) => return End::Failed(format!("read failed: {e}")),
                        Ok(Some(Ok(WsMessage::Binary(b)))) => b,
                        Ok(Some(Ok(WsMessage::Text(t)))) => t.into(),
                        // Pings are answered by tungstenite.
                        Ok(Some(Ok(_))) => continue,
                    };
                    if let Some(end) = self.on_frame(&bytes) {
                        return end;
                    }
                }
            }
        }
    }

    /// Handles one data frame; `Some` ends the connection.
    fn on_frame(&mut self, bytes: &[u8]) -> Option<End> {
        self.counters.frames += 1;
        tracing::trace!("ais frame: {}", String::from_utf8_lossy(bytes));
        match parse_frame(bytes) {
            Ok(Frame::Error(e)) => {
                self.counters.upstream_errors += 1;
                return Some(End::Failed(format!("aisstream.io error: {e}")));
            }
            Ok(frame) => {
                if matches!(frame, Frame::Position(_)) {
                    self.counters.positions += 1;
                }
                self.tracker.apply(frame, now_s());
            }
            Err(e) => {
                self.counters.malformed += 1;
                if self.counters.malformed <= 5 {
                    tracing::warn!("feed ais: skipping malformed frame: {e}");
                }
            }
        }
        None
    }

    /// Writes the coalesced rows. A failed write is logged and dropped: each vessel's
    /// next report rewrites it.
    async fn flush(&mut self, ctx: &FeedContext) {
        let rows = self.tracker.take_pending();
        if rows.is_empty() {
            return;
        }
        let n = rows.len();
        match ctx
            .ingest(rows.into_iter().map(IngestRow::from).collect())
            .await
        {
            Ok(r) => {
                self.counters.rows_written += r.upserted;
                if let Some(e) = r.errors.first() {
                    tracing::debug!("feed ais: {} rows rejected, e.g. {}", r.rejected, e.error);
                }
            }
            Err(e) => {
                self.counters.write_errors += 1;
                tracing::warn!("feed ais: writing {n} rows failed: {e:#}");
            }
        }
    }
}

/// ±20 % so many restarted servers don't reconnect in lockstep.
fn jitter(d: Duration) -> Duration {
    d.mul_f64(rand::random_range(0.8..1.2))
}

/// rustls with the ring provider and the Mozilla roots, so no system OpenSSL is needed.
fn tls_connector() -> tokio_tungstenite::Connector {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("ring supports the default TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    tokio_tungstenite::Connector::Rustls(std::sync::Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = include_str!("../../tests/fixtures/ais/stream.jsonl");
    const MALFORMED: &str = include_str!("../../tests/fixtures/ais/malformed.jsonl");
    const ERROR: &str = include_str!("../../tests/fixtures/ais/error.json");
    const CAPTURE: &str = include_str!("../../tests/fixtures/ais/capture.jsonl");
    /// 2026-11-16 14:05:00 UTC, a few minutes after the fixture frames.
    const NOW: u32 = 1_794_837_900;

    fn replay(text: &str) -> (Tracker, usize) {
        let mut t = Tracker::default();
        let mut bad = 0;
        for line in text.lines() {
            match parse_frame(line.as_bytes()) {
                Ok(f) => t.apply(f, NOW),
                Err(_) => bad += 1,
            }
        }
        (t, bad)
    }

    fn row<'a>(rows: &'a [VesselRow], mmsi: &str) -> &'a VesselRow {
        rows.iter()
            .find(|r| r.id == mmsi)
            .unwrap_or_else(|| panic!("no row {mmsi}"))
    }

    #[test]
    fn time_utc_parses() {
        assert_eq!(parse_time_utc("1970-01-01 00:00:00 +0000 UTC"), Some(0));
        assert_eq!(parse_time_utc("1970-01-01 01:00:00 +0100 CET"), Some(0));
        assert_eq!(
            parse_time_utc("2026-11-16 14:02:11.523117981 +0000 UTC"),
            Some(1_794_837_731)
        );
        assert_eq!(
            parse_time_utc("2024-02-29 00:00:00 +0000 UTC"),
            Some(1_709_164_800)
        );
        for bad in [
            "",
            "garbage",
            "2026-13-01 00:00:00 +0000 UTC",
            "2026-11-16",
            "1960-01-01 00:00:00 +0000 UTC",
        ] {
            assert_eq!(parse_time_utc(bad), None, "{bad}");
        }
    }

    #[test]
    fn ship_type_buckets() {
        assert_eq!(kind_for_ship_type(0), "");
        assert_eq!(kind_for_ship_type(52), "tug");
        assert_eq!(kind_for_ship_type(31), "tug");
        assert_eq!(kind_for_ship_type(37), "pleasure");
        assert_eq!(kind_for_ship_type(36), "pleasure");
        assert_eq!(kind_for_ship_type(60), "passenger");
        assert_eq!(kind_for_ship_type(69), "passenger");
        assert_eq!(kind_for_ship_type(71), "cargo");
        assert_eq!(kind_for_ship_type(84), "tanker");
        assert_eq!(kind_for_ship_type(30), "other");
        assert_eq!(kind_for_ship_type(99), "other");
    }

    #[test]
    fn heading_and_speed_sentinels() {
        assert_eq!(heading(Some(21), Some(22.4)), 21.0);
        assert_eq!(heading(Some(511), Some(180.3)), 180.3);
        assert_eq!(heading(Some(511), Some(360.0)), 0.0);
        assert_eq!(heading(None, None), 0.0);
        assert!((speed_ms(Some(10.0)) - 5.144_444).abs() < 1e-4);
        assert_eq!(speed_ms(Some(102.3)), 0.0);
        assert_eq!(speed_ms(Some(-1.0)), 0.0);
        assert_eq!(speed_ms(None), 0.0);
    }

    #[test]
    fn fixture_stream_maps_to_rows() {
        let (mut t, bad) = replay(STREAM);
        assert_eq!(bad, 0);
        let rows = t.take_pending();
        let ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
        // The no-fix report (367999999) and the base station are not vessels on the map.
        assert_eq!(
            ids,
            [
                "338123456",
                "366952890",
                "367004670",
                "367555000",
                "368001234",
                "538006575",
                "636019825"
            ]
        );

        // Ferry: two reports coalesce to the later one; TrueHeading used; type 60.
        let ferry = row(&rows, "366952890");
        assert_eq!(ferry.kind, "passenger");
        assert_eq!(ferry.route, "SAMUEL I NEWHOUSE");
        assert_eq!((ferry.lat, ferry.lng), (40.673402, -74.038113));
        assert_eq!(ferry.heading, 22.0);
        assert!((ferry.speed - 15.4 * KNOTS_TO_MS).abs() < 1e-4);
        assert_eq!(
            ferry.ts,
            parse_time_utc("2026-11-16 14:02:21 +0000 UTC").unwrap()
        );

        // Tug: TrueHeading 511 falls back to Cog; static data after the position updates kind.
        let tug = row(&rows, "367004670");
        assert_eq!((tug.kind, tug.heading), ("tug", 180.3));

        // Tanker at its berth: Sog 0, Cog 360 n/a but TrueHeading valid.
        let tanker = row(&rows, "538006575");
        assert_eq!(
            (tanker.kind, tanker.heading, tanker.speed),
            ("tanker", 254.0, 0.0)
        );

        // Cargo: static data arrived before the first position.
        let cargo = row(&rows, "636019825");
        assert_eq!((cargo.kind, cargo.route.as_str()), ("cargo", "MSC ANNA"));

        // Class B: everything n/a in the position, name from 24A and type from 24B.
        let yacht = row(&rows, "338123456");
        assert_eq!(
            (yacht.kind, yacht.route.as_str()),
            ("pleasure", "SEA BREEZE")
        );
        assert_eq!((yacht.heading, yacht.speed), (0.0, 0.0));

        // Extended class B carries its own name and type.
        let sail = row(&rows, "368001234");
        assert_eq!(
            (sail.kind, sail.route.as_str(), sail.heading),
            ("pleasure", "WINDSONG", 92.0)
        );

        // No static data and no name yet.
        let unknown = row(&rows, "367555000");
        assert_eq!((unknown.kind, unknown.route.as_str()), ("", ""));

        assert!(rows.iter().all(|r| r.ts <= NOW && r.ts > NOW - 600));
        assert!(t.take_pending().is_empty(), "pending is drained");
    }

    /// The real capture (aisstream.io, NY Harbor, 2026-11-17 05:38–05:54 UTC).
    #[test]
    fn real_capture_maps_to_rows() {
        // 2026-11-17 06:00:00 UTC, after the last captured frame.
        const NOW: u32 = 1_794_895_200;
        let mut t = Tracker::default();
        let mut ignored = 0;
        for line in CAPTURE.lines() {
            let frame = parse_frame(line.as_bytes()).unwrap_or_else(|e| panic!("{e}: {line}"));
            assert!(!matches!(frame, Frame::Error(_)));
            ignored += matches!(frame, Frame::Ignored) as usize;
            t.apply(frame, NOW);
        }
        // SubscriptionConfirmation.
        assert_eq!(ignored, 1);
        let rows = t.take_pending();
        assert_eq!(rows.len(), 45);
        assert!(rows.iter().all(|r| {
            (40.45..=40.95).contains(&r.lat)
                && (-74.30..=-73.70).contains(&r.lng)
                && (0.0..360.0).contains(&r.heading)
                && (0.0..20.0).contains(&r.speed)
                && r.ts > NOW - 1500
                && r.ts <= NOW
        }));

        // Class A with its ShipStaticData (type 70).
        let hmm = row(&rows, "440176000");
        assert_eq!(
            (hmm.kind, hmm.route.as_str(), hmm.heading),
            ("cargo", "HMM HOPE", 328.0)
        );
        assert!((hmm.speed - 5.0 * KNOTS_TO_MS).abs() < 1e-4);
        assert_eq!(
            hmm.ts,
            parse_time_utc("2026-11-17 05:38:49 +0000 UTC").unwrap()
        );
        // TrueHeading 511 falls back to Cog; static data (type 39) after the position.
        let sorensen = row(&rows, "367116570");
        assert_eq!((sorensen.kind, sorensen.heading), ("other", 269.8));
        // Type 31 (towing).
        assert_eq!(row(&rows, "367560590").kind, "tug");
        // Sog 102.3 is "not available".
        let charger = row(&rows, "368410790");
        assert_eq!((charger.speed, charger.heading), (0.0, 216.0));
        // A pilot boat at 19.8 kn with no gyro.
        let pilot = row(&rows, "367726790");
        assert_eq!(
            (pilot.route.as_str(), pilot.heading),
            ("PILOT WANDERER", 267.4)
        );
        assert!((pilot.speed - 19.8 * KNOTS_TO_MS).abs() < 1e-4);
        // Class B with an empty MetaData.ShipName, named later by a message 24 part A
        // whose part B is marked invalid; no type ever arrives.
        let fever = row(&rows, "338407976");
        assert_eq!((fever.kind, fever.route.as_str()), ("", "FEVER"));

        // SWEETWATER sent only static data (24A name, then 24B type 37); its next position
        // picks both up.
        let pos = CAPTURE
            .lines()
            .find(|l| l.contains("StandardClassBPositionReport"))
            .unwrap()
            .replace("338407976", "316058828");
        t.apply(parse_frame(pos.as_bytes()).unwrap(), NOW);
        let sweet = t.take_pending();
        assert_eq!(
            (sweet[0].id.as_str(), sweet[0].kind, sweet[0].route.as_str()),
            ("316058828", "pleasure", "SWEETWATER")
        );
    }

    #[test]
    fn static_after_flush_requeues_vessel() {
        let mut t = Tracker::default();
        let lines: Vec<_> = STREAM.lines().collect();
        t.apply(parse_frame(lines[2].as_bytes()).unwrap(), NOW); // tug position
        let first = t.take_pending();
        assert_eq!(first[0].kind, "");
        t.apply(parse_frame(lines[3].as_bytes()).unwrap(), NOW); // tug static
        let second = t.take_pending();
        assert_eq!(second.len(), 1);
        assert_eq!((second[0].kind, second[0].lat), ("tug", first[0].lat));
        // Same static again: nothing changed, nothing to write.
        t.apply(parse_frame(lines[3].as_bytes()).unwrap(), NOW);
        assert!(t.take_pending().is_empty());
    }

    #[test]
    fn older_report_does_not_overwrite_newer() {
        let lines: Vec<_> = STREAM.lines().collect();
        let mut t = Tracker::default();
        t.apply(parse_frame(lines[15].as_bytes()).unwrap(), NOW); // ferry at :21
        t.apply(parse_frame(lines[0].as_bytes()).unwrap(), NOW); // ferry at :11
        let rows = t.take_pending();
        assert_eq!(rows[0].lat, 40.673402);
    }

    #[test]
    fn future_and_missing_times_use_receive_time() {
        let mut t = Tracker::default();
        let line = STREAM.lines().next().unwrap();
        t.apply(parse_frame(line.as_bytes()).unwrap(), 1_000);
        assert_eq!(t.take_pending()[0].ts, 1_000);
    }

    #[test]
    fn malformed_frames_are_skipped() {
        let (mut t, bad) = replay(MALFORMED);
        let lines = MALFORMED.lines().count();
        // Only the `time_utc: "garbage"` frame is usable.
        assert_eq!(bad, lines - 1);
        let rows = t.take_pending();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].id.as_str(), rows[0].ts), ("366952892", NOW));
    }

    #[test]
    fn error_frame_is_recognised() {
        assert_eq!(
            parse_frame(ERROR.as_bytes()).unwrap(),
            Frame::Error("Api Key Is Not Valid".into())
        );
    }

    #[test]
    fn prune_forgets_expired_vessels() {
        let (mut t, _) = replay(STREAM);
        assert_eq!(t.vessels(), 7);
        t.prune(NOW + TTL_S + 600);
        assert_eq!(t.vessels(), 0);
    }

    #[test]
    fn subscription_has_bbox_lat_first() {
        let v: serde_json::Value = serde_json::from_str(&subscription_json("k")).unwrap();
        assert_eq!(v["APIKey"], "k");
        assert_eq!(
            v["BoundingBoxes"],
            serde_json::json!([[[40.45, -74.30], [40.95, -73.70]]])
        );
        assert_eq!(
            v["FilterMessageTypes"].as_array().unwrap().len(),
            MESSAGE_TYPES.len()
        );
    }

    #[test]
    fn rows_convert_for_ingest() {
        let (mut t, _) = replay(STREAM);
        let tug: IngestRow = t
            .take_pending()
            .into_iter()
            .find(|r| r.id == "367004670")
            .unwrap()
            .into();
        assert_eq!(tug.kind.as_deref(), Some("tug"));
        assert_eq!(tug.route.as_deref(), Some("MCALLISTER GIRLS"));
        assert_eq!(tug.heading, Some(180.3f32 as f64));
        assert_eq!(tug.ts, Some(1_794_837_732.0));
        assert_eq!((tug.attr1, tug.attr2), (None, None));
    }

    /// A feeder context over a fresh engine, with the `ais` dataset registered the way
    /// `feeds::start` does it.
    fn context(
        dir: &std::path::Path,
        key: &str,
    ) -> (FeedContext, tokio::sync::watch::Sender<bool>) {
        let engine = std::sync::Arc::new(
            s2db_engine::Engine::open(
                dir,
                s2db_engine::EngineOptions {
                    fresh: true,
                    disable_wal: true,
                },
            )
            .unwrap(),
        );
        let spec = Ais::default().dataset();
        engine
            .register_dataset(
                spec.name,
                s2db_engine::DatasetUpdate {
                    label: Some(spec.label.into()),
                    ttl_s: Some(spec.ttl_s),
                    attrs: Some(spec.attrs.map(str::to_string)),
                },
            )
            .unwrap();
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let ctx = FeedContext {
            engine,
            name: DATASET,
            dataset: DATASET,
            interval: Duration::from_secs(1),
            secrets: HashMap::from([(KEY_ENV, key.to_string())]),
            shutdown,
            http: super::super::http_client(),
        };
        (ctx, stop)
    }

    /// A local websocket server plays aisstream: connection 1 streams the fixtures (with
    /// malformed frames mixed in) and closes, connection 2 rejects the subscription, and
    /// connection 3 streams one more report and stays open. The feeder must subscribe
    /// within 3 s each time, survive all of it, and land every vessel in the engine
    /// through the ingest path. The key must not appear in anything it logs.
    #[tokio::test]
    async fn streams_into_engine_through_close_and_upstream_error() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for conn in 0..3 {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                let sub = tokio::time::timeout(Duration::from_secs(3), ws.next())
                    .await
                    .expect("subscription within 3 s")
                    .unwrap()
                    .unwrap();
                let sub: serde_json::Value = serde_json::from_slice(&sub.into_data()).unwrap();
                assert_eq!(sub["APIKey"], "test-key-123");
                assert!(sub["BoundingBoxes"].is_array());
                let late = STREAM
                    .lines()
                    .nth(4)
                    .unwrap()
                    .replace("538006575", "538006576");
                let frames: Vec<&str> = match conn {
                    0 => STREAM.lines().chain(MALFORMED.lines()).collect(),
                    1 => vec![ERROR.trim()],
                    _ => vec![late.as_str()],
                };
                for f in frames {
                    ws.send(WsMessage::binary(f.as_bytes().to_vec()))
                        .await
                        .unwrap();
                }
                if conn < 2 {
                    let _ = ws.close(None).await;
                } else {
                    // Hold the socket open until the client closes it.
                    while let Some(Ok(_)) = ws.next().await {}
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let (ctx, stop) = context(dir.path(), "test-key-123");
        let engine = ctx.engine().clone();
        let mut feeder = Ais::default();
        feeder.opts.url = format!("ws://{addr}");
        feeder.opts.flush_every = Duration::from_millis(20);
        feeder.opts.backoff_min = Duration::from_millis(10);
        feeder.opts.backoff_max = Duration::from_millis(40);
        let task = tokio::spawn(async move {
            feeder.run(&ctx).await.unwrap();
            feeder
        });

        // Wait for the vessel only connection 3 reports.
        let ds = engine.dataset_id(DATASET).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while engine.lookup_ids(ds, &["538006576"]).unwrap()[0].is_none() {
            assert!(tokio::time::Instant::now() < deadline, "feeder stalled");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        stop.send(true).unwrap();
        let feeder = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("feeder stops on shutdown")
            .unwrap();
        server.await.unwrap();

        let c = &feeder.counters;
        assert_eq!(c.connects, 3);
        assert_eq!(c.upstream_errors, 1);
        assert_eq!(c.malformed, MALFORMED.lines().count() as u64 - 1);
        assert_eq!(c.write_errors, 0);

        // 7 fixture vessels, the usable frame in malformed.jsonl, and connection 3's vessel.
        let info = engine
            .datasets()
            .into_iter()
            .find(|d| d.name == DATASET)
            .unwrap();
        assert_eq!((info.count, info.ttl_s, info.live), (9, Some(TTL_S), true));
        let id = engine.lookup_ids(ds, &["366952890"]).unwrap()[0].unwrap();
        let ferry = engine.get(id).unwrap().unwrap();
        assert_eq!(
            (ferry.lat, ferry.lng, ferry.heading),
            (40.673402, -74.038113, 22.0)
        );
        assert_eq!(&*engine.kind_name(ferry.kind), "passenger");
        assert_eq!(&*engine.route_name(ferry.route), "SAMUEL I NEWHOUSE");
        assert_eq!(ferry.updated_at, 1_794_837_741);
    }
}
