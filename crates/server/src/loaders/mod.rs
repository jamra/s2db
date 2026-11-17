//! Historical bulk loaders: `s2db-server load <source>`.
//!
//! # Adding a source
//!
//! 1. Create `loaders/<source>.rs` with a type implementing [`Loader`]. Its
//!    [`Loader::run`] streams the source (page by page, row group by row
//!    group; never the whole file in memory) and calls [`LoadContext::push`]
//!    per row. Stop early when [`LoadContext::done`] says the `--limit` is hit.
//! 2. Add `pub mod <source>;` below and one line to [`registry`].
//! 3. Add the dataset's row to CONTRACT.md.
//!
//! Rows are batched (`--batch-size`, default 10000) and written through the
//! same path as `/api/ingest`: over HTTP to a running server (`--server`,
//! the default), or in-process into a database the server is not using
//! (`--db`). Upserts are keyed by external id, so re-running a load does not
//! duplicate rows, and nothing holds a per-row id map in memory.

pub mod example;
pub mod nyc_open_data;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context as _};
use serde_json::json;

use s2db_engine::{DatasetUpdate, Engine, EngineOptions};

use crate::feeds::{http_client, redact, BoxFuture, DatasetSpec};
use crate::ingest::{self, IngestReply, IngestRequest, IngestRow};

/// Every loader compiled into the server. Each source adds one line here.
pub fn registry() -> Vec<Box<dyn Loader>> {
    vec![
        Box::new(example::Example),
        Box::new(nyc_open_data::Socrata(&nyc_open_data::NYC311)),
        Box::new(nyc_open_data::Socrata(&nyc_open_data::COLLISIONS)),
    ]
}

pub trait Loader: Send {
    /// Name used on the command line.
    fn name(&self) -> &'static str;

    /// One line for `load --list`.
    fn about(&self) -> &'static str;

    fn dataset(&self) -> DatasetSpec;

    /// Accepted `--opt key=value` keys, each with a short description.
    fn options(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    /// Env vars that must be set. If any is missing the load is skipped with
    /// one log line (exit status 0). Read them with [`LoadContext::secret`].
    fn required_env(&self) -> &'static [&'static str] {
        &[]
    }

    fn run<'a>(&'a mut self, ctx: &'a mut LoadContext) -> BoxFuture<'a, anyhow::Result<()>>;
}

/// Command-line options shared by every loader.
#[derive(Clone, Debug)]
pub struct LoadOptions {
    /// Base URL of a running server (used unless `db` is set).
    pub server: String,
    /// Write in-process into this database instead (the server must not be running on it).
    pub db: Option<PathBuf>,
    pub batch_size: usize,
    /// Stop after this many rows.
    pub limit: Option<u64>,
    /// Empty the dataset before loading.
    pub replace: bool,
    /// Loader-specific `key=value` options.
    pub opts: HashMap<String, String>,
}

impl Default for LoadOptions {
    fn default() -> Self {
        LoadOptions {
            server: "http://127.0.0.1:8080".into(),
            db: None,
            batch_size: 10_000,
            limit: None,
            replace: false,
            opts: HashMap::new(),
        }
    }
}

/// Totals of one load.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadReport {
    pub upserted: u64,
    pub inserted: u64,
    pub rejected: u64,
    pub batches: u64,
}

enum Sink {
    Http { url: String },
    Engine(Arc<Engine>),
}

/// What a running loader gets: options, an HTTP client for downloads, its
/// keys, and the batched write path.
pub struct LoadContext {
    pub http: reqwest::Client,
    sink: Sink,
    spec: DatasetSpec,
    opts: HashMap<String, String>,
    secrets: HashMap<&'static str, String>,
    batch_size: usize,
    limit: Option<u64>,
    buf: Vec<IngestRow>,
    pushed: u64,
    sent_meta: bool,
    pub report: LoadReport,
    started: Instant,
}

impl LoadContext {
    /// A loader-specific option.
    pub fn opt(&self, key: &str) -> Option<&str> {
        self.opts.get(key).map(String::as_str)
    }

