//! Starts the app in-process, calls every endpoint, and checks responses
//! (including Arrow schemas) against CONTRACT.md.

use std::path::{Path, PathBuf};

use arrow_array::RecordBatch;
use arrow_ipc::reader::StreamReader;
use arrow_schema::DataType;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use s2db_server::{bootstrap, router, Config};

const ARROW: &str = "application/vnd.apache.arrow.stream";

struct App {
    router: Router,
    _dir: tempfile::TempDir,
}

fn zones_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/nyc_nta.geojson")
}

fn app() -> App {
    app_with_static(None)
}

fn app_with_static(static_dir: Option<&Path>) -> App {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        db: dir.path().join("db"),
        fresh: true,
        sim_objects: 3000,
        tick_ms: 1000,
        zones: Some(zones_path()),
    };
    let (state, _vehicles) = bootstrap(&cfg).unwrap();
    let static_dir = static_dir.map_or_else(|| dir.path().join("no-such-dist"), Path::to_path_buf);
    App {
        router: router(state, &static_dir),
        _dir: dir,
    }
}

struct Reply {
    status: StatusCode,
    content_type: String,
    stats: Option<Value>,
    timing: Option<String>,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("json body")
    }

    fn arrow(&self) -> RecordBatch {
        assert_eq!(
            self.status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&self.body)
        );
        assert_eq!(self.content_type, ARROW);
        let mut reader = StreamReader::try_new(self.body.as_slice(), None).unwrap();
        let batch = reader.next().expect("one batch").unwrap();
        assert!(reader.next().is_none(), "exactly one record batch");
        batch
    }
}

async fn call(app: &App, method: &str, path: &str, body: Option<Value>) -> Reply {
    let mut req = Request::builder().method(method).uri(path);
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let req = req
        .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    let header = |name: &str| {
        resp.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
    };
    let content_type = header("content-type").unwrap_or_default();
    let stats = header("x-query-stats").map(|s| serde_json::from_str(&s).unwrap());
    let timing = header("server-timing");
    let status = resp.status();
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    Reply {
        status,
        content_type,
        stats,
        timing,
        body,
    }
}

fn assert_schema(batch: &RecordBatch, want: &[(&str, DataType)]) {
    let schema = batch.schema();
    let got: Vec<(&str, DataType)> = schema
        .fields()
        .iter()
        .map(|f| (f.name().as_str(), f.data_type().clone()))
        .collect();
    assert_eq!(got, want);
    assert!(schema.fields().iter().all(|f| !f.is_nullable()));
}

fn assert_query_headers(r: &Reply) {
    let stats = r.stats.as_ref().expect("X-Query-Stats");
    for key in [
        "covering_cells",
        "ranges",
        "seeks",
        "rows_scanned",
        "rows_returned",
        "micros",
    ] {
        assert!(stats[key].is_u64(), "stats.{key} in {stats}");
    }
    assert!(stats["truncated"].is_boolean());
    assert!(r.timing.as_deref().unwrap().starts_with("engine;dur="));
}

fn manhattan() -> Value {
    json!({ "west": -74.02, "south": 40.70, "east": -73.93, "north": 40.80 })
}

