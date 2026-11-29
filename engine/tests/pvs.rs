use shark_engine::{
    BoardSize, Move, Player, Position, SearchLimits, Searcher, StopReason, endgame,
    evaluation::Evaluation,
};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

fn position(size: BoardSize, drawn: u64, player: Player) -> Position {
    let mut p = Position::new(size);
    for mv in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << mv.index(size).unwrap()) != 0 {
            p.play(mv).unwrap();
        }
    }
    Position::from_parts(size, drawn, [p.completed_boxes(), 0], player).unwrap()
}
type Memo = HashMap<(u64, u8, Player), i16>;
fn score(p: Position, memo: &mut Memo) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&v) = memo.get(&key) {
        return v;
    }
    let values = p.legal_moves().map(|m| {
        let mut c = p;
        c.play(m).unwrap();
        score(c, memo)
    });
    let v = if p.player() == Player::Zero {
        values.max().unwrap()
    } else {
        values.min().unwrap()
    };
    memo.insert(key, v);
    v
}
fn limits(depth: u8) -> SearchLimits {
    SearchLimits {
        time: None,
        nodes: None,
        depth,
        cancel: None,
    }
}
fn plain(size: BoardSize, bytes: usize) -> Searcher {
    Searcher::new(size, bytes)
        .unwrap()
        .with_capture_oracle(false)
        .with_capture_prefixes(false)
        .with_component_oracle(false)
}

#[test]
fn every_small_mask_and_both_players_keep_exact_values_and_moves_with_scouts() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = Memo::new();
    let mut scouts = 0;
    let mut researches = 0;
    for (bytes, topology, corners, dual, evaluation) in [
        (0, 0, false, false, Evaluation::Neutral),
        (8192, 0, true, true, Evaluation::Neutral),
        (8192, 12, true, true, Evaluation::Neutral),
        (8192, 12, true, true, Evaluation::Linear),
    ] {
        let mut search = plain(size, bytes)
            .with_evaluation(evaluation)
            .with_topology_limit(topology)
            .unwrap()
            .with_corner_symmetry(corners)
            .with_dual_bounds(dual)
            .with_principal_variation_search(true);
        for drawn in 0..=size.edge_mask() {
            for player in [Player::Zero, Player::One] {
                let p = position(size, drawn, player);
                let expected = score(p, &mut memo);
                let r = search.analyze(p, limits(60)).unwrap();
                assert!(r.exact && r.principal_variation_search);
                assert!(r.table_bytes <= bytes);
                assert_eq!(
                    r.projected_margin(p),
                    expected,
                    "{drawn:x}, {bytes}, {player:?}"
                );
                if let Some(mv) = r.best_move {
                    let mut c = p;
                    c.play(mv).unwrap();
                    assert_eq!(score(c, &mut memo), expected);
                } else {
                    assert!(p.is_over());
                }
                scouts += r.scout_searches;
                researches += r.scout_researches;
            }
        }
    }
    assert!(scouts > 0 && researches > 0);
}

type HorizonMemo = HashMap<(u64, u8, Player, u8), i16>;
fn horizon(p: Position, depth: u8, full: &mut Memo, memo: &mut HorizonMemo) -> i16 {
    let key = (p.drawn(), p.scores()[0], p.player(), depth);
    if let Some(&v) = memo.get(&key) {
        return v;
    }
    if p.is_over() {
        return p.margin();
    }
    if endgame::evaluate(p).is_some() {
        return score(p, full);
    }
    if depth == 0 {
        return p.margin();
    }
    let values = p.legal_moves().map(|m| {
        let mut c = p;
        c.play(m).unwrap();
        horizon(c, depth - 1, full, memo)
    });
    let value = if p.player() == Player::Zero {
        values.max().unwrap()
    } else {
        values.min().unwrap()
    };
    memo.insert(key, value);
    value
}
#[test]
fn scout_failures_and_researches_preserve_independent_horizons_and_estimate_status() {
    let size = BoardSize::new(2).unwrap();
    let mut full = Memo::new();
    let mut reference = HorizonMemo::new();
    // The independent horizon has no retained full-game child proofs. Such
    // proofs can legitimately improve a cached search beyond that horizon.
    let mut search = plain(size, 0).with_principal_variation_search(true);
    for drawn in (0..=size.edge_mask()).step_by(17) {
        for depth in [0, 1, 2, 4] {
            for player in [Player::Zero, Player::One] {
                let p = position(size, drawn, player);
                let r = search.analyze(p, limits(depth)).unwrap();
                assert_eq!(
                    r.projected_margin(p),
                    horizon(p, depth, &mut full, &mut reference),
                    "{drawn:x}, {depth}, full {}, analysis {r:?}",
                    score(p, &mut full)
                );
                if r.exact {
                    assert_eq!(r.projected_margin(p), score(p, &mut full));
                }
            }
        }
    }
    let p = position(size, 0x1ba, Player::Zero);
    let mut warm = plain(size, 4096).with_principal_variation_search(true);
    assert!(warm.analyze(p, limits(60)).unwrap().exact);
    let r = warm.analyze(p, limits(1)).unwrap();
    assert!(r.exact && r.table_hits > 0);
    assert_eq!(r.projected_margin(p), score(p, &mut full));
    for evaluation in [
        Evaluation::Neutral,
        Evaluation::Tactical,
        Evaluation::Playout,
        Evaluation::Linear,
    ] {
        let mut candidate = plain(size, 0)
            .with_evaluation(evaluation)
            .with_principal_variation_search(true);
        let mut baseline = plain(size, 0)
            .with_evaluation(evaluation)
            .with_principal_variation_search(false);
        for drawn in (0..=size.edge_mask()).step_by(59) {
            let p = position(size, drawn, Player::One);
            let a = candidate.analyze(p, limits(2)).unwrap();
            let b = baseline.analyze(p, limits(2)).unwrap();
            assert_eq!(a.value, b.value, "{drawn:x}, {evaluation:?}");
            if a.exact {
                assert_eq!(a.projected_margin(p), score(p, &mut full));
            }
        }
    }
}

