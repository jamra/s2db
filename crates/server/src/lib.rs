//! HTTP API for s2db (see CONTRACT.md).

pub mod arrow;
pub mod feeds;
pub mod ingest;
pub mod loaders;
pub mod sim;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, Path as UrlPath, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::compression::CompressionLayer;
use tower_http::services::{ServeDir, ServeFile};

use s2db_engine::zones::{zones_fingerprint, ZoneCoverOptions};
use s2db_engine::{
    DatasetUpdate, Engine, EngineOptions, FilterNames, Point, Rect, Stats, ZoneSet,
    COUNT_LEVEL_MAX, COUNT_LEVEL_MIN, KEY_LEVEL,
};

pub use sim::SimStatus;

const DEFAULT_LIMIT: usize = 50_000;
const MAX_LIMIT: usize = 200_000;
const ARROW_STREAM: &str = "application/vnd.apache.arrow.stream";
/// `/api/ingest` bodies can hold 100k rows (~15 MB of JSON).
const INGEST_BODY_LIMIT: usize = 64 << 20;
/// Dataset the simulator writes.
pub const SIM_DATASET: &str = "sim";
/// Used for `/api/info` bounds when no zones are loaded.
const NYC_BOUNDS: Rect = Rect {
    west: -74.26,
    south: 40.49,
    east: -73.70,
    north: 40.92,
};

#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<Engine>,
    /// `/api/zones` body, serialised once at startup.
    pub zones_geojson: Arc<String>,
    pub bounds: Rect,
    pub sim: Arc<SimStatus>,
}

/// Startup settings shared by the binary and tests.
pub struct Config {
    pub db: PathBuf,
    /// Wipe the database before opening.
    pub fresh: bool,
    /// Simulated vehicles to seed into dataset `sim` (0 = none).
    pub sim_objects: u32,
    pub tick_ms: u64,
    pub zones: Option<PathBuf>,
}

/// Opens the engine, loads and covers zones, and re-seeds the simulator's
/// dataset (emptied on every start; other datasets are kept).
/// Returns the state and the vehicles for the simulation.
pub fn bootstrap(cfg: &Config) -> anyhow::Result<(AppState, Vec<Point>)> {
    let engine = Engine::open(
        &cfg.db,
        EngineOptions {
            fresh: cfg.fresh,
            disable_wal: false,
        },
    )?;

    let zones = match &cfg.zones {
        Some(path) => load_zones(&engine, path)?,
        None => ZoneSet::default(),
    };
    let bounds = zones.bounds().unwrap_or(NYC_BOUNDS);
    let zones_geojson = Arc::new(zones_feature_collection(&zones));

    if !engine.is_empty() {
        tracing::info!("kept {} existing objects", engine.len());
    }
    let vehicles = seed_sim(&engine, &zones, bounds, cfg.sim_objects)?;
    engine.set_zones(zones);

    let sim = Arc::new(SimStatus::default());
    sim.objects.store(vehicles.len() as u64, Ordering::Relaxed);
    sim.tick_ms.store(cfg.tick_ms, Ordering::Relaxed);
    let state = AppState {
        engine: Arc::new(engine),
        zones_geojson,
        bounds,
        sim,
    };
    Ok((state, vehicles))
}

/// Empties dataset `sim` and, if `n > 0`, seeds `n` vehicles into it.
fn seed_sim(engine: &Engine, zones: &ZoneSet, bounds: Rect, n: u32) -> anyhow::Result<Vec<Point>> {
    if let Some(id) = engine.dataset_id(SIM_DATASET) {
        let removed = engine.clear_dataset(id)?;
        if removed > 0 {
            tracing::info!("removed {removed} vehicles of the previous simulation");
        }
    }
    if n == 0 {
        return Ok(Vec::new());
    }
    let started = Instant::now();
    let ds = engine.register_dataset(
        SIM_DATASET,
        DatasetUpdate {
            label: Some("Simulated vehicles".into()),
            ttl_s: Some(None),
            attrs: Some([String::new(), String::new()]),
        },
    )?;
    let kind = engine.intern_kind("vehicle")?;
    let mut v = sim::seed(zones, bounds, n, &mut rand::rng());
    let ext: Vec<String> = (0..n).map(|i| i.to_string()).collect();
    let ext: Vec<&str> = ext.iter().map(String::as_str).collect();
    let ids = engine.resolve_ids(ds, &ext)?;
    let now = ingest::now_s();
    for (p, id) in v.iter_mut().zip(ids) {
        p.id = id;
        p.dataset = ds;
        p.kind = kind;
        p.updated_at = now;
    }
    sim::write_all(engine, &v)?;
    tracing::info!(
        "seeded {} simulated vehicles in {:?}",
        v.len(),
        started.elapsed()
    );
    Ok(v)
}

