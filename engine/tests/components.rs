use shark_engine::{BoardSize, Move, Player, Position, SearchLimits, Searcher, StopReason};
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

// Independent full-score minimax, without reductions, transposition keys,
// alpha-beta windows, or a component representation.
fn reference(p: Position, memo: &mut HashMap<(u64, u8, Player), i16>) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&value) = memo.get(&key) {
        return value;
    }
    let mut values = p.legal_moves().map(|mv| {
        let mut child = p;
        child.play(mv).unwrap();
        reference(child, memo)
    });
    let mut value = values.next().unwrap();
    for next in values {
        value = if p.player() == Player::Zero {
            value.max(next)
        } else {
            value.min(next)
        };
    }
    memo.insert(key, value);
    value
}

fn unlimited() -> SearchLimits {
    SearchLimits {
        time: None,
        nodes: None,
        depth: 0,
        cancel: None,
    }
}

fn degree_two(p: Position) -> bool {
    let side = p.size().side();
    for row in 0..side {
        for col in 0..side {
            let missing = [
                (2 * row, 2 * col + 1),
                (2 * row + 1, 2 * col),
                (2 * row + 1, 2 * col + 2),
                (2 * row + 2, 2 * col + 1),
            ]
            .into_iter()
            .filter(|&(r, c)| !p.is_drawn(Move::new(r, c).unwrap()).unwrap())
            .count();
            if missing > 2 {
                return false;
            }
        }
    }
    true
}

#[test]
fn every_2x2_component_ending_has_the_exact_value_and_an_optimal_physical_move() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = HashMap::new();
    let mut oracle_nodes = 0;
    for (bytes, topology_edges) in [(0, 0), (32, 0), (4096, 0), (4096, 60)] {
        let mut search = Searcher::new(size, bytes)
            .unwrap()
            .with_topology_limit(topology_edges)
            .unwrap()
            .with_capture_oracle(false)
            .with_capture_prefixes(false)
            .with_component_oracle(true);
        for drawn in 0..=size.edge_mask() {
            let p = position(size, drawn, Player::Zero);
            if !degree_two(p) {
                continue;
            }
            let result = search.analyze(p, unlimited()).unwrap();
            assert!(result.exact, "{drawn:x}, {bytes} bytes");
            assert!(result.table_bytes <= bytes);
            let expected = reference(p, &mut memo);
            assert_eq!(
                result.projected_margin(p),
                expected,
                "{drawn:x}, {bytes} bytes"
            );
            oracle_nodes += result.component_nodes;
            if let Some(mv) = result.best_move {
                let mut child = p;
                child.play(mv).unwrap();
                assert_eq!(reference(child, &mut memo), expected, "{drawn:x}: {mv}");
            } else {
                assert!(p.is_over());
            }
        }
    }
    assert!(oracle_nodes > 1000);
}

#[test]
fn mixed_short_chains_open_paths_and_loops_match_independent_minimax() {
    let size = BoardSize::FIVE;
    let mut short = 0;
    for mv in [Move::new(0, 1).unwrap(), Move::new(1, 0).unwrap()] {
        short |= 1 << mv.index(size).unwrap();
    }
    let mut long = 0;
    for col in 0..=5 {
        long |= 1 << Move::new(9, 2 * col).unwrap().index(size).unwrap();
    }
    let mut loop_edges = 0;
    for (r, c) in [(3, 4), (4, 3), (5, 4), (4, 5)] {
        loop_edges |= 1 << Move::new(r, c).unwrap().index(size).unwrap();
    }
    let original = size.edge_mask() ^ (short | long | loop_edges);
    let masks: Vec<_> = (0..size.edge_count())
        .filter(|&edge| original & (1 << edge) == 0)
        .collect();
    let mut reference_cache = HashMap::new();
    let mut search = Searcher::new(size, 8192)
        .unwrap()
        .with_component_oracle(true)
        .with_capture_oracle(false)
        .with_capture_prefixes(false);
    for cut in 0..(1 << masks.len()) {
        // All 4096 subpositions of a one-chain, five-chain and four-loop.
        let drawn = masks.iter().enumerate().fold(original, |d, (i, edge)| {
            d | ((u64::from(cut & (1 << i) != 0)) << edge)
        });
        let p = position(size, drawn, Player::One);
        let result = search.analyze(p, unlimited()).unwrap();
        assert!(result.exact);
        assert_eq!(
            result.projected_margin(p),
            reference(p, &mut reference_cache),
            "{drawn:x}"
        );
        if let Some(mv) = result.best_move {
            let mut child = p;
            child.play(mv).unwrap();
            assert_eq!(
                reference(child, &mut reference_cache),
                reference(p, &mut reference_cache),
                "{drawn:x}: {mv}"
            );
        }
    }
}

#[test]
fn component_search_respects_budgets_and_does_not_certify_junctions() {
    let size = BoardSize::new(2).unwrap();
    // Two isolated short chains along the top and bottom boundary.
    let mut remaining = 0;
    for (r, c) in [(0, 1), (1, 2), (0, 3), (4, 1), (3, 2), (4, 3)] {
        remaining |= 1 << Move::new(r, c).unwrap().index(size).unwrap();
    }
    let p = position(size, size.edge_mask() ^ remaining, Player::One);
    let expected = reference(p, &mut HashMap::new());
    for bytes in [0, 32, 4096] {
        for budget in [0, 1, 2, 7, 32, 128, 4096] {
            let mut search = Searcher::new(size, bytes)
                .unwrap()
                .with_component_oracle(true);
            let result = search
                .analyze(
                    p,
                    SearchLimits {
                        nodes: Some(budget),
                        ..unlimited()
                    },
                )
                .unwrap();
            assert!(result.nodes <= budget);
            assert!(!p.is_drawn(result.best_move.unwrap()).unwrap());
            if result.exact {
                assert_eq!(result.projected_margin(p), expected);
            } else {
                assert_eq!(result.stopped, StopReason::NodeLimit);
            }
        }
    }
    for limits in [
        SearchLimits {
            time: Some(Duration::ZERO),
            ..unlimited()
        },
        SearchLimits {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..unlimited()
        },
    ] {
        let result = Searcher::new(size, 4096)
            .unwrap()
            .with_component_oracle(true)
            .analyze(p, limits)
            .unwrap();
        assert!(!result.exact);
        assert_eq!(result.nodes, 0);
    }
    let p = Position::new(size);
    let result = Searcher::new(size, 4096)
        .unwrap()
        .with_component_oracle(true)
        .analyze(p, unlimited())
        .unwrap();
    assert!(!result.exact);
    assert_eq!(result.component_nodes, 0);
}
