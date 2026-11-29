//! Experimental graph-local value calibration. A prediction is never a bound.
use crate::{BoardSize, Error, geometry::Geometry};

pub const FEATURE_COUNT: usize = 48;
pub const FEATURE_NAMES: [&str; FEATURE_COUNT] = [
    "bias",
    "coins",
    "degree2",
    "degree3",
    "degree4",
    "edges",
    "ground",
    "safe",
    "tempo_coins",
    "edge_parity_coins",
    "coin_parity_coins",
    "long_chains",
    "chain_boxes",
    "loops",
    "loop_boxes",
    "short_chains",
    "short_boxes",
    "ground_segments",
    "junction_segments",
    "segment_boxes",
    "segment_square_per_coin",
    "odd_segments",
    "even_segments",
    "odd_ground_segments",
    "odd_junction_segments",
    "tempo_degree2",
    "tempo_degree3",
    "tempo_degree4",
    "tempo_chain_boxes",
    "tempo_segment_boxes",
    "edge01",
    "edge02",
    "edge03",
    "edge04",
    "edge11",
    "edge12",
    "edge13",
    "edge14",
    "edge22",
    "edge23",
    "edge24",
    "edge33",
    "edge34",
    "edge44",
    "tempo_safe",
    "four_loops",
    "long_loops",
    "junction_components",
];

#[derive(Clone, Debug)]
pub struct Features {
    pub values: [f32; FEATURE_COUNT],
    pub coins: u8,
    pub capturable: u8,
}
/// Reusable geometry for bounded offline calibration; no game values loaded.
pub struct FeatureExtractor {
    geometry: Geometry,
}
impl FeatureExtractor {
    pub fn new(size: BoardSize) -> Self {
        Self {
            geometry: Geometry::new(size),
        }
    }
    pub fn extract(&self, drawn: u64) -> Result<Features, Error> {
        if drawn & !self.geometry.all != 0 {
            return Err(Error("feature mask exceeds its board".into()));
        }
        Ok(features(&self.geometry, drawn))
    }
}

fn features(g: &Geometry, drawn: u64) -> Features {
    let remaining = g.all & !drawn;
    let mut values = [0.; FEATURE_COUNT];
    let mut degree = [0u8; 25];
    let mut links = [0u32; 25];
    let mut ground = [0u8; 25];
    let mut low = 0u32;
    let mut high = 0u32;
    let mut coins = 0u8;
    let mut capturable = 0u8;
    for (b, degree) in degree
        .iter_mut()
        .enumerate()
        .take(usize::from(g.size.box_count()))
    {
        let d = (g.boxes[b] & remaining).count_ones() as u8;
        *degree = d;
        if d == 0 {
            continue;
        }
        coins += 1;
        if d == 1 {
            capturable += 1;
        }
        if d <= 2 {
            low |= 1 << b;
        } else {
            high |= 1 << b;
        }
        if d >= 2 {
            values[usize::from(d)] += 1.;
        }
    }
    if coins == 0 {
        return Features {
            values,
            coins,
            capturable,
        };
    }
    values[0] = 1.;
    values[1] = f32::from(coins);
    values[5] = remaining.count_ones() as f32;
    let mut edges = remaining;
    while edges != 0 {
        let e = edges.trailing_zeros() as usize;
        edges &= edges - 1;
        let adjacent = g.adjacent[e];
        let a = adjacent.trailing_zeros() as usize;
        let rest = adjacent & (adjacent - 1);
        let (a_degree, b_degree) = if rest == 0 {
            ground[a] += 1;
            values[6] += 1.;
            (0, degree[a])
        } else {
            let b = rest.trailing_zeros() as usize;
            links[a] |= 1 << b;
            links[b] |= 1 << a;
            (degree[a].min(degree[b]), degree[a].max(degree[b]))
        };
        let index = if a_degree == 0 {
            usize::from(b_degree - 1)
        } else {
            4 + usize::from((a_degree - 1) * (10 - a_degree) / 2 + b_degree - a_degree)
        };
        values[30 + index] += 1.;
        if adjacent & !high == 0 {
            values[7] += 1.;
        }
    }
    let mut long_chains = 0;
    let mut segment_squares = 0u16;
    let mut unseen = low;
    while unseen != 0 {
        let mut pending = 1u32 << unseen.trailing_zeros();
        let mut n = 0;
        let mut exits = 0;
        let mut junctions = 0;
        let mut tips = 0;
        while pending != 0 {
            let b = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            if unseen & (1 << b) == 0 {
                continue;
            }
            unseen &= !(1 << b);
            n += 1;
            exits += ground[b];
            junctions += (links[b] & high).count_ones();
            tips += u8::from(degree[b] == 1);
            pending |= links[b] & unseen;
        }
        if junctions == 0 && tips == 0 {
            if exits == 2 {
                let i = if n >= 3 {
                    long_chains += 1;
                    11
                } else {
                    15
                };
                values[i] += 1.;
                values[i + 1] += n as f32;
            } else if exits == 0 {
                values[13] += 1.;
                values[14] += n as f32;
                values[if n == 4 { 45 } else { 46 }] += 1.;
            }
        } else {
            values[if exits > 0 { 17 } else { 18 }] += 1.;
            values[19] += n as f32;
            segment_squares += (n * n) as u16;
            values[if n % 2 == 1 { 21 } else { 22 }] += 1.;
            if n % 2 == 1 {
                values[if exits > 0 { 23 } else { 24 }] += 1.;
            }
        }
    }
    values[20] = f32::from(segment_squares) / f32::from(coins);
    let mut unseen = high;
    while unseen != 0 {
        values[47] += 1.;
        let mut pending = 1u32 << unseen.trailing_zeros();
        while pending != 0 {
            let b = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            if unseen & (1 << b) == 0 {
                continue;
            }
            unseen &= !(1 << b);
            pending |= links[b] & unseen;
        }
    }
    let parity = (remaining.count_ones() as i32 - i32::from(coins) + long_chains - 1
        + i32::from(high != 0))
    .rem_euclid(2);
    let sign = if parity == 0 { 1. } else { -1. };
    values[8] = sign * f32::from(coins);
    values[9] = if remaining.count_ones() % 2 == 0 {
        f32::from(coins)
    } else {
        -f32::from(coins)
    };
    values[10] = if coins % 2 == 0 {
        f32::from(coins)
    } else {
        -f32::from(coins)
    };
    for (to, from) in [(25, 2), (26, 3), (27, 4), (28, 12), (29, 19), (44, 7)] {
        values[to] = sign * values[from];
    }
    Features {
        values,
        coins,
        capturable,
    }
}

