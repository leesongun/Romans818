use shark_engine::{
    BoardSize, Move, Player, Position, SearchLimits, Searcher, StopReason, endgame,
};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

fn unlimited() -> SearchLimits {
    SearchLimits {
        time: None,
        nodes: None,
        depth: 60,
        cancel: None,
    }
}

fn state(size: BoardSize, drawn: u64, player: Player) -> Position {
    let mut replay = Position::new(size);
    for mv in replay.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << mv.index(size).unwrap()) != 0 {
            replay.play(mv).unwrap();
        }
    }
    Position::from_parts(size, drawn, [replay.completed_boxes(), 0], player).unwrap()
}

// Independent full-score minimax: no alpha-beta, symmetry, endgame reduction,
// heuristic horizon, or mover-relative value convention.
type Reference = HashMap<(u64, u8, Player), i16>;
fn minimax(p: Position, memo: &mut Reference) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&value) = memo.get(&key) {
        return value;
    }
    let mut best = if p.player() == Player::Zero {
        i16::MIN
    } else {
        i16::MAX
    };
    for mv in p.legal_moves() {
        let mut child = p;
        child.play(mv).unwrap();
        let value = minimax(child, memo);
        best = if p.player() == Player::Zero {
            best.max(value)
        } else {
            best.min(value)
        };
    }
    memo.insert(key, best);
    best
}

#[test]
fn every_2x2_edge_state_and_both_players_match_full_score_minimax() {
    let size = BoardSize::new(2).unwrap();
    let mut reference = Reference::new();
    for center in [false, true] {
        let mut search = Searcher::new(size, 64 * 1024)
            .unwrap()
            .with_center_ordering(center);
        for drawn in 0..=size.edge_mask() {
            for player in [Player::Zero, Player::One] {
                let p = state(size, drawn, player);
                let expected = minimax(p, &mut reference);
                let result = search.analyze(p, unlimited()).unwrap();
                assert!(result.exact, "not solved: {drawn:x}");
                assert_eq!(
                    result.projected_margin(p),
                    expected,
                    "edges {drawn:x}, player {player:?}"
                );
                if let Some(mv) = result.best_move {
                    let mut child = p;
                    child.play(mv).unwrap();
                    assert_eq!(
                        minimax(child, &mut reference),
                        expected,
                        "suboptimal {mv} at {drawn:x}"
                    );
                } else {
                    assert!(p.is_over());
                }
            }
        }
    }
}

#[test]
fn disabled_and_collision_heavy_tables_preserve_values() {
    let size = BoardSize::new(2).unwrap();
    let mut reference = Reference::new();
    for bytes in [0, 16, 32, 1000] {
        let mut search = Searcher::new(size, bytes).unwrap();
        for drawn in (0..=size.edge_mask())
            .step_by(47)
            .filter(|n| n.count_ones() >= 6)
        {
            let p = state(size, drawn, Player::One);
            let result = search.analyze(p, unlimited()).unwrap();
            assert!(result.exact);
            assert!(result.table_bytes <= bytes);
            assert_eq!(result.projected_margin(p), minimax(p, &mut reference));
        }
    }
}

fn row_chains(side: u8, rows: &[u8]) -> Position {
    let size = BoardSize::new(side).unwrap();
    let mut remaining = 0;
    for &row in rows {
        for col in 0..=side {
            let mv = Move::new(2 * row + 1, 2 * col).unwrap();
            remaining |= 1 << mv.index(size).unwrap();
        }
    }
    state(size, size.edge_mask() ^ remaining, Player::Zero)
}

#[test]
fn closed_chains_and_loops_match_the_unreduced_game_tree() {
    let chain = row_chains(3, &[0]);
    let two_chains = row_chains(3, &[0, 2]);
    let mut missing = 0;
    let size = BoardSize::new(3).unwrap();
    // A four-loop on the bottom-right 2x2 boxes, independent of the top chain.
    for mv in [
        Move::new(3, 4),
        Move::new(4, 3),
        Move::new(5, 4),
        Move::new(4, 5),
    ] {
        missing |= 1 << mv.unwrap().index(size).unwrap();
    }
    let loop_only = state(size, size.edge_mask() ^ missing, Player::Zero);
    let mixed = state(size, chain.drawn() & loop_only.drawn(), Player::Zero);
    for (p, expected) in [(chain, -3), (two_chains, -2), (loop_only, -4), (mixed, -1)] {
        let ending = endgame::evaluate(p).expect("closed long components");
        assert_eq!(ending.value, expected);
        assert_eq!(p.margin() + ending.value, minimax(p, &mut Reference::new()));
        let mut search = Searcher::new(size, 0).unwrap();
        let result = search.analyze(p, unlimited()).unwrap();
        assert!(result.exact);
        assert_eq!(result.nodes, 1);
        assert_eq!(result.value, ending.value);
    }
    assert!(
        endgame::evaluate(row_chains(2, &[0, 1])).is_none(),
        "short chains must use general search"
    );
    let five = row_chains(5, &[0, 1, 2, 3, 4]);
    let result = Searcher::new(five.size(), 0)
        .unwrap()
        .analyze(five, unlimited())
        .unwrap();
    assert!(result.exact);
    assert_eq!(result.value, -9);
    assert_eq!(result.nodes, 1);
}

