//! NYC TLC yellow taxi pickups, bulk-loaded from the official monthly Parquet
//! files (<https://www.nyc.gov/site/tlc/about/tlc-trip-record-data.page>).
//!
//! Only 2009-01..2010-12 files carry pickup coordinates; later files have just
//! a taxi-zone id, so they are refused. The default month is 2010-01 (515 MB,
//! one 14.9M-row row group). The file is downloaded once into `cache_dir` and
//! read with column projection in small batches on a blocking thread, so
//! memory stays bounded however many rows are loaded.
//!
//! Each kept row becomes one object: the pickup point, `ts` = pickup time
//! (NYC local time converted to UTC), `kind` = payment type, `route` = vendor,
//! `attr1` = trip distance in miles, `attr2` = total amount in USD. External
//! ids are `<month>:<row index in the file>`, so re-running a load upserts
//! the same objects. Rows with zero or out-of-NYC coordinates (about 2% of
//! the file) or an unparseable time are skipped and counted.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context as _};
use arrow_array::cast::AsArray;
use arrow_array::types::{Float64Type, TimestampSecondType};
use arrow_array::{Array, ArrayRef, Float64Array, RecordBatch, StringArray};
use arrow_schema::{DataType, Schema, TimeUnit};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ProjectionMask;
use tokio::sync::mpsc;

use super::{LoadContext, Loader};
use crate::feeds::{BoxFuture, DatasetSpec};
use crate::ingest::IngestRow;

pub const DEFAULT_MONTH: &str = "2010-01";
pub const DEFAULT_ROWS: u64 = 1_000_000;
const BASE_URL: &str = "https://d37ci6vzurychx.cloudfront.net/trip-data";
const READ_BATCH: usize = 8192;

/// Pickups outside this box (lng/lat 0, GPS garbage, far-off trips) are skipped.
pub const NYC_BBOX: (f64, f64, f64, f64) = (-74.30, 40.45, -73.65, 40.95);

pub struct Taxi;

impl Loader for Taxi {
    fn name(&self) -> &'static str {
        "taxi"
    }

    fn about(&self) -> &'static str {
        "NYC TLC yellow taxi pickups from the monthly Parquet files (2009-2010)"
    }

    fn dataset(&self) -> DatasetSpec {
        DatasetSpec {
            name: "taxi",
            label: "Yellow taxi pickups (TLC)",
            ttl_s: None,
            attrs: ["trip distance (mi)", "total amount (USD)"],
        }
    }

    fn options(&self) -> &'static [(&'static str, &'static str)] {
        &[
            (
                "month",
                "YYYY-MM between 2009-01 and 2010-12 (default 2010-01)",
            ),
            ("rows", "pickups to load, or `all` (default 1000000)"),
            (
                "file",
                "read this local Parquet file instead of downloading",
            ),
            ("cache_dir", "where downloads are kept (default data/taxi)"),
            (
                "url",
                "download URL (default: the TLC CDN file for `month`)",
            ),
        ]
    }

    fn run<'a>(&'a mut self, ctx: &'a mut LoadContext) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            let rows = match ctx.opt("rows") {
                Some("all") => None,
                _ => Some(ctx.opt_or("rows", DEFAULT_ROWS)?),
            };
            let (path, tag) = match ctx.opt("file") {
                Some(f) => {
                    let p = PathBuf::from(f);
                    let tag = file_tag(&p);
                    (p, tag)
                }
                None => {
                    let month = ctx.opt("month").unwrap_or(DEFAULT_MONTH).to_string();
                    check_month(&month)?;
                    let url = ctx
                        .opt("url")
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("{BASE_URL}/yellow_tripdata_{month}.parquet"));
                    let dir = PathBuf::from(ctx.opt("cache_dir").unwrap_or("data/taxi"));
                    let path = dir.join(format!("yellow_tripdata_{month}.parquet"));
                    download(&url, &path).await?;
                    (path, month)
                }
            };
            let report = load_file(ctx, &path, &tag, rows).await?;
            tracing::info!(
                "taxi: {}: kept {} of the first {} rows (skipped {} with bad coordinates or time)",
                path.display(),
                report.kept,
                report.read,
                report.read - report.kept,
            );
            Ok(())
        })
    }
}

