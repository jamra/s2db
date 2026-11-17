//! The feeder and loader frameworks end to end: a feeder runs, writes
//! through the ingest path and stops; a missing key skips a feeder; a loader
//! posts batches to a real HTTP server and also writes in-process.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use s2db_engine::{Engine, EngineOptions};
use s2db_server::feeds::{
    self, BoxFuture, DatasetSpec, FeedConfig, FeedContext, Feeder, Selection,
};
use s2db_server::ingest::IngestRow;
use s2db_server::loaders::{self, LoadOptions};
use s2db_server::{bootstrap, router, Config};

fn engine() -> (tempfile::TempDir, Arc<Engine>) {
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::open(
        dir.path().join("db"),
        EngineOptions {
            fresh: true,
            disable_wal: true,
        },
    )
    .unwrap();
    (dir, Arc::new(e))
}

/// Needs a key that is never set.
struct Keyed;

impl Feeder for Keyed {
    fn name(&self) -> &'static str {
        "keyed"
    }
    fn dataset(&self) -> DatasetSpec {
        DatasetSpec {
            name: "keyed",
            label: "",
            ttl_s: Some(30),
            attrs: ["", ""],
        }
    }
    fn required_env(&self) -> &'static [&'static str] {
        &["S2DB_TEST_KEY_THAT_IS_NEVER_SET"]
    }
    fn poll<'a>(&'a mut self, _: &'a FeedContext) -> BoxFuture<'a, anyhow::Result<Vec<IngestRow>>> {
        Box::pin(async { panic!("must not run without its key") })
    }
}

/// Fails its first two polls, then succeeds: errors must not kill the loop.
#[derive(Default)]
struct Flaky {
    polls: u32,
}

impl Feeder for Flaky {
    fn name(&self) -> &'static str {
        "flaky"
    }
    fn dataset(&self) -> DatasetSpec {
        DatasetSpec {
            name: "flaky",
            label: "Flaky",
            ttl_s: None,
            attrs: ["", ""],
        }
    }
    fn poll<'a>(&'a mut self, _: &'a FeedContext) -> BoxFuture<'a, anyhow::Result<Vec<IngestRow>>> {
        Box::pin(async move {
            self.polls += 1;
            if self.polls <= 2 {
                anyhow::bail!("upstream down (poll {})", self.polls);
            }
            Ok(vec![IngestRow {
                id: "x".into(),
                lng: -73.9,
                lat: 40.7,
                ..Default::default()
            }])
        })
    }
}

#[tokio::test]
async fn feeders_run_skip_and_stop() {
    let (_d, engine) = engine();
    let available: Vec<Box<dyn Feeder>> = vec![
        Box::new(feeds::example::Example::default()),
        Box::new(Keyed),
        Box::new(Flaky::default()),
    ];
    let cfg = FeedConfig {
        selection: Selection::Names(vec!["example".into(), "keyed".into(), "flaky".into()]),
        ttl: HashMap::from([("example".into(), 5)]),
        interval: HashMap::from([("example".into(), 1), ("flaky".into(), 1)]),
    };
    let running = feeds::start(engine.clone(), available, &cfg).unwrap();
    assert_eq!(
        running.names(),
        vec!["example", "flaky"],
        "keyed is skipped"
    );
    tokio::time::sleep(Duration::from_millis(3500)).await;
    running.stop().await;

    let info = engine.datasets();
    let example = info.iter().find(|d| d.name == "example").unwrap();
    assert_eq!(example.count, feeds::example::POINTS as u64);
    assert_eq!(example.ttl_s, Some(5), "TTL override applied");
    assert_eq!(example.label, "Demo feeder");
    let flaky = info.iter().find(|d| d.name == "flaky").unwrap();
    assert_eq!(flaky.count, 1, "recovered after failed polls");
    assert!(info.iter().all(|d| d.name != "keyed"));
}

#[tokio::test]
async fn feed_selection_errors_and_defaults() {
    let (_d, engine) = engine();
    let bad = FeedConfig {
        selection: Selection::Names(vec!["nope".into()]),
        ..FeedConfig::default()
    };
    let err = feeds::start(engine.clone(), feeds::registry(), &bad)
        .err()
        .unwrap();
    assert!(err.to_string().contains("available: example"), "{err}");
    let bad_ttl = FeedConfig {
        ttl: HashMap::from([("nope".into(), 1)]),
        ..FeedConfig::default()
    };
    assert!(feeds::start(engine.clone(), feeds::registry(), &bad_ttl).is_err());
    // `all` only starts default-enabled feeders (the example is not one).
    // Not the whole registry: real sources would reach the network.
    let only_example: Vec<Box<dyn Feeder>> = vec![Box::new(feeds::example::Example::default())];
    let all = feeds::start(engine.clone(), only_example, &FeedConfig::default()).unwrap();
    assert!(all.names().is_empty());
    all.stop().await;
}

#[tokio::test]
async fn loader_posts_to_a_running_server_and_writes_in_process() {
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

    let opts = |rows: &str| LoadOptions {
        server: format!("http://{addr}"),
        batch_size: 300,
        opts: HashMap::from([("rows".to_string(), rows.to_string())]),
        ..LoadOptions::default()
    };
    let r = loaders::run("example", opts("1000"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((r.upserted, r.inserted, r.batches), (1000, 1000, 4));
    // Re-running upserts by external id: nothing new.
    let r = loaders::run(
        "example",
        LoadOptions {
            limit: Some(500),
            ..opts("1000")
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!((r.upserted, r.inserted), (500, 0));
    let ds = engine.datasets();
    assert_eq!(
        (ds[0].name.as_str(), ds[0].count, ds[0].live),
        ("example_static", 1000, false)
    );
    assert_eq!(ds[0].attrs[0], "row");
    // --replace empties the dataset first.
    let r = loaders::run(
        "example",
        LoadOptions {
            replace: true,
            ..opts("10")
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(r.inserted, 10);
    assert_eq!(engine.datasets()[0].count, 10);
    server.abort();

    // Unknown loaders and options are errors.
    assert!(loaders::run("nope", LoadOptions::default()).await.is_err());
    let bad = LoadOptions {
        opts: HashMap::from([("x".into(), "1".into())]),
        ..LoadOptions::default()
    };
    assert!(loaders::run("example", bad).await.is_err());

    // In-process into a database nobody else has open.
    let db = tempfile::tempdir().unwrap();
    let r = loaders::run(
        "example",
        LoadOptions {
            db: Some(db.path().join("db")),
            ..opts("50")
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(r.inserted, 50);
    let e = Engine::open(db.path().join("db"), EngineOptions::default()).unwrap();
    assert_eq!(e.len(), 50);
    assert!(loaders::list().contains("example"));
}
