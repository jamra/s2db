//! RocksDB setup and the write path.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use rocksdb::{
    BoundColumnFamily, ColumnFamilyDescriptor, IteratorMode, MultiThreaded, Options, WriteBatch,
    WriteOptions,
};
use s2::cellid::CellID;

use crate::keys::{self, Point, COUNT_LEVEL_MAX, COUNT_LEVEL_MIN};
use crate::zones::ZoneSet;
use crate::Result;

pub(crate) const CF_POINTS: &str = "points";
pub(crate) const CF_OBJECTS: &str = "objects";
pub(crate) const CF_COUNTS: &str = "counts";
pub(crate) const CF_ZONES: &str = "zones";

/// Writes to the same object are serialised by hashing its id onto one of these locks.
const LOCK_STRIPES: usize = 64;

pub(crate) type Db = rocksdb::DBWithThreadMode<MultiThreaded>;

#[derive(Clone, Debug, Default)]
pub struct EngineOptions {
    /// Delete any existing database at the path before opening.
    pub fresh: bool,
    /// Skip the write-ahead log (fine when the data is re-seeded on start).
    pub disable_wal: bool,
}

pub struct Engine {
    pub(crate) db: Db,
    stripes: Vec<Mutex<()>>,
    disable_wal: bool,
    live: AtomicU64,
    pub(crate) zones: RwLock<Arc<ZoneSet>>,
}

impl Engine {
    pub fn open(path: impl AsRef<Path>, opts: EngineOptions) -> Result<Self> {
        let path = path.as_ref();
        if opts.fresh && path.exists() {
            std::fs::remove_dir_all(path)
                .map_err(|e| crate::Error::Other(format!("wiping {}: {e}", path.display())))?;
        }

        let mut db_opts = Options::default();
        db_opts.create_if_missing(true);
        db_opts.create_missing_column_families(true);
        db_opts.increase_parallelism(2);

        // Moving objects overwrite the same keys constantly. Small memtables
        // flush often, and flushing drops shadowed versions that range scans
        // would otherwise have to step over.
        // Measured with the 100k-object sim: 64 MB -> 8 MB made scans ~4x faster.
        let write_buffer = 8 << 20;
        let mut points = Options::default();
        points.set_compression_type(rocksdb::DBCompressionType::Lz4);
        points.set_write_buffer_size(write_buffer);
        let mut counts = Options::default();
        counts.set_merge_operator_associative("i64_add", keys::add_merge);
        counts.set_write_buffer_size(write_buffer);
        let cfs = vec![
            ColumnFamilyDescriptor::new(CF_POINTS, points),
            ColumnFamilyDescriptor::new(CF_OBJECTS, Options::default()),
            ColumnFamilyDescriptor::new(CF_COUNTS, counts),
            ColumnFamilyDescriptor::new(CF_ZONES, Options::default()),
        ];
        let db = Db::open_cf_descriptors(&db_opts, path, cfs)?;

        let live = db
            .iterator_cf(
                &db.cf_handle(CF_OBJECTS).expect("objects cf"),
                IteratorMode::Start,
            )
            .count();
        Ok(Engine {
            db,
            stripes: (0..LOCK_STRIPES).map(|_| Mutex::new(())).collect(),
            disable_wal: opts.disable_wal,
            live: AtomicU64::new(live as u64),
            zones: RwLock::new(Arc::new(ZoneSet::default())),
        })
    }

