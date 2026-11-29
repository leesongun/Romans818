use shark_engine::{BoardSize, Player, Position, SearchLimits, StopReason, montecarlo::MonteCarlo};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

fn limits() -> SearchLimits {
    SearchLimits {
        time: None,
        nodes: Some(100_000),
        depth: 60,
        cancel: None,
    }
}
fn position(size: BoardSize, remaining: u64) -> Position {
    let mut p = Position::new(size);
    for mv in p.legal_moves().collect::<Vec<_>>() {
        if remaining & (1 << mv.index(size).unwrap()) == 0 {
            p.play(mv).unwrap();
        }
    }
    p
}
fn minimax(p: Position, memo: &mut HashMap<(u64, u8, Player), i16>) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&v) = memo.get(&key) {
        return v;
    }
    let mut best = if p.player() == Player::Zero {
        i16::MIN
    } else {
        i16::MAX
    };
    for mv in p.legal_moves() {
        let mut next = p;
        next.play(mv).unwrap();
        let value = minimax(next, memo);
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
fn complete_small_proofs_and_every_claimed_two_board_proof_match_independent_minimax() {
    let mut reference = HashMap::new();
    let size = BoardSize::new(1).unwrap();
    let mut search = MonteCarlo::new(size, 8192).unwrap();
    for remaining in 0..=size.edge_mask() {
        let p = position(size, remaining);
        let result = search.analyze(p, limits()).unwrap();
        assert!(result.exact, "one box left unsolved: {remaining:x}");
        assert_eq!(result.projected_margin(p), minimax(p, &mut reference));
        if let Some(mv) = result.best_move {
            let mut next = p;
            next.play(mv).unwrap();
            assert_eq!(minimax(next, &mut reference), result.projected_margin(p));
        }
    }
    let size = BoardSize::new(2).unwrap();
    reference.clear();
    let mut search = MonteCarlo::new(size, 128 << 10)
        .unwrap()
        .with_simulations(64);
    let mut proofs = 0;
    for remaining in 0..=size.edge_mask() {
        let p = position(size, remaining);
        let expected = minimax(p, &mut reference);
        for depth in [0, 2, 60] {
            let result = search
                .analyze(
                    p,
                    SearchLimits {
                        depth,
                        nodes: Some(256),
                        ..limits()
                    },
                )
                .unwrap();
            assert!(result.nodes <= 256);
            assert!(result.playout_nodes <= result.nodes);
            assert!(result.value.abs() <= i16::from(p.size().box_count() - p.completed_boxes()));
            if result.exact {
                proofs += 1;
                assert_eq!(
                    result.projected_margin(p),
                    expected,
                    "remaining={remaining:x}, depth={depth}"
                );
            }
            if let Some(mv) = result.best_move {
                assert!(!p.is_drawn(mv).unwrap());
                if result.exact {
                    let mut next = p;
                    next.play(mv).unwrap();
                    assert_eq!(minimax(next, &mut reference), expected);
                }
            } else {
                assert!(p.is_over());
            }
        }
    }
    assert!(proofs > 1000, "proof propagation was not exercised");
}

#[test]
fn work_memory_simulation_depth_and_cancellation_budgets_have_legal_fallbacks() {
    let p = Position::default();
    for (budget, reason) in [
        (
            SearchLimits {
                nodes: Some(0),
                ..limits()
            },
            StopReason::NodeLimit,
        ),
        (
            SearchLimits {
                nodes: Some(1),
                ..limits()
            },
            StopReason::NodeLimit,
        ),
        (
            SearchLimits {
                nodes: Some(17),
                ..limits()
            },
            StopReason::NodeLimit,
        ),
        (
            SearchLimits {
                time: Some(Duration::ZERO),
                ..limits()
            },
            StopReason::TimeLimit,
        ),
        (
            SearchLimits {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..limits()
            },
            StopReason::Cancelled,
        ),
        (
            SearchLimits {
                depth: 0,
                ..limits()
            },
            StopReason::DepthLimit,
        ),
    ] {
        let cap = budget.nodes;
        let mut search = MonteCarlo::new(p.size(), 65536).unwrap();
        let result = search.analyze(p, budget).unwrap();
        assert!(!result.exact);
        assert_eq!(result.stopped, reason);
        assert!(!p.is_drawn(result.best_move.unwrap()).unwrap());
        if let Some(cap) = cap {
            assert!(result.nodes <= cap);
        }
    }
    for bytes in [0, 64, 1024] {
        let mut search = MonteCarlo::new(p.size(), bytes).unwrap();
        assert!(search.tree_bytes() <= bytes);
        let result = search.analyze(p, limits()).unwrap();
        assert!(!result.exact);
        assert_eq!(result.stopped, StopReason::MemoryLimit);
    }
    for simulations in [0, 1] {
        let mut search = MonteCarlo::new(p.size(), 65536)
            .unwrap()
            .with_simulations(simulations);
        let result = search.analyze(p, limits()).unwrap();
        assert!(!result.exact);
        assert_eq!(result.stopped, StopReason::SimulationLimit);
        assert_eq!(result.simulations, simulations);
    }
    let mut search = MonteCarlo::new(p.size(), 0).unwrap().with_simulations(0);
    let terminal = search.analyze(position(p.size(), 0), limits()).unwrap();
    assert!(terminal.exact);
    assert_eq!(terminal.value, 0);
    assert!(terminal.best_move.is_none());
    assert!(
        search
            .analyze(Position::new(BoardSize::new(2).unwrap()), limits())
            .is_err()
    );
}

#[test]
fn opened_endgames_keep_capture_control_and_inexact_junctions_remain_unproven() {
    let size = BoardSize::FIVE;
    let mut remaining = 0;
    for row in 0..5 {
        for col in 0..=5 {
            remaining |= 1
                << shark_engine::Move::new(2 * row + 1, 2 * col)
                    .unwrap()
                    .index(size)
                    .unwrap();
        }
    }
    let mut p = position(size, remaining);
    p.play("BA".parse().unwrap()).unwrap();
    let mut search = MonteCarlo::new(size, 0).unwrap();
    let result = search.analyze(p, limits()).unwrap();
    assert!(result.exact);
    assert_eq!(result.value, 9);
    assert_eq!(result.nodes, 2);
    assert_eq!(result.chain_hits, 1);
    for mv in ["BC", "BE", "BG"] {
        p.play(mv.parse().unwrap()).unwrap();
    }
    let handout = search.analyze(p, limits()).unwrap();
    assert!(handout.exact);
    assert_eq!(p.preview(handout.best_move.unwrap()).unwrap().captures(), 0);
    let junction = position(size, 0x0430_000f_9080_0000);
    let unproved = search
        .analyze(
            junction,
            SearchLimits {
                nodes: Some(1),
                ..limits()
            },
        )
        .unwrap();
    assert!(!unproved.exact);
}