fn load_zones(engine: &Engine, path: &Path) -> anyhow::Result<ZoneSet> {
    let started = Instant::now();
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("reading zones {}: {e}", path.display()))?;
    let raw = ZoneSet::parse_geojson(&text)?;
    let opts = ZoneCoverOptions::default();
    let fingerprint = zones_fingerprint(&raw, opts);
    let saved = engine.load_zone_coverings(raw.len(), fingerprint)?;
    let reused = saved.is_some();
    let zones = ZoneSet::build(raw, opts, saved);
    if !reused {
        engine.save_zone_coverings(&zones, fingerprint)?;
    }
    tracing::info!(
        "loaded {} zones ({} covering cells, {}) in {:?}",
        zones.len(),
        zones.cell_count(),
        if reused { "from db" } else { "computed" },
        started.elapsed()
    );
    Ok(zones)
}

fn zones_feature_collection(zones: &ZoneSet) -> String {
    let features: Vec<geojson::Feature> = zones
        .zones
        .iter()
        .map(|z| {
            let mut props = serde_json::Map::new();
            props.insert("zone_id".into(), json!(z.id));
            props.insert("name".into(), json!(z.name));
            props.insert("borough".into(), json!(z.borough));
            geojson::Feature {
                geometry: Some(geojson::Geometry::from(&z.geometry)),
                properties: Some(props),
                ..Default::default()
            }
        })
        .collect();
    geojson::FeatureCollection {
        features,
        bbox: None,
        foreign_members: None,
    }
    .to_string()
}

/// API routes plus static files from `static_dir` (SPA fallback to index.html).
pub fn router(state: AppState, static_dir: &Path) -> Router {
    let api = Router::new()
        .route("/health", get(|| async { Json(json!({ "ok": true })) }))
        .route("/info", get(info))
        .route("/datasets", get(datasets))
        .route(
            "/ingest",
            post(ingest_handler).layer(DefaultBodyLimit::max(INGEST_BODY_LIMIT)),
        )
        .route("/delete", post(delete_handler))
        .route("/objects/{id}", get(object))
        .route("/zones", get(zones))
        .route("/points", post(points))
        .route("/aggregate", post(aggregate))
        .route("/plan", post(plan))
        .route("/zone-counts", post(zone_counts))
        .route("/knn", post(knn))
        .fallback(|| async { ApiError::new(StatusCode::NOT_FOUND, "no such endpoint") })
        .method_not_allowed_fallback(|| async {
            ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
        })
        // Every API error, even a panic, must carry a JSON {"error"} body.
        .layer(CatchPanicLayer::custom(|_| {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
        }))
        .with_state(state);

    let router = Router::new().nest("/api", api);
    let router = if static_dir.join("index.html").is_file() {
        let index = ServeFile::new(static_dir.join("index.html"));
        router.fallback_service(ServeDir::new(static_dir).fallback(index))
    } else {
        tracing::warn!(
            "{} has no index.html; serving a placeholder page",
            static_dir.display()
        );
        router.fallback(|| async { Html(PLACEHOLDER) })
    };
    // gzip when the client accepts it (/api/zones alone is ~4.5 MB of JSON).
    router.layer(CompressionLayer::new())
}

const PLACEHOLDER: &str = "<!doctype html><title>s2db</title>\
<h1>s2db</h1><p>The API is running under <code>/api</code>. \
Build the frontend with <code>cd web &amp;&amp; npm ci &amp;&amp; npm run build</code> to serve the map here.</p>";

// ---------- errors and request bodies ----------

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        ApiError {
            status,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

impl From<s2db_engine::Error> for ApiError {
    fn from(e: s2db_engine::Error) -> Self {
        match e {
            s2db_engine::Error::BadInput(m) => Self::bad_request(m),
            other => Self::new(StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
        }
    }
}

/// A JSON request body whose parse errors become `400 {"error": ...}`.
pub struct Body<T>(T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Body<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        let bytes = Bytes::from_request(req, state)
            .await
            .map_err(|e| ApiError::bad_request(e.body_text()))?;
        serde_json::from_slice(&bytes)
            .map(Body)
            .map_err(|e| ApiError::bad_request(format!("invalid request body: {e}")))
    }
}

#[derive(Deserialize)]
struct RectBody {
    west: f64,
    south: f64,
    east: f64,
    north: f64,
}

impl From<RectBody> for Rect {
    fn from(r: RectBody) -> Rect {
        Rect {
            west: r.west,
            south: r.south,
            east: r.east,
            north: r.north,
        }
    }
}

/// Numbers arrive as JSON numbers (possibly with a fractional part); this
/// rounds and clamps them, rejecting NaN/inf.
fn int_param(
    v: Option<f64>,
    name: &str,
    default: usize,
    lo: usize,
    hi: usize,
) -> Result<usize, ApiError> {
    match v {
        None => Ok(default),
        Some(x) if x.is_finite() => Ok((x.round().max(0.0) as usize).clamp(lo, hi)),
        Some(_) => Err(ApiError::bad_request(format!(
            "{name} must be a finite number"
        ))),
    }
}

fn max_cells(v: Option<f64>) -> Result<Option<usize>, ApiError> {
    v.map(|_| int_param(v, "max_cells", 16, 1, 256)).transpose()
}

/// Runs an engine call on the blocking pool.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> s2db_engine::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(ApiError::from)
}

