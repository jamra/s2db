//! The `mta_bus` feeder end to end: a mock Bus Time server serves the real
//! capture (timestamps shifted to now, positions nudged per request), the
//! feeder polls it through the supervisor into a real engine, and the API
//! answers points / knn / datasets queries over the result. Then the
//! upstream rejects the key and finally hangs: the feeder backs off, keeps
//! its data, never logs the key, and stops promptly.
//!
//! This file is its own test binary because it sets `MTA_BUSTIME_API_KEY`
//! and installs a global log subscriber.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arrow_array::{Array, Float32Array, Float64Array, RecordBatch, StringArray, UInt32Array};
use arrow_ipc::reader::StreamReader;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use http_body_util::BodyExt;
use prost::Message;
use serde_json::{json, Value};
use tower::ServiceExt;

use s2db_server::feeds::mta_bus::{self, gtfs_rt::FeedMessage, MtaBus};
use s2db_server::feeds::{self, FeedConfig, Feeder, Selection};
use s2db_server::{bootstrap, router, Config};

const FIXTURE: &[u8] = include_bytes!("fixtures/mta_bus/vehicle_positions.pb");
const KEY: &str = "test-key-5f3a9c";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Ok,
    Forbidden,
    Hang,
}

struct Upstream {
    mode: Mutex<Mode>,
    requests: AtomicUsize,
    keys: Mutex<Vec<String>>,
}

/// The capture with report times moved to now (so nothing is stale) and
/// every bus moved north by `n` × ~11 m.
fn fresh_feed(n: usize) -> Vec<u8> {
    let mut feed = FeedMessage::decode(FIXTURE).unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let old = feed.header.timestamp.unwrap();
    feed.header.timestamp = Some(now);
    for e in &mut feed.entity {
        let v = e.vehicle.as_mut().unwrap();
        v.timestamp = v.timestamp.map(|t| now - (old - t));
        v.position.as_mut().unwrap().latitude += n as f32 * 0.0001;
    }
    feed.encode_to_vec()
}

async fn vehicle_positions(
    State(up): State<Arc<Upstream>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let n = up.requests.fetch_add(1, Ordering::SeqCst);
    up.keys
        .lock()
        .unwrap()
        .push(q.get("key").cloned().unwrap_or_default());
    let mode = *up.mode.lock().unwrap();
    match mode {
        Mode::Ok => fresh_feed(n).into_response(),
        Mode::Forbidden => (StatusCode::FORBIDDEN, "API key invalid").into_response(),
        Mode::Hang => {
            tokio::time::sleep(Duration::from_secs(120)).await;
            StatusCode::GATEWAY_TIMEOUT.into_response()
        }
    }
}

/// Log lines captured from the whole binary.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
    let mut req = Request::builder().method(method).uri(path);
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let req = req
        .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, body)
}