/// Row counts of one file read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadReport {
    pub read: u64,
    pub kept: u64,
    pub bad_coords: u64,
    pub bad_time: u64,
}

impl ReadReport {
    pub fn skipped(&self) -> u64 {
        self.bad_coords + self.bad_time
    }

    fn add(&mut self, o: ReadReport) {
        self.read += o.read;
        self.kept += o.kept;
        self.bad_coords += o.bad_coords;
        self.bad_time += o.bad_time;
    }
}

/// Streams `path` into the context, stopping after `rows` kept rows (or the
/// global `--limit`). Returns how many file rows were consumed and kept.
async fn load_file(
    ctx: &mut LoadContext,
    path: &Path,
    tag: &str,
    rows: Option<u64>,
) -> anyhow::Result<ReadReport> {
    let (tx, mut rx) = mpsc::channel::<anyhow::Result<(Vec<IngestRow>, ReadReport)>>(4);
    let (path_buf, tag) = (path.to_path_buf(), tag.to_string());
    let reader = tokio::task::spawn_blocking(move || {
        if let Err(e) = read_parquet(&path_buf, &tag, |rows, rep| {
            tx.blocking_send(Ok((rows, rep))).is_ok()
        }) {
            let _ = tx.blocking_send(Err(e));
        }
    });
    // Batches are decoded ahead of the writer, so on an early stop the rows
    // consumed are counted up to the last row pushed (its id ends in its index).
    let mut total = ReadReport::default();
    let mut last_pushed = None;
    'outer: while let Some(msg) = rx.recv().await {
        let (batch, rep) = msg?;
        for row in batch {
            if ctx.done() || rows.is_some_and(|r| total.kept >= r) {
                total.read = last_pushed.map_or(0, |i| i + 1);
                break 'outer;
            }
            last_pushed = row
                .id
                .rsplit(':')
                .next()
                .and_then(|i| i.parse::<u64>().ok());
            ctx.push(row).await?;
            total.kept += 1;
        }
        total.add(ReadReport { kept: 0, ..rep });
    }
    // Dropping the receiver makes the reader thread stop at its next batch.
    drop(rx);
    reader.await?;
    Ok(total)
}

/// Column names, lower-cased, across the 2009 and 2010 schemas.
const LNG: &[&str] = &["pickup_longitude", "start_lon"];
const LAT: &[&str] = &["pickup_latitude", "start_lat"];
const TIME: &[&str] = &[
    "pickup_datetime",
    "trip_pickup_datetime",
    "tpep_pickup_datetime",
];
const VENDOR: &[&str] = &["vendor_id", "vendor_name", "vendorid"];
const PAYMENT: &[&str] = &["payment_type"];
const DISTANCE: &[&str] = &["trip_distance"];
const TOTAL: &[&str] = &["total_amount", "total_amt"];

/// Indices of the columns we read in a file's Arrow schema.
#[derive(Clone, Copy, Debug)]
struct Columns {
    lng: usize,
    lat: usize,
    time: usize,
    vendor: Option<usize>,
    payment: Option<usize>,
    distance: Option<usize>,
    total: Option<usize>,
}

impl Columns {
    fn find(schema: &Schema) -> anyhow::Result<Columns> {
        let find = |names: &[&str]| {
            schema
                .fields()
                .iter()
                .position(|f| names.contains(&f.name().to_ascii_lowercase().as_str()))
        };
        let need = |names: &[&str]| {
            find(names).with_context(|| {
                if find(&["pulocationid"]).is_some() {
                    "this TLC file has only PULocationID (no coordinates); \
                     only 2009-01..2010-12 files carry pickup lat/lng"
                        .to_string()
                } else {
                    format!("no column named any of {names:?}")
                }
            })
        };
        Ok(Columns {
            lng: need(LNG)?,
            lat: need(LAT)?,
            time: need(TIME)?,
            vendor: find(VENDOR),
            payment: find(PAYMENT),
            distance: find(DISTANCE),
            total: find(TOTAL),
        })
    }

