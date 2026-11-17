//! The one write path for external data: `/api/ingest`, `/api/delete`, the
//! live feeders and (over HTTP) the bulk loaders all go through here.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize};

use s2db_engine::{DatasetUpdate, Engine, Error, Record};

/// Most rows accepted in one ingest request.
pub const MAX_ROWS: usize = 100_000;
/// How many rejected rows are described in a reply.
const MAX_ERRORS: usize = 10;

/// One row of `POST /api/ingest` (see CONTRACT.md).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IngestRow {
    pub id: String,
    pub lng: f64,
    pub lat: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// Epoch seconds; defaults to now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr1: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr2: Option<f64>,
}

/// Body of `POST /api/ingest`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IngestRequest {
    pub dataset: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Absent: keep. `null`: make static. Number: TTL in seconds.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub ttl_s: Option<Option<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attrs: Option<[String; 2]>,
    pub rows: Vec<IngestRow>,
}

/// Distinguishes an absent field (`None`) from an explicit `null` (`Some(None)`).
fn double_option<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<f64>>, D::Error> {
    Option::<f64>::deserialize(d).map(Some)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RowError {
    pub index: usize,
    pub error: String,
}

/// Reply of `POST /api/ingest`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IngestReply {
    pub dataset: String,
    pub dataset_id: u16,
    pub upserted: u64,
    pub inserted: u64,
    pub rejected: u64,
    pub errors: Vec<RowError>,
}

/// Body of `POST /api/delete`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct DeleteRequest {
    pub dataset: String,
    pub ids: Option<Vec<String>>,
    pub older_than: Option<f64>,
    pub all: Option<bool>,
}

pub fn now_s() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().min(u32::MAX as u64) as u32)
        .unwrap_or(0)
}

/// Seconds as a u32, or a message saying why not.
fn epoch(v: f64, name: &str) -> Result<u32, String> {
    if v.is_finite() && (0.0..=u32::MAX as f64).contains(&v) {
        Ok(v as u32)
    } else {
        Err(format!("{name} must be epoch seconds in 0..=4294967295"))
    }
}

/// Converts a TTL in seconds (JSON number) to the engine's form.
fn ttl(v: Option<Option<f64>>) -> Result<Option<Option<u32>>, Error> {
    match v {
        None => Ok(None),
        Some(None) => Ok(Some(None)),
        Some(Some(t)) if t.is_finite() && t >= 1.0 && t <= u32::MAX as f64 => {
            Ok(Some(Some(t.round() as u32)))
        }
        Some(Some(_)) => Err(Error::BadInput(
            "ttl_s must be a positive number or null".into(),
        )),
    }
}

/// Registers or updates the dataset, validates rows, and writes the valid
/// ones as one atomic batch. Engine errors are returned; bad rows are not
/// errors, they are counted and described in the reply.
pub fn apply(engine: &Engine, req: &IngestRequest) -> Result<IngestReply, Error> {
    if req.rows.len() > MAX_ROWS {
        return Err(Error::BadInput(format!(
            "at most {MAX_ROWS} rows per request, got {}",
            req.rows.len()
        )));
    }
    let dataset_id = engine.register_dataset(
        &req.dataset,
        DatasetUpdate {
            label: req.label.clone(),
            ttl_s: ttl(req.ttl_s)?,
            attrs: req.attrs.clone(),
        },
    )?;

    let now = now_s();
    let mut records = Vec::with_capacity(req.rows.len());
    let mut errors = Vec::new();
    let mut rejected = 0u64;
    for (index, row) in req.rows.iter().enumerate() {
        match to_record(row, now) {
            Ok(r) => records.push(r),
            Err(error) => {
                rejected += 1;
                if errors.len() < MAX_ERRORS {
                    errors.push(RowError { index, error });
                }
            }
        }
    }
    let report = engine.ingest(dataset_id, &records)?;
    Ok(IngestReply {
        dataset: req.dataset.clone(),
        dataset_id,
        upserted: report.upserted,
        inserted: report.inserted,
        rejected,
        errors,
    })
}

