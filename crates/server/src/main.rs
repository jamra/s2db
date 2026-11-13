use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;
use s2db_server::{bootstrap, router, sim, Config};

/// s2db: S2 + RocksDB spatial engine with an Arrow HTTP API.
#[derive(Parser, Debug)]
#[command(version)]
struct Args {
    /// Address to listen on.
    #[arg(long, env = "S2DB_ADDR", default_value = "0.0.0.0:8080")]
    addr: SocketAddr,
    /// RocksDB directory. Wiped and re-seeded on start unless --keep.
    #[arg(long, default_value = "./db")]
    db: PathBuf,
    /// Keep the existing database (and its objects) instead of re-seeding.
    #[arg(long)]
    keep: bool,
    /// Number of simulated vehicles to seed.
    #[arg(long, default_value_t = 100_000)]
    objects: u32,
    /// Simulation tick in milliseconds.
    #[arg(long, default_value_t = 1000)]
    tick_ms: u64,
    /// Seed positions but don't move them.
    #[arg(long)]
    no_sim: bool,
    /// GeoJSON FeatureCollection of zone polygons.
    #[arg(long, default_value = "data/nyc_nta.geojson")]
    zones: PathBuf,
    /// Directory of the built frontend.
    #[arg(long, default_value = "web/dist")]
    static_dir: PathBuf,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args = Args::parse();

    let cfg = Config {
        db: args.db,
        keep: args.keep,
        objects: args.objects,
        tick_ms: args.tick_ms,
        zones: Some(args.zones),
    };
    let (state, vehicles) = tokio::task::spawn_blocking(move || bootstrap(&cfg)).await??;

    let sim_status = state.sim.clone();
    let sim_task = (!args.no_sim).then(|| {
        tokio::spawn(sim::run(
            state.engine.clone(),
            vehicles,
            state.bounds,
            state.sim.clone(),
        ))
    });

    let app = router(state, &args.static_dir);
    let listener = tokio::net::TcpListener::bind(args.addr).await?;
    tracing::info!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;

    // Stop the simulation so its blocking thread doesn't hold the runtime open.
    sim_status.stop();
    if let Some(task) = sim_task {
        let _ = task.await;
    }
    tracing::info!("shut down");
    Ok(())
}
