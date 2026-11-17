//! Live feeders: in-process sources that write through [`crate::ingest`].
//!
//! # Adding a source
//!
//! 1. Create `feeds/<source>.rs` with a type implementing [`Feeder`].
//!    - Poll-based sources implement [`Feeder::poll`] (one fetch → rows); the
//!      default [`Feeder::run`] calls it every interval and ingests the rows.
//!    - Streaming sources (websockets) override [`Feeder::run`] and call
//!      [`FeedContext::ingest`] themselves, returning when
//!      [`FeedContext::shutdown`] fires.
//! 2. Add `pub mod <source>;` below and one line to [`registry`].
//! 3. Add the dataset's row to CONTRACT.md (*Objects and datasets*).
//!
//! The supervisor ([`start`]) handles everything else: `--feeds` selection,
//! required env keys (missing → one log line, feeder skipped), dataset
//! registration with TTL/interval overrides, restarts with backoff, and
//! redacting key values from logged errors. Keys are read from the
//! environment only; never log or print them (use [`FeedContext::secret`]).

pub mod ais;
pub mod citibike;
pub mod example;
pub mod mta_bus;
pub mod opensky;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use s2db_engine::{DatasetUpdate, Engine};

use crate::ingest::{self, IngestReply, IngestRequest, IngestRow};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Every feeder compiled into the server. Each source adds one line here.
pub fn registry() -> Vec<Box<dyn Feeder>> {
    vec![
        Box::new(example::Example::default()),
        Box::new(citibike::Citibike::default()),
        Box::new(mta_bus::MtaBus::default()),
        Box::new(ais::Ais::default()),
        Box::new(opensky::OpenSky::default()),
    ]
}

/// The dataset a feeder or loader writes, and its default metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct DatasetSpec {
    /// Dataset name (`[a-z0-9][a-z0-9_-]{0,31}`).
    pub name: &'static str,
    /// Display name.
    pub label: &'static str,
    /// Default TTL in seconds for live datasets (`None` = static).
    pub ttl_s: Option<u32>,
    /// Labels of attr1 / attr2 (`""` when unused).
    pub attrs: [&'static str; 2],
}

/// A live data source.
pub trait Feeder: Send + 'static {
    /// Name used in `--feeds`, overrides and logs. Usually the dataset name.
    fn name(&self) -> &'static str;

    fn dataset(&self) -> DatasetSpec;

    /// Env vars that must be set (API keys). If any is missing or empty the
    /// feeder is skipped with one log line. Read them with [`FeedContext::secret`].
    fn required_env(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether `--feeds all` (the default) includes this feeder.
    fn default_enabled(&self) -> bool {
        true
    }

    /// Poll interval unless overridden with `--feed-interval name=secs`.
    fn default_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    /// One fetch: the rows to upsert. Errors are logged and retried next interval.
    fn poll<'a>(
        &'a mut self,
        _ctx: &'a FeedContext,
    ) -> BoxFuture<'a, anyhow::Result<Vec<IngestRow>>> {
        Box::pin(async { anyhow::bail!("feeder implements neither poll nor run") })
    }

    /// Runs until [`FeedContext::shutdown`]. The default polls every
    /// [`FeedContext::interval`]. An `Err` makes the supervisor restart it
    /// after a backoff; `Ok` means the feeder is done.
    fn run<'a>(&'a mut self, ctx: &'a FeedContext) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            loop {
                match self.poll(ctx).await {
                    Ok(rows) => {
                        let r = ctx.ingest(rows).await?;
                        tracing::debug!(
                            "feed {}: {} rows ({} new, {} rejected)",
                            ctx.name(),
                            r.upserted,
                            r.inserted,
                            r.rejected
                        );
                    }
                    Err(e) => tracing::warn!(
                        "feed {}: poll failed: {}",
                        ctx.name(),
                        ctx.redact(&format!("{e:#}"))
                    ),
                }
                if !ctx.sleep(ctx.interval()).await {
                    return Ok(());
                }
            }
        })
    }
}

/// What a running feeder gets: the write path, an HTTP client, its keys,
/// its interval and the shutdown signal.
pub struct FeedContext {
    engine: Arc<Engine>,
    name: &'static str,
    dataset: &'static str,
    interval: Duration,
    secrets: HashMap<&'static str, String>,
    shutdown: watch::Receiver<bool>,
    pub http: reqwest::Client,
}