// Ridge calibration from verified 3x3 values; never used as proof bounds.
// See docs/measurements/linear-evaluation-2026-10-25.json for provenance.
const WEIGHTS: [f32; FEATURE_COUNT] = [
    -1.296955,   // bias
    0.1371393,   // coins
    0.03482714,  // degree2
    0.09538921,  // degree3
    0.006922962, // degree4
    0.117647,    // edges
    -0.1482197,  // ground
    -0.02280139, // safe
    0.2475898,   // tempo_coins
    0.02262192,  // edge_parity_coins
    0.01630496,  // coin_parity_coins
    -0.4056336,  // long_chains
    0.3125342,   // chain_boxes
    0.3944876,   // loops
    -0.2729233,  // loop_boxes
    0.2584319,   // short_chains
    0.117264,    // short_boxes
    0.09669605,  // ground_segments
    0.156127,    // junction_segments
    -0.1220478,  // segment_boxes
    0.4507167,   // segment_square_per_coin
    -0.05549065, // odd_segments
    0.3083137,   // even_segments
    0.1335264,   // odd_ground_segments
    -0.189017,   // odd_junction_segments
    0.1315155,   // tempo_degree2
    0.01035848,  // tempo_degree3
    0.1057158,   // tempo_degree4
    -0.3813702,  // tempo_chain_boxes
    -0.1061395,  // tempo_segment_boxes
    0.,          // edge01
    -0.1977075,  // edge02
    0.01641536,  // edge03
    0.03307241,  // edge04
    0.,          // edge11
    0.,          // edge12
    0.,          // edge13
    0.,          // edge14
    -0.07079414, // edge22
    0.2409687,   // edge23
    0.1679814,   // edge24
    0.03355726,  // edge33
    -0.03833091, // edge34
    -0.06751551, // edge44
    0.02052129,  // tempo_safe
    1.319924,    // four_loops
    -0.9254368,  // long_loops
    -0.3161554,  // junction_components
];
pub(crate) fn estimate(g: &Geometry, drawn: u64) -> i16 {
    let original = features(g, drawn);
    let (f, gain, drawn) = if original.capturable == 0 {
        (original, 0, drawn)
    } else {
        let next = super::capture_closure(g, drawn);
        let f = features(g, next);
        let gain = i16::from(original.coins - f.coins);
        (f, gain, next)
    };
    if f.coins == 0 {
        return gain;
    }
    if let Some(ending) = crate::endgame::solve(g, drawn) {
        return gain + ending.value;
    }
    let value = f
        .values
        .iter()
        .zip(WEIGHTS)
        .map(|(x, w)| x * w)
        .sum::<f32>();
    let n = f32::from(f.coins);
    gain + (2. * ((value.clamp(-n, n) + n) / 2.).round() - n) as i16
}