    /// A loader-specific option parsed as `T`, or `default` when absent.
    pub fn opt_or<T: std::str::FromStr>(&self, key: &str, default: T) -> anyhow::Result<T>
    where
        T::Err: std::fmt::Display,
    {
        match self.opt(key) {
            None => Ok(default),
            Some(v) => v
                .parse()
                .map_err(|e| anyhow::anyhow!("--opt {key}={v}: {e}")),
        }
    }

    /// The value of a [`Loader::required_env`] variable. Never log it.
    pub fn secret(&self, var: &str) -> &str {
        self.secrets.get(var).map(String::as_str).unwrap_or("")
    }

    /// An optional env var (e.g. an app token), `None` when unset or empty.
    pub fn env(&self, var: &str) -> Option<String> {
        std::env::var(var).ok().filter(|v| !v.is_empty())
    }

    /// Replaces key values in `text` with `***`.
    pub fn redact(&self, text: &str) -> String {
        redact(text, self.secrets.values())
    }

    pub fn limit(&self) -> Option<u64> {
        self.limit
    }

    /// Rows accepted by [`LoadContext::push`] so far.
    pub fn pushed(&self) -> u64 {
        self.pushed
    }

    /// True once `--limit` rows have been pushed.
    pub fn done(&self) -> bool {
        self.limit.is_some_and(|l| self.pushed >= l)
    }

    /// Queues one row, sending a batch when it is full. Rows past the limit are ignored.
    pub async fn push(&mut self, row: IngestRow) -> anyhow::Result<()> {
        if self.done() {
            return Ok(());
        }
        self.pushed += 1;
        self.buf.push(row);
        if self.buf.len() >= self.batch_size {
            self.flush().await?;
        }
        Ok(())
    }

    /// Sends queued rows.
    pub async fn flush(&mut self) -> anyhow::Result<()> {
        if self.buf.is_empty() && self.sent_meta {
            return Ok(());
        }
        let rows = std::mem::take(&mut self.buf);
        let mut req = IngestRequest {
            dataset: self.spec.name.to_string(),
            rows,
            ..IngestRequest::default()
        };
        if !self.sent_meta {
            req.label = Some(self.spec.label.to_string());
            req.ttl_s = Some(self.spec.ttl_s.map(f64::from));
            req.attrs = Some(self.spec.attrs.map(str::to_string));
        }
        let reply = self.send(&req).await?;
        self.sent_meta = true;
        self.report.upserted += reply.upserted;
        self.report.inserted += reply.inserted;
        self.report.rejected += reply.rejected;
        self.report.batches += 1;
        if let Some(e) = reply.errors.first() {
            tracing::debug!("rejected row {}: {}", e.index, e.error);
        }
        if self.report.batches.is_multiple_of(10) {
            tracing::info!(
                "{}: {} rows written ({} rejected) in {:.0?}",
                self.spec.name,
                self.report.upserted,
                self.report.rejected,
                self.started.elapsed()
            );
        }
        Ok(())
    }

    async fn send(&self, req: &IngestRequest) -> anyhow::Result<IngestReply> {
        match &self.sink {
            Sink::Engine(engine) => {
                let (engine, req) = (engine.clone(), req.clone());
                Ok(tokio::task::spawn_blocking(move || ingest::apply(&engine, &req)).await??)
            }
            Sink::Http { url } => {
                let url = format!("{url}/api/ingest");
                let mut wait = Duration::from_secs(2);
                for attempt in 1.. {
                    let res = self.http.post(&url).json(req).send().await;
                    let retry = match res {
                        Ok(r) if r.status().is_success() => return Ok(r.json().await?),
                        Ok(r) if r.status().is_client_error() => {
                            bail!(
                                "{url}: HTTP {}: {}",
                                r.status(),
                                r.text().await.unwrap_or_default()
                            )
                        }
                        Ok(r) => format!("HTTP {}", r.status()),
                        Err(e) => e.to_string(),
                    };
                    if attempt >= 4 {
                        bail!("{url}: {retry} (gave up after {attempt} attempts)");
                    }
                    tracing::warn!("{url}: {retry}; retrying in {wait:?}");
                    tokio::time::sleep(wait).await;
                    wait *= 2;
                }
                unreachable!()
            }
        }
    }

