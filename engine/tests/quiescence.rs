use shark_engine::{
    BoardSize, Move, Player, Position, SearchLimits, Searcher, StopReason, endgame,
};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

fn position(size: BoardSize, drawn: u64, player: Player) -> Position {
    let mut replay = Position::new(size);
    for mv in replay.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << mv.index(size).unwrap()) != 0 {
            replay.play(mv).unwrap();
        }
    }
    Position::from_parts(size, drawn, [replay.completed_boxes(), 0], player).unwrap()
}

type FullMemo = HashMap<(u64, u8, Player), i16>;
fn full_score(p: Position, memo: &mut FullMemo) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&score) = memo.get(&key) {
        return score;
    }
    let mut value = if p.player() == Player::Zero {
        i16::MIN
    } else {
        i16::MAX
    };
    for mv in p.legal_moves() {
        let mut child = p;
        child.play(mv).unwrap();
        let score = full_score(child, memo);
        value = if p.player() == Player::Zero {
            value.max(score)
        } else {
            value.min(score)
        };
    }
    memo.insert(key, value);
    value
}

fn tactical(p: Position) -> bool {
    if p.legal_moves()
        .any(|mv| p.preview(mv).unwrap().captures() > 0)
    {
        return true;
    }
    !p.legal_moves().any(|mv| {
        let mut child = p;
        child.play(mv).unwrap();
        !child
            .legal_moves()
            .any(|reply| child.preview(reply).unwrap().captures() > 0)
    })
}

// Independent absolute-score horizon minimax. Only the already-tested closed
// long-chain oracle is enabled in this comparison, and its score is recomputed
// through unreduced full minimax. Safe moves use public rule previews.
type HorizonMemo = HashMap<(u64, u8, Player, u8, u8), i16>;
fn horizon(p: Position, main: u8, q: u8, memo: &mut HorizonMemo, full: &mut FullMemo) -> i16 {
    let key = (p.drawn(), p.scores()[0], p.player(), main, q);
    if let Some(&score) = memo.get(&key) {
        return score;
    }
    let score = if p.is_over() {
        p.margin()
    } else if endgame::evaluate(p).is_some() {
        full_score(p, full)
    } else if main == 0 && (q == 0 || !tactical(p)) {
        p.margin()
    } else {
        let (main, q) = if main > 0 { (main - 1, q) } else { (0, q - 1) };
        let mut value = if p.player() == Player::Zero {
            i16::MIN
        } else {
            i16::MAX
        };
        for mv in p.legal_moves() {
            let mut child = p;
            child.play(mv).unwrap();
            let score = horizon(child, main, q, memo, full);
            value = if p.player() == Player::Zero {
                value.max(score)
            } else {
                value.min(score)
            };
        }
        value
    };
    memo.insert(key, score);
    score
}

fn limits(depth: u8) -> SearchLimits {
    SearchLimits {
        time: None,
        nodes: None,
        depth,
        cancel: None,
    }
}

#[test]
fn every_2x2_mask_matches_independent_tactical_horizon_minimax() {
    let size = BoardSize::new(2).unwrap();
    let mut full = FullMemo::new();
    let mut memo = HorizonMemo::new();
    for (q, depth) in [(0, 1), (2, 0), (4, 1)] {
        let mut search = Searcher::new(size, 0)
            .unwrap()
            .with_capture_oracle(false)
            .with_capture_prefixes(false)
            .with_component_oracle(false)
            .with_corner_symmetry(true)
            .with_dual_bounds(true)
            .with_center_ordering(q != 0)
            .with_quiescence_limit(q)
            .unwrap();
        for drawn in 0..=size.edge_mask() {
            let player = if drawn % 2 == 0 {
                Player::Zero
            } else {
                Player::One
            };
            let p = position(size, drawn, player);
            let result = search.analyze(p, limits(depth)).unwrap();
            assert_eq!(
                result.projected_margin(p),
                horizon(p, depth, q, &mut memo, &mut full),
                "{drawn:x}, depth {depth}, q {q}"
            );
            assert_eq!(result.table_bytes, 0);
            if result.exact {
                let score = full_score(p, &mut full);
                assert_eq!(result.projected_margin(p), score);
                if let Some(mv) = result.best_move {
                    let mut child = p;
                    child.play(mv).unwrap();
                    assert_eq!(full_score(child, &mut full), score, "{drawn:x}: {mv}");
                }
            }
        }
    }
}

