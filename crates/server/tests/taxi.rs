//! The `taxi` loader against small recorded TLC Parquet samples
//! (`tests/fixtures/taxi/`, see its README): schema mapping for both the 2009
//! and 2010 layouts, bad-row filtering, and a load through a real HTTP server
//! followed by dataset-filtered queries. No network.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow_array::cast::AsArray;
use arrow_array::types::{Float32Type, Float64Type, UInt16Type, UInt32Type};
use arrow_array::{ArrayRef, Float64Array, Int64Array, RecordBatch, TimestampMicrosecondArray};
use parquet::arrow::ArrowWriter;
use s2db_server::ingest::IngestRow;
use s2db_server::loaders::taxi::{self, ReadReport};
use s2db_server::loaders::{self, LoadOptions};
use s2db_server::{bootstrap, router, Config};

fn fixture(month: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "tests/fixtures/taxi/yellow_tripdata_{month}_sample.parquet"
    ))
}

fn read_all(path: &Path) -> anyhow::Result<(Vec<IngestRow>, ReadReport)> {
    let (mut rows, mut total) = (Vec::new(), ReadReport::default());
    taxi::read_parquet(path, "t", |r, rep| {
        rows.extend(r);
        total.read += rep.read;
        total.kept += rep.kept;
        total.bad_coords += rep.bad_coords;
        total.bad_time += rep.bad_time;
        true
    })?;
    Ok((rows, total))
}

/// UTC epoch seconds of the first instant of a month, from the loader's own
/// helpers (checked against known values in its unit tests).
fn month_start(s: &str) -> f64 {
    taxi::nyc_local_to_utc(taxi::parse_local(s).unwrap()) as f64
}

fn check_rows(rows: &[IngestRow], from: &str, to: &str) {
    let (lo, hi) = (month_start(from), month_start(to));
    let ids: HashSet<_> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids.len(), rows.len(), "external ids are unique");
    let kinds = ["cash", "credit", "no_charge", "dispute", "unknown"];
    for r in rows {
        assert!(taxi::in_nyc(r.lng, r.lat), "{r:?}");
        let ts = r.ts.unwrap();
        assert!((lo..hi).contains(&ts), "{r:?} outside {from}..{to}");
        assert!(kinds.contains(&r.kind.as_deref().unwrap()), "{r:?}");
        assert!(r.attr1.is_some_and(|d| d >= 0.0), "{r:?}");
        assert!(r.attr2.is_some(), "{r:?}");
    }
    // Most pickups are paid in cash or by card, and every row has a vendor.
    let paid = rows
        .iter()
        .filter(|r| matches!(r.kind.as_deref(), Some("cash" | "credit")))
        .count();
    assert!(paid * 10 > rows.len() * 9, "{paid} of {}", rows.len());
    assert!(rows
        .iter()
        .all(|r| r.route.as_deref().is_some_and(|v| !v.is_empty())));
}

#[test]
fn reads_the_2010_layout() {
    let (rows, rep) = read_all(&fixture("2010-01")).unwrap();
    assert_eq!(rep.read, 325);
    assert_eq!(rep.kept as usize, rows.len());
    assert_eq!(rep.kept + rep.skipped(), 325);
    // The fixture has 25 planted bad rows; the first 300 rows are unfiltered
    // and contain a few zero coordinates of their own.
    assert!((25..=40).contains(&rep.bad_coords), "{rep:?}");
    assert_eq!(rep.bad_time, 0);
    check_rows(&rows, "2010-01-01 00:00:00", "2010-02-01 00:00:00");
    let vendors: HashSet<_> = rows.iter().filter_map(|r| r.route.as_deref()).collect();
    assert!(
        vendors.iter().all(|v| ["CMT", "VTS", "DDS"].contains(v)),
        "{vendors:?}"
    );
    assert!(rows[0].id.starts_with("t:"));
}

#[test]
fn reads_the_2009_layout() {
    let (rows, rep) = read_all(&fixture("2009-01")).unwrap();
    assert_eq!(rep.read, 125);
    assert_eq!(rep.kept + rep.skipped(), 125);
    assert!((25..=35).contains(&rep.bad_coords), "{rep:?}");
    check_rows(&rows, "2009-01-01 00:00:00", "2009-02-01 00:00:00");
}

fn write_parquet(path: &Path, cols: Vec<(&str, ArrayRef)>) {
    let batch = RecordBatch::try_from_iter(cols).unwrap();
    let mut w =
        ArrowWriter::try_new(std::fs::File::create(path).unwrap(), batch.schema(), None).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
}

