//! Byte layouts for the RocksDB column families.
//!
//! All integers in keys are big-endian so that RocksDB's bytewise comparator
//! orders keys exactly like the numeric (Hilbert-curve) order of S2 cell ids.

use s2::cellid::CellID;
use s2::latlng::LatLng;

/// Points are keyed by the level-16 cell that contains them (~140 m).
pub const KEY_LEVEL: u8 = 16;
/// Per-cell counts are maintained for every level in this inclusive range.
pub const COUNT_LEVEL_MIN: u8 = 2;
pub const COUNT_LEVEL_MAX: u8 = 16;

pub const POINT_KEY_LEN: usize = 12;
pub const POINT_VALUE_LEN: usize = 24;
pub const COUNT_KEY_LEN: usize = 9;

/// A stored point: what `/api/points` returns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub id: u32,
    pub lng: f64,
    pub lat: f64,
    pub heading: f32,
    pub speed: f32,
}

impl Point {
    pub fn cell(&self) -> CellID {
        key_cell(self.lng, self.lat)
    }
}

/// The level-16 cell that keys a point at this position.
pub fn key_cell(lng: f64, lat: f64) -> CellID {
    CellID::from(LatLng::from_degrees(lat, lng)).parent(KEY_LEVEL as u64)
}

/// `points` key: cell id (u64 BE) ‖ object id (u32 BE).
pub fn point_key(cell: CellID, id: u32) -> [u8; POINT_KEY_LEN] {
    let mut k = [0u8; POINT_KEY_LEN];
    k[..8].copy_from_slice(&cell.0.to_be_bytes());
    k[8..].copy_from_slice(&id.to_be_bytes());
    k
}

pub fn decode_point_key(k: &[u8]) -> (CellID, u32) {
    let cell = u64::from_be_bytes(k[..8].try_into().expect("point key"));
    let id = u32::from_be_bytes(k[8..12].try_into().expect("point key"));
    (CellID(cell), id)
}

/// `points` value: lng f64, lat f64, heading f32, speed f32 (little-endian).
pub fn point_value(p: &Point) -> [u8; POINT_VALUE_LEN] {
    let mut v = [0u8; POINT_VALUE_LEN];
    v[..8].copy_from_slice(&p.lng.to_le_bytes());
    v[8..16].copy_from_slice(&p.lat.to_le_bytes());
    v[16..20].copy_from_slice(&p.heading.to_le_bytes());
    v[20..24].copy_from_slice(&p.speed.to_le_bytes());
    v
}

pub fn decode_point(id: u32, v: &[u8]) -> Point {
    Point {
        id,
        lng: f64::from_le_bytes(v[..8].try_into().expect("point value")),
        lat: f64::from_le_bytes(v[8..16].try_into().expect("point value")),
        heading: f32::from_le_bytes(v[16..20].try_into().expect("point value")),
        speed: f32::from_le_bytes(v[20..24].try_into().expect("point value")),
    }
}

/// `objects` key: object id (u32 BE). The value is the current key cell (u64 BE).
pub fn object_key(id: u32) -> [u8; 4] {
    id.to_be_bytes()
}

/// `counts` key: level (u8) ‖ cell id at that level (u64 BE).
pub fn count_key(level: u8, cell: CellID) -> [u8; COUNT_KEY_LEN] {
    let mut k = [0u8; COUNT_KEY_LEN];
    k[0] = level;
    k[1..].copy_from_slice(&cell.0.to_be_bytes());
    k
}

/// Same as [`count_key`] but for an arbitrary u64 bound (e.g. a leaf-range end).
pub fn count_bound(level: u8, raw: u64) -> [u8; COUNT_KEY_LEN] {
    count_key(level, CellID(raw))
}

pub fn decode_count_key(k: &[u8]) -> (u8, CellID) {
    (
        k[0],
        CellID(u64::from_be_bytes(k[1..9].try_into().expect("count key"))),
    )
}

pub fn decode_count(v: &[u8]) -> i64 {
    v.try_into().map(i64::from_le_bytes).unwrap_or(0)
}

/// Associative merge operator for `counts`: values and operands are i64 LE deltas.
pub fn add_merge(
    _key: &[u8],
    existing: Option<&[u8]>,
    operands: &rocksdb::MergeOperands,
) -> Option<Vec<u8>> {
    let mut total = existing.map(decode_count).unwrap_or(0);
    for op in operands {
        total += decode_count(op);
    }
    Some(total.to_le_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng};

    #[test]
    fn point_key_order_matches_cell_order() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        let mut cells: Vec<(CellID, u32)> = (0..5000)
            .map(|_| {
                let lat = rng.random_range(-90.0..90.0);
                let lng = rng.random_range(-180.0..180.0);
                (key_cell(lng, lat), rng.random())
            })
            .collect();
        let mut by_key = cells.clone();
        cells.sort_by_key(|&(c, id)| (c.0, id));
        by_key.sort_by_key(|&(c, id)| point_key(c, id));
        assert_eq!(cells, by_key);
        // Every key round-trips.
        for &(c, id) in &cells {
            assert_eq!(decode_point_key(&point_key(c, id)), (c, id));
        }
    }

    #[test]
    fn numeric_order_is_hilbert_order() {
        // Walking a cell's children in Hilbert order (via next()) yields strictly
        // increasing ids, so byte order == numeric order == curve order.
        let start = key_cell(-73.98, 40.75).parent(10);
        let mut prev = None;
        let mut c = start.child_begin_at_level(KEY_LEVEL as u64);
        let end = start.child_end_at_level(KEY_LEVEL as u64);
        while c != end {
            if let Some(p) = prev {
                assert!(point_key(p, u32::MAX) < point_key(c, 0));
            }
            prev = Some(c);
            c = c.next();
        }
    }

    #[test]
    fn count_keys_group_by_level() {
        let c = key_cell(-73.98, 40.75);
        let a = count_key(5, c.parent(5));
        let b = count_key(6, c.parent(6));
        assert!(a < b, "all level-5 keys sort before level-6 keys");
        assert_eq!(decode_count_key(&b), (6, c.parent(6)));
    }

    #[test]
    fn point_value_round_trip() {
        let p = Point {
            id: 9,
            lng: -73.9,
            lat: 40.7,
            heading: 271.5,
            speed: 12.25,
        };
        assert_eq!(decode_point(9, &point_value(&p)), p);
    }
}