#[test]
fn declining_a_capture_can_be_the_only_optimal_move() {
    let mut p = row_chains(5, &[0, 2]);
    // Open a five-chain and take its first three boxes, leaving a two-box
    // handout and an unopened five-chain. Taking the next box loses control.
    for col in 0..=3 {
        p.play(Move::new(1, 2 * col).unwrap()).unwrap();
    }
    assert!(
        p.legal_moves()
            .any(|mv| p.preview(mv).unwrap().captures() > 0)
    );
    let result = Searcher::new(p.size(), 1024 * 1024)
        .unwrap()
        .analyze(p, unlimited())
        .unwrap();
    assert!(result.exact);
    assert_eq!(result.value, 3);
    let best = result.best_move.unwrap();
    assert_eq!(
        p.preview(best).unwrap().captures(),
        0,
        "must decline the available capture"
    );
    assert_eq!(best, Move::new(1, 10).unwrap());
    assert_eq!(
        result.projected_margin(p),
        minimax(p, &mut Reference::new())
    );
}

#[test]
fn random_5x5_endings_and_reused_scores_match_minimax() {
    let size = BoardSize::FIVE;
    let mut random = 0x818_5348_4152_4b21u64;
    let mut search = Searcher::new(size, 1024 * 1024).unwrap();
    for _ in 0..60 {
        let mut remaining = 0u64;
        while remaining.count_ones() < 7 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            remaining |= 1u64 << (random % 60);
        }
        let raw = state(size, size.edge_mask() ^ remaining, Player::Zero);
        let complete = raw.completed_boxes();
        let mut previous_value = None;
        for player in [Player::Zero, Player::One] {
            for score0 in [0, complete / 2, complete] {
                let p =
                    Position::from_parts(size, raw.drawn(), [score0, complete - score0], player)
                        .unwrap();
                let result = search.analyze(p, unlimited()).unwrap();
                assert!(result.exact);
                assert_eq!(
                    result.projected_margin(p),
                    minimax(p, &mut Reference::new())
                );
                if let Some(value) = previous_value {
                    assert_eq!(
                        result.value, value,
                        "mover-relative value depends only on edges"
                    );
                }
                previous_value = Some(result.value);
            }
        }
    }
}

#[test]
fn budgets_and_cancellation_never_claim_a_horizon_value_is_exact() {
    let p = Position::default();
    let mut search = Searcher::new(p.size(), 1024).unwrap();
    let cases = [
        (
            SearchLimits {
                nodes: Some(0),
                ..unlimited()
            },
            StopReason::NodeLimit,
        ),
        (
            SearchLimits {
                time: Some(Duration::ZERO),
                ..unlimited()
            },
            StopReason::TimeLimit,
        ),
        (
            SearchLimits {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..unlimited()
            },
            StopReason::Cancelled,
        ),
        (
            SearchLimits {
                depth: 0,
                ..unlimited()
            },
            StopReason::DepthLimit,
        ),
        (
            SearchLimits {
                nodes: Some(2),
                ..unlimited()
            },
            StopReason::NodeLimit,
        ),
        (
            SearchLimits {
                depth: 3,
                ..unlimited()
            },
            StopReason::DepthLimit,
        ),
    ];
    for (limits, reason) in cases {
        let cap = limits.nodes;
        let result = search.analyze(p, limits).unwrap();
        assert!(!result.exact);
        assert_eq!(result.stopped, reason);
        assert!(!p.is_drawn(result.best_move.unwrap()).unwrap());
        if let Some(cap) = cap {
            assert!(result.nodes <= cap);
        }
    }
    let full = state(p.size(), p.size().edge_mask(), Player::One);
    let terminal = search.analyze(full, unlimited()).unwrap();
    assert!(terminal.exact);
    assert_eq!(terminal.value, 0);
    assert!(terminal.best_move.is_none());
}

#[test]
fn any_early_exact_claim_under_a_budget_agrees_with_minimax() {
    let size = BoardSize::new(3).unwrap();
    let mut random = 818u64;
    for _ in 0..80 {
        let mut remaining = 0u64;
        while remaining.count_ones() < 8 {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            remaining |= 1 << ((random >> 32) % u64::from(size.edge_count()));
        }
        let p = state(size, size.edge_mask() ^ remaining, Player::One);
        let expected = minimax(p, &mut Reference::new());
        for depth in 0..=8 {
            let mut search = Searcher::new(size, 4096).unwrap();
            let result = search
                .analyze(
                    p,
                    SearchLimits {
                        depth,
                        nodes: Some(180),
                        ..unlimited()
                    },
                )
                .unwrap();
            assert!(result.nodes <= 180);
            if result.exact {
                assert_eq!(result.projected_margin(p), expected);
            }
        }
    }
}