    fn indices(&self) -> Vec<usize> {
        let mut v = vec![self.lng, self.lat, self.time];
        v.extend(
            [self.vendor, self.payment, self.distance, self.total]
                .into_iter()
                .flatten(),
        );
        v
    }
}

/// Reads a TLC Parquet file in batches, mapping each to ingest rows and
/// handing them to `sink`. Stops early when `sink` returns false.
pub fn read_parquet(
    path: &Path,
    tag: &str,
    mut sink: impl FnMut(Vec<IngestRow>, ReadReport) -> bool,
) -> anyhow::Result<()> {
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)
        .with_context(|| format!("{}: not a Parquet file", path.display()))?;
    let cols = Columns::find(builder.schema())?;
    let mask = ProjectionMask::roots(builder.parquet_schema(), cols.indices());
    // Projected batches keep the file's column order; look the columns up again.
    let projected = Arc::new(builder.schema().project(&{
        let mut i = cols.indices();
        i.sort_unstable();
        i
    })?);
    let cols = Columns::find(&projected)?;
    let reader = builder
        .with_projection(mask)
        .with_batch_size(READ_BATCH)
        .build()?;
    let mut index = 0u64;
    for batch in reader {
        let batch = batch.with_context(|| format!("read {}", path.display()))?;
        let (rows, rep) = map_batch(&batch, &cols, tag, index)?;
        index += batch.num_rows() as u64;
        if !sink(rows, rep) {
            break;
        }
    }
    Ok(())
}

/// Maps one record batch to ingest rows. `first` is the file row index of the
/// batch's first row (used for external ids).
fn map_batch(
    batch: &RecordBatch,
    cols: &Columns,
    tag: &str,
    first: u64,
) -> anyhow::Result<(Vec<IngestRow>, ReadReport)> {
    let f64s = |i: usize| -> anyhow::Result<ArrayRef> {
        Ok(arrow_cast::cast(batch.column(i), &DataType::Float64)?)
    };
    let strs = |i: usize| -> anyhow::Result<ArrayRef> {
        Ok(arrow_cast::cast(batch.column(i), &DataType::Utf8)?)
    };
    let (lng, lat) = (f64s(cols.lng)?, f64s(cols.lat)?);
    let (lng, lat) = (
        lng.as_primitive::<Float64Type>(),
        lat.as_primitive::<Float64Type>(),
    );
    let times = times(batch.column(cols.time))?;
    let vendor = cols.vendor.map(strs).transpose()?;
    let payment = cols.payment.map(strs).transpose()?;
    let distance = cols.distance.map(f64s).transpose()?;
    let total = cols.total.map(f64s).transpose()?;
    let (vendor, payment) = (
        vendor.as_ref().map(|a| a.as_string::<i32>()),
        payment.as_ref().map(|a| a.as_string::<i32>()),
    );
    let (distance, total) = (
        distance.as_ref().map(|a| a.as_primitive::<Float64Type>()),
        total.as_ref().map(|a| a.as_primitive::<Float64Type>()),
    );
    fn str_at(a: Option<&StringArray>, i: usize) -> Option<&str> {
        a.filter(|a| a.is_valid(i)).map(|a| a.value(i))
    }
    fn num_at(a: Option<&Float64Array>, i: usize) -> Option<f64> {
        a.filter(|a| a.is_valid(i))
            .map(|a| a.value(i))
            .filter(|v| v.is_finite())
    }

    let mut rep = ReadReport {
        read: batch.num_rows() as u64,
        ..ReadReport::default()
    };
    let mut rows = Vec::with_capacity(batch.num_rows());
    for (i, ts) in times.iter().enumerate() {
        let (x, y) = (
            lng.is_valid(i).then(|| lng.value(i)),
            lat.is_valid(i).then(|| lat.value(i)),
        );
        let (Some(x), Some(y)) = (x, y) else {
            rep.bad_coords += 1;
            continue;
        };
        if !in_nyc(x, y) {
            rep.bad_coords += 1;
            continue;
        }
        let Some(ts) = *ts else {
            rep.bad_time += 1;
            continue;
        };
        rows.push(IngestRow {
            id: format!("{tag}:{}", first + i as u64),
            lng: x,
            lat: y,
            kind: Some(payment_kind(str_at(payment, i).unwrap_or("")).into()),
            route: str_at(vendor, i)
                .map(|v| v.trim().to_ascii_uppercase())
                .filter(|v| !v.is_empty()),
            ts: Some(ts as f64),
            attr1: num_at(distance, i),
            attr2: num_at(total, i),
            ..IngestRow::default()
        });
    }
    rep.kept = rows.len() as u64;
    Ok((rows, rep))
}

