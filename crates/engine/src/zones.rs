//! Polygon zones: loading, S2 coverings, and the zone-count spatial join.
//!
//! The `s2` crate has no polygon type, so zones are `geo` MultiPolygons in
//! planar lng/lat and we cover them ourselves. Planar geometry is a fine
//! approximation at city scale (NYC), but would be wrong for zones that are
//! continent-sized, cross the antimeridian or contain a pole.

use std::collections::{HashMap, VecDeque};
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Instant;

use geo::{BoundingRect, Intersects, MultiPolygon, PreparedGeometry, Relate};
use rocksdb::{IteratorMode, WriteBatch};
use s2::cell::Cell;
use s2::cellid::CellID;

use crate::cover::{self, KeyRange, Rect, MERGE_GAP_KEY_CELLS};
use crate::filter::Filter;
use crate::join::{sweep, Span};
use crate::keys::{Point, KEY_LEVEL};
use crate::store::{Engine, CF_ZONES};
use crate::{Error, Result, Stats};

/// Covering parameters for zones.
#[derive(Clone, Copy, Debug)]
pub struct ZoneCoverOptions {
    pub max_level: u8,
    /// Upper bound on cells per zone; refinement stops when it would be exceeded.
    pub max_cells: usize,
}

impl Default for ZoneCoverOptions {
    fn default() -> Self {
        ZoneCoverOptions {
            max_level: KEY_LEVEL,
            max_cells: 512,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoneCell {
    pub cell: CellID,
    /// The whole cell lies inside the zone, so its points need no exact test.
    pub interior: bool,
}

pub struct Zone {
    pub id: u32,
    pub name: String,
    pub borough: String,
    pub geometry: MultiPolygon<f64>,
    /// Disjoint cells, sorted by id.
    pub covering: Vec<ZoneCell>,
}

/// Every zone cell, sorted by [`Span::order`] for the sweep join.
struct JoinIndex {
    spans: Vec<Span>,
    zone: Vec<u32>,
    interior: Vec<bool>,
}

#[derive(Default)]
pub struct ZoneSet {
    pub zones: Vec<Zone>,
    index: Option<JoinIndex>,
}

pub struct ZoneCounts {
    /// `(zone_id, count)` for zones with count > 0, by zone id.
    pub counts: Vec<(u32, u32)>,
    pub stats: Stats,
}

impl ZoneSet {
    /// Parses a GeoJSON FeatureCollection of (Multi)Polygons. Names come from
    /// `ntaname`/`name` and boroughs from `boroname`/`borough`.
    pub fn parse_geojson(text: &str) -> Result<Vec<(String, String, MultiPolygon<f64>)>> {
        let fc: geojson::FeatureCollection = text
            .parse()
            .map_err(|e| Error::BadInput(format!("zones geojson: {e}")))?;
        let prop = |f: &geojson::Feature, keys: &[&str]| {
            keys.iter()
                .find_map(|k| f.property(k).and_then(|v| v.as_str()))
                .unwrap_or_default()
                .to_string()
        };
        fc.features
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let geom = f
                    .geometry
                    .clone()
                    .ok_or_else(|| Error::BadInput(format!("zone {i} has no geometry")))?;
                let geom = geo::Geometry::<f64>::try_from(geom)
                    .map_err(|e| Error::BadInput(format!("zone {i}: {e}")))?;
                let mp = match geom {
                    geo::Geometry::Polygon(p) => MultiPolygon(vec![p]),
                    geo::Geometry::MultiPolygon(mp) => mp,
                    _ => return Err(Error::BadInput(format!("zone {i} is not a polygon"))),
                };
                Ok((
                    prop(f, &["ntaname", "name"]),
                    prop(f, &["boroname", "borough"]),
                    mp,
                ))
            })
            .collect()
    }

    /// Builds zones, computing coverings in parallel unless `coverings` are given.
    pub fn build(
        raw: Vec<(String, String, MultiPolygon<f64>)>,
        opts: ZoneCoverOptions,
        coverings: Option<Vec<Vec<ZoneCell>>>,
    ) -> ZoneSet {
        let coverings = coverings.unwrap_or_else(|| {
            let geoms: Vec<&MultiPolygon<f64>> = raw.iter().map(|(_, _, g)| g).collect();
            cover_all(&geoms, opts)
        });
        let zones = raw
            .into_iter()
            .zip(coverings)
            .enumerate()
            .map(|(i, ((name, borough, geometry), covering))| Zone {
                id: i as u32,
                name,
                borough,
                geometry,
                covering,
            })
            .collect();
        let mut set = ZoneSet { zones, index: None };
        set.index = Some(set.build_index());
        set
    }

    fn build_index(&self) -> JoinIndex {
        let mut all: Vec<(Span, u32, bool)> = self
            .zones
            .iter()
            .flat_map(|z| {
                z.covering
                    .iter()
                    .map(|c| (Span::of(c.cell), z.id, c.interior))
            })
            .collect();
        all.sort_by_key(|(s, z, _)| (s.order(), *z));
        JoinIndex {
            spans: all.iter().map(|a| a.0).collect(),
            zone: all.iter().map(|a| a.1).collect(),
            interior: all.iter().map(|a| a.2).collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.zones.len()
    }

    pub fn is_empty(&self) -> bool {
        self.zones.is_empty()
    }

    /// Total covering cells over all zones.
    pub fn cell_count(&self) -> usize {
        self.zones.iter().map(|z| z.covering.len()).sum()
    }

    /// Bounding rect of all zones, if any.
    pub fn bounds(&self) -> Option<Rect> {
        self.zones
            .iter()
            .filter_map(|z| z.geometry.bounding_rect())
            .map(|r| Rect {
                west: r.min().x,
                south: r.min().y,
                east: r.max().x,
                north: r.max().y,
            })
            .reduce(|a, b| Rect {
                west: a.west.min(b.west),
                south: a.south.min(b.south),
                east: a.east.max(b.east),
                north: a.north.max(b.north),
            })
    }

    /// Counts `points` per zone with the sweep join. Returns counts by zone id
    /// plus (candidates, exact_tests). `points` must be sorted by key cell.
    pub fn count_points(&self, points: &[Point]) -> (Vec<(u32, u32)>, u64, u64) {
        let Some(index) = &self.index else {
            return (Vec::new(), 0, 0);
        };

        // One span per distinct point cell; `groups[g]` is its slice of `points`.
        let mut spans: Vec<Span> = Vec::new();
        let mut groups: Vec<std::ops::Range<usize>> = Vec::new();
        let mut cells = points.iter().map(Point::cell).enumerate().peekable();
        while let Some((start, cell)) = cells.next() {
            let mut end = start + 1;
            while cells.next_if(|(_, c)| *c == cell).is_some() {
                end += 1;
            }
            spans.push(Span::of(cell));
            groups.push(start..end);
        }

        // Each zone's covering is disjoint, so a point overlaps at most one
        // cell per zone and can only be counted once for that zone.
        let mut counts: HashMap<u32, u32> = HashMap::new();
        let (mut candidates, mut exact_tests) = (0u64, 0u64);
        sweep(&index.spans, &spans, |zi, gi| {
            let zone = index.zone[zi];
            let group = &points[groups[gi].clone()];
            candidates += group.len() as u64;
            let (zs, ps) = (index.spans[zi], spans[gi]);
            let n = if index.interior[zi] && zs.lo <= ps.lo && ps.hi <= zs.hi {
                group.len() as u32
            } else {
                let geom = &self.zones[zone as usize].geometry;
                exact_tests += group.len() as u64;
                group
                    .iter()
                    .filter(|p| geom.intersects(&geo::Point::new(p.lng, p.lat)))
                    .count() as u32
            };
            if n > 0 {
                *counts.entry(zone).or_default() += n;
            }
        });
        let mut counts: Vec<(u32, u32)> = counts.into_iter().collect();
        counts.sort_unstable();
        (counts, candidates, exact_tests)
    }
}

/// Key of the fingerprint entry in the `zones` CF; its length (4) can't clash
/// with the 12-byte covering keys.
const ZONES_META_KEY: &[u8] = b"meta";

/// A stable hash (FNV-1a) of zone geometries and covering options, so saved
/// coverings are only reused for exactly the data they were computed from.
pub fn zones_fingerprint(
    raw: &[(String, String, MultiPolygon<f64>)],
    opts: ZoneCoverOptions,
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for b in bytes {
            h = (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3);
        }
    };
    eat(&[opts.max_level]);
    eat(&(opts.max_cells as u64).to_le_bytes());
    eat(&(raw.len() as u64).to_le_bytes());
    for (_, _, mp) in raw {
        eat(&(mp.0.len() as u64).to_le_bytes());
        for poly in &mp.0 {
            for ring in std::iter::once(poly.exterior()).chain(poly.interiors()) {
                eat(&(ring.0.len() as u64).to_le_bytes());
                for c in &ring.0 {
                    eat(&c.x.to_le_bytes());
                    eat(&c.y.to_le_bytes());
                }
            }
        }
    }
    h
}

/// Covers every zone, spread over a few threads (coverings are independent).
fn cover_all(geoms: &[&MultiPolygon<f64>], opts: ZoneCoverOptions) -> Vec<Vec<ZoneCell>> {
    let threads = std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .min(8);
    let chunk = geoms.len().div_ceil(threads).max(1);
    std::thread::scope(|s| {
        let handles: Vec<_> = geoms
            .chunks(chunk)
            .map(|part| {
                s.spawn(move || part.iter().map(|g| cover_zone(g, opts)).collect::<Vec<_>>())
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("cover thread"))
            .collect()
    })
}

/// Covers one zone by recursive subdivision, coarse cells first.
///
/// Each cell is tested through its lat/lng bounding rectangle rather than
/// its four vertices: S2 cell edges are geodesics that bulge slightly in
/// lng/lat, and the bound contains that bulge, so "bound inside zone" safely
/// implies "cell inside zone" and "bound outside zone" implies "cell outside".
pub fn cover_zone(zone: &MultiPolygon<f64>, opts: ZoneCoverOptions) -> Vec<ZoneCell> {
    let Some(bbox) = zone.bounding_rect() else {
        return Vec::new();
    };
    let start_rect = Rect {
        west: bbox.min().x,
        south: bbox.min().y,
        east: bbox.max().x,
        north: bbox.max().y,
    };
    let start = cover::cover_rect(&[start_rect], 8);
    let prepared = PreparedGeometry::from(zone);

    let mut queue: VecDeque<CellID> = start.into();
    let mut out = Vec::new();
    while let Some(c) = queue.pop_front() {
        let b = Cell::from(c).rect_bound();
        let bound = geo::Rect::new(
            geo::coord! { x: b.lng_lo().deg(), y: b.lat_lo().deg() },
            geo::coord! { x: b.lng_hi().deg(), y: b.lat_hi().deg() },
        );
        if !bound.intersects(&bbox) {
            continue;
        }
        let m = prepared.relate(&bound.to_polygon());
        if m.is_contains() {
            out.push(ZoneCell {
                cell: c,
                interior: true,
            });
        } else if m.is_intersects() {
            let room = out.len() + queue.len() + 4 <= opts.max_cells;
            if c.level() < opts.max_level as u64 && room {
                queue.extend(c.children());
            } else {
                out.push(ZoneCell {
                    cell: c,
                    interior: false,
                });
            }
        }
    }
    out.sort_by_key(|z| z.cell);
    out
}

impl Engine {
    pub fn set_zones(&self, zones: ZoneSet) {
        *self.zones.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(zones);
    }

    pub fn zones(&self) -> Arc<ZoneSet> {
        self.zones.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Persists coverings in the `zones` CF, replacing any previous ones:
    /// zone id (u32 BE) ‖ cell (u64 BE) → interior (u8), plus a meta key holding
    /// the [`zones_fingerprint`] of the data they were computed from.
    pub fn save_zone_coverings(&self, zones: &ZoneSet, fingerprint: u64) -> Result<()> {
        let cf = self.cf(CF_ZONES);
        let mut batch = WriteBatch::default();
        batch.delete_range_cf(&cf, &[][..], &[0xffu8; 13][..]);
        batch.put_cf(&cf, ZONES_META_KEY, fingerprint.to_be_bytes());
        for z in &zones.zones {
            for c in &z.covering {
                let mut k = [0u8; 12];
                k[..4].copy_from_slice(&z.id.to_be_bytes());
                k[4..].copy_from_slice(&c.cell.0.to_be_bytes());
                batch.put_cf(&cf, k, [c.interior as u8]);
            }
        }
        self.db.write(batch)?;
        Ok(())
    }

    /// Loads coverings saved by [`Engine::save_zone_coverings`], but only if
    /// they were computed from data with this `fingerprint` (`n` zones).
    pub fn load_zone_coverings(
        &self,
        n: usize,
        fingerprint: u64,
    ) -> Result<Option<Vec<Vec<ZoneCell>>>> {
        let cf = self.cf(CF_ZONES);
        match self.db.get_cf(&cf, ZONES_META_KEY)? {
            Some(v) if v.as_slice() == fingerprint.to_be_bytes() => {}
            _ => return Ok(None),
        }
        let mut out: Vec<Vec<ZoneCell>> = vec![Vec::new(); n];
        for kv in self.db.iterator_cf(&cf, IteratorMode::Start) {
            let (k, v) = kv?;
            if k.len() != 12 {
                continue; // The meta key.
            }
            let zone = u32::from_be_bytes(k[..4].try_into().expect("zone key")) as usize;
            let cell = CellID(u64::from_be_bytes(k[4..12].try_into().expect("zone key")));
            let Some(cov) = out.get_mut(zone) else {
                return Ok(None);
            };
            cov.push(ZoneCell {
                cell,
                interior: v.first() == Some(&1),
            });
        }
        Ok(out.iter().all(|c| !c.is_empty()).then_some(out))
    }

    /// Points per zone, optionally restricted to points inside `rect`, among
    /// points passing `filter`.
    pub fn zone_counts(
        &self,
        rect: Option<&Rect>,
        max_cells: Option<usize>,
        filter: &Filter,
    ) -> Result<ZoneCounts> {
        let start = Instant::now();
        let zones = self.zones();
        let mut stats = Stats::default();

        let points = match rect {
            Some(rect) => {
                let pieces = rect.pieces()?;
                let cells = cover::cover_rect(&pieces, cover::clamp_max_cells(max_cells));
                let ranges = cover::merge_ranges(&cells, cover::key_cell_gap(MERGE_GAP_KEY_CELLS));
                let mut pts = Vec::new();
                let c = self.scan_points(&ranges, |_, p| {
                    if pieces.iter().any(|r| r.contains(p.lng, p.lat)) && filter.matches(&p) {
                        pts.push(p);
                    }
                    ControlFlow::Continue(())
                })?;
                stats.covering_cells = cells.len() as u64;
                stats.ranges = ranges.len() as u64;
                stats.seeks = c.seeks;
                stats.rows_scanned = c.rows_scanned;
                pts
            }
            None => {
                // The whole keyspace as one range.
                let all = KeyRange {
                    lo: 0,
                    hi: u64::MAX - 1,
                    cells: 0..0,
                };
                let mut pts = Vec::with_capacity(self.len() as usize);
                let c = self.scan_points(std::slice::from_ref(&all), |_, p| {
                    if filter.matches(&p) {
                        pts.push(p);
                    }
                    ControlFlow::Continue(())
                })?;
                stats.ranges = 1;
                stats.seeks = c.seeks;
                stats.rows_scanned = c.rows_scanned;
                pts
            }
        };

        // Rows come back in key order, which is what the sweep needs.
        let (counts, candidates, exact_tests) = zones.count_points(&points);
        stats.rows_returned = counts.len() as u64;
        stats.candidates = Some(candidates);
        stats.exact_tests = Some(exact_tests);
        stats.micros = start.elapsed().as_micros() as u64;
        Ok(ZoneCounts { counts, stats })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_engine;
    use geo::{polygon, Contains};
    use rand::{Rng, SeedableRng};

    /// A few overlapping/adjacent synthetic zones near Manhattan, with holes and concavities.
    fn synthetic_zones() -> Vec<(String, String, MultiPolygon<f64>)> {
        let a = polygon![
            exterior: [(x: -74.02, y: 40.70), (x: -73.95, y: 40.70), (x: -73.95, y: 40.78), (x: -74.02, y: 40.78)],
            interiors: [[(x: -74.0, y: 40.72), (x: -73.97, y: 40.72), (x: -73.97, y: 40.75), (x: -74.0, y: 40.75)]],
        ];
        let b = polygon![
            (x: -73.95, y: 40.70), (x: -73.88, y: 40.69), (x: -73.90, y: 40.80),
            (x: -73.93, y: 40.74), (x: -73.95, y: 40.80),
        ];
        let c = polygon![(x: -73.99, y: 40.73), (x: -73.98, y: 40.73), (x: -73.985, y: 40.74)];
        vec![
            ("a".into(), "x".into(), MultiPolygon(vec![a])),
            ("b".into(), "x".into(), MultiPolygon(vec![b])),
            ("c".into(), "y".into(), MultiPolygon(vec![c])),
        ]
    }

    #[test]
    fn coverings_are_disjoint_and_sound() {
        let zones = ZoneSet::build(synthetic_zones(), ZoneCoverOptions::default(), None);
        let mut rng = rand::rngs::StdRng::seed_from_u64(5);
        for z in &zones.zones {
            assert!(!z.covering.is_empty());
            assert!(z.covering.len() <= ZoneCoverOptions::default().max_cells);
            assert!(z
                .covering
                .windows(2)
                .all(|w| w[0].cell.range_max() < w[1].cell.range_min()));
            for _ in 0..2000 {
                let (lng, lat) = (
                    rng.random_range(-74.03..-73.87),
                    rng.random_range(40.68..40.81),
                );
                let inside = z.geometry.contains(&geo::Point::new(lng, lat));
                let cell = crate::keys::key_cell(lng, lat);
                let hit = z.covering.iter().find(|c| c.cell.contains(&cell));
                if inside {
                    assert!(hit.is_some(), "covering misses an inside point");
                }
                if hit.is_some_and(|c| c.interior) {
                    assert!(inside, "interior cell holds an outside point");
                }
            }
        }
    }

    #[test]
    fn join_matches_brute_force() {
        let (_d, e) = temp_engine();
        let zones = ZoneSet::build(
            synthetic_zones(),
            ZoneCoverOptions {
                max_level: 16,
                max_cells: 128,
            },
            None,
        );
        let mut rng = rand::rngs::StdRng::seed_from_u64(9);
        let pts: Vec<Point> = (0..20_000)
            .map(|id| Point {
                id,
                lng: rng.random_range(-74.03..-73.87),
                lat: rng.random_range(40.68..40.81),
                kind: (id % 3 == 0) as u16,
                ..Point::default()
            })
            .collect();
        e.upsert_many(&pts).unwrap();
        e.save_zone_coverings(&zones, 7).unwrap();
        // Coverings computed from different data are never reused.
        assert!(e.load_zone_coverings(zones.len(), 8).unwrap().is_none());
        let reloaded = e.load_zone_coverings(zones.len(), 7).unwrap().unwrap();
        assert_eq!(
            reloaded,
            zones
                .zones
                .iter()
                .map(|z| z.covering.clone())
                .collect::<Vec<_>>()
        );

        let oracle = |filter: &dyn Fn(&Point) -> bool| -> Vec<(u32, u32)> {
            zones
                .zones
                .iter()
                .map(|z| {
                    let n = pts
                        .iter()
                        .filter(|p| {
                            filter(p) && z.geometry.intersects(&geo::Point::new(p.lng, p.lat))
                        })
                        .count();
                    (z.id, n as u32)
                })
                .filter(|(_, n)| *n > 0)
                .collect()
        };
        let rect = Rect {
            west: -73.99,
            south: 40.71,
            east: -73.92,
            north: 40.76,
        };
        let want_all = oracle(&|_| true);
        let want_rect = oracle(&|p| rect.contains(p.lng, p.lat));
        let want_kind1 = oracle(&|p| rect.contains(p.lng, p.lat) && p.kind == 1);
        e.set_zones(zones);

        let all_rows = Filter::default();
        let all = e.zone_counts(None, None, &all_rows).unwrap();
        assert_eq!(all.counts, want_all);
        let stats = &all.stats;
        assert!(
            stats.exact_tests.unwrap() < stats.candidates.unwrap(),
            "interior cells skip tests"
        );

        let some = e.zone_counts(Some(&rect), Some(32), &all_rows).unwrap();
        assert_eq!(some.counts, want_rect);
        let kind1 = Filter {
            kinds: Some(vec![1]),
            ..Filter::default()
        };
        let some = e.zone_counts(Some(&rect), Some(32), &kind1).unwrap();
        assert_eq!(some.counts, want_kind1);
        let none = e.zone_counts(None, None, &Filter::datasets([])).unwrap();
        assert!(none.counts.is_empty());
    }

    #[test]
    fn fingerprint_tracks_geometry_and_options() {
        let opts = ZoneCoverOptions::default();
        let a = synthetic_zones();
        let mut b = synthetic_zones();
        assert_eq!(zones_fingerprint(&a, opts), zones_fingerprint(&b, opts));
        // Same zone count, one vertex moved.
        b[2].2 .0[0].exterior_mut(|r| r.0[0].x += 1e-9);
        assert_ne!(zones_fingerprint(&a, opts), zones_fingerprint(&b, opts));
        let other = ZoneCoverOptions {
            max_cells: 64,
            ..opts
        };
        assert_ne!(zones_fingerprint(&a, opts), zones_fingerprint(&a, other));
    }

    #[test]
    fn parses_nyc_zones() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/nyc_nta.geojson"
        ))
        .expect("data file");
        let raw = ZoneSet::parse_geojson(&text).unwrap();
        assert_eq!(raw.len(), 262);
        assert!(raw
            .iter()
            .all(|(name, borough, _)| !name.is_empty() && !borough.is_empty()));
    }
}