fn three_arms() -> Position {
    let size = BoardSize::FIVE;
    let mut remaining = 0;
    // The centre box has degree three, and each two-box arm ends at ground.
    // There are seven live boxes, nine missing edges, and no safe move.
    for (row, col) in [
        (0, 5),
        (2, 5),
        (4, 5),
        (5, 0),
        (5, 2),
        (5, 4),
        (5, 6),
        (5, 8),
        (5, 10),
    ] {
        remaining |= 1 << Move::new(row, col).unwrap().index(size).unwrap();
    }
    position(size, size.edge_mask() ^ remaining, Player::One)
}

#[test]
fn junction_control_is_proved_beyond_zero_depth_and_all_subpositions_match_full_minimax() {
    let p = three_arms();
    assert!(tactical(p));
    assert!(
        p.legal_moves()
            .all(|mv| p.preview(mv).unwrap().captures() == 0)
    );
    let mut full = FullMemo::new();
    let expected = full_score(p, &mut full);
    let base = Searcher::new(p.size(), 4096)
        .unwrap()
        .analyze(p, limits(0))
        .unwrap();
    assert!(!base.exact);
    let mut search = Searcher::new(p.size(), 4096)
        .unwrap()
        .with_quiescence_limit(8)
        .unwrap();
    let proof = search.analyze(p, limits(0)).unwrap();
    assert!(proof.exact);
    assert!(proof.quiescence_nodes > 0);
    assert_eq!(proof.projected_margin(p), expected);
    let edges: Vec<_> = p
        .legal_moves()
        .map(|mv| mv.index(p.size()).unwrap())
        .collect();
    for (bytes, topology) in [(0, 0), (32, 0), (8192, 60)] {
        let mut search = Searcher::new(p.size(), bytes)
            .unwrap()
            .with_topology_limit(topology)
            .unwrap()
            .with_quiescence_limit(8)
            .unwrap();
        for subset in 0..1u16 << edges.len() {
            let drawn = edges.iter().enumerate().fold(p.drawn(), |d, (i, e)| {
                d | (u64::from(subset & (1 << i) != 0) << e)
            });
            let state = position(p.size(), drawn, Player::Zero);
            let result = search.analyze(state, limits(0)).unwrap();
            assert!(result.exact, "{drawn:x}, {bytes}");
            assert!(result.table_bytes <= bytes);
            assert_eq!(result.projected_margin(state), full_score(state, &mut full));
            if let Some(mv) = result.best_move {
                let mut child = state;
                child.play(mv).unwrap();
                assert_eq!(
                    full_score(child, &mut full),
                    full_score(state, &mut full),
                    "{drawn:x}: {mv}"
                );
            }
        }
    }
}

#[test]
fn tactical_extensions_keep_resource_limits_and_proofs_separate_from_estimates() {
    let size = BoardSize::new(2).unwrap();
    assert!(
        Searcher::new(size, 0)
            .unwrap()
            .with_quiescence_limit(61)
            .is_err()
    );
    let mut full = FullMemo::new();
    for drawn in (0..=size.edge_mask()).step_by(37) {
        let p = position(size, drawn, Player::One);
        for (bytes, topology) in [(0, 0), (32, 0), (8192, 60)] {
            let mut search = Searcher::new(size, bytes)
                .unwrap()
                .with_topology_limit(topology)
                .unwrap()
                .with_quiescence_limit(8)
                .unwrap()
                .with_center_ordering(bytes != 0);
            for depth in [0, 1, 3] {
                for nodes in [0, 1, 7, 64, 256] {
                    let result = search
                        .analyze(
                            p,
                            SearchLimits {
                                nodes: Some(nodes),
                                ..limits(depth)
                            },
                        )
                        .unwrap();
                    assert!(result.nodes <= nodes);
                    assert!(result.quiescence_nodes <= result.nodes);
                    if result.exact {
                        assert_eq!(result.projected_margin(p), full_score(p, &mut full));
                        if let Some(mv) = result.best_move {
                            let mut child = p;
                            child.play(mv).unwrap();
                            assert_eq!(full_score(child, &mut full), full_score(p, &mut full));
                        }
                    } else if nodes == 0 {
                        assert_eq!(result.stopped, StopReason::NodeLimit);
                    }
                    if let Some(mv) = result.best_move {
                        assert!(!p.is_drawn(mv).unwrap());
                    } else {
                        assert!(p.is_over());
                    }
                }
            }
        }
    }
    for cap in [
        SearchLimits {
            time: Some(Duration::ZERO),
            ..limits(0)
        },
        SearchLimits {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..limits(0)
        },
    ] {
        let p = three_arms();
        let result = Searcher::new(p.size(), 4096)
            .unwrap()
            .with_quiescence_limit(8)
            .unwrap()
            .analyze(p, cap)
            .unwrap();
        assert!(!result.exact);
        assert_eq!(result.nodes, 0);
        assert_eq!(result.quiescence_nodes, 0);
    }
}
