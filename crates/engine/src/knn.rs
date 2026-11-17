//! k-nearest-neighbour search by expanding caps.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::f64::consts::PI;
use std::ops::ControlFlow;
use std::time::Instant;

use s2::cap::Cap;
use s2::cell::Cell;
use s2::cellid::CellID;
use s2::cellunion::CellUnion;
use s2::latlng::LatLng;
use s2::s1::{Angle, Rad};

use crate::cover::{self, MERGE_GAP_KEY_CELLS};
use crate::filter::Filter;
use crate::keys::{self, Point, COUNT_LEVEL_MAX, COUNT_LEVEL_MIN};
use crate::store::{Engine, CF_COUNTS};
use crate::{Error, Result, Stats};

pub const EARTH_RADIUS_M: f64 = 6_371_008.8;
pub const MAX_K: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Neighbor {
    pub point: Point,
    pub distance_m: f64,
}

/// Great-circle angle in radians between two lng/lat positions (haversine).
pub fn angle_between(lng1: f64, lat1: f64, lng2: f64, lat2: f64) -> f64 {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = p2 - p1;
    let dl = (lng2 - lng1).to_radians();
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * a.sqrt().min(1.0).asin()
}

/// Max-heap entry ordered by distance.
struct ByDistance(Neighbor);

impl PartialEq for ByDistance {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for ByDistance {}
impl PartialOrd for ByDistance {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for ByDistance {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0
            .distance_m
            .total_cmp(&other.0.distance_m)
            .then(self.0.point.id.cmp(&other.0.point.id))
    }
}

impl Engine {
    /// The `k` points passing `filter` nearest to (lng, lat), optionally
    /// within `max_distance_m`.
    ///
    /// Starts from a cap sized by local density (from `counts`), scans its
    /// covering, and doubles the radius until the k-th distance found is
    /// within the cap — at that point nothing outside the cap can be closer.
    pub fn knn(
        &self,
        lng: f64,
        lat: f64,
        k: usize,
        max_distance_m: Option<f64>,
        filter: &Filter,
    ) -> Result<(Vec<Neighbor>, Stats)> {
        let start = Instant::now();
        if !(-180.0..=180.0).contains(&lng) || !(-90.0..=90.0).contains(&lat) {
            return Err(Error::BadInput("lng/lat out of range".into()));
        }
        if !(1..=MAX_K).contains(&k) {
            return Err(Error::BadInput(format!("k must be in 1..={MAX_K}")));
        }
        let max_angle = match max_distance_m {
            Some(m) if !(m.is_finite() && m > 0.0) => {
                return Err(Error::BadInput(
                    "max_distance_m must be a positive number".into(),
                ));
            }
            Some(m) => (m / EARTH_RADIUS_M).min(PI),
            None => PI,
        };

        let center = LatLng::from_degrees(lat, lng);
        let datasets = match &filter.datasets {
            Some(d) => d.clone(),
            None => self.dataset_ids(),
        };
        let mut radius = self
            .initial_radius(CellID::from(center), k, &datasets)?
            .min(max_angle);
        let coverer = cover::coverer(cover::DEFAULT_MAX_CELLS);
        let mut stats = Stats::default();
        let mut heap: BinaryHeap<ByDistance> = BinaryHeap::with_capacity(k + 1);

        loop {
            let cap = Cap::from_center_angle(&center.into(), &Angle::from(Rad(radius)));
            let mut cells = coverer.covering(&cap);
            cells.normalize();
            let CellUnion(cells) = cells;
            let ranges = cover::merge_ranges(&cells, cover::key_cell_gap(MERGE_GAP_KEY_CELLS));

            heap.clear();
            let c = self.scan_points(&ranges, |_, p| {
                if !filter.matches(&p) {
                    return ControlFlow::Continue(());
                }
                let a = angle_between(lng, lat, p.lng, p.lat);
                if a <= max_angle {
                    heap.push(ByDistance(Neighbor {
                        point: p,
                        distance_m: a * EARTH_RADIUS_M,
                    }));
                    if heap.len() > k {
                        heap.pop();
                    }
                }
                ControlFlow::Continue(())
            })?;
            stats.covering_cells = cells.len() as u64;
            stats.ranges = ranges.len() as u64;
            stats.seeks += c.seeks;
            stats.rows_scanned += c.rows_scanned;

            let kth_inside = heap.len() == k
                && heap
                    .peek()
                    .is_some_and(|f| f.0.distance_m <= radius * EARTH_RADIUS_M);
            if kth_inside || radius >= max_angle {
                break;
            }
            radius = (radius * 2.0).min(max_angle);
        }

        let rows: Vec<Neighbor> = heap.into_sorted_vec().into_iter().map(|b| b.0).collect();
        stats.rows_returned = rows.len() as u64;
        stats.micros = start.elapsed().as_micros() as u64;
        Ok((rows, stats))
    }

