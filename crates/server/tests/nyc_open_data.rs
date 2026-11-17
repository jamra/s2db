//! The NYC Open Data loaders against a scripted mock Socrata server: paging with the keyset
//! cursor, retries on upstream errors, rows through the ingest path, idempotent reruns,
//! resume from a checkpoint, and failure without a crash on a bad request.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::Router;
use serde_json::Value;

use s2db_engine::{Engine, EngineOptions};
use s2db_server::loaders::{self, LoadOptions, LoadReport};

const P311: &str = include_str!("fixtures/nyc_open_data/nyc311_page.json");
const PCOL: &str = include_str!("fixtures/nyc_open_data/collisions_page.json");
const ERR400: &str = include_str!("fixtures/nyc_open_data/error_400.json");

#[derive(Default)]
struct Mock {
    /// Responses in order; an empty queue answers `[]`.
    script: VecDeque<(u16, String)>,
    /// (path, decoded query, X-App-Token) of every request.
    seen: Vec<(String, HashMap<String, String>, Option<String>)>,
}

type Shared = Arc<Mutex<Mock>>;

async fn resource(
    State(m): State<Shared>,
    axum::extract::Path(id): axum::extract::Path<String>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
) -> (StatusCode, String) {
    let query = url_decode_pairs(q.as_deref().unwrap_or(""));
    let token = headers
        .get("x-app-token")
        .map(|v| v.to_str().unwrap().to_string());
    let mut m = m.lock().unwrap();
    m.seen.push((id, query, token));
    let (status, body) = m.script.pop_front().unwrap_or((200, "[]".into()));
    (StatusCode::from_u16(status).unwrap(), body)
}

fn url_decode_pairs(q: &str) -> HashMap<String, String> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            let dec = |s: &str| {
                let s = s.replace('+', " ");
                let b = s.as_bytes();
                let mut out = Vec::new();
                let mut i = 0;
                while i < b.len() {
                    if b[i] == b'%' {
                        out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                        i += 3;
                    } else {
                        out.push(b[i]);
                        i += 1;
                    }
                }
                String::from_utf8(out).unwrap()
            };
            (dec(k), dec(v))
        })
        .collect()
}

async fn mock(script: Vec<(u16, String)>) -> (Shared, String) {
    let m: Shared = Arc::new(Mutex::new(Mock {
        script: script.into(),
        ..Mock::default()
    }));
    let app = Router::new()
        .route("/resource/{id}", get(resource))
        .with_state(m.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (m, url)
}

/// Splits a fixture array into pages of `n` rows (JSON text each).
fn pages(fixture: &str, n: usize) -> Vec<String> {
    let rows: Vec<Value> = serde_json::from_str(fixture).unwrap();
    rows.chunks(n)
        .map(|c| serde_json::to_string(c).unwrap())
        .collect()
}

fn opts(base: &str, db: &Path, extra: &[(&str, &str)]) -> LoadOptions {
    let mut o: HashMap<String, String> = [
        ("base_url", base),
        ("page", "8"),
        ("backoff_ms", "1"),
        ("start", "2025-01-01"),
        ("end", "2026-11-18"),
    ]
    .into_iter()
    .chain(extra.iter().copied())
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    o.entry("checkpoint".into())
        .or_insert_with(|| db.with_extension("ckpt").display().to_string());
    LoadOptions {
        db: Some(db.to_path_buf()),
        batch_size: 5,
        opts: o,
        ..LoadOptions::default()
    }
}

async fn run(name: &str, o: LoadOptions) -> anyhow::Result<LoadReport> {
    Ok(loaders::run(name, o).await?.expect("not skipped"))
}

#[tokio::test]
async fn nyc311_pages_retries_upserts_and_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let p = pages(P311, 8); // 14 rows: a full page of 8, then 6
    let (m, base) = mock(vec![
        (500, "oops".into()),
        (200, p[0].clone()),
        (429, "slow down".into()),
        (200, "<html>truncated".into()),
        (200, p[1].clone()),
    ])
    .await;

    let r = run("nyc311", opts(&base, &db, &[])).await.unwrap();
    // 14 rows, 2 without coordinates.
    assert_eq!((r.upserted, r.inserted, r.rejected), (12, 12, 0));

    {
        let m = m.lock().unwrap();
        assert_eq!(m.seen.len(), 5, "two pages, three retries");
        let (path, q1, _) = &m.seen[1];
        assert_eq!(path, "erm2-nwe9.json");
        assert_eq!(
            q1["$select"],
            "unique_key,created_date,complaint_type,descriptor,agency,latitude,longitude"
        );
        assert_eq!(q1["$order"], "created_date,unique_key");
        assert_eq!(q1["$limit"], "8");
        assert_eq!(
            q1["$where"],
            "created_date >= '2025-01-01' AND created_date < '2026-11-18'"
        );
        // The second page continues after the last row of the first.
        let first: Vec<Value> = serde_json::from_str(&p[0]).unwrap();
        let last = first.last().unwrap();
        let (d, k) = (
            last["created_date"].as_str().unwrap(),
            last["unique_key"].as_str().unwrap(),
        );
        assert!(
            m.seen[4].1["$where"].ends_with(&format!(
                "(created_date > '{d}' OR (created_date = '{d}' AND unique_key > '{k}'))"
            )),
            "{}",
            m.seen[4].1["$where"]
        );
    }

    // Rows went through the ingest path with their attributes.
    {
        let e = Engine::open(&db, EngineOptions::default()).unwrap();
        let ds = e.datasets();
        let d = ds.iter().find(|d| d.name == "nyc311").unwrap();
        assert_eq!((d.count, d.live), (12, false));
        let pts = e.all_points().unwrap();
        let p = pts
            .iter()
            .find(|p| e.external_id(p.id).unwrap().unwrap().1 == "70593835")
            .unwrap();
        assert_eq!(&*e.kind_name(p.kind), "Noise - Commercial");
        assert_eq!(&*e.route_name(p.route), "Loud Talking");
        assert_eq!(p.updated_at, 1_790_827_348); // 2026-10-01T00:02:28 EDT
        assert!((p.lat - 40.802219).abs() < 1e-5 && (p.lng + 73.964426).abs() < 1e-5);
    }

    // The checkpoint is at the end, so a rerun asks only for rows after it.
    m.lock().unwrap().seen.clear();
    let r = run("nyc311", opts(&base, &db, &[])).await.unwrap();
    assert_eq!(r.upserted, 0);
    let w = m.lock().unwrap().seen[0].1["$where"].clone();
    assert!(w.contains("unique_key > '70592855'"), "{w}");

    // restart=1 reloads the window: upserts, no duplicates.
    m.lock().unwrap().script.extend([(200, p[0].clone()), (200, p[1].clone())]);
    let r = run("nyc311", opts(&base, &db, &[("restart", "1")]))
        .await
        .unwrap();
    assert_eq!((r.upserted, r.inserted), (12, 0));
    let e = Engine::open(&db, EngineOptions::default()).unwrap();
    assert_eq!(e.len(), 12);
}