impl FeedContext {
    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn dataset(&self) -> &'static str {
        self.dataset
    }

    pub fn engine(&self) -> &Arc<Engine> {
        &self.engine
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// The value of a [`Feeder::required_env`] variable. Never log it.
    pub fn secret(&self, var: &str) -> &str {
        self.secrets.get(var).map(String::as_str).unwrap_or("")
    }

    /// An optional env var (e.g. optional credentials), `None` when unset or empty.
    pub fn env(&self, var: &str) -> Option<String> {
        std::env::var(var).ok().filter(|v| !v.is_empty())
    }

    /// Replaces every key value in `text` with `***` (for error messages
    /// that may contain request URLs).
    pub fn redact(&self, text: &str) -> String {
        redact(text, self.secrets.values())
    }

    /// Upserts rows into this feeder's dataset through [`ingest::apply`],
    /// in batches of at most [`ingest::MAX_ROWS`]. Returns the summed reply.
    pub async fn ingest(&self, rows: Vec<IngestRow>) -> anyhow::Result<IngestReply> {
        let mut total = IngestReply {
            dataset: self.dataset.to_string(),
            dataset_id: 0,
            upserted: 0,
            inserted: 0,
            rejected: 0,
            errors: Vec::new(),
        };
        let mut rows = rows;
        while !rows.is_empty() {
            let rest = rows.split_off(rows.len().min(ingest::MAX_ROWS));
            let req = IngestRequest {
                dataset: self.dataset.to_string(),
                rows,
                ..IngestRequest::default()
            };
            let engine = self.engine.clone();
            let r = tokio::task::spawn_blocking(move || ingest::apply(&engine, &req))
                .await
                .context("ingest task")??;
            total.dataset_id = r.dataset_id;
            total.upserted += r.upserted;
            total.inserted += r.inserted;
            total.rejected += r.rejected;
            if total.errors.is_empty() {
                total.errors = r.errors;
            }
            rows = rest;
        }
        if let Some(e) = total.errors.first() {
            tracing::debug!("feed {}: rejected row {}: {}", self.name, e.index, e.error);
        }
        Ok(total)
    }

    /// Sleeps for `d`; returns false (early) if shutdown was requested.
    pub async fn sleep(&self, d: Duration) -> bool {
        if self.is_shutdown() {
            return false;
        }
        tokio::select! {
            _ = tokio::time::sleep(d) => !self.is_shutdown(),
            _ = self.shutdown() => false,
        }
    }

    pub fn is_shutdown(&self) -> bool {
        *self.shutdown.borrow()
    }

    /// Completes when shutdown is requested (for `tokio::select!` in streams).
    pub async fn shutdown(&self) {
        let mut rx = self.shutdown.clone();
        let _ = rx.wait_for(|stop| *stop).await;
    }
}

pub fn redact<'a>(text: &str, secrets: impl IntoIterator<Item = &'a String>) -> String {
    let mut out = text.to_string();
    for s in secrets {
        if !s.is_empty() {
            out = out.replace(s.as_str(), "***");
        }
    }
    out
}

/// Which feeders to run: `all` (default-enabled ones), `none`, or names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    All,
    None,
    Names(Vec<String>),
}

impl std::str::FromStr for Selection {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s.trim() {
            "" | "none" => Ok(Selection::None),
            "all" => Ok(Selection::All),
            list => Ok(Selection::Names(
                list.split(',')
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty())
                    .collect(),
            )),
        }
    }
}

/// Parses `name=secs,name=secs` (for `--feed-ttl` / `--feed-interval`).
pub fn parse_overrides(s: &str) -> Result<HashMap<String, u32>, String> {
    let mut out = HashMap::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (name, secs) = part
            .split_once('=')
            .ok_or_else(|| format!("expected name=seconds, got {part:?}"))?;
        let secs: u32 = secs
            .trim()
            .parse()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| format!("{part:?}: seconds must be a positive integer"))?;
        out.insert(name.trim().to_string(), secs);
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub struct FeedConfig {
    pub selection: Selection,
    /// TTL overrides by feeder name.
    pub ttl: HashMap<String, u32>,
    /// Interval overrides by feeder name.
    pub interval: HashMap<String, u32>,
}

impl Default for FeedConfig {
    fn default() -> Self {
        FeedConfig {
            selection: Selection::All,
            ttl: HashMap::new(),
            interval: HashMap::new(),
        }
    }
}

/// Handle to the running feeders.
pub struct Feeds {
    pub tasks: Vec<(&'static str, JoinHandle<()>)>,
    stop: watch::Sender<bool>,
}

impl Feeds {
    /// Names of the feeders that started.
    pub fn names(&self) -> Vec<&'static str> {
        self.tasks.iter().map(|(n, _)| *n).collect()
    }

    /// Signals every feeder to stop and waits for them.
    pub async fn stop(self) {
        let _ = self.stop.send(true);
        for (name, task) in self.tasks {
            if tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .is_err()
            {
                tracing::warn!("feed {name}: did not stop within 5 s");
            }
        }
    }
}

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("s2db/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .expect("http client")
}

