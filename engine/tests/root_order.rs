use shark_engine::{
    BoardSize, Move, Player, Position, RootOrdering, SearchLimits, Searcher, StopReason, endgame,
    evaluation::Evaluation,
};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

fn position(size: BoardSize, drawn: u64, player: Player) -> Position {
    let mut p = Position::new(size);
    for m in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << m.index(size).unwrap()) != 0 {
            p.play(m).unwrap();
        }
    }
    Position::from_parts(size, drawn, [p.completed_boxes(), 0], player).unwrap()
}
type Memo = HashMap<(u64, u8, Player), i16>;
// Independent absolute-score minimax, without pruning or heuristic estimates.
fn minimax(p: Position, memo: &mut Memo) -> i16 {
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
        minimax(c, memo)
    });
    let v = if p.player() == Player::Zero {
        values.max().unwrap()
    } else {
        values.min().unwrap()
    };
    memo.insert(key, v);
    v
}
fn horizon(p: Position, depth: u8, full: &mut Memo) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    if endgame::evaluate(p).is_some() {
        return minimax(p, full);
    }
    if depth == 0 {
        return p.margin();
    }
    let values = p.legal_moves().map(|m| {
        let mut c = p;
        c.play(m).unwrap();
        horizon(c, depth - 1, full)
    });
    if p.player() == Player::Zero {
        values.max().unwrap()
    } else {
        values.min().unwrap()
    }
}
fn limits(depth: u8) -> SearchLimits {
    SearchLimits {
        time: None,
        nodes: None,
        depth,
        cancel: None,
    }
}
fn search(size: BoardSize, bytes: usize) -> Searcher {
    Searcher::new(size, bytes)
        .unwrap()
        .with_capture_oracle(false)
        .with_capture_prefixes(false)
        .with_component_oracle(false)
        .with_root_ordering(RootOrdering::Fine)
}
fn check_exact(p: Position, s: &mut Searcher, memo: &mut Memo) -> u64 {
    let r = s.analyze(p, limits(60)).unwrap();
    assert!(r.exact && r.root_ordering != RootOrdering::Natural);
    assert_eq!(r.evaluation, Evaluation::Neutral);
    assert!(r.root_order_evaluations <= r.nodes);
    let v = minimax(p, memo);
    assert_eq!(
        r.projected_margin(p),
        v,
        "{:x}, {:?}",
        p.drawn(),
        p.player()
    );
    if let Some(m) = r.best_move {
        let mut c = p;
        c.play(m).unwrap();
        assert_eq!(minimax(c, memo), v);
    } else {
        assert!(p.is_over());
    }
    r.root_order_evaluations
}

#[test]
fn root_predictions_keep_every_small_value_and_an_optimal_move_with_and_without_scouts() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = Memo::new();
    for (bytes, pvs, mode) in [
        (0, false, RootOrdering::Rounded),
        (8192, true, RootOrdering::Rounded),
        (0, false, RootOrdering::Fine),
        (8192, true, RootOrdering::Fine),
    ] {
        let mut s = search(size, bytes)
            .with_root_ordering(mode)
            .with_principal_variation_search(pvs);
        let mut predictions = 0;
        for drawn in 0..=size.edge_mask() {
            for player in [Player::Zero, Player::One] {
                predictions += check_exact(position(size, drawn, player), &mut s, &mut memo);
            }
        }
        assert!(predictions > 0);
    }
}

#[test]
fn root_ordering_preserves_uncached_neutral_horizons_and_uses_warm_proofs_before_predictions() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = Memo::new();
    let mut s = search(size, 0);
    for drawn in (0..=size.edge_mask()).step_by(17) {
        for player in [Player::Zero, Player::One] {
            let p = position(size, drawn, player);
            for depth in [0, 1, 2, 4] {
                let r = s.analyze(p, limits(depth)).unwrap();
                assert_eq!(r.projected_margin(p), horizon(p, depth, &mut memo));
                if r.exact {
                    assert_eq!(r.projected_margin(p), minimax(p, &mut memo));
                }
            }
        }
    }
    let p = Position::new(size);
    let mut warm = search(size, 8192);
    assert!(warm.analyze(p, limits(60)).unwrap().exact);
    warm = warm.with_root_ordering(RootOrdering::Rounded);
    let r = warm
        .analyze(
            p,
            SearchLimits {
                nodes: Some(2),
                ..limits(1)
            },
        )
        .unwrap();
    assert!(r.exact && r.table_hits > 0);
    assert_eq!(r.root_order_evaluations, 0);
    assert_eq!(r.projected_margin(p), minimax(p, &mut memo));
}

#[test]
fn every_small_five_board_ladder_tail_keeps_capture_and_control_values() {
    let size = BoardSize::FIVE;
    let edges = [(1, 2), (1, 4), (3, 2), (3, 4), (2, 1), (2, 3), (2, 5)]
        .map(|(r, c)| Move::new(r, c).unwrap().index(size).unwrap());
    let mut memo = Memo::new();
    let mut predictions = 0;
    for (bytes, mode) in [
        (0, RootOrdering::Rounded),
        (8192, RootOrdering::Rounded),
        (0, RootOrdering::Fine),
        (8192, RootOrdering::Fine),
    ] {
        let mut s = search(size, bytes)
            .with_root_ordering(mode)
            .with_topology_limit(if bytes == 0 { 0 } else { 60 })
            .unwrap();
        for mask in 0..128u64 {
            let remaining = edges
                .iter()
                .enumerate()
                .fold(0, |r, (i, e)| r | (((mask >> i) & 1) << e));
            for player in [Player::Zero, Player::One] {
                predictions += check_exact(
                    position(size, size.edge_mask() ^ remaining, player),
                    &mut s,
                    &mut memo,
                );
            }
        }
    }
    assert!(predictions > 0);
}

#[test]
fn predictions_are_once_per_root_budgeted_and_never_certify_an_opening() {
    let p = Position::new(BoardSize::FIVE);
    let mut s = search(p.size(), 0);
    let r = s.analyze(p, limits(2)).unwrap();
    assert!(!r.exact);
    assert_eq!(r.value, 0);
    assert_eq!(r.root_order_evaluations, 56);
    assert!(r.nodes > r.root_order_evaluations);
    for cap in [0, 1, 2, 3, 17, 37] {
        let r = s
            .analyze(
                p,
                SearchLimits {
                    nodes: Some(cap),
                    ..limits(60)
                },
            )
            .unwrap();
        assert!(!r.exact && r.nodes <= cap);
        assert_eq!(r.stopped, StopReason::NodeLimit);
        assert!(r.root_order_evaluations <= r.nodes);
        assert!(p.preview(r.best_move.unwrap()).is_ok());
    }
    for (time, cancel, reason) in [
        (Some(Duration::ZERO), None, StopReason::TimeLimit),
        (
            None,
            Some(Arc::new(AtomicBool::new(true))),
            StopReason::Cancelled,
        ),
    ] {
        let r = s
            .analyze(
                p,
                SearchLimits {
                    time,
                    cancel,
                    ..limits(60)
                },
            )
            .unwrap();
        assert!(!r.exact && r.root_order_evaluations == 0);
        assert_eq!(r.stopped, reason);
    }
}
