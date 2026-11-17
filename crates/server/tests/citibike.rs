//! The Citi Bike feeder end to end against a local fake of the GBFS feed
//! serving the recorded fixtures: upstream errors back off without crashing,
//! rows go through the ingest path, a kind-filtered `/api/knn` finds the
//! nearest station with a bike, and a station that leaves the feed is deleted.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use arrow_array::{Array, Float32Array, Float64Array, StringArray};
use arrow_ipc::reader::StreamReader;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};

use s2db_server::feeds::citibike::{self, Citibike};
use s2db_server::feeds::{self, FeedConfig, Feeder, Selection};
use s2db_server::{bootstrap, router, Config};

const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/citibike");

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{FIX}/{name}")).unwrap()
}

struct Upstream {
    base: String,
    status_calls: AtomicU32,
    drop_first_station: AtomicBool,
}

async fn discovery(State(u): State<Arc<Upstream>>) -> String {
    fixture("gbfs.json").replace("https://gbfs.lyft.com/gbfs/2.3/bkn", &u.base)
}

async fn status(State(u): State<Arc<Upstream>>) -> axum::response::Response {
    match u.status_calls.fetch_add(1, Ordering::SeqCst) {
        0 => (StatusCode::BAD_GATEWAY, "upstream down").into_response(),
        1 => "<html>not json</html>".into_response(),
        _ => {
            let mut v: Value = serde_json::from_str(&fixture("station_status.json")).unwrap();
            if u.drop_first_station.load(Ordering::SeqCst) {
                v["data"]["stations"].as_array_mut().unwrap().remove(0);
            }
            v.to_string().into_response()
        }
    }
}

async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..300 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

fn haversine_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, la2) = (a.1.to_radians(), b.1.to_radians());
    let dla = la2 - la1;
    let dlo = (b.0 - a.0).to_radians();
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * 6_371_008.8 * h.sqrt().asin()
}

#[tokio::test]
async fn feeds_fixtures_and_answers_nearest_bike() {
    // Fake GBFS upstream.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = Arc::new(Upstream {
        base: format!("http://{}", listener.local_addr().unwrap()),
        status_calls: AtomicU32::new(0),
        drop_first_station: AtomicBool::new(false),
    });
    let fake = Router::new()
        .route("/gbfs.json", get(discovery))
        .route(
            "/en/station_information.json",
            get(|| async { fixture("station_information.json") }),
        )
        .route(
            "/en/free_bike_status.json",
            get(|| async { fixture("free_bike_status.json") }),
        )
        .route("/en/station_status.json", get(status))
        .with_state(up.clone());
    let fake_task = tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });

    // s2db.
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s2db = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let feeder: Vec<Box<dyn Feeder>> =
        vec![Box::new(Citibike::new(format!("{}/gbfs.json", up.base)))];
    let running = feeds::start(
        engine.clone(),
        feeder,
        &FeedConfig {
            selection: Selection::Names(vec!["citibike".into()]),
            ttl: HashMap::new(),
            interval: HashMap::from([("citibike".into(), 1)]),
        },
    )
    .unwrap();

    let count = || {
        engine
            .datasets()
            .iter()
            .find(|d| d.name == "citibike")
            .map_or(0, |d| d.count)
    };
    // A 502 and a garbage body first: the feeder backs off and recovers.
    wait_until("40 stations", || count() == 40).await;
    assert!(up.status_calls.load(Ordering::SeqCst) >= 3);

    let http = reqwest::Client::new();
    let ds: Value = http
        .get(format!("{s2db}/api/datasets"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ds = ds["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "citibike")
        .unwrap()
        .clone();
    assert_eq!(ds["live"], true);
    assert_eq!(ds["ttl_s"], citibike::TTL_S);
    assert_eq!(ds["attrs"], json!(["bikes available", "docks available"]));

    // Nearest station with a bike, from Times Square.
    let here = (-73.9855, 40.7580);
    let resp = http
        .post(format!("{s2db}/api/knn"))
        .json(&json!({
            "lng": here.0, "lat": here.1, "k": 3,
            "datasets": ["citibike"],
            "kinds": citibike::RENTABLE,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.bytes().await.unwrap();
    let batch = StreamReader::try_new(body.as_ref(), None)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let col = |n: &str| batch.column_by_name(n).unwrap().clone();
    let kinds = col("kind");
    let kinds = kinds.as_any().downcast_ref::<StringArray>().unwrap();
    let bikes = col("attr1");
    let bikes = bikes.as_any().downcast_ref::<Float32Array>().unwrap();
    let dist = col("distance_m");
    let dist = dist.as_any().downcast_ref::<Float64Array>().unwrap();
    let names = col("route");
    let names = names.as_any().downcast_ref::<StringArray>().unwrap();
    assert_eq!(batch.num_rows(), 3);
    for i in 0..3 {
        assert!(citibike::RENTABLE.contains(&kinds.value(i)));
        assert!(bikes.value(i) >= 1.0);
    }
    assert!(dist.value(0) <= dist.value(1) && dist.value(1) <= dist.value(2));

    // Brute force over the fixtures agrees on the nearest rentable station.
    let info = citibike::parse_station_information(fixture("station_information.json").as_bytes())
        .unwrap()
        .items;
    let status = citibike::parse_station_status(fixture("station_status.json").as_bytes())
        .unwrap()
        .items;
    let best = status
        .iter()
        .filter(|s| citibike::RENTABLE.contains(&citibike::kind(s)))
        .map(|s| {
            let i = info.iter().find(|i| i.station_id == s.station_id).unwrap();
            (haversine_m(here, (i.lon, i.lat)), i.name.clone())
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .unwrap();
    assert_eq!(names.value(0), best.1);
    assert!(
        (dist.value(0) - best.0).abs() < 1.0,
        "{} vs {}",
        dist.value(0),
        best.0
    );

    // A station that leaves the feed is deleted on the next poll.
    up.drop_first_station.store(true, Ordering::SeqCst);
    wait_until("39 stations", || count() == 39).await;

    running.stop().await;
    server.abort();
    fake_task.abort();
}