/// Adds `X-Query-Stats` and `Server-Timing` to a response.
fn with_stats(mut resp: Response, stats: &Stats) -> Response {
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&serde_json::to_string(stats).unwrap_or_default()) {
        h.insert("x-query-stats", v);
    }
    let timing = format!("engine;dur={:.3}", stats.micros as f64 / 1000.0);
    h.insert(
        "server-timing",
        HeaderValue::from_str(&timing).expect("ascii"),
    );
    resp
}

fn arrow_response(
    body: Result<Vec<u8>, arrow_schema::ArrowError>,
    stats: &Stats,
) -> Result<Response, ApiError> {
    let body = body.map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let resp = ([(header::CONTENT_TYPE, ARROW_STREAM)], body).into_response();
    Ok(with_stats(resp, stats))
}

// ---------- handlers ----------

async fn info(State(s): State<AppState>) -> Json<serde_json::Value> {
    let b = s.bounds;
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "key_level": KEY_LEVEL,
        "count_levels": [COUNT_LEVEL_MIN, COUNT_LEVEL_MAX],
        "points": s.engine.len(),
        "datasets": s.engine.dataset_ids().len(),
        "zones": s.engine.zones().len(),
        "bounds": { "west": b.west, "south": b.south, "east": b.east, "north": b.north },
        "sim": {
            "running": s.sim.running.load(Ordering::Relaxed),
            "objects": s.sim.objects.load(Ordering::Relaxed),
            "tick_ms": s.sim.tick_ms.load(Ordering::Relaxed),
            "updates_per_sec": s.sim.updates_per_sec(),
        },
    }))
}

async fn zones(State(s): State<AppState>) -> Response {
    (
        [(header::CONTENT_TYPE, "application/json")],
        (*s.zones_geojson).clone(),
    )
        .into_response()
}

#[derive(Deserialize)]
struct PointsBody {
    rect: RectBody,
    limit: Option<f64>,
    max_cells: Option<f64>,
    #[serde(flatten)]
    filter: FilterNames,
}

fn check_filter(f: &FilterNames) -> Result<(), ApiError> {
    match f.min_attr1 {
        Some(m) if !m.is_finite() => {
            Err(ApiError::bad_request("min_attr1 must be a finite number"))
        }
        _ => Ok(()),
    }
}

async fn points(
    State(s): State<AppState>,
    Body(b): Body<PointsBody>,
) -> Result<Response, ApiError> {
    let limit = int_param(b.limit, "limit", DEFAULT_LIMIT, 1, MAX_LIMIT)?;
    let (rect, mc) = (Rect::from(b.rect), max_cells(b.max_cells)?);
    check_filter(&b.filter)?;
    let engine = s.engine.clone();
    let (body, stats) = blocking(move || {
        let filter = engine.resolve_filter(&b.filter);
        let r = engine.points(&rect, mc, limit, &filter)?;
        let body = engine.with_names(|kinds, routes| arrow::points(&r.rows, kinds, routes));
        Ok((body, r.stats))
    })
    .await?;
    arrow_response(body, &stats)
}

async fn plan(State(s): State<AppState>, Body(b): Body<PointsBody>) -> Result<Response, ApiError> {
    let limit = int_param(b.limit, "limit", DEFAULT_LIMIT, 1, MAX_LIMIT)?;
    let (rect, mc) = (Rect::from(b.rect), max_cells(b.max_cells)?);
    check_filter(&b.filter)?;
    let p = blocking(move || {
        let filter = s.engine.resolve_filter(&b.filter);
        s.engine.plan(&rect, mc, limit, &filter)
    })
    .await?;
    let body = json!({
        "cells": p.cells.iter().map(|c| json!({
            "token": c.cell.to_token(),
            "level": c.cell.level(),
            "range": c.range,
        })).collect::<Vec<_>>(),
        "ranges": p.ranges.iter().map(|r| json!({
            "first_token": r.first.to_token(),
            "last_token": r.last.to_token(),
            "scanned": r.scanned,
            "returned": r.returned,
        })).collect::<Vec<_>>(),
        "stats": p.stats,
    });
    Ok(with_stats(Json(body).into_response(), &p.stats))
}