    pub(crate) fn cf(&self, name: &str) -> Arc<BoundColumnFamily<'_>> {
        self.db.cf_handle(name).expect("column family exists")
    }

    /// Number of live objects.
    pub fn len(&self) -> u64 {
        self.live.load(Ordering::Relaxed)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn upsert(&self, p: Point) -> Result<()> {
        self.upsert_many(&[p])
    }

    /// Inserts or moves objects in one atomic WriteBatch.
    ///
    /// For each object: if its level-16 cell is unchanged the value is
    /// overwritten in place; otherwise the old key is deleted, the new one put,
    /// and counts are moved only at levels where the ancestor cell changed.
    pub fn upsert_many(&self, points: &[Point]) -> Result<()> {
        if points.is_empty() {
            return Ok(());
        }
        let _guards = self.lock_ids(points.iter().map(|p| p.id));

        let objects = self.cf(CF_OBJECTS);
        let points_cf = self.cf(CF_POINTS);
        let counts = self.cf(CF_COUNTS);

        let ids: Vec<[u8; 4]> = points.iter().map(|p| keys::object_key(p.id)).collect();
        let olds = self.db.batched_multi_get_cf(&objects, ids.iter(), false);
        // Tracks cells written earlier in this batch, in case an id appears twice.
        let mut in_batch: HashMap<u32, CellID> = HashMap::new();
        let mut batch = WriteBatch::default();
        let mut inserted = 0u64;

        for (p, old) in points.iter().zip(olds) {
            let old = match in_batch.get(&p.id) {
                Some(&c) => Some(c),
                None => old?.map(|v| CellID(u64::from_be_bytes(v[..8].try_into().expect("cell")))),
            };
            let new = p.cell();
            let value = keys::point_value(p);
            match old {
                Some(old) if old == new => {
                    batch.put_cf(&points_cf, keys::point_key(new, p.id), value);
                }
                Some(old) => {
                    batch.delete_cf(&points_cf, keys::point_key(old, p.id));
                    batch.put_cf(&points_cf, keys::point_key(new, p.id), value);
                    batch.put_cf(&objects, keys::object_key(p.id), new.0.to_be_bytes());
                    // Ancestors are shared above the first common level, so stop there.
                    for level in (COUNT_LEVEL_MIN..=COUNT_LEVEL_MAX).rev() {
                        let (a, b) = (old.parent(level as u64), new.parent(level as u64));
                        if a == b {
                            break;
                        }
                        batch.merge_cf(&counts, keys::count_key(level, a), (-1i64).to_le_bytes());
                        batch.merge_cf(&counts, keys::count_key(level, b), 1i64.to_le_bytes());
                    }
                }
                None => {
                    batch.put_cf(&points_cf, keys::point_key(new, p.id), value);
                    batch.put_cf(&objects, keys::object_key(p.id), new.0.to_be_bytes());
                    for level in COUNT_LEVEL_MIN..=COUNT_LEVEL_MAX {
                        let c = new.parent(level as u64);
                        batch.merge_cf(&counts, keys::count_key(level, c), 1i64.to_le_bytes());
                    }
                    inserted += 1;
                }
            }
            in_batch.insert(p.id, new);
        }

        let mut wo = WriteOptions::default();
        wo.disable_wal(self.disable_wal);
        self.db.write_opt(batch, &wo)?;
        self.live.fetch_add(inserted, Ordering::Relaxed);
        Ok(())
    }

    /// Locks every stripe touched by `ids`, in stripe order to avoid deadlocks.
    fn lock_ids(&self, ids: impl Iterator<Item = u32>) -> Vec<MutexGuard<'_, ()>> {
        let mut used = [false; LOCK_STRIPES];
        for id in ids {
            used[id as usize % LOCK_STRIPES] = true;
        }
        used.iter()
            .zip(&self.stripes)
            .filter(|(u, _)| **u)
            .map(|(_, m)| m.lock().unwrap_or_else(|e| e.into_inner()))
            .collect()
    }

    pub fn get(&self, id: u32) -> Result<Option<Point>> {
        let Some(cell) = self.db.get_cf(&self.cf(CF_OBJECTS), keys::object_key(id))? else {
            return Ok(None);
        };
        let cell = CellID(u64::from_be_bytes(cell[..8].try_into().expect("cell")));
        Ok(self
            .db
            .get_cf(&self.cf(CF_POINTS), keys::point_key(cell, id))?
            .map(|v| keys::decode_point(id, &v)))
    }

    /// The stored count for one cell at a count level (0 if never written).
    pub fn count(&self, level: u8, cell: CellID) -> Result<i64> {
        let cell = cell.parent(level as u64);
        Ok(self
            .db
            .get_cf(&self.cf(CF_COUNTS), keys::count_key(level, cell))?
            .map(|v| keys::decode_count(&v))
            .unwrap_or(0))
    }

    /// Every stored point, in key order.
    pub fn all_points(&self) -> Result<Vec<Point>> {
        let mut out = Vec::with_capacity(self.len() as usize);
        for kv in self
            .db
            .iterator_cf(&self.cf(CF_POINTS), IteratorMode::Start)
        {
            let (k, v) = kv?;
            let (_, id) = keys::decode_point_key(&k);
            out.push(keys::decode_point(id, &v));
        }
        Ok(out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rand::{Rng, SeedableRng};

    pub(crate) fn temp_engine() -> (tempfile::TempDir, Engine) {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(
            dir.path().join("db"),
            EngineOptions {
                fresh: true,
                disable_wal: true,
            },
        )
        .unwrap();
        (dir, e)
    }

    #[test]
    fn upsert_and_get() {
        let (_d, e) = temp_engine();
        let p = Point {
            id: 1,
            lng: -73.98,
            lat: 40.75,
            heading: 90.0,
            speed: 5.0,
        };
        e.upsert(p).unwrap();
        assert_eq!(e.get(1).unwrap(), Some(p));
        assert_eq!(e.len(), 1);
        // Tiny move: same cell, overwritten in place.
        let q = Point {
            lng: -73.98001,
            ..p
        };
        e.upsert(q).unwrap();
        assert_eq!(e.get(1).unwrap(), Some(q));
        assert_eq!(e.all_points().unwrap(), vec![q]);
        assert_eq!(e.len(), 1);
    }

    #[test]
    fn counts_consistent_after_many_moves() {
        let (_d, e) = temp_engine();
        let mut rng = rand::rngs::StdRng::seed_from_u64(42);
        let n = 500u32;
        let mut pts: Vec<Point> = (0..n)
            .map(|id| Point {
                id,
                lng: rng.random_range(-74.1..-73.8),
                lat: rng.random_range(40.6..40.9),
                heading: 0.0,
                speed: 0.0,
            })
            .collect();
        e.upsert_many(&pts).unwrap();
        for round in 0..40 {
            // Mix of small (often same-cell) and large moves, batched and single.
            for p in pts.iter_mut() {
                let step = if round % 3 == 0 { 0.05 } else { 0.0005 };
                p.lng = (p.lng + rng.random_range(-step..step)).clamp(-74.1, -73.8);
                p.lat = (p.lat + rng.random_range(-step..step)).clamp(40.6, 40.9);
            }
            if round % 2 == 0 {
                e.upsert_many(&pts).unwrap();
            } else {
                for p in &pts {
                    e.upsert(*p).unwrap();
                }
            }
        }
        // A batch containing the same id twice must still leave counts right.
        let mut twice = pts[0];
        twice.lng += 0.1;
        e.upsert_many(&[twice, pts[0]]).unwrap();

        let stored = e.all_points().unwrap();
        assert_eq!(stored.len(), n as usize);
        assert_eq!(e.len(), n as u64);
        for level in COUNT_LEVEL_MIN..=COUNT_LEVEL_MAX {
            let mut expect: HashMap<u64, i64> = HashMap::new();
            for p in &pts {
                *expect.entry(p.cell().parent(level as u64).0).or_default() += 1;
            }
            // Every stored nonzero count matches, and the totals agree.
            let mut total = 0;
            for (cell, want) in &expect {
                assert_eq!(
                    e.count(level, CellID(*cell)).unwrap(),
                    *want,
                    "level {level}"
                );
                total += want;
            }
            assert_eq!(total, n as i64);
        }
        // No stale counts: every stored key is either expected or zero.
        for kv in e.db.iterator_cf(&e.cf(CF_COUNTS), IteratorMode::Start) {
            let (k, v) = kv.unwrap();
            let (level, cell) = keys::decode_count_key(&k);
            let want = pts
                .iter()
                .filter(|p| p.cell().parent(level as u64) == cell)
                .count();
            assert_eq!(
                keys::decode_count(&v),
                want as i64,
                "level {level} cell {cell:?}"
            );
        }
        let mut sorted = pts.clone();
        sorted.sort_by_key(|p| keys::point_key(p.cell(), p.id));
        assert_eq!(stored, sorted);
    }
}
