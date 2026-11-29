use shark_engine::{BoardSize, Player, Position, SearchLimits, Searcher};
use std::collections::HashMap;

fn state(size: BoardSize, drawn: u64, player: Player) -> Position {
    let mut p = Position::new(size);
    for mv in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << mv.index(size).unwrap()) != 0 {
            p.play(mv).unwrap();
        }
    }
    Position::from_parts(size, drawn, [p.completed_boxes(), 0], player).unwrap()
}
type Memo = HashMap<(u64, u8, Player), i16>;
// Unpruned, absolute-score minimax, independent of cache provenance and bounds.
fn reference(p: Position, memo: &mut Memo) -> i16 {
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
        let score = reference(child, memo);
        value = if p.player() == Player::Zero {
            value.max(score)
        } else {
            value.min(score)
        };
    }
    memo.insert(key, value);
    value
}
fn unlimited() -> SearchLimits {
    SearchLimits {
        time: None,
        nodes: None,
        depth: 60,
        cancel: None,
    }
}

#[test]
fn every_small_mask_and_player_preserves_value_and_optimal_action_with_dual_bounds() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = Memo::new();
    let mut merges = 0;
    let mut hits = 0;
    for (bytes, topology) in [(0, 0), (16, 0), (8192, 0), (8192, 60)] {
        let mut search = Searcher::new(size, bytes)
            .unwrap()
            .with_topology_limit(topology)
            .unwrap()
            .with_dual_bounds(true);
        for drawn in 0..=size.edge_mask() {
            for player in [Player::Zero, Player::One] {
                let p = state(size, drawn, player);
                let result = search.analyze(p, unlimited()).unwrap();
                assert!(result.exact && result.dual_bounds);
                assert!(result.table_bytes <= bytes && result.dual_hits <= result.table_hits);
                assert_eq!(
                    result.projected_margin(p),
                    reference(p, &mut memo),
                    "{drawn:x}, {player:?}, {bytes}, {topology}"
                );
                if let Some(mv) = result.best_move {
                    let mut child = p;
                    child.play(mv).unwrap();
                    assert_eq!(
                        reference(child, &mut memo),
                        reference(p, &mut memo),
                        "{drawn:x}: {mv}"
                    );
                } else {
                    assert!(p.is_over());
                }
                merges += result.bound_merges;
                hits += result.dual_hits;
            }
        }
    }
    assert!(merges > 0 && hits > 0);
}

#[test]
fn resource_limited_dual_search_does_not_certify_an_unresolved_horizon() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = Memo::new();
    for (bytes, topology) in [(0, 0), (16, 0), (8192, 60)] {
        let mut search = Searcher::new(size, bytes)
            .unwrap()
            .with_topology_limit(topology)
            .unwrap()
            .with_capture_prefixes(false)
            .with_capture_oracle(false)
            .with_component_oracle(false)
            .with_dual_bounds(true)
            .with_quiescence_limit(2)
            .unwrap();
        for drawn in (0..=size.edge_mask()).step_by(37) {
            let p = state(size, drawn, Player::One);
            for depth in [0, 1, 3] {
                for nodes in [0, 1, 7, 64, 256] {
                    let result = search
                        .analyze(
                            p,
                            SearchLimits {
                                depth,
                                nodes: Some(nodes),
                                ..unlimited()
                            },
                        )
                        .unwrap();
                    assert!(result.nodes <= nodes && result.table_bytes <= bytes);
                    if result.exact {
                        assert_eq!(result.projected_margin(p), reference(p, &mut memo));
                        if let Some(mv) = result.best_move {
                            let mut child = p;
                            child.play(mv).unwrap();
                            assert_eq!(reference(child, &mut memo), reference(p, &mut memo));
                        }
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
}