#[tokio::test]
async fn every_endpoint_matches_contract() {
    let app = app();

    let r = call(&app, "GET", "/api/health", None).await;
    assert_eq!(r.json(), json!({ "ok": true }));

    let r = call(&app, "GET", "/api/info", None).await;
    let info = r.json();
    assert_eq!(info["key_level"], 16);
    assert_eq!(info["count_levels"], json!([2, 16]));
    assert_eq!(info["points"], 3000);
    assert_eq!(info["datasets"], 1);
    assert_eq!(info["zones"], 262);
    assert!(info["bounds"]["west"].as_f64().unwrap() < -74.0);
    assert_eq!(info["sim"]["objects"], 3000);
    assert_eq!(info["sim"]["tick_ms"], 1000);
    assert!(info["sim"]["running"].is_boolean() && info["sim"]["updates_per_sec"].is_number());
    assert!(info["version"].is_string());

    let r = call(&app, "GET", "/api/zones", None).await;
    assert!(r.content_type.starts_with("application/json"));
    let fc = r.json();
    let features = fc["features"].as_array().unwrap();
    assert_eq!(features.len(), 262);
    assert_eq!(
        features[0]["properties"],
        json!({ "zone_id": 0, "name": "Greenpoint", "borough": "Brooklyn" })
    );

    // points
    let r = call(
        &app,
        "POST",
        "/api/points",
        Some(json!({ "rect": manhattan() })),
    )
    .await;
    let batch = r.arrow();
    assert_schema(
        &batch,
        &[
            ("id", DataType::UInt32),
            ("lng", DataType::Float64),
            ("lat", DataType::Float64),
            ("heading", DataType::Float32),
            ("speed", DataType::Float32),
            ("dataset", DataType::UInt16),
            ("kind", DataType::Utf8),
            ("route", DataType::Utf8),
            ("updated_at", DataType::UInt32),
            ("attr1", DataType::Float32),
            ("attr2", DataType::Float32),
        ],
    );
    assert!(batch.num_rows() > 0);
    assert_query_headers(&r);
    assert_eq!(
        r.stats.as_ref().unwrap()["rows_returned"],
        batch.num_rows() as u64
    );
    let n_points = batch.num_rows();

    let r = call(
        &app,
        "POST",
        "/api/points",
        Some(json!({ "rect": manhattan(), "limit": 5, "max_cells": 4 })),
    )
    .await;
    assert_eq!(r.arrow().num_rows(), 5);
    assert_eq!(r.stats.as_ref().unwrap()["truncated"], true);

    // Empty result still carries the schema.
    let empty = json!({ "rect": { "west": 10.0, "south": 10.0, "east": 10.001, "north": 10.001 } });
    let r = call(&app, "POST", "/api/points", Some(empty)).await;
    let batch = r.arrow();
    assert_eq!(batch.num_rows(), 0);
    assert_eq!(batch.num_columns(), 11);

    // plan
    let r = call(
        &app,
        "POST",
        "/api/plan",
        Some(json!({ "rect": manhattan(), "max_cells": 8 })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_query_headers(&r);
    let plan = r.json();
    let cells = plan["cells"].as_array().unwrap();
    let ranges = plan["ranges"].as_array().unwrap();
    assert!(!cells.is_empty() && cells.len() <= 8);
    assert!(cells.iter().all(|c| c["token"].is_string()
        && c["level"].is_u64()
        && (c["range"].as_u64().unwrap() as usize) < ranges.len()));
    assert!(ranges
        .iter()
        .all(|r| r["first_token"].is_string() && r["last_token"].is_string()));
    let returned: u64 = ranges.iter().map(|r| r["returned"].as_u64().unwrap()).sum();
    assert_eq!(returned as usize, n_points);
    assert_eq!(plan["stats"]["rows_returned"], n_points as u64);

    // aggregate
    let r = call(
        &app,
        "POST",
        "/api/aggregate",
        Some(json!({ "rect": manhattan(), "level": 12 })),
    )
    .await;
    let batch = r.arrow();
    assert_schema(
        &batch,
        &[
            ("token", DataType::Utf8),
            ("level", DataType::UInt8),
            ("count", DataType::UInt32),
        ],
    );
    assert!(batch.num_rows() > 0);
    assert_query_headers(&r);
    let levels = batch
        .column(1)
        .as_any()
        .downcast_ref::<arrow_array::UInt8Array>()
        .unwrap();
    assert!(levels.iter().all(|l| l == Some(12)));
    // Level is clamped into count_levels.
    let r = call(
        &app,
        "POST",
        "/api/aggregate",
        Some(json!({ "rect": manhattan(), "level": 40 })),
    )
    .await;
    let levels = r
        .arrow()
        .column(1)
        .as_any()
        .downcast_ref::<arrow_array::UInt8Array>()
        .unwrap()
        .clone();
    assert!(levels.iter().all(|l| l == Some(16)));

    // zone-counts, whole dataset and in a rect
    let r = call(&app, "POST", "/api/zone-counts", Some(json!({}))).await;
    let batch = r.arrow();
    assert_schema(
        &batch,
        &[("zone_id", DataType::UInt32), ("count", DataType::UInt32)],
    );
    assert_query_headers(&r);
    let stats = r.stats.as_ref().unwrap();
    assert!(stats["candidates"].is_u64() && stats["exact_tests"].is_u64());
    let counts = batch
        .column(1)
        .as_any()
        .downcast_ref::<arrow_array::UInt32Array>()
        .unwrap();
    // Every seeded point starts inside some zone (zones don't overlap).
    assert_eq!(counts.values().iter().map(|&c| c as u64).sum::<u64>(), 3000);
    let r = call(
        &app,
        "POST",
        "/api/zone-counts",
        Some(json!({ "rect": manhattan(), "max_cells": 32 })),
    )
    .await;
    assert!(r.arrow().num_rows() > 0);

    // knn
    let r = call(
        &app,
        "POST",
        "/api/knn",
        Some(json!({ "lng": -73.985, "lat": 40.758, "k": 10 })),
    )
    .await;
    let batch = r.arrow();
    assert_schema(
        &batch,
        &[
            ("id", DataType::UInt32),
            ("lng", DataType::Float64),
            ("lat", DataType::Float64),
            ("distance_m", DataType::Float64),
            ("dataset", DataType::UInt16),
            ("kind", DataType::Utf8),
            ("route", DataType::Utf8),
            ("updated_at", DataType::UInt32),
            ("attr1", DataType::Float32),
            ("attr2", DataType::Float32),
        ],
    );
    assert_eq!(batch.num_rows(), 10);
    assert_query_headers(&r);
    let d = batch
        .column(3)
        .as_any()
        .downcast_ref::<arrow_array::Float64Array>()
        .unwrap();
    assert!(d.values().windows(2).all(|w| w[0] <= w[1]));
    let r = call(
        &app,
        "POST",
        "/api/knn",
        Some(json!({ "lng": -73.985, "lat": 40.758, "k": 10, "max_distance_m": 1.0 })),
    )
    .await;
    assert!(r.arrow().num_rows() <= 10);
}

#[tokio::test]
async fn errors_are_json() {
    let app = app();
    let cases = [
        (
            "/api/points",
            json!({ "rect": { "west": 0, "south": 1, "east": 1, "north": 0 } }),
        ),
        ("/api/points", json!({ "nope": true })),
        (
            "/api/aggregate",
            json!({ "rect": { "west": 0, "south": 0, "east": 1, "north": 1 } }),
        ),
        ("/api/knn", json!({ "lng": 500, "lat": 0, "k": 1 })),
        (
            "/api/aggregate",
            json!({ "rect": manhattan(), "level": 10, "kinds": ["bus"] }),
        ),
        ("/api/ingest", json!({ "dataset": "Bad Name", "rows": [] })),
        ("/api/ingest", json!({ "dataset": "a", "rows": {} })),
        (
            "/api/ingest",
            json!({ "dataset": "a", "ttl_s": 0, "rows": [] }),
        ),
        ("/api/delete", json!({ "dataset": "no_such", "all": true })),
        ("/api/delete", json!({ "dataset": "sim" })),
        (
            "/api/delete",
            json!({ "dataset": "sim", "all": true, "ids": ["1"] }),
        ),
    ];
    for (path, body) in cases {
        let r = call(&app, "POST", path, Some(body.clone())).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path} {body}");
        assert!(r.json()["error"].is_string());
    }
    let r = call(&app, "GET", "/api/nope", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.json()["error"].is_string());
    let r = call(&app, "GET", "/api/points", None).await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(r.json()["error"].is_string());
}

#[tokio::test]
async fn responses_are_gzipped_on_request() {
    let app = app();
    let req = Request::get("/api/zones")
        .header("accept-encoding", "gzip")
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.headers().get("content-encoding").unwrap(), "gzip");
    let zipped = resp.into_body().collect().await.unwrap().to_bytes();
    let plain = call(&app, "GET", "/api/zones", None).await.body;
    assert!(
        zipped.len() * 2 < plain.len(),
        "{} vs {}",
        zipped.len(),
        plain.len()
    );
}

