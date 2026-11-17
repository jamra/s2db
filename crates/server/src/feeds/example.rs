//! A tiny demo feeder: a few points circling Columbus Circle, one step per
//! poll. Off unless named in `--feeds`; it exists to show (and test) the
//! [`Feeder`] shape, not as a data source.

use std::time::Duration;

use super::{BoxFuture, DatasetSpec, FeedContext, Feeder};
use crate::ingest::IngestRow;

pub const POINTS: u32 = 8;
const CENTER: (f64, f64) = (-73.9819, 40.7681);
const RADIUS_DEG: f64 = 0.004;

#[derive(Debug, Default)]
pub struct Example {
    tick: u64,
}

/// The rows for one tick (pure, so it is easy to test).
pub fn rows(tick: u64) -> Vec<IngestRow> {
    (0..POINTS)
        .map(|i| {
            let a = (i as f64 / POINTS as f64 + tick as f64 / 60.0) * std::f64::consts::TAU;
            IngestRow {
                id: format!("demo-{i}"),
                lng: CENTER.0 + RADIUS_DEG * a.cos() / CENTER.1.to_radians().cos(),
                lat: CENTER.1 + RADIUS_DEG * a.sin(),
                heading: Some((360.0 - a.to_degrees()).rem_euclid(360.0)),
                speed: Some(5.0),
                kind: Some("demo".into()),
                route: Some(format!("loop {}", i % 2)),
                ts: None,
                attr1: Some(tick as f64),
                attr2: None,
            }
        })
        .collect()
}

impl Feeder for Example {
    fn name(&self) -> &'static str {
        "example"
    }

    fn dataset(&self) -> DatasetSpec {
        DatasetSpec {
            name: "example",
            label: "Demo feeder",
            ttl_s: Some(60),
            attrs: ["tick", ""],
        }
    }

    fn default_enabled(&self) -> bool {
        false
    }

    fn default_interval(&self) -> Duration {
        Duration::from_secs(1)
    }

    fn poll<'a>(
        &'a mut self,
        _ctx: &'a FeedContext,
    ) -> BoxFuture<'a, anyhow::Result<Vec<IngestRow>>> {
        Box::pin(async move {
            self.tick += 1;
            Ok(rows(self.tick))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_move_and_keep_ids() {
        let (a, b) = (rows(1), rows(2));
        assert_eq!(a.len(), POINTS as usize);
        assert!(a
            .iter()
            .zip(&b)
            .all(|(x, y)| x.id == y.id && x.lng != y.lng));
        assert!(a
            .iter()
            .all(|r| (r.lat - CENTER.1).abs() <= RADIUS_DEG + 1e-12));
    }
}
