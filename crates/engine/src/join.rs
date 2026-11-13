//! Sweep join over two lists of S2 cell intervals.
//!
//! Any two S2 cells either nest or are disjoint, and so do their leaf-id
//! ranges `[range_min, range_max]`. Sorting each list by `(lo asc, hi desc)`
//! (parents before children) means the cells still "open" at any position
//! form a chain where each contains the next, which a stack represents
//! exactly. When a cell arrives, every open cell on the *other* side
//! contains it, and every later cell of the other side that it contains
//! will find it on its stack. Each overlapping pair is therefore emitted
//! exactly once, in O(n + m + output).

/// A closed interval of leaf-cell ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub lo: u64,
    pub hi: u64,
}

impl Span {
    pub fn of(cell: s2::cellid::CellID) -> Self {
        Span {
            lo: cell.range_min().0,
            hi: cell.range_max().0,
        }
    }

    /// Sort key that puts parents before their children.
    pub fn order(&self) -> (u64, std::cmp::Reverse<u64>) {
        (self.lo, std::cmp::Reverse(self.hi))
    }
}

/// Calls `emit(i, j)` for every pair where `a[i]` and `b[j]` overlap (one
/// contains the other). Both slices must be sorted by [`Span::order`].
pub fn sweep(a: &[Span], b: &[Span], mut emit: impl FnMut(usize, usize)) {
    debug_assert!(a.windows(2).all(|w| w[0].order() <= w[1].order()));
    debug_assert!(b.windows(2).all(|w| w[0].order() <= w[1].order()));
    let (mut i, mut j) = (0, 0);
    let mut open_a: Vec<usize> = Vec::new();
    let mut open_b: Vec<usize> = Vec::new();

    while i < a.len() || j < b.len() {
        let take_a = j == b.len() || (i < a.len() && a[i].order() <= b[j].order());
        let lo = if take_a { a[i].lo } else { b[j].lo };
        // Close cells that end before this one starts. Lower entries contain
        // the top, so once the top is still open, all of them are.
        while open_a.last().is_some_and(|&k| a[k].hi < lo) {
            open_a.pop();
        }
        while open_b.last().is_some_and(|&k| b[k].hi < lo) {
            open_b.pop();
        }
        if take_a {
            for &k in &open_b {
                emit(i, k);
            }
            open_a.push(i);
            i += 1;
            if j == b.len() && open_b.is_empty() {
                break; // Nothing left on the other side to match.
            }
        } else {
            for &k in &open_a {
                emit(k, j);
            }
            open_b.push(j);
            j += 1;
            if i == a.len() && open_a.is_empty() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng};
    use s2::cellid::CellID;

    fn random_cells(
        rng: &mut impl Rng,
        n: usize,
        levels: std::ops::RangeInclusive<u64>,
    ) -> Vec<CellID> {
        // Cluster around one spot so that nesting actually happens.
        let base = crate::keys::key_cell(-73.98, 40.75).parent(6);
        (0..n)
            .map(|_| {
                let mut c = base;
                let level = rng.random_range(levels.clone());
                while c.level() < level {
                    c = c.children()[rng.random_range(0..4)];
                }
                c
            })
            .collect()
    }

    #[test]
    fn sweep_matches_brute_force() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(11);
        for _ in 0..50 {
            let mut a = random_cells(&mut rng, 200, 6..=12);
            let mut b = random_cells(&mut rng, 300, 8..=16);
            a.sort_by_key(|c| Span::of(*c).order());
            b.sort_by_key(|c| Span::of(*c).order());
            let sa: Vec<Span> = a.iter().map(|c| Span::of(*c)).collect();
            let sb: Vec<Span> = b.iter().map(|c| Span::of(*c)).collect();

            let mut got = Vec::new();
            sweep(&sa, &sb, |i, j| got.push((i, j)));
            got.sort();
            let mut want = Vec::new();
            for (i, x) in a.iter().enumerate() {
                for (j, y) in b.iter().enumerate() {
                    if x.intersects(y) {
                        want.push((i, j));
                    }
                }
            }
            assert_eq!(got, want);
        }
    }
}
