//! Moving-vehicle simulation. Every move goes through the engine's write path.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use geo::{BoundingRect, Contains};
use rand::{Rng, SeedableRng};
use s2db_engine::{Engine, Point, Rect, ZoneSet};

const EARTH_RADIUS_M: f64 = 6_371_008.8;
const MAX_SPEED: f32 = 20.0;
/// Objects per WriteBatch.
const WRITE_CHUNK: usize = 1000;
/// Longest the loop sleeps before re-checking for a stop request.
const STOP_POLL: Duration = Duration::from_millis(50);

/// Live simulation numbers for `/api/info`.
#[derive(Debug, Default)]
pub struct SimStatus {
    pub running: AtomicBool,
    pub objects: AtomicU64,
    pub tick_ms: AtomicU64,
    updates_per_sec_bits: AtomicU64,
    stop: AtomicBool,
}

impl SimStatus {
    /// Asks the simulation loop to exit; it checks between sleeps and ticks.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub fn updates_per_sec(&self) -> f64 {
        f64::from_bits(self.updates_per_sec_bits.load(Ordering::Relaxed))
    }

    fn set_updates_per_sec(&self, v: f64) {
        self.updates_per_sec_bits
            .store(v.to_bits(), Ordering::Relaxed);
    }
}

/// `n` vehicles placed uniformly inside randomly chosen zones (rejection
/// sampling over each zone's bbox), or inside `bounds` if there are no zones.
pub fn seed(zones: &ZoneSet, bounds: Rect, n: u32, rng: &mut impl Rng) -> Vec<Point> {
    let boxes: Vec<_> = zones
        .zones
        .iter()
        .filter_map(|z| z.geometry.bounding_rect().map(|b| (z, b)))
        .collect();
    (0..n)
        .map(|id| {
            let (lng, lat) = if boxes.is_empty() {
                (
                    rng.random_range(bounds.west..=bounds.east),
                    rng.random_range(bounds.south..=bounds.north),
                )
            } else {
                let (zone, b) = boxes[rng.random_range(0..boxes.len())];
                loop {
                    let lng = rng.random_range(b.min().x..=b.max().x);
                    let lat = rng.random_range(b.min().y..=b.max().y);
                    if zone.geometry.contains(&geo::Point::new(lng, lat)) {
                        break (lng, lat);
                    }
                }
            };
            Point {
                id,
                lng,
                lat,
                heading: rng.random_range(0.0..360.0),
                speed: rng.random_range(0.0..=MAX_SPEED),
                ..Point::default()
            }
        })
        .collect()
}

/// Advances every vehicle by `dt` seconds: heading and speed random-walk, and
/// vehicles bounce off `bounds`.
pub fn step(vehicles: &mut [Point], dt: f64, bounds: Rect, rng: &mut impl Rng) {
    for v in vehicles {
        v.heading = (v.heading + rng.random_range(-15.0..15.0)).rem_euclid(360.0);
        v.speed = (v.speed + rng.random_range(-1.0..1.0)).clamp(0.0, MAX_SPEED);
        let d = v.speed as f64 * dt;
        let h = (v.heading as f64).to_radians();
        let mut lat = v.lat + (d * h.cos() / EARTH_RADIUS_M).to_degrees();
        let mut lng =
            v.lng + (d * h.sin() / (EARTH_RADIUS_M * v.lat.to_radians().cos())).to_degrees();
        // Reflect off the walls: east/west flips the x component, north/south the y.
        if lng < bounds.west || lng > bounds.east {
            lng = lng.clamp(bounds.west, bounds.east);
            v.heading = (360.0 - v.heading).rem_euclid(360.0);
        }
        if lat < bounds.south || lat > bounds.north {
            lat = lat.clamp(bounds.south, bounds.north);
            v.heading = (180.0 - v.heading).rem_euclid(360.0);
        }
        v.lng = lng;
        v.lat = lat;
    }
}

/// Writes vehicles in chunked atomic batches. Their ids and dataset must
/// already be set (see `bootstrap`).
pub fn write_all(engine: &Engine, vehicles: &[Point]) -> s2db_engine::Result<()> {
    for chunk in vehicles.chunks(WRITE_CHUNK) {
        engine.upsert_many(chunk)?;
    }
    Ok(())
}

/// Runs the simulation loop on a blocking thread until [`SimStatus::stop`].
pub async fn run(
    engine: Arc<Engine>,
    mut vehicles: Vec<Point>,
    bounds: Rect,
    status: Arc<SimStatus>,
) {
    let tick = Duration::from_millis(status.tick_ms.load(Ordering::Relaxed).max(1));
    status.running.store(true, Ordering::Relaxed);
    let writer_status = status.clone();
    let result = tokio::task::spawn_blocking(move || {
        let mut rng = rand::rngs::StdRng::from_os_rng();
        let mut last = Instant::now();
        loop {
            // Sleep in short slices so a stop request is noticed quickly
            // (otherwise the runtime would wait on this thread at shutdown).
            let next = last + tick;
            while let Some(wait) = next.checked_duration_since(Instant::now()) {
                if writer_status.stopping() {
                    return;
                }
                std::thread::sleep(wait.min(STOP_POLL));
            }
            if writer_status.stopping() {
                return;
            }
            let now = Instant::now();
            let dt = now.duration_since(last).as_secs_f64();
            last = now;
            step(&mut vehicles, dt, bounds, &mut rng);
            if let Err(e) = write_all(&engine, &vehicles) {
                tracing::error!("simulation write failed: {e}");
                return;
            }
            tracing::debug!("tick: {} updates in {:?}", vehicles.len(), now.elapsed());
            // Updates per second of wall time, including any time spent writing.
            writer_status
                .set_updates_per_sec(vehicles.len() as f64 / now.elapsed().max(tick).as_secs_f64());
        }
    })
    .await;
    if let Err(e) = result {
        tracing::error!("simulation stopped: {e}");
    }
    status.running.store(false, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vehicles_stay_in_bounds() {
        let bounds = Rect {
            west: -74.0,
            south: 40.7,
            east: -73.99,
            north: 40.71,
        };
        let mut rng = rand::rngs::StdRng::seed_from_u64(1);
        let mut v = seed(&ZoneSet::default(), bounds, 200, &mut rng);
        for _ in 0..500 {
            step(&mut v, 1.0, bounds, &mut rng);
        }
        assert!(v.iter().all(|p| bounds.contains(p.lng, p.lat)));
        assert!(v
            .iter()
            .all(|p| (0.0..=MAX_SPEED).contains(&p.speed) && (0.0..360.0).contains(&p.heading)));
    }

    #[tokio::test]
    async fn run_exits_on_stop() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Arc::new(
            Engine::open(
                dir.path().join("db"),
                s2db_engine::EngineOptions {
                    fresh: true,
                    disable_wal: true,
                },
            )
            .unwrap(),
        );
        let bounds = Rect {
            west: -74.0,
            south: 40.7,
            east: -73.99,
            north: 40.71,
        };
        engine.register_dataset("sim", Default::default()).unwrap();
        let mut rng = rand::rngs::StdRng::seed_from_u64(2);
        let vehicles = seed(&ZoneSet::default(), bounds, 100, &mut rng);
        let status = Arc::new(SimStatus::default());
        // A long tick: stop must not wait for it to elapse.
        status.tick_ms.store(60_000, Ordering::Relaxed);
        let task = tokio::spawn(run(engine, vehicles, bounds, status.clone()));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(status.running.load(Ordering::Relaxed));
        status.stop();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("sim stops")
            .unwrap();
        assert!(!status.running.load(Ordering::Relaxed));
    }
}
