//! The two external strings on a corner box have the same coin and ground
//! endpoints. Swapping them is an exact game isomorphism, independently at
//! each corner. Fold after every geometric transform, then keep the minimum.
use super::Geometry;

impl Geometry {
    fn fold_corners(&self, mut drawn: u64) -> (u64, u8, u8) {
        let mut flips = 0;
        let mut singles = 0;
        for (i, &(pair, high)) in self.corners.iter().enumerate() {
            let bits = drawn & pair;
            if bits != 0 && bits != pair {
                singles |= 1 << i;
                if bits == high {
                    drawn ^= pair;
                    flips |= 1 << i;
                }
            }
        }
        (drawn, singles, flips)
    }

    /// Low three tag bits are D4, and the next four identify corner swaps in
    /// the transformed orientation. One-box boards retain their D4 handling;
    /// their four corner pairs overlap and cannot use independent swaps.
    pub fn canonical_corners(&self, drawn: u64) -> (u64, u8) {
        let (folded, singles, flips) = self.fold_corners(drawn);
        if singles == 0 {
            let (key, symmetry) = self.canonical(drawn);
            return (key, symmetry as u8);
        }
        let mut best = (folded, flips << 3);
        for symmetry in 1..8 {
            let permuted = self.corner_permutations[symmetry][usize::from(singles)];
            let mut key = self.transform(folded, symmetry);
            // Odd quarter turns exchange horizontal/vertical corner edges.
            // Correct the already-folded singletons with one mask lookup,
            // rather than checking four pairs after each D4 transform.
            let correction = if symmetry & 1 != 0 { permuted } else { 0 };
            key ^= self.corner_masks[usize::from(correction)];
            if key < best.0 {
                let output_flips =
                    self.corner_permutations[symmetry][usize::from(flips)] ^ correction;
                best = (key, symmetry as u8 | (output_flips << 3));
            }
        }
        best
    }

    fn swap_corner_move(&self, edge: u8, flips: u8) -> u8 {
        if flips == 0 {
            return edge;
        }
        let bit = 1u64 << edge;
        for (i, &(pair, _)) in self.corners.iter().enumerate() {
            if flips & (1 << i) != 0 && pair & bit != 0 {
                return (pair ^ bit).trailing_zeros() as u8;
            }
        }
        edge
    }

    pub fn map_corner_move(&self, edge: u8, transform: u8) -> u8 {
        self.swap_corner_move(
            self.map_move(edge, usize::from(transform & 7)),
            transform >> 3,
        )
    }

    pub fn unmap_corner_move(&self, edge: u8, transform: u8) -> u8 {
        self.unmap_move(
            self.swap_corner_move(edge, transform >> 3),
            usize::from(transform & 7),
        )
    }

    /// With both strings absent, either cut has the same capture count and
    /// isomorphic successor. Retain the lower-index edge in each pair.
    pub fn duplicate_corner_moves(&self, drawn: u64) -> u64 {
        self.corners.iter().fold(0, |mask, &(pair, high)| {
            mask | if drawn & pair == 0 { high } else { 0 }
        })
    }

    pub fn preferred_corner_move(&self, drawn: u64, edge: u8) -> u8 {
        if self.duplicate_corner_moves(drawn) & (1 << edge) != 0 {
            self.corner_representatives[usize::from(edge)]
        } else {
            edge
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BoardSize, topology::Graph};
    use std::collections::{HashMap, HashSet};

    fn transform_mask(g: &Geometry, drawn: u64, transform: u8) -> u64 {
        (0..g.size.edge_count())
            .filter(|&e| drawn & (1 << e) != 0)
            .fold(0, |mask, e| mask | (1 << g.map_corner_move(e, transform)))
    }

    #[test]
    fn every_2x2_fold_and_pruned_cut_preserves_the_full_graph() {
        let size = BoardSize::new(2).unwrap();
        let g = Geometry::new(size);
        let mut keys = HashMap::new();
        let mut d4_keys = HashSet::new();
        for drawn in 0..=size.edge_mask() {
            let (key, transform) = g.canonical_corners(drawn);
            assert_eq!(key, transform_mask(&g, drawn, transform));
            assert!(key <= g.canonical(drawn).0);
            let graph = Graph::from_drawn(size, drawn).unwrap().canonicalize(10000);
            assert!(graph.complete);
            if let Some(prior) = keys.insert(key, graph.key) {
                assert_eq!(prior, graph.key);
            }
            d4_keys.insert(g.canonical(drawn).0);
            let mut duplicate = g.duplicate_corner_moves(drawn);
            while duplicate != 0 {
                let edge = duplicate.trailing_zeros() as u8;
                duplicate &= duplicate - 1;
                let keep = g.preferred_corner_move(drawn, edge);
                assert_ne!(edge, keep);
                assert_eq!(drawn & (1 << keep), 0);
                assert_eq!(g.captures(drawn, edge), g.captures(drawn, keep));
                let a = Graph::from_drawn(size, drawn | (1 << edge))
                    .unwrap()
                    .canonicalize(10000);
                let b = Graph::from_drawn(size, drawn | (1 << keep))
                    .unwrap()
                    .canonicalize(10000);
                assert!(a.complete && b.complete);
                assert_eq!(a.key, b.key);
            }
        }
        // Independently obtained by averaging 2^(permutation cycle count)
        // over D4 and the 128-element corner/D4 group (Burnside's lemma).
        assert_eq!(d4_keys.len(), 570);
        assert_eq!(keys.len(), 213);
    }

    #[test]
    fn all_corner_and_geometric_maps_are_bijective_and_preserve_captures() {
        for side in 1..=5 {
            let size = BoardSize::new(side).unwrap();
            let g = Geometry::new(size);
            let mut random = 818u64;
            for _ in 0..24 {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let drawn = random & size.edge_mask();
                let canonical = g.canonical_corners(drawn).0;
                for transform in 0..128 {
                    let mapped = transform_mask(&g, drawn, transform);
                    assert_eq!(g.canonical_corners(mapped).0, canonical);
                    let mut all = 0;
                    for edge in 0..size.edge_count() {
                        let next = g.map_corner_move(edge, transform);
                        assert_eq!(g.unmap_corner_move(next, transform), edge);
                        all |= 1 << next;
                        if drawn & (1 << edge) == 0 {
                            assert_eq!(g.captures(drawn, edge), g.captures(mapped, next));
                        }
                    }
                    assert_eq!(all, size.edge_mask());
                }
            }
        }
    }
}
