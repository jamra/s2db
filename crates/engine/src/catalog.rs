//! Datasets, string dictionaries and external ids.
//!
//! - A dataset is a named source of objects (`citibike`, `nyc311`, ...) with a
//!   u16 id that every stored point carries. Its metadata lives in `datasets`.
//! - `kind` and `route` strings are dictionary-coded (u16 / u32) in `dicts`,
//!   so a point value stays fixed-size and filters compare integers.
//! - External ids are strings scoped to a dataset. `ext_ids` maps
//!   `dataset ‖ external id` to a stable engine id (allocated from a persisted
//!   counter), and `ext_rev` maps it back. Mappings are never removed, so an
//!   object that is deleted and re-ingested gets its old id back.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, RwLock};

use rocksdb::{Direction, IteratorMode, WriteBatch};
use serde::{Deserialize, Serialize};

use crate::keys::{self, Point};
use crate::store::{Db, Engine, CF_EXPIRY, CF_OBJECTS};
use crate::{Error, Result};

pub(crate) const CF_DICTS: &str = "dicts";
pub(crate) const CF_DATASETS: &str = "datasets";
pub(crate) const CF_EXT_IDS: &str = "ext_ids";
pub(crate) const CF_EXT_REV: &str = "ext_rev";
pub(crate) const CF_META: &str = "meta";

pub(crate) const META_NEXT_ID: &[u8] = b"next_id";

const TAG_KIND: u8 = 1;
const TAG_ROUTE: u8 = 2;

/// Longest external id, kind, route or label, in bytes.
pub const MAX_STRING_LEN: usize = 128;
pub const MAX_DATASET_NAME_LEN: usize = 32;

/// Persisted description of a dataset.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DatasetMeta {
    pub name: String,
    #[serde(default)]
    pub label: String,
    /// Objects older than this many seconds are expired. `None` = static.
    #[serde(default)]
    pub ttl_s: Option<u32>,
    /// Labels of attr1 / attr2.
    #[serde(default)]
    pub attrs: [String; 2],
}

/// Fields to change when registering a dataset; `None` leaves a field as is.
#[derive(Clone, Debug, Default)]
pub struct DatasetUpdate {
    pub label: Option<String>,
    pub ttl_s: Option<Option<u32>>,
    pub attrs: Option<[String; 2]>,
}

/// What `/api/datasets` reports.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DatasetInfo {
    pub id: u16,
    pub name: String,
    pub label: String,
    pub live: bool,
    pub ttl_s: Option<u32>,
    pub count: u64,
    pub last_update: Option<u32>,
    pub attrs: [String; 2],
}

#[derive(Debug, Default)]
pub(crate) struct DatasetStats {
    pub count: AtomicI64,
    /// Max updated_at seen (0 = none).
    pub last_update: AtomicU32,
}

pub(crate) struct DatasetEntry {
    pub meta: DatasetMeta,
    pub stats: Arc<DatasetStats>,
}

/// One row to ingest, before dictionary coding and id resolution.
#[derive(Clone, Debug, Default)]
pub struct Record<'a> {
    pub ext_id: &'a str,
    pub lng: f64,
    pub lat: f64,
    pub heading: f32,
    pub speed: f32,
    pub kind: &'a str,
    pub route: &'a str,
    pub updated_at: u32,
    pub attr1: f32,
    pub attr2: f32,
}