    async fn clear(&self) -> anyhow::Result<u64> {
        match &self.sink {
            Sink::Engine(engine) => Ok(match engine.dataset_id(self.spec.name) {
                Some(id) => engine.clear_dataset(id)?,
                None => 0,
            }),
            Sink::Http { url } => {
                let r = self
                    .http
                    .post(format!("{url}/api/delete"))
                    .json(&json!({ "dataset": self.spec.name, "all": true }))
                    .send()
                    .await?;
                match r.status() {
                    s if s.is_success() => {
                        let v: serde_json::Value = r.json().await?;
                        Ok(v["deleted"].as_u64().unwrap_or(0))
                    }
                    // Unknown dataset: nothing to replace.
                    reqwest::StatusCode::BAD_REQUEST => Ok(0),
                    s => bail!("delete: HTTP {s}"),
                }
            }
        }
    }
}

/// One line per loader, for `load --list`.
pub fn list() -> String {
    let mut out = String::new();
    for l in registry() {
        out.push_str(&format!(
            "{:<12} {} (dataset {})\n",
            l.name(),
            l.about(),
            l.dataset().name
        ));
        for (k, d) in l.options() {
            out.push_str(&format!("    --opt {k}=...  {d}\n"));
        }
        for v in l.required_env() {
            out.push_str(&format!("    needs env {v}\n"));
        }
    }
    out
}

/// Runs loader `name`. Returns `None` if it was skipped for a missing key.
pub async fn run(name: &str, opts: LoadOptions) -> anyhow::Result<Option<LoadReport>> {
    let mut loader = registry()
        .into_iter()
        .find(|l| l.name() == name)
        .with_context(|| {
            let names: Vec<_> = registry().iter().map(|l| l.name()).collect();
            format!("unknown loader {name:?}; available: {}", names.join(", "))
        })?;
    let known: Vec<&str> = loader.options().iter().map(|(k, _)| *k).collect();
    if let Some(k) = opts.opts.keys().find(|k| !known.contains(&k.as_str())) {
        bail!(
            "loader {name} has no option {k:?}; options: {}",
            known.join(", ")
        );
    }
    let mut secrets = HashMap::new();
    let missing: Vec<&str> = loader
        .required_env()
        .iter()
        .copied()
        .filter(|var| match std::env::var(var) {
            Ok(v) if !v.is_empty() => {
                secrets.insert(*var, v);
                false
            }
            _ => true,
        })
        .collect();
    if !missing.is_empty() {
        tracing::warn!(
            "loader {name}: skipped, {} not set in the environment",
            missing.join(", ")
        );
        return Ok(None);
    }

    let spec = loader.dataset();
    let sink = match &opts.db {
        Some(path) => {
            let engine = Engine::open(path, EngineOptions::default())?;
            engine.register_dataset(spec.name, DatasetUpdate::default())?;
            Sink::Engine(Arc::new(engine))
        }
        None => Sink::Http {
            url: opts.server.trim_end_matches('/').to_string(),
        },
    };
    let mut ctx = LoadContext {
        http: http_client(),
        sink,
        spec: spec.clone(),
        opts: opts.opts.clone(),
        secrets,
        batch_size: opts.batch_size.clamp(1, ingest::MAX_ROWS),
        limit: opts.limit,
        buf: Vec::new(),
        pushed: 0,
        sent_meta: false,
        report: LoadReport::default(),
        started: Instant::now(),
    };
    if opts.replace {
        let n = ctx.clear().await?;
        tracing::info!("{}: removed {n} existing objects", spec.name);
    }
    tracing::info!("loader {name}: loading into dataset {}", spec.name);
    let result = loader.run(&mut ctx).await;
    if let Err(e) = result {
        bail!("loader {name}: {}", ctx.redact(&format!("{e:#}")));
    }
    ctx.flush().await?;
    let r = ctx.report;
    tracing::info!(
        "loader {name}: done, {} rows written ({} new, {} rejected) in {:.1?}",
        r.upserted,
        r.inserted,
        r.rejected,
        ctx.started.elapsed()
    );
    Ok(Some(r))
}

/// Parses repeated `--opt key=value` arguments.
pub fn parse_opts(pairs: &[String]) -> anyhow::Result<HashMap<String, String>> {
    pairs
        .iter()
        .map(|p| {
            p.split_once('=')
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .with_context(|| format!("--opt expects key=value, got {p:?}"))
        })
        .collect()
}