/// Finer model output for experimental move ordering only. Scaling preserves
/// sub-box differences without changing the integer horizon evaluator.
pub(crate) fn ordering_priority(g: &Geometry, drawn: u64) -> i16 {
    let original = features(g, drawn);
    let (f, gain, drawn) = if original.capturable == 0 {
        (original, 0, drawn)
    } else {
        let next = super::capture_closure(g, drawn);
        let f = features(g, next);
        let gain = i16::from(original.coins - f.coins);
        (f, gain, next)
    };
    let residual = if f.coins == 0 {
        0.
    } else if let Some(ending) = crate::endgame::solve(g, drawn) {
        f32::from(ending.value)
    } else {
        let value = f
            .values
            .iter()
            .zip(WEIGHTS)
            .map(|(x, w)| x * w)
            .sum::<f32>();
        let n = f32::from(f.coins);
        value.clamp(-n, n)
    };
    ((f32::from(gain) + residual) * 256.).round() as i16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Move;

    #[test]
    fn features_count_known_opening_chain_loop_and_terminal_graphs() {
        let size = BoardSize::FIVE;
        let g = Geometry::new(size);
        let f = features(&g, 0);
        assert_eq!((f.coins, f.capturable), (25, 0));
        for (i, expected) in [
            (4, 25.),
            (5, 60.),
            (6, 20.),
            (7, 60.),
            (33, 20.),
            (43, 40.),
            (47, 1.),
        ] {
            assert_eq!(f.values[i], expected, "{}", FEATURE_NAMES[i]);
        }
        let chain = (0..=5).fold(0, |r, col| {
            r | (1 << Move::new(1, 2 * col).unwrap().index(size).unwrap())
        });
        let f = features(&g, g.all ^ chain);
        assert_eq!((f.coins, f.capturable), (5, 0));
        assert_eq!((f.values[11], f.values[12], f.values[15]), (1., 5., 0.));
        let loop_edges = [(3, 4), (4, 3), (5, 4), (4, 5)]
            .into_iter()
            .fold(0, |r, (row, col)| {
                r | (1 << Move::new(row, col).unwrap().index(size).unwrap())
            });
        let f = features(&g, g.all ^ (chain | loop_edges));
        assert_eq!((f.coins, f.capturable), (9, 0));
        assert_eq!((f.values[13], f.values[14], f.values[45]), (1., 4., 1.));
        assert_eq!(features(&g, g.all).values, [0.; FEATURE_COUNT]);
        assert_eq!(estimate(&g, g.all), 0);
        assert!(FeatureExtractor::new(size).extract(1 << 60).is_err());
    }

    fn check(g: &Geometry, drawn: u64) {
        let f = features(g, drawn);
        assert!(f.values.iter().all(|v| v.is_finite()));
        let value = estimate(g, drawn);
        let priority = ordering_priority(g, drawn);
        assert!(priority.abs() <= i16::from(f.coins) * 256);
        assert!(value.abs() <= i16::from(f.coins));
        assert_eq!((value - i16::from(f.coins)).rem_euclid(2), 0);
        for symmetry in 0..8 {
            let transformed = g.transform(drawn, symmetry);
            assert_eq!(features(g, transformed).values, f.values);
            assert_eq!(estimate(g, transformed), value);
            assert_eq!(ordering_priority(g, transformed), priority);
        }
        let folded = g.canonical_corners(drawn).0;
        assert_eq!(features(g, folded).values, f.values);
        assert_eq!(estimate(g, folded), value);
        assert_eq!(ordering_priority(g, folded), priority);
    }

    #[test]
    fn values_are_finite_bounded_parity_correct_and_invariant_under_cache_symmetries() {
        let small = Geometry::new(BoardSize::new(2).unwrap());
        for drawn in 0..=small.all {
            check(&small, drawn);
        }
        let mut random = 818u64;
        for side in [1, 3, 4, 5] {
            let g = Geometry::new(BoardSize::new(side).unwrap());
            for count in 0..=g.size.edge_count() {
                for _ in 0..8 {
                    let mut remaining = 0u64;
                    while remaining.count_ones() < u32::from(count) {
                        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                        remaining |= 1u64 << ((random >> 32) % u64::from(g.size.edge_count()));
                    }
                    check(&g, g.all ^ remaining);
                }
            }
        }
    }

    #[test]
    fn estimated_horizons_never_certify_a_large_board_and_obey_search_limits() {
        use crate::{Position, SearchLimits, Searcher, StopReason, evaluation::Evaluation};
        use std::{
            sync::{Arc, atomic::AtomicBool},
            time::Duration,
        };
        let size = BoardSize::FIVE;
        let p = Position::new(size);
        let mut search = Searcher::new(size, 8192)
            .unwrap()
            .with_evaluation(Evaluation::Linear);
        let shallow = search
            .analyze(
                p,
                SearchLimits {
                    depth: 0,
                    nodes: Some(1),
                    time: None,
                    cancel: None,
                },
            )
            .unwrap();
        assert!(!shallow.exact);
        assert_eq!(shallow.heuristic_leaves, 1);
        assert_eq!(shallow.value, estimate(&Geometry::new(size), 0));
        assert_eq!(shallow.evaluation, Evaluation::Linear);
        for (nodes, time, cancel, reason) in [
            (Some(37), None, None, StopReason::NodeLimit),
            (None, Some(Duration::ZERO), None, StopReason::TimeLimit),
            (
                None,
                None,
                Some(Arc::new(AtomicBool::new(true))),
                StopReason::Cancelled,
            ),
        ] {
            let r = search
                .analyze(
                    p,
                    SearchLimits {
                        depth: 60,
                        nodes,
                        time,
                        cancel,
                    },
                )
                .unwrap();
            assert!(!r.exact);
            assert_eq!(r.stopped, reason);
            if let Some(limit) = nodes {
                assert!(r.nodes <= limit);
            }
            assert!(p.preview(r.best_move.unwrap()).is_ok());
        }
    }
}