#[derive(Deserialize)]
struct AggregateBody {
    rect: RectBody,
    level: f64,
    max_cells: Option<f64>,
    #[serde(flatten)]
    filter: FilterNames,
}

async fn aggregate(
    State(s): State<AppState>,
    Body(b): Body<AggregateBody>,
) -> Result<Response, ApiError> {
    let level = int_param(
        Some(b.level),
        "level",
        0,
        COUNT_LEVEL_MIN as usize,
        COUNT_LEVEL_MAX as usize,
    )? as u8;
    let (rect, mc) = (Rect::from(b.rect), max_cells(b.max_cells)?);
    if b.filter.kinds.is_some() || b.filter.routes.is_some() || b.filter.min_attr1.is_some() {
        return Err(ApiError::bad_request(
            "aggregate filters by datasets only (counts are kept per dataset)",
        ));
    }
    let (rows, stats) = blocking(move || {
        let datasets = s.engine.resolve_filter(&b.filter).datasets;
        s.engine.aggregate(&rect, level, mc, datasets.as_deref())
    })
    .await?;
    arrow_response(arrow::aggregate(&rows), &stats)
}

#[derive(Deserialize)]
struct ZoneCountsBody {
    rect: Option<RectBody>,
    max_cells: Option<f64>,
    #[serde(flatten)]
    filter: FilterNames,
}

async fn zone_counts(
    State(s): State<AppState>,
    Body(b): Body<ZoneCountsBody>,
) -> Result<Response, ApiError> {
    let (rect, mc) = (b.rect.map(Rect::from), max_cells(b.max_cells)?);
    check_filter(&b.filter)?;
    let r = blocking(move || {
        let filter = s.engine.resolve_filter(&b.filter);
        s.engine.zone_counts(rect.as_ref(), mc, &filter)
    })
    .await?;
    arrow_response(arrow::zone_counts(&r.counts), &r.stats)
}

#[derive(Deserialize)]
struct KnnBody {
    lng: f64,
    lat: f64,
    k: f64,
    max_distance_m: Option<f64>,
    #[serde(flatten)]
    filter: FilterNames,
}

async fn knn(State(s): State<AppState>, Body(b): Body<KnnBody>) -> Result<Response, ApiError> {
    let k = int_param(Some(b.k), "k", 1, 1, 1000)?;
    check_filter(&b.filter)?;
    let engine = s.engine.clone();
    let (body, stats) = blocking(move || {
        let filter = engine.resolve_filter(&b.filter);
        let (rows, stats) = engine.knn(b.lng, b.lat, k, b.max_distance_m, &filter)?;
        let body = engine.with_names(|kinds, routes| arrow::knn(&rows, kinds, routes));
        Ok((body, stats))
    })
    .await?;
    arrow_response(body, &stats)
}

async fn datasets(State(s): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({ "datasets": s.engine.datasets() }))
}

async fn ingest_handler(
    State(s): State<AppState>,
    Body(b): Body<ingest::IngestRequest>,
) -> Result<Response, ApiError> {
    let reply = blocking(move || ingest::apply(&s.engine, &b)).await?;
    Ok(Json(reply).into_response())
}

async fn delete_handler(
    State(s): State<AppState>,
    Body(b): Body<ingest::DeleteRequest>,
) -> Result<Response, ApiError> {
    let deleted = blocking(move || ingest::delete(&s.engine, &b)).await?;
    Ok(Json(json!({ "deleted": deleted })).into_response())
}

async fn object(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, ApiError> {
    let id: u32 = id
        .parse()
        .map_err(|_| ApiError::bad_request("object id must be a u32"))?;
    let engine = s.engine.clone();
    let found = blocking(move || {
        let Some(p) = engine.get(id)? else {
            return Ok(None);
        };
        let ext = engine.external_id(id)?.map(|(_, e)| e).unwrap_or_default();
        let dataset = engine
            .dataset_meta(p.dataset)
            .map(|m| m.name)
            .unwrap_or_default();
        Ok(Some(json!({
            "id": p.id,
            "dataset": dataset,
            "ext_id": ext,
            "lng": p.lng,
            "lat": p.lat,
            "heading": p.heading,
            "speed": p.speed,
            "kind": &*engine.kind_name(p.kind),
            "route": &*engine.route_name(p.route),
            "updated_at": p.updated_at,
            "attr1": p.attr1,
            "attr2": p.attr2,
        })))
    })
    .await?;
    match found {
        Some(v) => Ok(Json(v).into_response()),
        None => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no object {id}"),
        )),
    }
}