#[test]
fn timestamp_columns_numeric_codes_and_zone_only_files() {
    let dir = tempfile::tempdir().unwrap();
    // A later-style layout: naive timestamps, numeric payment codes.
    let p = dir.path().join("pickups.parquet");
    let t = taxi::parse_local("2010-07-01 12:00:00").unwrap() * 1_000_000;
    write_parquet(
        &p,
        vec![
            (
                "tpep_pickup_datetime",
                Arc::new(TimestampMicrosecondArray::from(vec![t, t, t])) as ArrayRef,
            ),
            (
                "pickup_longitude",
                Arc::new(Float64Array::from(vec![-73.98, 0.0, -73.95])),
            ),
            (
                "pickup_latitude",
                Arc::new(Float64Array::from(vec![40.75, 0.0, 40.78])),
            ),
            ("payment_type", Arc::new(Int64Array::from(vec![1, 2, 2]))),
        ],
    );
    let (rows, rep) = read_all(&p).unwrap();
    assert_eq!((rep.read, rep.kept, rep.bad_coords), (3, 2, 1));
    // Noon EDT is 16:00 UTC.
    assert_eq!(rows[0].ts, Some(1_278_000_000.0));
    assert_eq!(rows[0].kind.as_deref(), Some("credit"));
    assert_eq!(rows[1].kind.as_deref(), Some("cash"));
    assert_eq!(
        rows[1].id, "t:2",
        "ids are file row indices, skipped rows included"
    );
    assert_eq!((rows[0].route.clone(), rows[0].attr1), (None, None));

    // 2011+ files only have a zone id: refuse with a clear message.
    let p = dir.path().join("zones.parquet");
    write_parquet(
        &p,
        vec![(
            "PULocationID",
            Arc::new(Int64Array::from(vec![161])) as ArrayRef,
        )],
    );
    let err = read_all(&p).unwrap_err().to_string();
    assert!(err.contains("PULocationID"), "{err}");
}

async fn post(base: &str, path: &str, body: serde_json::Value) -> reqwest::Response {
    let r = reqwest::Client::new()
        .post(format!("{base}{path}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{path}: {}", r.status());
    r
}

async fn arrow(r: reqwest::Response) -> RecordBatch {
    let bytes = r.bytes().await.unwrap();
    let mut rd =
        arrow_ipc::reader::StreamReader::try_new(std::io::Cursor::new(bytes), None).unwrap();
    rd.next().unwrap().unwrap()
}

#[tokio::test]
async fn loads_fixtures_through_the_server() {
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
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = format!("http://{addr}");

    let opts = |month: &str, extra: &[(&str, &str)]| {
        let mut o = HashMap::from([(
            "file".to_string(),
            fixture(month).to_string_lossy().into_owned(),
        )]);
        o.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        LoadOptions {
            server: base.clone(),
            batch_size: 100,
            opts: o,
            ..LoadOptions::default()
        }
    };
    let (want, _) = read_all(&fixture("2010-01")).unwrap();
    let r = loaders::run("taxi", opts("2010-01", &[]))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (r.upserted, r.inserted, r.rejected),
        (want.len() as u64, want.len() as u64, 0)
    );
    // Re-running upserts the same ids; `rows` caps the load.
    let r = loaders::run("taxi", opts("2010-01", &[("rows", "50")]))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((r.upserted, r.inserted), (50, 0));
    // The 2009 sample has its own id prefix, so it adds objects.
    let (want09, _) = read_all(&fixture("2009-01")).unwrap();
    let r = loaders::run("taxi", opts("2009-01", &[("rows", "all")]))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.inserted, want09.len() as u64);

    let ds = engine.datasets();
    let taxi_ds = ds.iter().find(|d| d.name == "taxi").unwrap();
    assert_eq!(taxi_ds.count, (want.len() + want09.len()) as u64);
    assert!(!taxi_ds.live);
    assert_eq!(taxi_ds.attrs[0], "trip distance (mi)");
    // Historical timestamps are kept as-is (no TTL), latest in Jan 2010.
    let last = taxi_ds.last_update.unwrap() as f64;
    assert!(
        (month_start("2010-01-01 00:00:00")..month_start("2010-02-01 00:00:00")).contains(&last)
    );

    // Points over Manhattan, filtered to the dataset.
    let manhattan =
        serde_json::json!({"west": -74.03, "south": 40.69, "east": -73.90, "north": 40.88});
    let b = arrow(
        post(
            &base,
            "/api/points",
            serde_json::json!({"rect": manhattan, "datasets": ["taxi"]}),
        )
        .await,
    )
    .await;
    assert!(b.num_rows() > 200, "{} rows", b.num_rows());
    let kind = b.column_by_name("kind").unwrap().as_string::<i32>();
    assert!(kind
        .iter()
        .all(|k| ["cash", "credit", "no_charge", "dispute", "unknown"].contains(&k.unwrap())));
    let dist = b
        .column_by_name("attr1")
        .unwrap()
        .as_primitive::<Float32Type>();
    assert!(dist.values().iter().any(|d| *d > 0.0));

    // Dataset-filtered kNN near Times Square.
    let b = arrow(
        post(
            &base,
            "/api/knn",
            serde_json::json!({"lng": -73.9855, "lat": 40.7580, "k": 5, "datasets": ["taxi"], "kinds": ["credit"]}),
        )
        .await,
    )
    .await;
    assert_eq!(b.num_rows(), 5);
    let d = b
        .column_by_name("distance_m")
        .unwrap()
        .as_primitive::<Float64Type>();
    assert!(d.values().windows(2).all(|w| w[0] <= w[1]));
    assert!(d.value(0) < 2000.0, "{}", d.value(0));
    let id = taxi_ds.id;
    let dsc = b
        .column_by_name("dataset")
        .unwrap()
        .as_primitive::<UInt16Type>();
    assert!(dsc.values().iter().all(|v| *v == id));
    let ts = b
        .column_by_name("updated_at")
        .unwrap()
        .as_primitive::<UInt32Type>();
    assert!(ts
        .values()
        .iter()
        .all(|t| (1_230_000_000..1_265_000_000).contains(t)));
    server.abort();
}
