//! Arrow IPC stream encoding for tabular responses.
//!
//! The contract keeps responses readable by apache-arrow JS: one record batch,
//! no compression or dictionaries, Utf8 strings, no 64-bit integers, and
//! non-nullable columns.

use std::sync::Arc;

use arrow_array::{
    ArrayRef, Float32Array, Float64Array, RecordBatch, StringArray, UInt16Array, UInt32Array,
    UInt8Array,
};
use arrow_ipc::writer::StreamWriter;
use arrow_schema::{ArrowError, DataType, Field, Schema};
use s2db_engine::{AggregateRow, Neighbor, Point};

fn schema(fields: &[(&str, DataType)]) -> Arc<Schema> {
    Arc::new(Schema::new(
        fields
            .iter()
            .map(|(name, ty)| Field::new(*name, ty.clone(), false))
            .collect::<Vec<_>>(),
    ))
}

fn encode(schema: Arc<Schema>, columns: Vec<ArrayRef>) -> Result<Vec<u8>, ArrowError> {
    let batch = RecordBatch::try_new(schema.clone(), columns)?;
    let mut writer = StreamWriter::try_new(Vec::new(), &schema)?;
    writer.write(&batch)?;
    writer.finish()?;
    writer.into_inner()
}

/// The attribute columns shared by `/api/points` and `/api/knn`, with
/// `kind` and `route` decoded through the engine's dictionaries.
fn attribute_columns<'a>(
    rows: impl Iterator<Item = &'a Point> + Clone,
    kinds: &[Arc<str>],
    routes: &[Arc<str>],
) -> (Vec<(&'static str, DataType)>, Vec<ArrayRef>) {
    fn name(table: &[Arc<str>], code: usize) -> &str {
        table.get(code).map_or("", |s| s)
    }
    (
        vec![
            ("dataset", DataType::UInt16),
            ("kind", DataType::Utf8),
            ("route", DataType::Utf8),
            ("updated_at", DataType::UInt32),
            ("attr1", DataType::Float32),
            ("attr2", DataType::Float32),
        ],
        vec![
            Arc::new(UInt16Array::from_iter_values(
                rows.clone().map(|p| p.dataset),
            )),
            Arc::new(StringArray::from_iter_values(
                rows.clone().map(|p| name(kinds, p.kind as usize)),
            )),
            Arc::new(StringArray::from_iter_values(
                rows.clone().map(|p| name(routes, p.route as usize)),
            )),
            Arc::new(UInt32Array::from_iter_values(
                rows.clone().map(|p| p.updated_at),
            )),
            Arc::new(Float32Array::from_iter_values(
                rows.clone().map(|p| p.attr1),
            )),
            Arc::new(Float32Array::from_iter_values(rows.map(|p| p.attr2))),
        ],
    )
}

pub fn points(
    rows: &[Point],
    kinds: &[Arc<str>],
    routes: &[Arc<str>],
) -> Result<Vec<u8>, ArrowError> {
    let mut fields = vec![
        ("id", DataType::UInt32),
        ("lng", DataType::Float64),
        ("lat", DataType::Float64),
        ("heading", DataType::Float32),
        ("speed", DataType::Float32),
    ];
    let mut columns: Vec<ArrayRef> = vec![
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|p| p.id))),
        Arc::new(Float64Array::from_iter_values(rows.iter().map(|p| p.lng))),
        Arc::new(Float64Array::from_iter_values(rows.iter().map(|p| p.lat))),
        Arc::new(Float32Array::from_iter_values(
            rows.iter().map(|p| p.heading),
        )),
        Arc::new(Float32Array::from_iter_values(rows.iter().map(|p| p.speed))),
    ];
    let (f, c) = attribute_columns(rows.iter(), kinds, routes);
    fields.extend(f);
    columns.extend(c);
    encode(schema(&fields), columns)
}

pub fn aggregate(rows: &[AggregateRow]) -> Result<Vec<u8>, ArrowError> {
    encode(
        schema(&[
            ("token", DataType::Utf8),
            ("level", DataType::UInt8),
            ("count", DataType::UInt32),
        ]),
        vec![
            Arc::new(StringArray::from_iter_values(
                rows.iter().map(|r| r.cell.to_token()),
            )),
            Arc::new(UInt8Array::from_iter_values(rows.iter().map(|r| r.level))),
            Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.count))),
        ],
    )
}

pub fn zone_counts(rows: &[(u32, u32)]) -> Result<Vec<u8>, ArrowError> {
    encode(
        schema(&[("zone_id", DataType::UInt32), ("count", DataType::UInt32)]),
        vec![
            Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.0))),
            Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.1))),
        ],
    )
}

pub fn knn(
    rows: &[Neighbor],
    kinds: &[Arc<str>],
    routes: &[Arc<str>],
) -> Result<Vec<u8>, ArrowError> {
    let mut fields = vec![
        ("id", DataType::UInt32),
        ("lng", DataType::Float64),
        ("lat", DataType::Float64),
        ("distance_m", DataType::Float64),
    ];
    let mut columns: Vec<ArrayRef> = vec![
        Arc::new(UInt32Array::from_iter_values(
            rows.iter().map(|n| n.point.id),
        )),
        Arc::new(Float64Array::from_iter_values(
            rows.iter().map(|n| n.point.lng),
        )),
        Arc::new(Float64Array::from_iter_values(
            rows.iter().map(|n| n.point.lat),
        )),
        Arc::new(Float64Array::from_iter_values(
            rows.iter().map(|n| n.distance_m),
        )),
    ];
    let (f, c) = attribute_columns(rows.iter().map(|n| &n.point), kinds, routes);
    fields.extend(f);
    columns.extend(c);
    encode(schema(&fields), columns)
}