impl Record<'_> {
    /// Checks one row; the message says what is wrong.
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.ext_id.is_empty() || self.ext_id.len() > MAX_STRING_LEN {
            return Err(format!("id must be 1..={MAX_STRING_LEN} bytes"));
        }
        if !(self.lng.is_finite() && (-180.0..=180.0).contains(&self.lng)) {
            return Err("lng must be a number in [-180, 180]".into());
        }
        if !(self.lat.is_finite() && (-90.0..=90.0).contains(&self.lat)) {
            return Err("lat must be a number in [-90, 90]".into());
        }
        if self.kind.len() > MAX_STRING_LEN || self.route.len() > MAX_STRING_LEN {
            return Err(format!(
                "kind and route must be at most {MAX_STRING_LEN} bytes"
            ));
        }
        let finite = [self.heading, self.speed, self.attr1, self.attr2];
        if !finite.iter().all(|v| v.is_finite()) {
            return Err("heading, speed, attr1 and attr2 must be finite".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IngestReport {
    /// Rows written (an id repeated in the batch counts each time).
    pub upserted: u64,
    /// Objects that did not exist before.
    pub inserted: u64,
}

pub fn valid_dataset_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_DATASET_NAME_LEN
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

/// An append-only string dictionary. Code 0 is always the empty string.
pub(crate) struct Dict {
    tag: u8,
    max: u32,
    inner: RwLock<DictInner>,
}

#[derive(Default)]
struct DictInner {
    codes: HashMap<Arc<str>, u32>,
    names: Vec<Arc<str>>,
}

fn dict_key(tag: u8, code: u32) -> [u8; 5] {
    let mut k = [0u8; 5];
    k[0] = tag;
    k[1..].copy_from_slice(&code.to_be_bytes());
    k
}

impl Dict {
    fn load(db: &Db, tag: u8, max: u32) -> Result<Dict> {
        let mut inner = DictInner::default();
        let empty: Arc<str> = Arc::from("");
        inner.codes.insert(empty.clone(), 0);
        inner.names.push(empty);
        let cf = db.cf_handle(CF_DICTS).expect("dicts cf");
        for kv in db.iterator_cf(&cf, IteratorMode::From(&[tag], Direction::Forward)) {
            let (k, v) = kv?;
            if k[0] != tag {
                break;
            }
            let code = u32::from_be_bytes(k[1..5].try_into().expect("dict key"));
            let name: Arc<str> = Arc::from(String::from_utf8_lossy(&v).as_ref());
            if code as usize != inner.names.len() {
                return Err(Error::Other(format!(
                    "dictionary {tag} has a gap at {code}"
                )));
            }
            inner.codes.insert(name.clone(), code);
            inner.names.push(name);
        }
        Ok(Dict {
            tag,
            max,
            inner: RwLock::new(inner),
        })
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, DictInner> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn code(&self, s: &str) -> Option<u32> {
        self.read().codes.get(s).copied()
    }

    pub fn name(&self, code: u32) -> Arc<str> {
        self.read()
            .names
            .get(code as usize)
            .cloned()
            .unwrap_or_else(|| Arc::from(""))
    }

    /// Runs `f` with the code → name table (index = code).
    pub fn with_names<R>(&self, f: impl FnOnce(&[Arc<str>]) -> R) -> R {
        f(&self.read().names)
    }

    pub fn intern(&self, db: &Db, s: &str) -> Result<u32> {
        if let Some(c) = self.code(s) {
            return Ok(c);
        }
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if let Some(&c) = inner.codes.get(s) {
            return Ok(c);
        }
        let code = inner.names.len() as u32;
        if code > self.max {
            return Err(Error::BadInput(format!(
                "dictionary {} is full ({} strings)",
                self.tag, self.max
            )));
        }
        let cf = db.cf_handle(CF_DICTS).expect("dicts cf");
        db.put_cf(&cf, dict_key(self.tag, code), s.as_bytes())?;
        let name: Arc<str> = Arc::from(s);
        inner.codes.insert(name.clone(), code);
        inner.names.push(name);
        Ok(code)
    }
}

/// In-memory catalog state of an [`Engine`].
pub(crate) struct Catalog {
    pub kinds: Dict,
    pub routes: Dict,
    pub datasets: RwLock<BTreeMap<u16, DatasetEntry>>,
    /// Serialises id allocation and dataset registration.
    pub alloc: std::sync::Mutex<()>,
    pub next_id: AtomicU32,
}

impl Catalog {
    /// Loads dictionaries and datasets, and recomputes per-dataset counts and
    /// last-update times from the reverse index and the expiry index.
    pub fn load(db: &Db) -> Result<(Catalog, u64)> {
        let kinds = Dict::load(db, TAG_KIND, u16::MAX as u32)?;
        let routes = Dict::load(db, TAG_ROUTE, u32::MAX - 1)?;

        let mut datasets = BTreeMap::new();
        let cf = db.cf_handle(CF_DATASETS).expect("datasets cf");
        for kv in db.iterator_cf(&cf, IteratorMode::Start) {
            let (k, v) = kv?;
            let id = u16::from_be_bytes(k[..2].try_into().expect("dataset key"));
            let meta: DatasetMeta = serde_json::from_slice(&v)
                .map_err(|e| Error::Other(format!("dataset {id} metadata: {e}")))?;
            datasets.insert(
                id,
                DatasetEntry {
                    meta,
                    stats: Arc::default(),
                },
            );
        }

        let mut live = 0u64;
        let objects = db.cf_handle(CF_OBJECTS).expect("objects cf");
        for kv in db.iterator_cf(&objects, IteratorMode::Start) {
            let (_, v) = kv?;
            let o = keys::decode_object(&v);
            live += 1;
            if let Some(e) = datasets.get(&o.dataset) {
                e.stats.count.fetch_add(1, Ordering::Relaxed);
            }
        }
        let expiry = db.cf_handle(CF_EXPIRY).expect("expiry cf");
        for (&id, e) in &datasets {
            let mut it = db.raw_iterator_cf(&expiry);
            it.seek_for_prev(keys::expiry_key(id, u32::MAX, u32::MAX));
            if let Some(k) = it.key() {
                let (ds, ts, _) = keys::decode_expiry_key(k);
                if ds == id {
                    e.stats.last_update.store(ts, Ordering::Relaxed);
                }
            }
        }

        let meta = db.cf_handle(CF_META).expect("meta cf");
        let next_id = db
            .get_cf(&meta, META_NEXT_ID)?
            .map(|v| u32::from_be_bytes(v[..4].try_into().expect("next_id")))
            .unwrap_or(0);
        Ok((
            Catalog {
                kinds,
                routes,
                datasets: RwLock::new(datasets),
                alloc: std::sync::Mutex::new(()),
                next_id: AtomicU32::new(next_id),
            },
            live,
        ))
    }

    pub fn read_datasets(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<u16, DatasetEntry>> {
        self.datasets.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn stats(&self, dataset: u16) -> Option<Arc<DatasetStats>> {
        self.read_datasets().get(&dataset).map(|e| e.stats.clone())
    }
}

impl Engine {
    /// Creates the dataset if needed and applies `update`. Returns its id.
    pub fn register_dataset(&self, name: &str, update: DatasetUpdate) -> Result<u16> {
        if !valid_dataset_name(name) {
            return Err(Error::BadInput(format!(
                "dataset name must match [a-z0-9][a-z0-9_-]{{0,{}}}",
                MAX_DATASET_NAME_LEN - 1
            )));
        }
        if let Some(l) = &update.label {
            if l.len() > MAX_STRING_LEN {
                return Err(Error::BadInput("label too long".into()));
            }
        }
        if let Some(a) = &update.attrs {
            if a.iter().any(|s| s.len() > MAX_STRING_LEN) {
                return Err(Error::BadInput("attr label too long".into()));
            }
        }
        if update.ttl_s == Some(Some(0)) {
            return Err(Error::BadInput("ttl_s must be positive".into()));
        }
        let _g = self.catalog.alloc.lock().unwrap_or_else(|e| e.into_inner());
        let mut datasets = self
            .catalog
            .datasets
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let existing = datasets
            .iter()
            .find(|(_, e)| e.meta.name == name)
            .map(|(&id, _)| id);
        let id = match existing {
            Some(id) => id,
            None => match datasets.keys().next_back() {
                None => 0,
                Some(&u16::MAX) => return Err(Error::BadInput("too many datasets".into())),
                Some(&last) => last + 1,
            },
        };
        let mut meta = datasets
            .get(&id)
            .map(|e| e.meta.clone())
            .unwrap_or(DatasetMeta {
                name: name.to_string(),
                ..DatasetMeta::default()
            });
        let before = meta.clone();
        if let Some(l) = update.label {
            meta.label = l;
        }
        if let Some(t) = update.ttl_s {
            meta.ttl_s = t;
        }
        if let Some(a) = update.attrs {
            meta.attrs = a;
        }
        if existing.is_none() || meta != before {
            let json = serde_json::to_vec(&meta).expect("serialisable");
            self.db
                .put_cf(&self.cf(CF_DATASETS), id.to_be_bytes(), json)?;
        }
        match datasets.get_mut(&id) {
            Some(e) => e.meta = meta,
            None => {
                datasets.insert(
                    id,
                    DatasetEntry {
                        meta,
                        stats: Arc::default(),
                    },
                );
            }
        }
        Ok(id)
    }

    pub fn dataset_id(&self, name: &str) -> Option<u16> {
        self.catalog
            .read_datasets()
            .iter()
            .find(|(_, e)| e.meta.name == name)
            .map(|(&id, _)| id)
    }

    pub fn dataset_meta(&self, id: u16) -> Option<DatasetMeta> {
        self.catalog
            .read_datasets()
            .get(&id)
            .map(|e| e.meta.clone())
    }

    /// Registered dataset ids, ascending.
    pub fn dataset_ids(&self) -> Vec<u16> {
        self.catalog.read_datasets().keys().copied().collect()
    }

    pub fn datasets(&self) -> Vec<DatasetInfo> {
        self.catalog
            .read_datasets()
            .iter()
            .map(|(&id, e)| {
                let count = e.stats.count.load(Ordering::Relaxed).max(0) as u64;
                let last = e.stats.last_update.load(Ordering::Relaxed);
                DatasetInfo {
                    id,
                    name: e.meta.name.clone(),
                    label: e.meta.label.clone(),
                    live: e.meta.ttl_s.is_some(),
                    ttl_s: e.meta.ttl_s,
                    count,
                    last_update: (count > 0 && last > 0).then_some(last),
                    attrs: e.meta.attrs.clone(),
                }
            })
            .collect()
    }

    pub fn kind_code(&self, s: &str) -> Option<u16> {
        self.catalog.kinds.code(s).map(|c| c as u16)
    }

    pub fn route_code(&self, s: &str) -> Option<u32> {
        self.catalog.routes.code(s)
    }

    pub fn intern_kind(&self, s: &str) -> Result<u16> {
        self.catalog.kinds.intern(&self.db, s).map(|c| c as u16)
    }

    pub fn intern_route(&self, s: &str) -> Result<u32> {
        self.catalog.routes.intern(&self.db, s)
    }

    pub fn kind_name(&self, code: u16) -> Arc<str> {
        self.catalog.kinds.name(code as u32)
    }

    pub fn route_name(&self, code: u32) -> Arc<str> {
        self.catalog.routes.name(code)
    }

    /// Runs `f` with the kind and route code → name tables.
    pub fn with_names<R>(&self, f: impl FnOnce(&[Arc<str>], &[Arc<str>]) -> R) -> R {
        self.catalog
            .kinds
            .with_names(|k| self.catalog.routes.with_names(|r| f(k, r)))
    }

    /// Engine ids of known external ids (no allocation).
    pub fn lookup_ids(&self, dataset: u16, ext: &[&str]) -> Result<Vec<Option<u32>>> {
        let cf = self.cf(CF_EXT_IDS);
        let ks: Vec<Vec<u8>> = ext.iter().map(|e| keys::ext_key(dataset, e)).collect();
        self.db
            .batched_multi_get_cf(&cf, ks.iter(), false)
            .into_iter()
            .map(|r| Ok(r?.map(|v| u32::from_be_bytes(v[..4].try_into().expect("id")))))
            .collect()
    }

    /// Engine ids for external ids, allocating new ones for unknown ids.
    pub fn resolve_ids(&self, dataset: u16, ext: &[&str]) -> Result<Vec<u32>> {
        let found = self.lookup_ids(dataset, ext)?;
        if found.iter().all(Option::is_some) {
            return Ok(found.into_iter().map(|o| o.expect("checked")).collect());
        }
        let _g = self.catalog.alloc.lock().unwrap_or_else(|e| e.into_inner());
        // Another writer may have allocated some of these meanwhile.
        let found = self.lookup_ids(dataset, ext)?;
        let mut next = self.catalog.next_id.load(Ordering::Relaxed);
        let mut fresh: HashMap<&str, u32> = HashMap::new();
        let mut batch = WriteBatch::default();
        let (ext_ids, ext_rev) = (self.cf(CF_EXT_IDS), self.cf(CF_EXT_REV));
        let mut out = Vec::with_capacity(ext.len());
        for (e, f) in ext.iter().zip(found) {
            let id = match f.or_else(|| fresh.get(e).copied()) {
                Some(id) => id,
                None => {
                    if next == u32::MAX {
                        return Err(Error::Other("object id space exhausted".into()));
                    }
                    let id = next;
                    next += 1;
                    batch.put_cf(&ext_ids, keys::ext_key(dataset, e), id.to_be_bytes());
                    batch.put_cf(&ext_rev, keys::object_key(id), keys::ext_key(dataset, e));
                    fresh.insert(e, id);
                    id
                }
            };
            out.push(id);
        }
        batch.put_cf(&self.cf(CF_META), META_NEXT_ID, next.to_be_bytes());
        self.db.write(batch)?;
        self.catalog.next_id.store(next, Ordering::Relaxed);
        Ok(out)
    }

    /// The (dataset, external id) an engine id was allocated for.
    pub fn external_id(&self, id: u32) -> Result<Option<(u16, String)>> {
        Ok(self
            .db
            .get_cf(&self.cf(CF_EXT_REV), keys::object_key(id))?
            .map(|v| {
                let ds = u16::from_be_bytes(v[..2].try_into().expect("ext rev"));
                (ds, String::from_utf8_lossy(&v[2..]).into_owned())
            }))
    }

    /// Validates, dictionary-codes, resolves ids and upserts `rows` into
    /// `dataset` as one atomic batch.
    pub fn ingest(&self, dataset: u16, rows: &[Record]) -> Result<IngestReport> {
        if self.dataset_meta(dataset).is_none() {
            return Err(Error::BadInput(format!("unknown dataset id {dataset}")));
        }
        for (i, r) in rows.iter().enumerate() {
            r.validate()
                .map_err(|e| Error::BadInput(format!("row {i}: {e}")))?;
        }
        let ext: Vec<&str> = rows.iter().map(|r| r.ext_id).collect();
        let ids = self.resolve_ids(dataset, &ext)?;
        let mut points = Vec::with_capacity(rows.len());
        for (r, id) in rows.iter().zip(ids) {
            points.push(Point {
                id,
                lng: r.lng,
                lat: r.lat,
                heading: r.heading,
                speed: r.speed,
                dataset,
                kind: self.intern_kind(r.kind)?,
                route: self.intern_route(r.route)?,
                updated_at: r.updated_at,
                attr1: r.attr1,
                attr2: r.attr2,
            });
        }
        let inserted = self.upsert_many(&points)?;
        Ok(IngestReport {
            upserted: points.len() as u64,
            inserted,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_engine;

    #[test]
    fn dataset_names() {
        for ok in ["citibike", "nyc311", "a", "mta_bus", "x-1"] {
            assert!(valid_dataset_name(ok), "{ok}");
        }
        for bad in ["", "_a", "Citi", "a b", "é", &"a".repeat(33)] {
            assert!(!valid_dataset_name(bad), "{bad}");
        }
    }

    #[test]
    fn ext_ids_are_namespaced_and_stable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let (a, b, ids_a, ids_b);
        {
            let e = Engine::open(&path, Default::default()).unwrap();
            a = e.register_dataset("a", DatasetUpdate::default()).unwrap();
            b = e.register_dataset("b", DatasetUpdate::default()).unwrap();
            assert_ne!(a, b);
            assert_eq!(
                e.register_dataset("a", DatasetUpdate::default()).unwrap(),
                a
            );
            ids_a = e.resolve_ids(a, &["1", "2", "1"]).unwrap();
            ids_b = e.resolve_ids(b, &["1", "2"]).unwrap();
            assert_eq!(ids_a[0], ids_a[2], "same external id, same engine id");
            assert_ne!(ids_a[0], ids_a[1]);
            assert!(ids_b.iter().all(|i| !ids_a.contains(i)), "no collisions");
            assert_eq!(e.external_id(ids_b[1]).unwrap(), Some((b, "2".into())));
            assert_eq!(e.lookup_ids(a, &["9"]).unwrap(), vec![None]);
            e.intern_kind("bus").unwrap();
            e.intern_route("M15").unwrap();
        }
        // Reopen: datasets, ids and dictionaries survive; new ids keep counting.
        let e = Engine::open(&path, Default::default()).unwrap();
        assert_eq!(e.dataset_id("b"), Some(b));
        assert_eq!(
            e.resolve_ids(a, &["2", "1"]).unwrap(),
            vec![ids_a[1], ids_a[0]]
        );
        let new = e.resolve_ids(a, &["3"]).unwrap()[0];
        assert!(!ids_a.contains(&new) && !ids_b.contains(&new));
        assert_eq!(e.kind_code("bus"), Some(1));
        assert_eq!(&*e.route_name(e.route_code("M15").unwrap()), "M15");
        assert_eq!(e.kind_code(""), Some(0));
    }

    #[test]
    fn dataset_metadata_updates() {
        let (_d, e) = temp_engine();
        let id = e
            .register_dataset(
                "bikes",
                DatasetUpdate {
                    label: Some("Bikes".into()),
                    ttl_s: Some(Some(60)),
                    attrs: Some(["bikes".into(), "docks".into()]),
                },
            )
            .unwrap();
        // Omitted fields are kept; ttl can be cleared.
        e.register_dataset(
            "bikes",
            DatasetUpdate {
                ttl_s: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        let m = e.dataset_meta(id).unwrap();
        assert_eq!((m.label.as_str(), m.ttl_s), ("Bikes", None));
        assert_eq!(m.attrs[1], "docks");
        assert!(e.register_dataset("Bad Name", Default::default()).is_err());
        assert!(e
            .register_dataset(
                "x",
                DatasetUpdate {
                    ttl_s: Some(Some(0)),
                    ..Default::default()
                }
            )
            .is_err());
    }

    #[test]
    fn ingest_validates_rows() {
        let (_d, e) = temp_engine();
        let ds = e.register_dataset("t", Default::default()).unwrap();
        let ok = Record {
            ext_id: "a",
            lng: -73.9,
            lat: 40.7,
            kind: "k",
            ..Default::default()
        };
        for bad in [
            Record {
                ext_id: "",
                ..ok.clone()
            },
            Record {
                lng: 200.0,
                ..ok.clone()
            },
            Record {
                lat: f64::NAN,
                ..ok.clone()
            },
            Record {
                speed: f32::INFINITY,
                ..ok.clone()
            },
        ] {
            assert!(bad.validate().is_err());
            assert!(e.ingest(ds, &[bad]).is_err());
        }
        assert!(
            e.ingest(ds + 1, std::slice::from_ref(&ok)).is_err(),
            "unknown dataset"
        );
        let r = e.ingest(ds, &[ok.clone(), ok]).unwrap();
        assert_eq!(
            r,
            IngestReport {
                upserted: 2,
                inserted: 1
            }
        );
        assert_eq!(e.len(), 1);
    }
}