async fn arrow(app: &Router, path: &str, body: Value) -> RecordBatch {
    let (status, bytes) = call(app, "POST", path, Some(body)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let mut reader = StreamReader::try_new(bytes.as_slice(), None).unwrap();
    reader.next().unwrap().unwrap()
}

fn col<'a, T: 'static>(b: &'a RecordBatch, name: &str) -> &'a T {
    b.column_by_name(name)
        .unwrap()
        .as_any()
        .downcast_ref::<T>()
        .unwrap()
}

fn manhattan(extra: Value) -> Value {
    let mut v = json!({
        "rect": { "west": -74.03, "south": 40.70, "east": -73.90, "north": 40.88 },
        "datasets": ["mta_bus"],
    });
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    v
}

/// id → (lat, route) for the buses in Manhattan.
async fn manhattan_buses(app: &Router) -> HashMap<u32, (f64, String)> {
    let b = arrow(app, "/api/points", manhattan(json!({}))).await;
    let (ids, lat, route) = (
        col::<UInt32Array>(&b, "id"),
        col::<Float64Array>(&b, "lat"),
        col::<StringArray>(&b, "route"),
    );
    (0..b.num_rows())
        .map(|i| (ids.value(i), (lat.value(i), route.value(i).to_string())))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn polls_mock_bus_time_into_engine_and_api() {
    let logs = Logs::default();
    let sink = logs.clone();
    tracing_subscriber::fmt()
        .with_env_filter("s2db_server=debug")
        .with_ansi(false)
        .with_writer(move || sink.clone())
        .init();
    // Edition 2021: set_var is safe; this binary has only this test.
    std::env::set_var(mta_bus::KEY_ENV, KEY);

    let up = Arc::new(Upstream {
        mode: Mutex::new(Mode::Ok),
        requests: AtomicUsize::new(0),
        keys: Mutex::new(Vec::new()),
    });
    let mock = Router::new()
        .route("/vehiclePositions", axum::routing::get(vehicle_positions))
        .with_state(up.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, mock).await });

    let dir = tempfile::tempdir().unwrap();
    let (state, _) = bootstrap(&Config {
        db: dir.path().join("db"),
        fresh: true,
        sim_objects: 0,
        tick_ms: 1000,
        zones: None,
    })
    .unwrap();
    let engine = state.engine.clone();
    let app = router(state, &dir.path().join("no-dist"));

    let feeder = MtaBus::with_url(format!("http://{addr}/vehiclePositions"));
    assert_eq!(feeder.default_interval(), Duration::from_secs(30));
    let cfg = FeedConfig {
        selection: Selection::Names(vec!["mta_bus".into()]),
        interval: HashMap::from([("mta_bus".into(), 1)]),
        ..FeedConfig::default()
    };
    let running = feeds::start(engine.clone(), vec![Box::new(feeder)], &cfg).unwrap();
    assert_eq!(running.names(), ["mta_bus"]);

    let count = || {
        engine
            .datasets()
            .iter()
            .find(|d| d.name == "mta_bus")
            .map_or(0, |d| d.count)
    };
    wait_until("first poll", Duration::from_secs(10), || count() == 22).await;

    // /api/datasets: live, TTL, attr labels, count.
    let (status, body) = call(&app, "GET", "/api/datasets", None).await;
    assert_eq!(status, StatusCode::OK);
    let ds: Value = serde_json::from_slice(&body).unwrap();
    let bus = ds["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "mta_bus")
        .unwrap()
        .clone();
    assert_eq!(bus["count"], 22);
    assert_eq!(bus["live"], true);
    assert_eq!(bus["ttl_s"], mta_bus::TTL_S);
    assert_eq!(bus["label"], "MTA buses");
    assert_eq!(bus["attrs"], json!(["bunched", ""]));

    // /api/points over Manhattan: buses with routes, kinds and bearings.
    let b = arrow(&app, "/api/points", manhattan(json!({}))).await;
    assert!(b.num_rows() >= 10, "{} buses in Manhattan", b.num_rows());
    let (route, kind, heading) = (
        col::<StringArray>(&b, "route"),
        col::<StringArray>(&b, "kind"),
        col::<Float32Array>(&b, "heading"),
    );
    let routes: Vec<&str> = (0..b.num_rows()).map(|i| route.value(i)).collect();
    assert!(
        routes.contains(&"M15") && routes.contains(&"M14D+"),
        "{routes:?}"
    );
    for i in 0..b.num_rows() {
        assert_eq!(kind.value(i), mta_bus::kind(route.value(i)));
        assert!((0.0..360.0).contains(&heading.value(i)));
    }
    assert!((0..b.num_rows()).any(|i| heading.value(i) > 0.0));
    let sbs = arrow(&app, "/api/points", manhattan(json!({ "kinds": ["sbs"] }))).await;
    assert!(sbs.num_rows() > 0 && sbs.num_rows() < b.num_rows());

    // Dataset-filtered knn from Union Square, and a filter that excludes the buses.
    let knn = arrow(
        &app,
        "/api/knn",
        json!({ "lng": -73.9903, "lat": 40.7359, "k": 5, "datasets": ["mta_bus"] }),
    )
    .await;
    assert_eq!(knn.num_rows(), 5);
    let d = col::<Float64Array>(&knn, "distance_m");
    assert!((1..5).all(|i| d.value(i - 1) <= d.value(i)));
    assert!(d.value(0) < 5000.0, "{}", d.value(0));
    let none = arrow(
        &app,
        "/api/knn",
        json!({ "lng": -73.9903, "lat": 40.7359, "k": 5, "datasets": ["citibike"] }),
    )
    .await;
    assert_eq!(none.num_rows(), 0);

    // Positions change between polls; ids are stable (upserts, no new objects).
    let before = manhattan_buses(&app).await;
    let polls = up.requests.load(Ordering::SeqCst);
    wait_until("another poll", Duration::from_secs(10), || {
        up.requests.load(Ordering::SeqCst) >= polls + 2
    })
    .await;
    let after = manhattan_buses(&app).await;
    assert_eq!(count(), 22);
    let moved = before
        .iter()
        .filter(|(id, (lat, r))| after.get(id).is_some_and(|(l, r2)| l > lat && r == r2))
        .count();
    assert!(moved >= 5, "{moved} of {} buses moved", before.len());

    // The upstream rejects the key: logged (without the key), data kept.
    *up.mode.lock().unwrap() = Mode::Forbidden;
    wait_until("a rejected poll", Duration::from_secs(10), || {
        logs.text().contains("HTTP 403")
    })
    .await;
    assert_eq!(count(), 22, "a failed poll keeps the last positions");

    // Backoff: after a failure the next try waits 2 × the interval.
    let failed_at = Instant::now();
    let n = up.requests.load(Ordering::SeqCst);
    *up.mode.lock().unwrap() = Mode::Hang;
    wait_until("the retry", Duration::from_secs(10), || {
        up.requests.load(Ordering::SeqCst) > n
    })
    .await;
    assert!(
        failed_at.elapsed() >= Duration::from_millis(1500),
        "retried after {:?}",
        failed_at.elapsed()
    );

    // Shutdown interrupts a hanging fetch at once.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let stopping = Instant::now();
    running.stop().await;
    assert!(
        stopping.elapsed() < Duration::from_secs(1),
        "stop took {:?}",
        stopping.elapsed()
    );

    let keys = up.keys.lock().unwrap().clone();
    assert!(keys.len() >= 5);
    assert!(keys.iter().all(|k| k == KEY), "key sent as ?key=");
    let text = logs.text();
    assert!(text.contains("feed mta_bus: 22 buses"), "{text}");
    assert!(text.contains("feed mta_bus: stopped"), "{text}");
    assert!(!text.contains(KEY), "key leaked into logs:\n{text}");
}
