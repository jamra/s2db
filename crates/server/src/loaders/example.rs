//! A tiny demo loader: a grid of synthetic points over Midtown. It exists to
//! show (and test) the [`Loader`] shape, not as a data source.

use super::{LoadContext, Loader};
use crate::feeds::{BoxFuture, DatasetSpec};
use crate::ingest::IngestRow;

pub struct Example;

impl Loader for Example {
    fn name(&self) -> &'static str {
        "example"
    }

    fn about(&self) -> &'static str {
        "synthetic grid of points over Midtown (demo)"
    }

    fn dataset(&self) -> DatasetSpec {
        DatasetSpec {
            name: "example_static",
            label: "Demo loader",
            ttl_s: None,
            attrs: ["row", ""],
        }
    }

    fn options(&self) -> &'static [(&'static str, &'static str)] {
        &[("rows", "number of points (default 1000)")]
    }

    fn run<'a>(&'a mut self, ctx: &'a mut LoadContext) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            let n: u64 = ctx.opt_or("rows", 1000)?;
            let side = (n as f64).sqrt().ceil().max(1.0) as u64;
            for i in 0..n {
                if ctx.done() {
                    break;
                }
                let (x, y) = (i % side, i / side);
                ctx.push(IngestRow {
                    id: i.to_string(),
                    lng: -74.00 + 0.03 * x as f64 / side as f64,
                    lat: 40.74 + 0.03 * y as f64 / side as f64,
                    kind: Some(if i % 2 == 0 { "even" } else { "odd" }.into()),
                    ts: Some(1_700_000_000.0 + i as f64),
                    attr1: Some(i as f64),
                    ..IngestRow::default()
                })
                .await?;
            }
            Ok(())
        })
    }
}