#[tokio::test]
async fn collisions_map_severity_and_factor() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let (_m, base) = mock(vec![(200, PCOL.to_string())]).await;
    // A page shorter than `page` ends the load.
    let r = run(
        "collisions",
        opts(&base, &db, &[("page", "100"), ("checkpoint", "none")]),
    )
    .await
    .unwrap();
    assert_eq!(r.inserted, 13);
    let e = Engine::open(&db, EngineOptions::default()).unwrap();
    let ds = e.datasets();
    let d = ds.iter().find(|d| d.name == "collisions").unwrap();
    assert_eq!(d.attrs, ["persons injured".to_string(), "persons killed".into()]);
    let mut kinds: HashMap<String, u32> = HashMap::new();
    for p in e.all_points().unwrap() {
        *kinds.entry(e.kind_name(p.kind).to_string()).or_default() += 1;
        if e.external_id(p.id).unwrap().unwrap().1 == "3c12b551867aa16731d0060e8c00cbb4" {
            assert_eq!(&*e.kind_name(p.kind), "fatal");
            assert_eq!(&*e.route_name(p.route), "Unsafe Speed");
            assert_eq!((p.attr1, p.attr2), (2.0, 2.0));
        }
    }
    assert_eq!(kinds["fatal"], 2);
    assert!(kinds["injury"] > 0 && kinds["property-only"] > 0);
}

#[tokio::test]
async fn upstream_errors_fail_the_load_without_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");

    // A 4xx is not retried.
    let (m, base) = mock(vec![(400, ERR400.to_string())]).await;
    let err = run("nyc311", opts(&base, &db, &[])).await.unwrap_err();
    assert!(err.to_string().contains("HTTP 400"), "{err}");
    assert_eq!(m.lock().unwrap().seen.len(), 1);

    // Persistent 5xx gives up after the retries.
    let (m, base) = mock(vec![(503, "down".into()); 10]).await;
    let err = run("collisions", opts(&base, &db, &[])).await.unwrap_err();
    assert!(err.to_string().contains("gave up"), "{err}");
    assert_eq!(m.lock().unwrap().seen.len(), 6);

    // Bad options are errors before any request.
    let (m, base) = mock(vec![]).await;
    assert!(run("nyc311", opts(&base, &db, &[("start", "2026-13-01")]))
        .await
        .is_err());
    assert!(run("nyc311", opts(&base, &db, &[("end", "2024-01-01")]))
        .await
        .is_err());
    assert!(m.lock().unwrap().seen.is_empty());
}

#[tokio::test]
async fn app_token_is_sent_as_a_header() {
    let dir = tempfile::tempdir().unwrap();
    let (m, base) = mock(vec![]).await;
    // Only this test sets the variable.
    std::env::set_var("SOCRATA_APP_TOKEN", "test-token");
    let r = run(
        "collisions",
        opts(&base, &dir.path().join("db"), &[("checkpoint", "none")]),
    )
    .await;
    std::env::remove_var("SOCRATA_APP_TOKEN");
    assert_eq!(r.unwrap().upserted, 0);
    let m = m.lock().unwrap();
    assert_eq!(m.seen[0].2.as_deref(), Some("test-token"));
    assert!(!m.seen[0].1.values().any(|v| v.contains("test-token")));
    assert!(loaders::list().contains("nyc311") && loaders::list().contains("collisions"));
}