/// Selects, registers and spawns feeders. Unknown names in the selection or
/// the overrides are an error; a feeder with a missing key is skipped.
pub fn start(
    engine: Arc<Engine>,
    available: Vec<Box<dyn Feeder>>,
    cfg: &FeedConfig,
) -> anyhow::Result<Feeds> {
    let names: Vec<&str> = available.iter().map(|f| f.name()).collect();
    let mentioned = match &cfg.selection {
        Selection::Names(n) => n.clone(),
        _ => Vec::new(),
    };
    for n in mentioned
        .iter()
        .chain(cfg.ttl.keys())
        .chain(cfg.interval.keys())
    {
        if !names.contains(&n.as_str()) {
            anyhow::bail!("unknown feed {n:?}; available: {}", names.join(", "));
        }
    }

    let (stop, shutdown) = watch::channel(false);
    let http = http_client();
    let mut tasks = Vec::new();
    for mut feeder in available {
        let name = feeder.name();
        let selected = match &cfg.selection {
            Selection::All => feeder.default_enabled(),
            Selection::None => false,
            Selection::Names(n) => n.iter().any(|x| x == name),
        };
        if !selected {
            continue;
        }
        let mut secrets = HashMap::new();
        let missing: Vec<&str> = feeder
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
                "feed {name}: skipped, {} not set in the environment",
                missing.join(", ")
            );
            continue;
        }

        let spec = feeder.dataset();
        let ttl = cfg.ttl.get(name).copied().or(spec.ttl_s);
        engine.register_dataset(
            spec.name,
            DatasetUpdate {
                label: Some(spec.label.to_string()),
                ttl_s: Some(ttl),
                attrs: Some(spec.attrs.map(str::to_string)),
            },
        )?;
        let interval = cfg
            .interval
            .get(name)
            .map(|&s| Duration::from_secs(s as u64))
            .unwrap_or_else(|| feeder.default_interval());
        let ctx = FeedContext {
            engine: engine.clone(),
            name,
            dataset: spec.name,
            interval,
            secrets,
            shutdown: shutdown.clone(),
            http: http.clone(),
        };
        tracing::info!(
            "feed {name}: started (dataset {}, every {:?}, ttl {})",
            spec.name,
            interval,
            ttl.map_or("none".into(), |t| format!("{t} s"))
        );
        let task = tokio::spawn(async move {
            let mut backoff = Duration::from_secs(5);
            loop {
                match feeder.run(&ctx).await {
                    Ok(()) => break,
                    Err(e) if !ctx.is_shutdown() => {
                        tracing::warn!(
                            "feed {name}: failed: {}; restarting in {backoff:?}",
                            ctx.redact(&format!("{e:#}"))
                        );
                        if !ctx.sleep(backoff).await {
                            break;
                        }
                        backoff = (backoff * 2).min(Duration::from_secs(300));
                    }
                    Err(_) => break,
                }
            }
            tracing::info!("feed {name}: stopped");
        });
        tasks.push((name, task));
    }
    Ok(Feeds { tasks, stop })
}

/// Background TTL sweep: every `every`, deletes expired objects of every
/// dataset with a TTL. Stops when `stop` fires.
pub fn spawn_expiry(
    engine: Arc<Engine>,
    every: Duration,
    mut stop: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(every) => {}
                _ = stop.wait_for(|s| *s) => return,
            }
            let e = engine.clone();
            match tokio::task::spawn_blocking(move || ingest::expire_all(&e)).await {
                Ok(Ok(0)) => {}
                Ok(Ok(n)) => tracing::debug!("expired {n} objects"),
                Ok(Err(e)) => tracing::warn!("expiry sweep failed: {e}"),
                Err(e) => tracing::warn!("expiry sweep panicked: {e}"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_and_overrides_parse() {
        assert_eq!("all".parse::<Selection>().unwrap(), Selection::All);
        assert_eq!("none".parse::<Selection>().unwrap(), Selection::None);
        assert_eq!(
            " a, b ,".parse::<Selection>().unwrap(),
            Selection::Names(vec!["a".into(), "b".into()])
        );
        let o = parse_overrides("a=60, b=5").unwrap();
        assert_eq!((o["a"], o["b"]), (60, 5));
        assert!(parse_overrides("a=0").is_err());
        assert!(parse_overrides("a").is_err());
        assert!(parse_overrides("").unwrap().is_empty());
    }

    #[test]
    fn redacts_every_secret() {
        let s = vec!["k3y".to_string(), String::new()];
        assert_eq!(
            redact("GET https://x/?key=k3y&b=k3y failed", &s),
            "GET https://x/?key=***&b=*** failed"
        );
    }
}
