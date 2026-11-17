//! RocksDB setup and the write path.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use rocksdb::{
    BoundColumnFamily, ColumnFamilyDescriptor, IteratorMode, MultiThreaded, Options, ReadOptions,
    WriteBatch, WriteOptions,
};
use s2::cellid::CellID;

use crate::catalog::{Catalog, CF_DATASETS, CF_DICTS, CF_EXT_IDS, CF_EXT_REV, CF_META};
use crate::keys::{self, ObjectState, Point, COUNT_LEVEL_MAX, COUNT_LEVEL_MIN};
use crate::zones::ZoneSet;
use crate::{Error, Result};

pub(crate) const CF_POINTS: &str = "points";
pub(crate) const CF_OBJECTS: &str = "objects";
pub(crate) const CF_COUNTS: &str = "counts";
pub(crate) const CF_ZONES: &str = "zones";
pub(crate) const CF_EXPIRY: &str = "expiry";

/// On-disk layout version, stored in `meta`. v1 had no datasets.
const FORMAT_VERSION: u32 = 2;
const META_FORMAT: &[u8] = b"format";

/// Writes to the same object are serialised by hashing its id onto one of these locks.
const LOCK_STRIPES: usize = 64;
/// Objects per delete batch when emptying or expiring a dataset.
const DELETE_CHUNK: usize = 10_000;

pub(crate) type Db = rocksdb::DBWithThreadMode<MultiThreaded>;

#[derive(Clone, Debug, Default)]
pub struct EngineOptions {
    /// Delete any existing database at the path before opening.
    pub fresh: bool,
    /// Skip the write-ahead log for every write (tests, throwaway data).
    pub disable_wal: bool,
}

pub struct Engine {
    pub(crate) db: Db,
    stripes: Vec<Mutex<()>>,
    disable_wal: bool,
    live: AtomicU64,
    pub(crate) zones: RwLock<Arc<ZoneSet>>,
    pub(crate) catalog: Catalog,
}

/// Count and last-update changes from one write batch, applied after it commits.
#[derive(Default)]
struct Deltas(HashMap<u16, (i64, u32)>);

impl Deltas {
    fn add(&mut self, dataset: u16, count: i64, ts: u32) {
        let e = self.0.entry(dataset).or_default();
        e.0 += count;
        e.1 = e.1.max(ts);
    }
}

