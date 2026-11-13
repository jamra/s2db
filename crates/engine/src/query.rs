//! Region queries: points in a rect, the plan of that query, and aggregates.

use std::ops::ControlFlow;
use std::time::Instant;

use rocksdb::ReadOptions;
use s2::cell::Cell;
use s2::cellid::CellID;
use s2::cellunion::CellUnion;
use s2::region::Region;

use crate::cover::{self, KeyRange, Rect, MERGE_GAP_KEY_CELLS};
use crate::keys::{self, Point, COUNT_LEVEL_MAX, COUNT_LEVEL_MIN};
use crate::store::{Engine, CF_COUNTS, CF_POINTS};
use crate::{Result, Stats};

pub struct PointsResult {
    pub rows: Vec<Point>,
    pub stats: Stats,
}

pub struct PlanCell {
    pub cell: CellID,
    /// Index into [`Plan::ranges`].
    pub range: usize,
}

pub struct PlanRange {
    pub first: CellID,
    pub last: CellID,
    pub scanned: u64,
    pub returned: u64,
}

pub struct Plan {
    pub cells: Vec<PlanCell>,
    pub ranges: Vec<PlanRange>,
    pub stats: Stats,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggregateRow {
    pub cell: CellID,
    pub level: u8,
    pub count: u32,
}

/// Everything one execution of a rect query produced.
struct RectScan {
    rows: Vec<Point>,
    cells: Vec<CellID>,
    ranges: Vec<KeyRange>,
    /// (scanned, returned) per range.
    per_range: Vec<(u64, u64)>,
    stats: Stats,
}

#[derive(Default)]
pub(crate) struct ScanCounters {
    pub seeks: u64,
    pub rows_scanned: u64,
}

/// Exclusive upper bound for a `points` key range ending at leaf id `hi`.
fn points_upper(hi: u64) -> Vec<u8> {
    keys::point_key(CellID(hi + 1), 0).to_vec()
}

impl Engine {
    /// Scans sorted, disjoint `ranges` of `points` with a single iterator.
    ///
    /// After a range is exhausted the iterator already sits on the next key in
    /// the store; we only seek if that key is before the next range, which
    /// saves a seek whenever ranges are densely populated.
    pub(crate) fn scan_points<F>(&self, ranges: &[KeyRange], mut visit: F) -> Result<ScanCounters>
    where
        F: FnMut(usize, Point) -> ControlFlow<()>,
    {
        let mut c = ScanCounters::default();
        let Some(last) = ranges.last() else {
            return Ok(c);
        };
        let mut ro = ReadOptions::default();
        ro.set_iterate_upper_bound(points_upper(last.hi));
        let mut it = self.db.raw_iterator_cf_opt(&self.cf(CF_POINTS), ro);
        let mut positioned = false;

        for (ri, r) in ranges.iter().enumerate() {
            if positioned && !it.valid() {
                break; // Hit the upper bound: every later range is empty.
            }
            let behind =
                !positioned || keys::decode_point_key(it.key().expect("valid")).0 .0 < r.lo;
            if behind {
                it.seek(keys::point_key(CellID(r.lo), 0));
                c.seeks += 1;
                positioned = true;
            }
            while let (Some(k), Some(v)) = (it.key(), it.value()) {
                let (cell, id) = keys::decode_point_key(k);
                if cell.0 > r.hi {
                    break;
                }
                c.rows_scanned += 1;
                if visit(ri, keys::decode_point(id, v)).is_break() {
                    it.status()?;
                    return Ok(c);
                }
                it.next();
            }
            it.status()?;
        }
        Ok(c)
    }

