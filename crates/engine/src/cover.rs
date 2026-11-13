//! Rect validation, coverings, and turning coverings into key ranges.

use s2::cellid::CellID;
use s2::cellunion::CellUnion;
use s2::rect::Rect as S2Rect;
use s2::region::RegionCoverer;

use crate::keys::KEY_LEVEL;
use crate::Error;

pub const DEFAULT_MAX_CELLS: usize = 16;
pub const MAX_MAX_CELLS: usize = 256;

/// Ranges separated by at most this many level-16 cells are merged into one:
/// scanning a handful of extra keys is cheaper than another iterator seek.
pub const MERGE_GAP_KEY_CELLS: u64 = 4;

/// A lat/lng rectangle in degrees. `west > east` means it crosses the antimeridian.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl Rect {
    /// Checks the rect and clamps latitudes, returning it as one or two
    /// non-wrapping pieces (split at the antimeridian).
    pub fn pieces(&self) -> Result<Vec<Rect>, Error> {
        let Rect {
            west,
            south,
            east,
            north,
        } = *self;
        if ![west, south, east, north].iter().all(|v| v.is_finite()) {
            return Err(Error::BadInput(
                "rect coordinates must be finite numbers".into(),
            ));
        }
        if south >= north {
            return Err(Error::BadInput("rect.south must be < rect.north".into()));
        }
        if !(-180.0..=180.0).contains(&west) || !(-180.0..=180.0).contains(&east) {
            return Err(Error::BadInput(
                "rect.west/east must be within [-180, 180]".into(),
            ));
        }
        let south = south.clamp(-90.0, 90.0);
        let north = north.clamp(-90.0, 90.0);
        Ok(if west > east {
            vec![
                Rect {
                    west,
                    south,
                    east: 180.0,
                    north,
                },
                Rect {
                    west: -180.0,
                    south,
                    east,
                    north,
                },
            ]
        } else {
            vec![Rect {
                west,
                south,
                east,
                north,
            }]
        })
    }

    /// Inclusive containment test for a non-wrapping piece.
    pub fn contains(&self, lng: f64, lat: f64) -> bool {
        lng >= self.west && lng <= self.east && lat >= self.south && lat <= self.north
    }

    pub(crate) fn to_s2(self) -> S2Rect {
        S2Rect::from_degrees(self.south, self.west, self.north, self.east)
    }
}

pub fn clamp_max_cells(max_cells: Option<usize>) -> usize {
    max_cells
        .unwrap_or(DEFAULT_MAX_CELLS)
        .clamp(1, MAX_MAX_CELLS)
}

pub fn coverer(max_cells: usize) -> RegionCoverer {
    RegionCoverer {
        min_level: 0,
        max_level: KEY_LEVEL,
        level_mod: 1,
        max_cells,
    }
}

/// Normalised covering of all rect pieces (each piece gets the full budget).
pub fn cover_rect(pieces: &[Rect], max_cells: usize) -> Vec<CellID> {
    let cov = coverer(max_cells);
    let mut cells = Vec::new();
    for p in pieces {
        cells.extend(cov.covering(&p.to_s2()).0);
    }
    let mut union = CellUnion(cells);
    union.normalize();
    union.0
}

/// An inclusive interval of leaf-cell ids, plus the covering cells it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRange {
    pub lo: u64,
    pub hi: u64,
    /// Indices into the covering that fall inside this range.
    pub cells: std::ops::Range<usize>,
}

impl KeyRange {
    pub fn contains(&self, cell: CellID) -> bool {
        cell.0 >= self.lo && cell.0 <= self.hi
    }
}

/// Turns a sorted, normalised covering into merged leaf-id intervals.
///
/// Normalised cells are disjoint and sorted, so their `[range_min, range_max]`
/// intervals are too. Leaf ids are odd, so adjacent intervals differ by 2
/// (`next.lo == prev.hi + 2`); `max_gap` is the extra id distance tolerated.
pub fn merge_ranges(cells: &[CellID], max_gap: u64) -> Vec<KeyRange> {
    let mut out: Vec<KeyRange> = Vec::new();
    for (i, c) in cells.iter().enumerate() {
        let (lo, hi) = (c.range_min().0, c.range_max().0);
        match out.last_mut() {
            Some(last) if lo <= last.hi.saturating_add(2).saturating_add(max_gap) => {
                last.hi = last.hi.max(hi);
                last.cells.end = i + 1;
            }
            _ => out.push(KeyRange {
                lo,
                hi,
                cells: i..i + 1,
            }),
        }
    }
    out
}

/// The leaf-id gap equivalent to `n` cells at the key level.
pub fn key_cell_gap(n: u64) -> u64 {
    // A level-L cell holds 4^(30-L) leaves, and leaf ids step by 2.
    n * 2 * (1u64 << (2 * (30 - KEY_LEVEL as u64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nyc() -> Rect {
        Rect {
            west: -74.05,
            south: 40.68,
            east: -73.90,
            north: 40.80,
        }
    }

    #[test]
    fn adjacent_cells_merge() {
        let c = crate::keys::key_cell(-73.98, 40.75).parent(12);
        let kids = c.children();
        // Children are contiguous in id space, so they collapse to their parent's range.
        let r = merge_ranges(&kids, 0);
        assert_eq!(
            r,
            vec![KeyRange {
                lo: c.range_min().0,
                hi: c.range_max().0,
                cells: 0..4
            }]
        );
        // Dropping a middle child leaves a gap of exactly one child cell.
        let sparse = [kids[0], kids[2], kids[3]];
        assert_eq!(merge_ranges(&sparse, 0).len(), 2);
        let child_span = kids[1].range_max().0 - kids[1].range_min().0 + 2;
        assert_eq!(merge_ranges(&sparse, child_span).len(), 1);
        assert_eq!(merge_ranges(&sparse, child_span - 1).len(), 2);
    }

    #[test]
    fn ranges_cover_every_cell_exactly() {
        let cells = cover_rect(&nyc().pieces().unwrap(), 64);
        assert!(cells
            .windows(2)
            .all(|w| w[0].range_max().0 < w[1].range_min().0));
        let ranges = merge_ranges(&cells, key_cell_gap(MERGE_GAP_KEY_CELLS));
        assert!(ranges.len() <= cells.len());
        assert!(ranges.windows(2).all(|w| w[0].hi < w[1].lo));
        for (i, c) in cells.iter().enumerate() {
            let owners: Vec<_> = ranges.iter().filter(|r| r.cells.contains(&i)).collect();
            assert_eq!(owners.len(), 1);
            assert!(owners[0].lo <= c.range_min().0 && c.range_max().0 <= owners[0].hi);
        }
    }

    #[test]
    fn antimeridian_rect_is_split() {
        let r = Rect {
            west: 170.0,
            south: -10.0,
            east: -170.0,
            north: 10.0,
        };
        let pieces = r.pieces().unwrap();
        assert_eq!(pieces.len(), 2);
        assert!(pieces.iter().any(|p| p.contains(175.0, 0.0)));
        assert!(pieces.iter().any(|p| p.contains(-175.0, 0.0)));
        assert!(!pieces.iter().any(|p| p.contains(0.0, 0.0)));
    }

    #[test]
    fn bad_rects_are_rejected() {
        assert!(Rect {
            west: 0.0,
            south: 1.0,
            east: 1.0,
            north: 0.0
        }
        .pieces()
        .is_err());
        assert!(Rect {
            west: f64::NAN,
            south: 0.0,
            east: 1.0,
            north: 1.0
        }
        .pieces()
        .is_err());
    }
}