    /// Radius (radians) of a cap expected to hold about `k` points, from the
    /// finest ancestor of `leaf` whose count (summed over `datasets`) reaches `k`.
    ///
    /// Finer filters (kind, route) make this an underestimate, which only
    /// costs extra rounds of doubling.
    fn initial_radius(&self, leaf: CellID, k: usize, datasets: &[u16]) -> Result<f64> {
        let cf = self.cf(CF_COUNTS);
        let levels: Vec<u8> = (COUNT_LEVEL_MIN..=COUNT_LEVEL_MAX).rev().collect();
        let keys: Vec<_> = levels
            .iter()
            .flat_map(|&l| {
                datasets
                    .iter()
                    .map(move |&d| keys::count_key(d, l, leaf.parent(l as u64)))
            })
            .collect();
        let counts = self.db.batched_multi_get_cf(&cf, keys.iter(), false);
        let mut counts = counts.into_iter();
        for &level in &levels {
            let mut count = 0i64;
            for _ in datasets {
                let v = counts.next().expect("one value per key")?;
                count += v.map(|v| keys::decode_count(&v)).unwrap_or(0);
            }
            if count >= k as i64 {
                let cell = Cell::from(leaf.parent(level as u64));
                let density = count as f64 / cell.approx_area();
                let r = (k as f64 / (PI * density)).sqrt();
                // A cap of the cell's diagonal around a point in it holds the
                // whole cell, so that radius is always enough.
                let diag = s2::metric::MAX_DIAGMETRIC.value(level);
                return Ok(r.min(diag));
            }
        }
        // Fewer than k points nearby at every level: start wide.
        Ok(s2::metric::MAX_DIAGMETRIC.value(COUNT_LEVEL_MIN))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_engine;
    use rand::{Rng, SeedableRng};

    #[test]
    fn knn_matches_brute_force() {
        let (_d, e) = temp_engine();
        let mut rng = rand::rngs::StdRng::seed_from_u64(21);
        // A dense cluster plus sparse outliers so radii must grow.
        let pts: Vec<Point> = (0..4000)
            .map(|id| {
                let (lng, lat) = if id % 10 == 0 {
                    (rng.random_range(-80.0..-68.0), rng.random_range(35.0..45.0))
                } else {
                    (
                        rng.random_range(-74.05..-73.90),
                        rng.random_range(40.65..40.80),
                    )
                };
                Point {
                    id,
                    lng,
                    lat,
                    kind: (id % 4 == 0) as u16,
                    ..Point::default()
                }
            })
            .collect();
        e.upsert_many(&pts).unwrap();

        for trial in 0..40 {
            let (lng, lat) = if trial % 4 == 0 {
                (rng.random_range(-82.0..-66.0), rng.random_range(33.0..47.0))
            } else {
                (
                    rng.random_range(-74.1..-73.85),
                    rng.random_range(40.6..40.85),
                )
            };
            let k = rng.random_range(1..300);
            let max_d = (trial % 3 == 0).then(|| rng.random_range(100.0..20_000.0));
            let filter = if trial % 5 == 1 {
                Filter {
                    kinds: Some(vec![1]),
                    ..Filter::default()
                }
            } else {
                Filter::default()
            };
            let (got, stats) = e.knn(lng, lat, k, max_d, &filter).unwrap();

            let mut want: Vec<(f64, u32)> = pts
                .iter()
                .map(|p| (angle_between(lng, lat, p.lng, p.lat) * EARTH_RADIUS_M, p.id))
                .filter(|(d, _)| max_d.is_none_or(|m| *d <= m))
                .filter(|(_, id)| filter.matches(&pts[*id as usize]))
                .collect();
            want.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            want.truncate(k);
            let got_d: Vec<f64> = got.iter().map(|n| n.distance_m).collect();
            let want_d: Vec<f64> = want.iter().map(|w| w.0).collect();
            assert_eq!(got_d, want_d, "trial {trial} k={k} max_d={max_d:?}");
            assert!(stats.rows_scanned >= got.len() as u64);
        }
    }

    #[test]
    fn knn_with_fewer_points_than_k() {
        let (_d, e) = temp_engine();
        e.upsert(Point {
            id: 1,
            lng: 10.0,
            lat: 10.0,
            ..Point::default()
        })
        .unwrap();
        let all = Filter::default();
        let (got, _) = e.knn(-170.0, -60.0, 5, None, &all).unwrap();
        assert_eq!(got.len(), 1);
        assert!(e.knn(0.0, 0.0, 0, None, &all).is_err());
        let (none, _) = e.knn(10.0, 10.0, 5, None, &Filter::datasets([])).unwrap();
        assert!(none.is_empty());
    }
}