fn to_record(row: &IngestRow, now: u32) -> Result<Record<'_>, String> {
    let num = |v: Option<f64>, name: &str| -> Result<f32, String> {
        match v {
            None => Ok(0.0),
            Some(x) if x.is_finite() && x.abs() <= f32::MAX as f64 => Ok(x as f32),
            Some(_) => Err(format!("{name} must be a finite number")),
        }
    };
    let r = Record {
        ext_id: &row.id,
        lng: row.lng,
        lat: row.lat,
        heading: num(row.heading, "heading")?,
        speed: num(row.speed, "speed")?,
        kind: row.kind.as_deref().unwrap_or(""),
        route: row.route.as_deref().unwrap_or(""),
        updated_at: match row.ts {
            None => now,
            Some(t) => epoch(t, "ts")?,
        },
        attr1: num(row.attr1, "attr1")?,
        attr2: num(row.attr2, "attr2")?,
    };
    r.validate()?;
    Ok(r)
}

/// Executes `POST /api/delete`. Returns how many objects were deleted.
pub fn delete(engine: &Engine, req: &DeleteRequest) -> Result<u64, Error> {
    let Some(ds) = engine.dataset_id(&req.dataset) else {
        return Err(Error::BadInput(format!(
            "unknown dataset {:?}",
            req.dataset
        )));
    };
    let all = req.all == Some(true);
    let selectors = req.ids.is_some() as u8 + req.older_than.is_some() as u8 + all as u8;
    if selectors != 1 || req.all == Some(false) {
        return Err(Error::BadInput(
            "give exactly one of ids, older_than or all: true".into(),
        ));
    }
    if let Some(ids) = &req.ids {
        let ext: Vec<&str> = ids.iter().map(String::as_str).collect();
        return engine.delete_external(ds, &ext);
    }
    if let Some(t) = req.older_than {
        return engine.expire(ds, epoch(t, "older_than").map_err(Error::BadInput)?);
    }
    engine.clear_dataset(ds)
}

/// Deletes expired objects of every dataset with a TTL. Returns how many.
pub fn expire_all(engine: &Engine) -> Result<u64, Error> {
    let now = now_s();
    let mut total = 0;
    for info in engine.datasets() {
        if let Some(ttl) = info.ttl_s {
            total += engine.expire(info.id, now.saturating_sub(ttl))?;
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_null_vs_absent() {
        let r: IngestRequest = serde_json::from_str(r#"{"dataset":"a","rows":[]}"#).unwrap();
        assert_eq!(r.ttl_s, None);
        let r: IngestRequest =
            serde_json::from_str(r#"{"dataset":"a","ttl_s":null,"rows":[]}"#).unwrap();
        assert_eq!(r.ttl_s, Some(None));
        let r: IngestRequest =
            serde_json::from_str(r#"{"dataset":"a","ttl_s":60,"rows":[]}"#).unwrap();
        assert_eq!(ttl(r.ttl_s).unwrap(), Some(Some(60)));
        assert!(ttl(Some(Some(0.0))).is_err());
    }

    #[test]
    fn rows_are_validated_individually() {
        let ok = IngestRow {
            id: "a".into(),
            lng: -73.9,
            lat: 40.7,
            ..Default::default()
        };
        assert!(to_record(&ok, 5).is_ok());
        assert_eq!(to_record(&ok, 5).unwrap().updated_at, 5);
        for bad in [
            IngestRow {
                ts: Some(-1.0),
                ..ok.clone()
            },
            IngestRow {
                speed: Some(f64::NAN),
                ..ok.clone()
            },
            IngestRow {
                attr1: Some(1e300),
                ..ok.clone()
            },
            IngestRow {
                lat: 91.0,
                ..ok.clone()
            },
            IngestRow {
                id: String::new(),
                ..ok.clone()
            },
        ] {
            assert!(to_record(&bad, 5).is_err(), "{bad:?}");
        }
    }
}