impl Engine {
    pub fn open(path: impl AsRef<Path>, opts: EngineOptions) -> Result<Self> {
        let path = path.as_ref();
        if opts.fresh && path.exists() {
            std::fs::remove_dir_all(path)
                .map_err(|e| Error::Other(format!("wiping {}: {e}", path.display())))?;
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
        let small = || {
            let mut o = Options::default();
            o.set_write_buffer_size(write_buffer);
            o
        };
        let cfs = vec![
            ColumnFamilyDescriptor::new(CF_POINTS, points),
            ColumnFamilyDescriptor::new(CF_OBJECTS, small()),
            ColumnFamilyDescriptor::new(CF_COUNTS, counts),
            ColumnFamilyDescriptor::new(CF_ZONES, Options::default()),
            ColumnFamilyDescriptor::new(CF_EXPIRY, small()),
            ColumnFamilyDescriptor::new(CF_EXT_IDS, small()),
            ColumnFamilyDescriptor::new(CF_EXT_REV, small()),
            ColumnFamilyDescriptor::new(CF_DICTS, Options::default()),
            ColumnFamilyDescriptor::new(CF_DATASETS, Options::default()),
            ColumnFamilyDescriptor::new(CF_META, Options::default()),
        ];
        let db = Db::open_cf_descriptors(&db_opts, path, cfs)?;
        check_format(&db, path)?;
        let (catalog, live) = Catalog::load(&db)?;

        Ok(Engine {
            db,
            stripes: (0..LOCK_STRIPES).map(|_| Mutex::new(())).collect(),
            disable_wal: opts.disable_wal,
            live: AtomicU64::new(live),
            zones: RwLock::new(Arc::new(ZoneSet::default())),
            catalog,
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
        self.upsert_many(&[p]).map(|_| ())
    }

    /// Inserts or moves objects in one atomic WriteBatch. Returns how many
    /// objects were new.
    ///
    /// For each object: if its level-16 cell and dataset are unchanged the
    /// value is overwritten in place; otherwise the old key is deleted, the new
    /// one put, and counts are moved only at levels where the ancestor cell
    /// changed. The expiry index follows `(dataset, updated_at)`.
    pub fn upsert_many(&self, points: &[Point]) -> Result<u64> {
        self.write_points(points, self.disable_wal)
    }

    fn write_points(&self, points: &[Point], disable_wal: bool) -> Result<u64> {
        if points.is_empty() {
            return Ok(0);
        }
        {
            let datasets = self.catalog.read_datasets();
            if let Some(p) = points.iter().find(|p| !datasets.contains_key(&p.dataset)) {
                return Err(Error::BadInput(format!("unknown dataset id {}", p.dataset)));
            }
        }
        let _guards = self.lock_ids(points.iter().map(|p| p.id));

        let objects = self.cf(CF_OBJECTS);
        let points_cf = self.cf(CF_POINTS);
        let counts = self.cf(CF_COUNTS);
        let expiry = self.cf(CF_EXPIRY);

        let ids: Vec<[u8; 4]> = points.iter().map(|p| keys::object_key(p.id)).collect();
        let olds = self.db.batched_multi_get_cf(&objects, ids.iter(), false);
        // Tracks state written earlier in this batch, in case an id appears twice.
        let mut in_batch: HashMap<u32, ObjectState> = HashMap::new();
        let mut batch = WriteBatch::default();
        let mut inserted = 0u64;
        let mut deltas = Deltas::default();

        for (p, old) in points.iter().zip(olds) {
            let old = match in_batch.get(&p.id) {
                Some(&s) => Some(s),
                None => old?.map(|v| keys::decode_object(&v)),
            };
            let new = ObjectState {
                cell: p.cell(),
                dataset: p.dataset,
                updated_at: p.updated_at,
            };
            let value = keys::point_value(p);
            match old {
                Some(old) => {
                    if old.cell != new.cell {
                        batch.delete_cf(&points_cf, keys::point_key(old.cell, p.id));
                    }
                    batch.put_cf(&points_cf, keys::point_key(new.cell, p.id), value);
                    if old != new {
                        batch.put_cf(&objects, keys::object_key(p.id), keys::object_value(&new));
                    }
                    if (old.dataset, old.updated_at) != (new.dataset, new.updated_at) {
                        batch.delete_cf(
                            &expiry,
                            keys::expiry_key(old.dataset, old.updated_at, p.id),
                        );
                        batch.put_cf(
                            &expiry,
                            keys::expiry_key(new.dataset, new.updated_at, p.id),
                            [],
                        );
                    }
                    if old.dataset != new.dataset {
                        count_merges(&mut batch, &counts, old.dataset, old.cell, -1);
                        count_merges(&mut batch, &counts, new.dataset, new.cell, 1);
                        deltas.add(old.dataset, -1, 0);
                        deltas.add(new.dataset, 1, new.updated_at);
                    } else {
                        // Ancestors are shared above the first common level, so stop there.
                        for level in (COUNT_LEVEL_MIN..=COUNT_LEVEL_MAX).rev() {
                            let (a, b) =
                                (old.cell.parent(level as u64), new.cell.parent(level as u64));
                            if a == b {
                                break;
                            }
                            let ds = new.dataset;
                            batch.merge_cf(
                                &counts,
                                keys::count_key(ds, level, a),
                                (-1i64).to_le_bytes(),
                            );
                            batch.merge_cf(
                                &counts,
                                keys::count_key(ds, level, b),
                                1i64.to_le_bytes(),
                            );
                        }
                        deltas.add(new.dataset, 0, new.updated_at);
                    }
                }
                None => {
                    batch.put_cf(&points_cf, keys::point_key(new.cell, p.id), value);
                    batch.put_cf(&objects, keys::object_key(p.id), keys::object_value(&new));
                    batch.put_cf(
                        &expiry,
                        keys::expiry_key(new.dataset, new.updated_at, p.id),
                        [],
                    );
                    count_merges(&mut batch, &counts, new.dataset, new.cell, 1);
                    deltas.add(new.dataset, 1, new.updated_at);
                    inserted += 1;
                }
            }
            in_batch.insert(p.id, new);
        }

        self.commit(batch, disable_wal)?;
        self.live.fetch_add(inserted, Ordering::Relaxed);
        self.apply_deltas(deltas);
        Ok(inserted)
    }

    fn commit(&self, batch: WriteBatch, disable_wal: bool) -> Result<()> {
        let mut wo = WriteOptions::default();
        wo.disable_wal(disable_wal);
        self.db.write_opt(batch, &wo)?;
        Ok(())
    }

    fn apply_deltas(&self, deltas: Deltas) {
        for (ds, (count, ts)) in deltas.0 {
            if let Some(s) = self.catalog.stats(ds) {
                s.count.fetch_add(count, Ordering::Relaxed);
                s.last_update.fetch_max(ts, Ordering::Relaxed);
            }
        }
    }

    pub fn delete(&self, id: u32) -> Result<bool> {
        self.delete_many(&[id]).map(|n| n == 1)
    }

    /// Deletes objects by engine id in one atomic WriteBatch: point key,
    /// reverse index, expiry key and counts at every level. Unknown ids are
    /// ignored. Returns how many objects were deleted.
    pub fn delete_many(&self, ids: &[u32]) -> Result<u64> {
        self.delete_where(ids, |_| true)
    }

    /// Deletes those of `ids` whose current state passes `pred`, checked
    /// under the object locks (so a concurrent refresh is not lost).
    fn delete_where(&self, ids: &[u32], pred: impl Fn(&ObjectState) -> bool) -> Result<u64> {
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Ok(0);
        }
        let _guards = self.lock_ids(ids.iter().copied());
        let objects = self.cf(CF_OBJECTS);
        let points_cf = self.cf(CF_POINTS);
        let counts = self.cf(CF_COUNTS);
        let expiry = self.cf(CF_EXPIRY);
        let ks: Vec<[u8; 4]> = ids.iter().map(|&id| keys::object_key(id)).collect();
        let olds = self.db.batched_multi_get_cf(&objects, ks.iter(), false);

        let mut batch = WriteBatch::default();
        let mut deltas = Deltas::default();
        let mut deleted = 0u64;
        for (&id, old) in ids.iter().zip(olds) {
            let Some(v) = old? else { continue };
            let o = keys::decode_object(&v);
            if !pred(&o) {
                continue;
            }
            batch.delete_cf(&points_cf, keys::point_key(o.cell, id));
            batch.delete_cf(&objects, keys::object_key(id));
            batch.delete_cf(&expiry, keys::expiry_key(o.dataset, o.updated_at, id));
            count_merges(&mut batch, &counts, o.dataset, o.cell, -1);
            deltas.add(o.dataset, -1, 0);
            deleted += 1;
        }
        if deleted == 0 {
            return Ok(0);
        }
        self.commit(batch, self.disable_wal)?;
        self.live.fetch_sub(deleted, Ordering::Relaxed);
        self.apply_deltas(deltas);
        Ok(deleted)
    }

    /// Deletes objects of a dataset by external id. Unknown ids are ignored.
    pub fn delete_external(&self, dataset: u16, ext: &[&str]) -> Result<u64> {
        let ids: Vec<u32> = self
            .lookup_ids(dataset, ext)?
            .into_iter()
            .flatten()
            .collect();
        self.delete_where(&ids, |o| o.dataset == dataset)
    }

    /// Deletes every object of `dataset` with `updated_at < cutoff` (TTL expiry).
    pub fn expire(&self, dataset: u16, cutoff: u32) -> Result<u64> {
        self.delete_before(dataset, cutoff as u64)
    }

    /// Deletes every object of `dataset`. The dataset stays registered.
    pub fn clear_dataset(&self, dataset: u16) -> Result<u64> {
        self.delete_before(dataset, u32::MAX as u64 + 1)
    }

    /// Walks the dataset's expiry index in chunks, deleting objects with
    /// `updated_at < cutoff`. Each chunk re-checks the state under the object
    /// locks, so an object refreshed meanwhile survives.
    fn delete_before(&self, dataset: u16, cutoff: u64) -> Result<u64> {
        let mut total = 0;
        let mut after: Option<[u8; keys::EXPIRY_KEY_LEN]> = None;
        loop {
            let chunk = self.expiry_chunk(dataset, after, cutoff)?;
            let Some(&(ts, id)) = chunk.last() else {
                return Ok(total);
            };
            after = Some(keys::expiry_key(dataset, ts, id));
            let ids: Vec<u32> = chunk.iter().map(|&(_, id)| id).collect();
            total += self.delete_where(&ids, |o| {
                o.dataset == dataset && (o.updated_at as u64) < cutoff
            })?;
        }
    }

    /// Up to [`DELETE_CHUNK`] `(updated_at, id)` entries of the dataset's
    /// expiry index with `updated_at < cutoff`, strictly after key `after`.
    fn expiry_chunk(
        &self,
        dataset: u16,
        after: Option<[u8; keys::EXPIRY_KEY_LEN]>,
        cutoff: u64,
    ) -> Result<Vec<(u32, u32)>> {
        let mut ro = ReadOptions::default();
        let upper = if cutoff > u32::MAX as u64 {
            match dataset.checked_add(1) {
                Some(next) => keys::expiry_key(next, 0, 0).to_vec(),
                None => vec![0xff; keys::EXPIRY_KEY_LEN + 1],
            }
        } else {
            keys::expiry_key(dataset, cutoff as u32, 0).to_vec()
        };
        ro.set_iterate_upper_bound(upper);
        let mut it = self.db.raw_iterator_cf_opt(&self.cf(CF_EXPIRY), ro);
        match after {
            Some(k) => {
                it.seek(k);
                if it.key() == Some(&k[..]) {
                    it.next();
                }
            }
            None => it.seek(keys::expiry_key(dataset, 0, 0)),
        }
        let mut out = Vec::new();
        while let Some(k) = it.key() {
            let (ds, ts, id) = keys::decode_expiry_key(k);
            if ds != dataset || out.len() >= DELETE_CHUNK {
                break;
            }
            out.push((ts, id));
            it.next();
        }
        it.status()?;
        Ok(out)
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
        let Some(v) = self.db.get_cf(&self.cf(CF_OBJECTS), keys::object_key(id))? else {
            return Ok(None);
        };
        let o = keys::decode_object(&v);
        Ok(self
            .db
            .get_cf(&self.cf(CF_POINTS), keys::point_key(o.cell, id))?
            .map(|v| keys::decode_point(id, &v)))
    }

    /// The stored count of one dataset for one cell at a count level (0 if never written).
    pub fn count(&self, dataset: u16, level: u8, cell: CellID) -> Result<i64> {
        let cell = cell.parent(level as u64);
        Ok(self
            .db
            .get_cf(&self.cf(CF_COUNTS), keys::count_key(dataset, level, cell))?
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

/// Adds `delta` to the dataset's count of every ancestor of `cell`.
fn count_merges(
    batch: &mut WriteBatch,
    counts: &Arc<BoundColumnFamily<'_>>,
    dataset: u16,
    cell: CellID,
    delta: i64,
) {
    for level in COUNT_LEVEL_MIN..=COUNT_LEVEL_MAX {
        let c = cell.parent(level as u64);
        batch.merge_cf(
            counts,
            keys::count_key(dataset, level, c),
            delta.to_le_bytes(),
        );
    }
}

/// Stamps a new database with the current format and refuses older ones.
fn check_format(db: &Db, path: &Path) -> Result<()> {
    let meta = db.cf_handle(CF_META).expect("meta cf");
    match db.get_cf(&meta, META_FORMAT)? {
        Some(v) if v.as_slice() == FORMAT_VERSION.to_be_bytes() => Ok(()),
        Some(v) => Err(Error::Other(format!(
            "{} has storage format {:?}, this build needs {FORMAT_VERSION}; start with --fresh to wipe it",
            path.display(),
            v
        ))),
        None => {
            let objects = db.cf_handle(CF_OBJECTS).expect("objects cf");
            if db.iterator_cf(&objects, IteratorMode::Start).next().is_some() {
                return Err(Error::Other(format!(
                    "{} was written by an older s2db (format 1); start with --fresh to wipe it",
                    path.display()
                )));
            }
            db.put_cf(&meta, META_FORMAT, FORMAT_VERSION.to_be_bytes())?;
            Ok(())
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::catalog::DatasetUpdate;
    use rand::{Rng, SeedableRng};
    use std::collections::BTreeMap;

    /// A fresh engine with dataset 0 ("test") registered.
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
        assert_eq!(
            e.register_dataset("test", DatasetUpdate::default())
                .unwrap(),
            0
        );
        (dir, e)
    }

    fn pt(id: u32, lng: f64, lat: f64) -> Point {
        Point {
            id,
            lng,
            lat,
            ..Point::default()
        }
    }

    /// Checks every index against the expected live objects: points, reverse
    /// index, expiry index, per-dataset counts at every level (no stale
    /// nonzero counts), the live total and per-dataset stats.
    pub(crate) fn assert_consistent(e: &Engine, want: &BTreeMap<u32, Point>) {
        let mut stored = e.all_points().unwrap();
        stored.sort_by_key(|p| p.id);
        assert_eq!(stored, want.values().copied().collect::<Vec<_>>());
        assert_eq!(e.len(), want.len() as u64);

        let mut objects = 0;
        for kv in e.db.iterator_cf(&e.cf(CF_OBJECTS), IteratorMode::Start) {
            let (k, v) = kv.unwrap();
            let id = u32::from_be_bytes(k[..4].try_into().unwrap());
            let p = want[&id];
            let o = keys::decode_object(&v);
            assert_eq!(
                o,
                ObjectState {
                    cell: p.cell(),
                    dataset: p.dataset,
                    updated_at: p.updated_at
                }
            );
            objects += 1;
        }
        assert_eq!(objects, want.len());

        let mut expiry = Vec::new();
        for kv in e.db.iterator_cf(&e.cf(CF_EXPIRY), IteratorMode::Start) {
            expiry.push(keys::decode_expiry_key(&kv.unwrap().0));
        }
        let mut want_expiry: Vec<_> = want
            .values()
            .map(|p| (p.dataset, p.updated_at, p.id))
            .collect();
        want_expiry.sort();
        assert_eq!(expiry, want_expiry);

        let mut want_counts: HashMap<(u16, u8, u64), i64> = HashMap::new();
        for p in want.values() {
            for level in COUNT_LEVEL_MIN..=COUNT_LEVEL_MAX {
                *want_counts
                    .entry((p.dataset, level, p.cell().parent(level as u64).0))
                    .or_default() += 1;
            }
        }
        let mut seen = 0;
        for kv in e.db.iterator_cf(&e.cf(CF_COUNTS), IteratorMode::Start) {
            let (k, v) = kv.unwrap();
            let (ds, level, cell) = keys::decode_count_key(&k);
            let got = keys::decode_count(&v);
            let want = want_counts.get(&(ds, level, cell.0)).copied().unwrap_or(0);
            assert_eq!(got, want, "dataset {ds} level {level} cell {cell:?}");
            seen += (want > 0) as usize;
        }
        assert_eq!(seen, want_counts.len(), "every expected count is stored");

        for info in e.datasets() {
            let n = want.values().filter(|p| p.dataset == info.id).count();
            assert_eq!(info.count, n as u64, "dataset {}", info.name);
        }
    }

    #[test]
    fn upsert_and_get() {
        let (_d, e) = temp_engine();
        let p = Point {
            heading: 90.0,
            speed: 5.0,
            ..pt(1, -73.98, 40.75)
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
        // Unregistered datasets are refused.
        assert!(e.upsert(Point { dataset: 9, ..q }).is_err());
    }

    #[test]
    fn counts_consistent_after_many_moves() {
        let (_d, e) = temp_engine();
        let mut rng = rand::rngs::StdRng::seed_from_u64(42);
        let n = 500u32;
        let mut pts: Vec<Point> = (0..n)
            .map(|id| {
                pt(
                    id,
                    rng.random_range(-74.1..-73.8),
                    rng.random_range(40.6..40.9),
                )
            })
            .collect();
        e.upsert_many(&pts).unwrap();
        for round in 0..40 {
            // Mix of small (often same-cell) and large moves, batched and single.
            for p in pts.iter_mut() {
                let step = if round % 3 == 0 { 0.05 } else { 0.0005 };
                p.lng = (p.lng + rng.random_range(-step..step)).clamp(-74.1, -73.8);
                p.lat = (p.lat + rng.random_range(-step..step)).clamp(40.6, 40.9);
                p.updated_at = round;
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
        twice.updated_at = 999;
        e.upsert_many(&[twice, pts[0]]).unwrap();

        let want: BTreeMap<u32, Point> = pts.iter().map(|p| (p.id, *p)).collect();
        assert_consistent(&e, &want);
    }

    #[test]
    fn deletes_keep_every_index_consistent() {
        let (_d, e) = temp_engine();
        let b = e.register_dataset("b", DatasetUpdate::default()).unwrap();
        let mut rng = rand::rngs::StdRng::seed_from_u64(5);
        let mut want: BTreeMap<u32, Point> = BTreeMap::new();
        for round in 0..60u32 {
            let mut batch = Vec::new();
            for _ in 0..rng.random_range(1..80) {
                let id = rng.random_range(0..300);
                let p = Point {
                    dataset: if id % 3 == 0 { b } else { 0 },
                    updated_at: round,
                    attr1: id as f32,
                    ..pt(
                        id,
                        rng.random_range(-74.1..-73.8),
                        rng.random_range(40.6..40.9),
                    )
                };
                batch.push(p);
                want.insert(id, p);
            }
            e.upsert_many(&batch).unwrap();
            // Delete a random handful, including unknown and repeated ids.
            let dels: Vec<u32> = (0..rng.random_range(0..40))
                .map(|_| rng.random_range(0..400))
                .collect();
            let expect = dels
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .iter()
                .filter(|id| want.contains_key(id))
                .count();
            assert_eq!(e.delete_many(&dels).unwrap(), expect as u64);
            for id in &dels {
                want.remove(id);
            }
        }
        assert_consistent(&e, &want);
        assert!(!e.delete(1_000_000).unwrap());
    }

    #[test]
    fn ttl_expiry_and_clear() {
        let (_d, e) = temp_engine();
        let b = e.register_dataset("b", DatasetUpdate::default()).unwrap();
        let mut want = BTreeMap::new();
        let mut batch = Vec::new();
        for id in 0..25_000u32 {
            // Enough rows for several expiry chunks.
            let p = Point {
                dataset: if id % 2 == 0 { 0 } else { b },
                updated_at: 1000 + id % 100,
                ..pt(
                    id,
                    -73.9 + (id % 500) as f64 * 1e-4,
                    40.7 + (id / 500) as f64 * 1e-4,
                )
            };
            batch.push(p);
            want.insert(id, p);
        }
        e.upsert_many(&batch).unwrap();
        assert_eq!(e.datasets()[0].last_update, Some(1098));

        // Refresh a few old objects: they must survive expiry.
        let refreshed: Vec<Point> = [0u32, 2, 4]
            .iter()
            .map(|id| Point {
                updated_at: 5000,
                ..want[id]
            })
            .collect();
        e.upsert_many(&refreshed).unwrap();
        for p in &refreshed {
            want.insert(p.id, *p);
        }

        let gone = e.expire(0, 1050).unwrap();
        let before = want.len();
        want.retain(|_, p| !(p.dataset == 0 && p.updated_at < 1050));
        assert_eq!(gone as usize, before - want.len());
        assert!(gone > 5_000);
        assert_consistent(&e, &want);

        let cleared = e.clear_dataset(b).unwrap();
        want.retain(|_, p| p.dataset != b);
        assert_eq!(cleared, 12_500);
        assert_consistent(&e, &want);
        let info = e.datasets();
        assert_eq!((info[1].count, info[1].last_update), (0, None));

        // updated_at == u32::MAX still clears.
        e.upsert(Point {
            dataset: b,
            updated_at: u32::MAX,
            ..pt(99_999, -73.9, 40.7)
        })
        .unwrap();
        assert_eq!(e.clear_dataset(b).unwrap(), 1);
        assert_consistent(&e, &want);
    }

    #[test]
    fn delete_external_ids() {
        let (_d, e) = temp_engine();
        let b = e.register_dataset("b", DatasetUpdate::default()).unwrap();
        let rec = |id| crate::catalog::Record {
            ext_id: id,
            lng: -73.9,
            lat: 40.7,
            ..Default::default()
        };
        e.ingest(0, &[rec("x"), rec("y")]).unwrap();
        e.ingest(b, &[rec("x")]).unwrap();
        assert_eq!(e.len(), 3);
        assert_eq!(e.delete_external(0, &["x", "nope"]).unwrap(), 1);
        assert_eq!(e.len(), 2);
        // "x" in dataset b is untouched; re-ingesting "x" in 0 gets its old id back.
        let old = e.lookup_ids(0, &["x"]).unwrap()[0].unwrap();
        e.ingest(0, &[rec("x")]).unwrap();
        assert!(e.get(old).unwrap().is_some());
        assert_eq!(e.datasets()[1].count, 1);
    }

    #[test]
    fn reopen_recomputes_stats_and_checks_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        {
            let e = Engine::open(&path, EngineOptions::default()).unwrap();
            let ds = e.register_dataset("a", DatasetUpdate::default()).unwrap();
            e.upsert_many(&[
                Point {
                    dataset: ds,
                    updated_at: 7,
                    ..pt(1, -73.9, 40.7)
                },
                Point {
                    dataset: ds,
                    updated_at: 9,
                    ..pt(2, -73.8, 40.7)
                },
            ])
            .unwrap();
        }
        let e = Engine::open(&path, EngineOptions::default()).unwrap();
        assert_eq!(e.len(), 2);
        let info = &e.datasets()[0];
        assert_eq!((info.count, info.last_update), (2, Some(9)));
        drop(e);

        // A database with a different format is refused, not misread.
        {
            let e = Engine::open(&path, EngineOptions::default()).unwrap();
            e.db.put_cf(&e.cf(CF_META), META_FORMAT, 1u32.to_be_bytes())
                .unwrap();
        }
        let err = Engine::open(&path, EngineOptions::default()).err().unwrap();
        assert!(err.to_string().contains("--fresh"), "{err}");
        assert!(Engine::open(
            &path,
            EngineOptions {
                fresh: true,
                disable_wal: false
            }
        )
        .is_ok());
    }
}