    /// Covers the rect, merges ranges, scans and filters. Shared by points and plan.
    fn execute_rect(
        &self,
        rect: &Rect,
        max_cells: Option<usize>,
        limit: usize,
        keep_rows: bool,
    ) -> Result<RectScan> {
        let start = Instant::now();
        let pieces = rect.pieces()?;
        let cells = cover::cover_rect(&pieces, cover::clamp_max_cells(max_cells));
        let ranges = cover::merge_ranges(&cells, cover::key_cell_gap(MERGE_GAP_KEY_CELLS));
        let mut per_range = vec![(0u64, 0u64); ranges.len()];
        let mut rows = Vec::new();
        let mut returned = 0u64;
        let mut truncated = false;

        let counters = self.scan_points(&ranges, |ri, p| {
            per_range[ri].0 += 1;
            if !pieces.iter().any(|r| r.contains(p.lng, p.lat)) {
                return ControlFlow::Continue(());
            }
            if returned as usize >= limit {
                truncated = true;
                return ControlFlow::Break(());
            }
            per_range[ri].1 += 1;
            returned += 1;
            if keep_rows {
                rows.push(p);
            }
            ControlFlow::Continue(())
        })?;

        let stats = Stats {
            covering_cells: cells.len() as u64,
            ranges: ranges.len() as u64,
            seeks: counters.seeks,
            rows_scanned: counters.rows_scanned,
            rows_returned: returned,
            micros: start.elapsed().as_micros() as u64,
            truncated,
            ..Stats::default()
        };
        Ok(RectScan {
            rows,
            cells,
            ranges,
            per_range,
            stats,
        })
    }

    /// Points exactly inside `rect`, at most `limit` of them.
    pub fn points(
        &self,
        rect: &Rect,
        max_cells: Option<usize>,
        limit: usize,
    ) -> Result<PointsResult> {
        let RectScan { rows, stats, .. } = self.execute_rect(rect, max_cells, limit, true)?;
        Ok(PointsResult { rows, stats })
    }

    /// Executes the points query but reports per-cell / per-range detail instead of rows.
    pub fn plan(&self, rect: &Rect, max_cells: Option<usize>, limit: usize) -> Result<Plan> {
        let RectScan {
            cells,
            ranges,
            per_range,
            stats,
            ..
        } = self.execute_rect(rect, max_cells, limit, false)?;
        let mut plan_cells = Vec::with_capacity(cells.len());
        let mut plan_ranges = Vec::with_capacity(ranges.len());
        for (ri, (r, (scanned, returned))) in ranges.iter().zip(per_range).enumerate() {
            plan_cells.extend(
                cells[r.cells.clone()]
                    .iter()
                    .map(|&cell| PlanCell { cell, range: ri }),
            );
            plan_ranges.push(PlanRange {
                first: cells[r.cells.start],
                last: cells[r.cells.end - 1],
                scanned,
                returned,
            });
        }
        Ok(Plan {
            cells: plan_cells,
            ranges: plan_ranges,
            stats,
        })
    }