fn three_arms() -> Position {
    let size = BoardSize::FIVE;
    let mut remaining = 0;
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
fn capture_and_handout_windows_on_five_board_tails_match_absolute_score_minimax() {
    let p = three_arms();
    assert_eq!(p.remaining_edges(), 9);
    let edges = p
        .legal_moves()
        .map(|m| m.index(p.size()).unwrap())
        .collect::<Vec<_>>();
    let mut memo = Memo::new();
    for (bytes, topology, evaluation) in [
        (0, 0, Evaluation::Neutral),
        (8192, 60, Evaluation::Neutral),
        (8192, 60, Evaluation::Linear),
    ] {
        let mut search = plain(p.size(), bytes)
            .with_evaluation(evaluation)
            .with_topology_limit(topology)
            .unwrap()
            .with_principal_variation_search(true);
        for subset in 0..1u16 << edges.len() {
            let drawn = edges.iter().enumerate().fold(p.drawn(), |d, (i, e)| {
                d | (u64::from(subset & (1 << i) != 0) << e)
            });
            for player in [Player::Zero, Player::One] {
                let state = position(p.size(), drawn, player);
                let r = search.analyze(state, limits(60)).unwrap();
                assert!(r.exact);
                assert_eq!(r.projected_margin(state), score(state, &mut memo));
                if let Some(m) = r.best_move {
                    let mut c = state;
                    c.play(m).unwrap();
                    assert_eq!(score(c, &mut memo), score(state, &mut memo));
                }
            }
        }
    }
}

#[test]
fn interrupted_scouts_keep_budgeted_legal_recommendations_and_reset_counters() {
    let size = BoardSize::new(2).unwrap();
    let p = Position::new(size);
    let mut reference = Memo::new();
    let mut search = plain(size, 4096).with_principal_variation_search(true);
    for cap in [0, 1, 2, 7, 17, 32, 64, 128, 256] {
        let r = search
            .analyze(
                p,
                SearchLimits {
                    nodes: Some(cap),
                    ..limits(60)
                },
            )
            .unwrap();
        assert!(r.nodes <= cap && r.principal_variation_search);
        let m = r.best_move.unwrap();
        let mut c = p;
        c.play(m).unwrap();
        if r.exact {
            assert_eq!(r.projected_margin(p), score(p, &mut reference));
            assert_eq!(score(c, &mut reference), score(p, &mut reference));
        }
    }
    for (limit, reason) in [
        (
            SearchLimits {
                time: Some(Duration::ZERO),
                ..limits(60)
            },
            StopReason::TimeLimit,
        ),
        (
            SearchLimits {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..limits(60)
            },
            StopReason::Cancelled,
        ),
    ] {
        let r = search.analyze(p, limit).unwrap();
        assert_eq!(r.stopped, reason);
        assert_eq!(r.nodes, 0);
        assert_eq!(r.scout_searches, 0);
        assert_eq!(r.scout_researches, 0);
        assert!(!r.exact && r.best_move.is_some());
    }
    let r = Searcher::new(BoardSize::FIVE, 4096)
        .unwrap()
        .with_principal_variation_search(true)
        .analyze(
            Position::default(),
            SearchLimits {
                nodes: Some(256),
                ..limits(60)
            },
        )
        .unwrap();
    assert!(!r.exact && r.nodes <= 256);
}