pub fn in_nyc(lng: f64, lat: f64) -> bool {
    let (w, s, e, n) = NYC_BBOX;
    (w..=e).contains(&lng) && (s..=n).contains(&lat)
}

/// Pickup times as UTC epoch seconds. TLC times are NYC wall-clock times,
/// stored as strings (2009-2010) or naive timestamps (later files).
fn times(col: &ArrayRef) -> anyhow::Result<Vec<Option<i64>>> {
    Ok(match col.data_type() {
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => {
            let s = arrow_cast::cast(col, &DataType::Utf8)?;
            s.as_string::<i32>()
                .iter()
                .map(|v| v.and_then(parse_local).map(nyc_local_to_utc))
                .collect()
        }
        DataType::Timestamp(_, _) | DataType::Date32 | DataType::Date64 => {
            let t = arrow_cast::cast(col, &DataType::Timestamp(TimeUnit::Second, None))?;
            t.as_primitive::<TimestampSecondType>()
                .iter()
                .map(|v| v.map(nyc_local_to_utc))
                .collect()
        }
        t => bail!("pickup time column has unsupported type {t}"),
    })
}

/// Normalises the payment codes of both schemas (`CAS`, `Cash`, `CRE`,
/// `Credit`, `No `, `No Charge`, `Dis`, `Dispute`, numeric codes 1-4).
pub fn payment_kind(raw: &str) -> &'static str {
    let p = raw.trim().to_ascii_lowercase();
    if p.starts_with("cas") || p.starts_with("csh") || p == "2" {
        "cash"
    } else if p.starts_with("cre") || p.starts_with("crd") || p == "1" {
        "credit"
    } else if p.starts_with("no") || p == "3" {
        "no_charge"
    } else if p.starts_with("dis") || p == "4" {
        "dispute"
    } else {
        "unknown"
    }
}