    /// Nonzero counts of `level` cells that intersect `rect`.
    ///
    /// Covering cells finer than `level` are replaced by their ancestor at
    /// `level`; each remaining cell is a contiguous run of `counts` keys under
    /// the level prefix (all level-`level` descendants), scanned like points.
    pub fn aggregate(
        &self,
        rect: &Rect,
        level: u8,
        max_cells: Option<usize>,
    ) -> Result<(Vec<AggregateRow>, Stats)> {
        let start = Instant::now();
        let level = level.clamp(COUNT_LEVEL_MIN, COUNT_LEVEL_MAX);
        let pieces = rect.pieces()?;
        let s2_pieces: Vec<_> = pieces.iter().map(|p| p.to_s2()).collect();
        let cells = cover::cover_rect(&pieces, cover::clamp_max_cells(max_cells));
        let mut coarse = CellUnion(
            cells
                .iter()
                .map(|c| c.parent(c.level().min(level as u64)))
                .collect(),
        );
        coarse.normalize();
        let ranges = cover::merge_ranges(&coarse.0, 0);

        let mut ro = ReadOptions::default();
        if let Some(last) = ranges.last() {
            ro.set_iterate_upper_bound(keys::count_bound(level, last.hi + 1).to_vec());
        }
        let mut it = self.db.raw_iterator_cf_opt(&self.cf(CF_COUNTS), ro);
        let mut rows = Vec::new();
        let (mut seeks, mut scanned) = (0u64, 0u64);
        for r in &ranges {
            // Level-`level` ids are the midpoints of their leaf ranges, so the
            // descendants of a coarse cell are exactly the ids in [lo, hi].
            it.seek(keys::count_bound(level, r.lo));
            seeks += 1;
            while let (Some(k), Some(v)) = (it.key(), it.value()) {
                let (l, cell) = keys::decode_count_key(k);
                if l != level || cell.0 > r.hi {
                    break;
                }
                scanned += 1;
                let count = keys::decode_count(v);
                if count > 0 {
                    let c = Cell::from(cell);
                    if s2_pieces.iter().any(|p| p.intersects_cell(&c)) {
                        rows.push(AggregateRow {
                            cell,
                            level,
                            count: count.min(u32::MAX as i64) as u32,
                        });
                    }
                }
                it.next();
            }
            it.status()?;
        }

        let stats = Stats {
            covering_cells: cells.len() as u64,
            ranges: ranges.len() as u64,
            seeks,
            rows_scanned: scanned,
            rows_returned: rows.len() as u64,
            micros: start.elapsed().as_micros() as u64,
            ..Stats::default()
        };
        Ok((rows, stats))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_engine;
    use rand::{Rng, SeedableRng};
    use std::collections::HashMap;

    fn random_points(n: u32, seed: u64) -> Vec<Point> {
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        (0..n)
            .map(|id| Point {
                id,
                lng: rng.random_range(-74.25..-73.70),
                lat: rng.random_range(40.50..40.92),
                heading: 0.0,
                speed: 0.0,
            })
            .collect()
    }

    #[test]
    fn points_match_brute_force() {
        let (_d, e) = temp_engine();
        let pts = random_points(5000, 1);
        e.upsert_many(&pts).unwrap();
        let mut rng = rand::rngs::StdRng::seed_from_u64(2);
        for _ in 0..30 {
            let west = rng.random_range(-74.3..-73.8);
            let south = rng.random_range(40.45..40.85);
            let rect = Rect {
                west,
                south,
                east: west + rng.random_range(0.001..0.3),
                north: south + rng.random_range(0.001..0.2),
            };
            let max_cells = rng.random_range(1..64);
            let got = e.points(&rect, Some(max_cells), usize::MAX).unwrap();
            let mut ids: Vec<u32> = got.rows.iter().map(|p| p.id).collect();
            ids.sort();
            let want: Vec<u32> = pts
                .iter()
                .filter(|p| rect.contains(p.lng, p.lat))
                .map(|p| p.id)
                .collect();
            assert_eq!(ids, want);
            assert!(got.stats.rows_scanned >= got.stats.rows_returned);
            assert!(got.stats.seeks <= got.stats.ranges);

            let plan = e.plan(&rect, Some(max_cells), usize::MAX).unwrap();
            assert_eq!(plan.stats.rows_returned, want.len() as u64);
            assert_eq!(
                plan.ranges.iter().map(|r| r.returned).sum::<u64>(),
                want.len() as u64
            );
            assert_eq!(
                plan.ranges.iter().map(|r| r.scanned).sum::<u64>(),
                plan.stats.rows_scanned
            );
            assert_eq!(plan.cells.len() as u64, plan.stats.covering_cells);
        }
    }

    #[test]
    fn limit_truncates() {
        let (_d, e) = temp_engine();
        e.upsert_many(&random_points(1000, 3)).unwrap();
        let rect = Rect {
            west: -75.0,
            south: 40.0,
            east: -73.0,
            north: 41.0,
        };
        let got = e.points(&rect, None, 10).unwrap();
        assert_eq!(got.rows.len(), 10);
        assert!(got.stats.truncated);
        let all = e.points(&rect, None, 1000).unwrap();
        assert_eq!(all.rows.len(), 1000);
        assert!(!all.stats.truncated);
    }

    #[test]
    fn aggregate_matches_brute_force() {
        let (_d, e) = temp_engine();
        let pts = random_points(3000, 4);
        e.upsert_many(&pts).unwrap();
        let rect = Rect {
            west: -74.0,
            south: 40.7,
            east: -73.9,
            north: 40.8,
        };
        let s2rect = rect.to_s2();
        for level in [6u8, 10, 13, 16] {
            let (rows, stats) = e.aggregate(&rect, level, Some(8)).unwrap();
            let mut want: HashMap<u64, u32> = HashMap::new();
            for p in &pts {
                let c = p.cell().parent(level as u64);
                if s2rect.intersects_cell(&Cell::from(c)) {
                    *want.entry(c.0).or_default() += 1;
                }
            }
            let got: HashMap<u64, u32> = rows.iter().map(|r| (r.cell.0, r.count)).collect();
            assert_eq!(got, want, "level {level}");
            assert_eq!(stats.rows_returned as usize, rows.len());
        }
        // Level is clamped into the count range.
        let (rows, _) = e.aggregate(&rect, 30, None).unwrap();
        assert!(rows.iter().all(|r| r.level == COUNT_LEVEL_MAX));
    }
}
