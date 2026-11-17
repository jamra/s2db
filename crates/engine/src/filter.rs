//! Row filters on dataset, kind, route and attr1.

use serde::Deserialize;

use crate::keys::Point;
use crate::store::Engine;

/// A resolved filter: `None` fields do not filter, empty lists match nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    /// Sorted dataset ids.
    pub datasets: Option<Vec<u16>>,
    /// Sorted kind codes.
    pub kinds: Option<Vec<u16>>,
    /// Sorted route codes.
    pub routes: Option<Vec<u32>>,
    pub min_attr1: Option<f32>,
}

impl Filter {
    pub fn datasets(ids: impl IntoIterator<Item = u16>) -> Filter {
        let mut v: Vec<u16> = ids.into_iter().collect();
        v.sort_unstable();
        v.dedup();
        Filter {
            datasets: Some(v),
            ..Filter::default()
        }
    }

    pub fn matches(&self, p: &Point) -> bool {
        self.datasets
            .as_ref()
            .is_none_or(|d| d.binary_search(&p.dataset).is_ok())
            && self
                .kinds
                .as_ref()
                .is_none_or(|k| k.binary_search(&p.kind).is_ok())
            && self
                .routes
                .as_ref()
                .is_none_or(|r| r.binary_search(&p.route).is_ok())
            && self.min_attr1.is_none_or(|m| p.attr1 >= m)
    }

    /// True if only the dataset field is set (what per-dataset counts can answer).
    pub fn datasets_only(&self) -> bool {
        self.kinds.is_none() && self.routes.is_none() && self.min_attr1.is_none()
    }
}

/// A filter as it arrives over the API, by name.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct FilterNames {
    pub datasets: Option<Vec<String>>,
    pub kinds: Option<Vec<String>>,
    pub routes: Option<Vec<String>>,
    pub min_attr1: Option<f64>,
}

impl Engine {
    /// Resolves names to codes. Unknown names are dropped, so a list of only
    /// unknown names matches nothing.
    pub fn resolve_filter(&self, f: &FilterNames) -> Filter {
        fn sorted<T: Ord>(mut v: Vec<T>) -> Vec<T> {
            v.sort_unstable();
            v.dedup();
            v
        }
        Filter {
            datasets: f
                .datasets
                .as_ref()
                .map(|names| sorted(names.iter().filter_map(|n| self.dataset_id(n)).collect())),
            kinds: f
                .kinds
                .as_ref()
                .map(|names| sorted(names.iter().filter_map(|n| self.kind_code(n)).collect())),
            routes: f
                .routes
                .as_ref()
                .map(|names| sorted(names.iter().filter_map(|n| self.route_code(n)).collect())),
            min_attr1: f.min_attr1.map(|m| m as f32),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_engine;

    #[test]
    fn resolve_and_match() {
        let (_d, e) = temp_engine();
        let b = e.register_dataset("b", Default::default()).unwrap();
        let bus = e.intern_kind("bus").unwrap();
        let m15 = e.intern_route("M15").unwrap();
        let f = e.resolve_filter(&FilterNames {
            datasets: Some(vec!["b".into(), "nope".into()]),
            kinds: Some(vec!["bus".into()]),
            routes: None,
            min_attr1: Some(1.0),
        });
        assert_eq!(f.datasets, Some(vec![b]));
        let p = Point {
            dataset: b,
            kind: bus,
            route: m15,
            attr1: 1.0,
            ..Point::default()
        };
        assert!(f.matches(&p));
        assert!(!f.matches(&Point { attr1: 0.5, ..p }));
        assert!(!f.matches(&Point { dataset: 0, ..p }));
        assert!(!f.matches(&Point { kind: 0, ..p }));
        assert!(Filter::default().matches(&p));
        // Only unknown names: matches nothing.
        let none = e.resolve_filter(&FilterNames {
            routes: Some(vec!["Q99".into()]),
            ..Default::default()
        });
        assert!(!none.matches(&p));
        assert!(!none.datasets_only());
    }
}