/// Parses `YYYY-MM-DD HH:MM:SS` (or `T` separator, optional fraction) into
/// wall-clock seconds since 1970-01-01 00:00 (no time zone applied).
pub fn parse_local(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b' ' | b'T') {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, mi, se) = (n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Converts NYC wall-clock seconds to UTC epoch seconds with the US rules in
/// force since 2007: EDT (UTC-4) from the second Sunday of March 02:00 to the
/// first Sunday of November 02:00, EST (UTC-5) otherwise. The repeated hour
/// in November is read as EDT.
pub fn nyc_local_to_utc(local: i64) -> i64 {
    let days = local.div_euclid(86_400);
    let year = year_of(days);
    let start = nth_sunday(year, 3, 2) * 86_400 + 2 * 3600;
    let end = nth_sunday(year, 11, 1) * 86_400 + 2 * 3600;
    let offset = if (start..end).contains(&local) { 4 } else { 5 };
    local + offset * 3600
}

fn year_of(days: i64) -> i64 {
    // Close enough to start the search, then correct.
    let mut y = 1970 + days.div_euclid(365);
    while days_from_civil(y, 1, 1) > days {
        y -= 1;
    }
    while days_from_civil(y + 1, 1, 1) <= days {
        y += 1;
    }
    y
}

/// Day number of the `n`th Sunday of `month`.
fn nth_sunday(year: i64, month: i64, n: i64) -> i64 {
    let first = days_from_civil(year, month, 1);
    // 1970-01-01 was a Thursday; weekday 0 = Sunday.
    let weekday = (first + 4).rem_euclid(7);
    first + (7 - weekday) % 7 + 7 * (n - 1)
}

fn check_month(month: &str) -> anyhow::Result<()> {
    let ok = month.len() == 7
        && matches!(&month[..5], "2009-" | "2010-")
        && month[5..]
            .parse::<u32>()
            .is_ok_and(|m| (1..=12).contains(&m));
    if !ok {
        bail!(
            "month {month:?}: expected YYYY-MM between 2009-01 and 2010-12 \
             (later TLC files have no pickup coordinates)"
        );
    }
    Ok(())
}

/// External-id prefix for a local file: the `YYYY-MM` in its name, else its stem.
fn file_tag(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    stem.as_bytes()
        .windows(7)
        .position(|w| {
            w[4] == b'-'
                && w[..4].iter().all(u8::is_ascii_digit)
                && w[5..].iter().all(u8::is_ascii_digit)
        })
        .map(|i| stem[i..i + 7].to_string())
        .unwrap_or(stem)
}

/// Downloads `url` to `path` unless it is already there. Writes to a `.part`
/// file first, so an interrupted download is never mistaken for a full one.
async fn download(url: &str, path: &Path) -> anyhow::Result<()> {
    use std::io::Write as _;
    if path.exists() {
        tracing::info!("taxi: using cached {}", path.display());
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    // The shared client has a 60 s total timeout; a 500 MB file needs longer.
    let http = reqwest::Client::builder()
        .user_agent(concat!("s2db/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(60))
        .build()?;
    tracing::info!("taxi: downloading {url} to {}", path.display());
    let mut res = http.get(url).send().await?.error_for_status()?;
    let size = res.content_length();
    let part = path.with_extension("parquet.part");
    let mut out = std::io::BufWriter::new(
        std::fs::File::create(&part).with_context(|| format!("create {}", part.display()))?,
    );
    let (mut got, mut next_log) = (0u64, 0u64);
    while let Some(chunk) = res.chunk().await? {
        out.write_all(&chunk)?;
        got += chunk.len() as u64;
        if got >= next_log {
            tracing::info!(
                "taxi: downloaded {} MB of {}",
                got >> 20,
                size.map_or("?".into(), |s| format!("{} MB", s >> 20))
            );
            next_log += 50 << 20;
        }
    }
    out.flush()?;
    drop(out);
    if size.is_some_and(|s| s != got) {
        bail!("{url}: got {got} bytes, expected {}", size.unwrap_or(0));
    }
    std::fs::rename(&part, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(engine: Arc<s2db_engine::Engine>, limit: Option<u64>) -> LoadContext {
        LoadContext {
            http: crate::feeds::http_client(),
            sink: super::super::Sink::Engine(engine),
            spec: Taxi.dataset(),
            opts: Default::default(),
            secrets: Default::default(),
            batch_size: 64,
            limit,
            buf: Vec::new(),
            pushed: 0,
            sent_meta: false,
            report: Default::default(),
            started: std::time::Instant::now(),
        }
    }

    #[tokio::test]
    async fn early_stop_counts_consumed_rows_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let engine =
            Arc::new(s2db_engine::Engine::open(dir.path().join("db"), Default::default()).unwrap());
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/taxi/yellow_tripdata_2010-01_sample.parquet");
        // The whole file: every row is consumed.
        let mut ctx = context(engine.clone(), None);
        let all = load_file(&mut ctx, &path, "x", None).await.unwrap();
        assert_eq!(all.read, 325);
        assert_eq!(all.read - all.kept, all.skipped());
        // Stopping early, by `rows` or by `--limit`, counts rows up to the last kept one.
        let mut kept_ids = Vec::new();
        read_parquet(&path, "x", |rows, _| {
            kept_ids.extend(rows.into_iter().map(|r| r.id));
            true
        })
        .unwrap();
        let index_of = |n: usize| kept_ids[n - 1][2..].parse::<u64>().unwrap() + 1;
        let mut ctx = context(engine.clone(), None);
        let r = load_file(&mut ctx, &path, "x", Some(250)).await.unwrap();
        assert_eq!((r.kept, r.read), (250, index_of(250)));
        let mut ctx = context(engine, Some(120));
        let r = load_file(&mut ctx, &path, "x", Some(250)).await.unwrap();
        assert_eq!((r.kept, r.read), (120, index_of(120)));
        assert_eq!(ctx.pushed(), 120);
    }

    #[test]
    fn local_time_parsing_and_dst() {
        assert_eq!(parse_local("1970-01-01 00:00:00"), Some(0));
        assert_eq!(parse_local("2010-01-26T07:41:00.5"), Some(1_264_491_660));
        assert_eq!(parse_local("2010-13-01 00:00:00"), None);
        assert_eq!(parse_local("26/01/2010 07:41"), None);
        assert_eq!(parse_local(""), None);
        // Winter: EST, UTC-5. 2010-01-26 07:41 EST = 12:41 UTC.
        let t = parse_local("2010-01-26 07:41:00").unwrap();
        assert_eq!(nyc_local_to_utc(t), 1_264_509_660);
        // Summer: EDT, UTC-4. 2009-07-04 12:00 EDT = 16:00 UTC.
        let t = parse_local("2009-07-04 12:00:00").unwrap();
        assert_eq!(nyc_local_to_utc(t), 1_246_723_200);
        // DST edges in 2010: Mar 14 and Nov 7.
        let at = |s| nyc_local_to_utc(parse_local(s).unwrap());
        assert_eq!(at("2010-03-14 01:59:59") + 1, at("2010-03-14 03:00:00"));
        assert_eq!(at("2010-11-07 02:00:00") - at("2010-11-07 01:59:59"), 3601);
        assert_eq!(nth_sunday(2009, 3, 2), days_from_civil(2009, 3, 8));
        assert_eq!(nth_sunday(2009, 11, 1), days_from_civil(2009, 11, 1));
    }

    #[test]
    fn payment_codes_both_schemas() {
        for (raw, kind) in [
            ("CAS", "cash"),
            ("Cas", "cash"),
            ("CASH", "cash"),
            ("Cash", "cash"),
            ("CRE", "credit"),
            ("Cre", "credit"),
            ("Credit", "credit"),
            ("CREDIT", "credit"),
            ("No ", "no_charge"),
            ("No Charge", "no_charge"),
            ("Dis", "dispute"),
            ("Dispute", "dispute"),
            ("1", "credit"),
            ("", "unknown"),
            ("UNK", "unknown"),
        ] {
            assert_eq!(payment_kind(raw), kind, "{raw:?}");
        }
    }

    #[test]
    fn months_tags_and_bbox() {
        assert!(check_month("2010-01").is_ok());
        assert!(check_month("2009-12").is_ok());
        assert!(check_month("2011-01").is_err());
        assert!(check_month("2010-13").is_err());
        assert!(check_month("2010-1").is_err());
        assert_eq!(
            file_tag(Path::new("x/yellow_tripdata_2009-01_sample.parquet")),
            "2009-01"
        );
        assert_eq!(file_tag(Path::new("pickups.parquet")), "pickups");
        assert!(in_nyc(-73.98, 40.75));
        assert!(!in_nyc(0.0, 0.0));
        assert!(!in_nyc(-783.0, 40.75));
        assert!(!in_nyc(-74.0, 41.2));
    }
}