#[tokio::test]
async fn missing_static_dir_serves_placeholder() {
    let app = app();
    for path in ["/", "/some/spa/route"] {
        let r = call(&app, "GET", path, None).await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(String::from_utf8_lossy(&r.body).contains("s2db"));
    }
}

#[tokio::test]
async fn static_files_with_spa_fallback() {
    let dist = tempfile::tempdir().unwrap();
    std::fs::write(dist.path().join("index.html"), "<html>spa index</html>").unwrap();
    std::fs::write(dist.path().join("app.js"), "console.log(1)").unwrap();
    let app = app_with_static(Some(dist.path()));
    let r = call(&app, "GET", "/app.js", None).await;
    assert_eq!(r.body, b"console.log(1)");
    let r = call(&app, "GET", "/zones/42", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body, b"<html>spa index</html>");
    // API routes are not shadowed by the fallback.
    assert_eq!(
        call(&app, "GET", "/api/health", None).await.json(),
        json!({ "ok": true })
    );
}

fn col<'a, T: 'static>(batch: &'a RecordBatch, name: &str) -> &'a T {
    batch
        .column_by_name(name)
        .unwrap_or_else(|| panic!("column {name}"))
        .as_any()
        .downcast_ref::<T>()
        .unwrap()
}

fn row(id: &str, lng: f64, lat: f64) -> Value {
    json!({ "id": id, "lng": lng, "lat": lat })
}

#[tokio::test]
async fn ingest_delete_and_datasets() {
    let app = app();

    // Create a live dataset with metadata and attributes.
    let body = json!({
        "dataset": "bikes",
        "label": "Bike stations",
        "ttl_s": 3600,
        "attrs": ["bikes", "docks"],
        "rows": [
            { "id": "s1", "lng": -73.985, "lat": 40.758, "kind": "station", "route": "W 42 St",
              "ts": 1700000000, "attr1": 3, "attr2": 10, "heading": 0, "speed": 0 },
            { "id": "s2", "lng": -73.986, "lat": 40.759, "kind": "station", "attr1": 0, "attr2": 5,
              "ts": 1700000100 },
            { "id": "", "lng": -73.9, "lat": 40.7 },
            { "id": "bad", "lng": -73.9, "lat": 140.7 },
        ],
    });
    let r = call(&app, "POST", "/api/ingest", Some(body)).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let reply = r.json();
    assert_eq!(reply["dataset"], "bikes");
    assert_eq!(reply["dataset_id"], 1, "sim is dataset 0");
    assert_eq!(
        (reply["upserted"].as_u64(), reply["inserted"].as_u64()),
        (Some(2), Some(2))
    );
    assert_eq!(reply["rejected"], 2);
    assert_eq!(reply["errors"][1]["index"], 3);

    // Upsert by external id: s1 moves, s3 is new; same external id in another dataset.
    let r = call(
        &app,
        "POST",
        "/api/ingest",
        Some(json!({ "dataset": "bikes", "rows": [
            { "id": "s1", "lng": -73.99, "lat": 40.75, "kind": "station", "attr1": 7, "ts": 1700000200 },
            row("s3", -73.95, 40.78),
        ]})),
    )
    .await;
    assert_eq!(
        (r.json()["upserted"].as_u64(), r.json()["inserted"].as_u64()),
        (Some(2), Some(1))
    );
    let r = call(
        &app,
        "POST",
        "/api/ingest",
        Some(json!({ "dataset": "other", "rows": [row("s1", -73.99, 40.75)] })),
    )
    .await;
    assert_eq!(r.json()["inserted"], 1);

    let r = call(&app, "GET", "/api/datasets", None).await;
    let ds = r.json()["datasets"].as_array().unwrap().clone();
    assert_eq!(ds.len(), 3);
    assert_eq!(ds[0]["name"], "sim");
    assert_eq!(ds[0]["count"], 3000);
    assert_eq!(
        ds[1],
        json!({ "id": 1, "name": "bikes", "label": "Bike stations", "live": true, "ttl_s": 3600,
                "count": 3, "last_update": ds[1]["last_update"], "attrs": ["bikes", "docks"] })
    );
    assert!(ds[1]["last_update"].as_u64().unwrap() >= 1700000200);
    assert_eq!(
        (ds[2]["live"].as_bool(), ds[2]["ttl_s"].is_null()),
        (Some(false), true)
    );
    assert_eq!(
        call(&app, "GET", "/api/info", None).await.json()["points"],
        3004
    );

    // Points with a dataset filter carry the new columns.
    let r = call(
        &app,
        "POST",
        "/api/points",
        Some(json!({ "rect": manhattan(), "datasets": ["bikes"] })),
    )
    .await;
    let b = r.arrow();
    assert_eq!(b.num_rows(), 3);
    let kinds = col::<arrow_array::StringArray>(&b, "kind");
    let routes = col::<arrow_array::StringArray>(&b, "route");
    let attr1 = col::<arrow_array::Float32Array>(&b, "attr1");
    let ids = col::<arrow_array::UInt32Array>(&b, "id");
    let datasets = col::<arrow_array::UInt16Array>(&b, "dataset");
    assert!(datasets.values().iter().all(|&d| d == 1));
    let s1 = (0..3).find(|&i| attr1.value(i) == 7.0).expect("moved s1");
    assert_eq!(
        (kinds.value(s1), routes.value(s1)),
        ("station", ""),
        "attributes replaced"
    );
    assert_eq!(
        col::<arrow_array::UInt32Array>(&b, "updated_at").value(s1),
        1700000200
    );

    // The object endpoint resolves names and the external id.
    let r = call(
        &app,
        "GET",
        &format!("/api/objects/{}", ids.value(s1)),
        None,
    )
    .await;
    let o = r.json();
    assert_eq!(
        (
            o["dataset"].as_str(),
            o["ext_id"].as_str(),
            o["kind"].as_str()
        ),
        (Some("bikes"), Some("s1"), Some("station"))
    );
    assert_eq!(
        call(&app, "GET", "/api/objects/4000000000", None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&app, "GET", "/api/objects/x", None).await.status,
        StatusCode::BAD_REQUEST
    );

    // Filters: kinds, routes, min_attr1; unknown names match nothing.
    let count = |body: Value| {
        let app = &app;
        async move {
            let mut body = body;
            body["rect"] = manhattan();
            call(app, "POST", "/api/points", Some(body))
                .await
                .arrow()
                .num_rows()
        }
    };
    assert_eq!(count(json!({ "kinds": ["station"] })).await, 2);
    assert_eq!(
        count(json!({ "datasets": ["bikes"], "min_attr1": 1 })).await,
        1
    );
    assert_eq!(count(json!({ "routes": ["nope"] })).await, 0);
    assert_eq!(count(json!({ "datasets": [] })).await, 0);
    assert_eq!(
        count(json!({ "datasets": ["sim", "other"] })).await,
        count(json!({})).await - 3
    );

    // kNN with a filter: nearest station with a bike.
    let r = call(
        &app,
        "POST",
        "/api/knn",
        Some(
            json!({ "lng": -73.985, "lat": 40.758, "k": 5, "datasets": ["bikes"], "min_attr1": 1 }),
        ),
    )
    .await;
    let b = r.arrow();
    assert_eq!(b.num_rows(), 1);
    assert_eq!(col::<arrow_array::Float32Array>(&b, "attr1").value(0), 7.0);

    // Aggregate and zone counts per dataset.
    let total = |b: &RecordBatch| {
        col::<arrow_array::UInt32Array>(b, "count")
            .values()
            .iter()
            .sum::<u32>()
    };
    let r = call(
        &app,
        "POST",
        "/api/aggregate",
        Some(json!({ "rect": manhattan(), "level": 10, "datasets": ["bikes", "other"] })),
    )
    .await;
    assert_eq!(total(&r.arrow()), 4);
    let r = call(
        &app,
        "POST",
        "/api/zone-counts",
        Some(json!({ "datasets": ["bikes"] })),
    )
    .await;
    assert_eq!(total(&r.arrow()), 3);
    let r = call(
        &app,
        "POST",
        "/api/zone-counts",
        Some(json!({ "kinds": ["station"] })),
    )
    .await;
    assert_eq!(total(&r.arrow()), 2);

    // Delete by id, by age, then everything.
    let del = |body: Value| {
        let app = &app;
        async move {
            let r = call(app, "POST", "/api/delete", Some(body)).await;
            assert_eq!(
                r.status,
                StatusCode::OK,
                "{}",
                String::from_utf8_lossy(&r.body)
            );
            r.json()["deleted"].as_u64().unwrap()
        }
    };
    assert_eq!(
        del(json!({ "dataset": "bikes", "ids": ["s2", "zzz"] })).await,
        1
    );
    assert_eq!(
        del(json!({ "dataset": "bikes", "older_than": 1700000300 })).await,
        1
    );
    assert_eq!(del(json!({ "dataset": "other", "all": true })).await, 1);
    let r = call(&app, "GET", "/api/datasets", None).await;
    let ds = r.json()["datasets"].clone();
    assert_eq!(
        (ds[1]["count"].as_u64(), ds[2]["count"].as_u64()),
        (Some(1), Some(0))
    );
    assert!(ds[2]["last_update"].is_null());
    assert_eq!(
        call(&app, "GET", "/api/info", None).await.json()["points"],
        3001
    );
}

#[tokio::test]
async fn ingest_limits() {
    let app = app();
    let rows: Vec<Value> = (0..100_001)
        .map(|i| row(&i.to_string(), -73.9, 40.7))
        .collect();
    let r = call(
        &app,
        "POST",
        "/api/ingest",
        Some(json!({ "dataset": "big", "rows": rows })),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("100000"));
    // A full-size batch (over axum's default 2 MB body limit) is accepted.
    let rows: Vec<Value> = (0..30_000)
        .map(|i| row(&format!("id-{i}"), -73.9, 40.7))
        .collect();
    let r = call(
        &app,
        "POST",
        "/api/ingest",
        Some(json!({ "dataset": "big", "rows": rows })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["inserted"], 30_000);
}

#[tokio::test]
async fn ttl_sweep_expires_stale_objects() {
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
    let now = s2db_server::ingest::now_s() as f64;
    let req = |dataset: &str, ttl: Option<f64>| s2db_server::ingest::IngestRequest {
        dataset: dataset.into(),
        ttl_s: Some(ttl),
        rows: vec![
            s2db_server::ingest::IngestRow {
                id: "old".into(),
                lng: -73.9,
                lat: 40.7,
                ts: Some(now - 600.0),
                ..Default::default()
            },
            s2db_server::ingest::IngestRow {
                id: "new".into(),
                lng: -73.9,
                lat: 40.7,
                ts: Some(now),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    s2db_server::ingest::apply(&engine, &req("live", Some(60.0))).unwrap();
    s2db_server::ingest::apply(&engine, &req("static", None)).unwrap();
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task =
        s2db_server::feeds::spawn_expiry(engine.clone(), std::time::Duration::from_millis(20), rx);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    stop.send(true).unwrap();
    task.await.unwrap();
    let counts: Vec<(String, u64)> = engine
        .datasets()
        .into_iter()
        .map(|d| (d.name, d.count))
        .collect();
    assert_eq!(counts, vec![("live".into(), 1), ("static".into(), 2)]);
}

#[tokio::test]
async fn sim_dataset_is_reseeded_and_other_data_kept() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = |fresh, sim_objects| Config {
        db: dir.path().join("db"),
        fresh,
        sim_objects,
        tick_ms: 1000,
        zones: None,
    };
    {
        let (state, v) = bootstrap(&cfg(true, 100)).unwrap();
        assert_eq!(v.len(), 100);
        let req = s2db_server::ingest::IngestRequest {
            dataset: "keep".into(),
            rows: vec![s2db_server::ingest::IngestRow {
                id: "a".into(),
                lng: -73.9,
                lat: 40.7,
                ..Default::default()
            }],
            ..Default::default()
        };
        s2db_server::ingest::apply(&state.engine, &req).unwrap();
    }
    // Restart without --sim: the old simulation is removed, ingested data stays.
    let (state, v) = bootstrap(&cfg(false, 0)).unwrap();
    assert!(v.is_empty());
    assert_eq!(state.engine.len(), 1);
    drop(state);
    let (state, _) = bootstrap(&cfg(true, 0)).unwrap();
    assert_eq!(state.engine.len(), 0, "--fresh wipes everything");
}
