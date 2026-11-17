use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args as ClapArgs, Parser, Subcommand};
use s2db_server::{bootstrap, feeds, loaders, router, sim, Config};

/// s2db: S2 + RocksDB spatial engine with an Arrow HTTP API.
#[derive(Parser, Debug)]
#[command(version, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    serve: Serve,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Bulk-load a historical source through /api/ingest (or straight into --db).
    Load(Load),
}

#[derive(ClapArgs, Debug)]
struct Serve {
    /// Address to listen on.
    #[arg(long, env = "S2DB_ADDR", default_value = "0.0.0.0:8080")]
    addr: SocketAddr,
    /// RocksDB directory. Kept across restarts (only dataset `sim` is re-seeded).
    #[arg(long, default_value = "./db")]
    db: PathBuf,
    /// Wipe the database before starting.
    #[arg(long)]
    fresh: bool,
    /// Run the moving-vehicle simulator (dataset `sim`).
    #[arg(long)]
    sim: bool,
    /// Number of simulated vehicles (with --sim).
    #[arg(long, default_value_t = 100_000)]
    objects: u32,
    /// Simulation tick in milliseconds.
    #[arg(long, default_value_t = 1000)]
    tick_ms: u64,
    /// Live feeders to run: `all` (every feeder on by default), `none`, or a comma list.
    #[arg(long, env = "S2DB_FEEDS", default_value = "all")]
    feeds: feeds::Selection,
    /// Per-feed TTL overrides, `name=secs,...`.
    #[arg(long, env = "S2DB_FEED_TTL", default_value = "", value_parser = feeds::parse_overrides)]
    feed_ttl: HashMap<String, u32>,
    /// Per-feed poll interval overrides, `name=secs,...`.
    #[arg(long, env = "S2DB_FEED_INTERVAL", default_value = "", value_parser = feeds::parse_overrides)]
    feed_interval: HashMap<String, u32>,
    /// Seconds between TTL expiry sweeps.
    #[arg(long, default_value_t = 10)]
    expire_every: u64,
    /// GeoJSON FeatureCollection of zone polygons.
    #[arg(long, default_value = "data/nyc_nta.geojson")]
    zones: PathBuf,
    /// Directory of the built frontend.
    #[arg(long, default_value = "web/dist")]
    static_dir: PathBuf,
}

#[derive(ClapArgs, Debug)]
struct Load {
    /// Loader name (see --list).
    #[arg(required_unless_present = "list")]
    source: Option<String>,
    /// List loaders and their options.
    #[arg(long)]
    list: bool,
    /// Base URL of the running server to post batches to.
    #[arg(long, env = "S2DB_SERVER", default_value = "http://127.0.0.1:8080")]
    server: String,
    /// Write in-process into this database instead (the server must not be using it).
    #[arg(long, conflicts_with = "server")]
    db: Option<PathBuf>,
    /// Rows per ingest batch (max 100000).
    #[arg(long, default_value_t = 10_000)]
    batch_size: usize,
    /// Stop after this many rows.
    #[arg(long)]
    limit: Option<u64>,
    /// Empty the dataset first.
    #[arg(long)]
    replace: bool,
    /// Loader-specific option, `key=value` (repeatable).
    #[arg(long = "opt")]
    opts: Vec<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Load(l)) => load(l).await,
        None => serve(cli.serve).await,
    }
}

async fn load(l: Load) -> anyhow::Result<()> {
    if l.list {
        print!("{}", loaders::list());
        return Ok(());
    }
    let opts = loaders::LoadOptions {
        server: l.server,
        db: l.db,
        batch_size: l.batch_size,
        limit: l.limit,
        replace: l.replace,
        opts: loaders::parse_opts(&l.opts)?,
    };
    loaders::run(l.source.as_deref().expect("required by clap"), opts).await?;
    Ok(())
}

async fn serve(args: Serve) -> anyhow::Result<()> {
    let cfg = Config {
        db: args.db,
        fresh: args.fresh,
        sim_objects: if args.sim { args.objects } else { 0 },
        tick_ms: args.tick_ms,
        zones: Some(args.zones),
    };
    let (state, vehicles) = tokio::task::spawn_blocking(move || bootstrap(&cfg)).await??;

    let sim_status = state.sim.clone();
    let sim_task = args.sim.then(|| {
        tokio::spawn(sim::run(
            state.engine.clone(),
            vehicles,
            state.bounds,
            state.sim.clone(),
        ))
    });
    let feed_cfg = feeds::FeedConfig {
        selection: args.feeds,
        ttl: args.feed_ttl,
        interval: args.feed_interval,
    };
    let running = feeds::start(state.engine.clone(), feeds::registry(), &feed_cfg)?;
    if running.tasks.is_empty() {
        tracing::info!("no live feeds running");
    }
    let (stop_expiry, expiry_rx) = tokio::sync::watch::channel(false);
    let expiry = feeds::spawn_expiry(
        state.engine.clone(),
        Duration::from_secs(args.expire_every.max(1)),
        expiry_rx,
    );

    let app = router(state, &args.static_dir);
    let listener = tokio::net::TcpListener::bind(args.addr).await?;
    tracing::info!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;

    // Stop background writers so their blocking threads don't hold the runtime open.
    running.stop().await;
    let _ = stop_expiry.send(true);
    let _ = expiry.await;
    sim_status.stop();
    if let Some(task) = sim_task {
        let _ = task.await;
    }
    tracing::info!("shut down");
    Ok(())
}
