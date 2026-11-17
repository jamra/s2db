//! s2db engine: a RocksDB-backed S2 cell index for moving points.
//!
//! Points are keyed by `level-16 cell ‖ object id`, so every S2 cell (at any
//! level ≤ 16) is one contiguous key range. Region queries become a covering,
//! then merged key ranges, then range scans with an exact filter.
//!
//! Every object belongs to a dataset and carries dictionary-coded attributes
//! (see [`catalog`]); counts are kept per dataset, and a TTL index lets live
//! datasets expire objects that stopped reporting.

pub mod catalog;
pub mod cover;
pub mod filter;
pub mod join;
pub mod keys;
mod knn;
mod query;
mod store;
pub mod zones;

pub use catalog::{
    valid_dataset_name, DatasetInfo, DatasetMeta, DatasetUpdate, IngestReport, Record,
    MAX_STRING_LEN,
};
pub use cover::Rect;
pub use filter::{Filter, FilterNames};
pub use keys::{Point, COUNT_LEVEL_MAX, COUNT_LEVEL_MIN, KEY_LEVEL};
pub use knn::Neighbor;
pub use query::{AggregateRow, Plan, PlanCell, PlanRange, PointsResult};
pub use store::{Engine, EngineOptions};
pub use zones::{Zone, ZoneCounts, ZoneSet};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    BadInput(String),
    #[error("storage: {0}")]
    Storage(#[from] rocksdb::Error),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Execution statistics, reported as `X-Query-Stats`.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Stats {
    pub covering_cells: u64,
    pub ranges: u64,
    pub seeks: u64,
    pub rows_scanned: u64,
    pub rows_returned: u64,
    pub micros: u64,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidates: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact_tests: Option<u64>,
}
