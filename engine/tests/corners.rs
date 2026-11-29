use shark_engine::{
    BoardSize, Move, Player, Position, SearchLimits, Searcher, evaluation::Evaluation,
};
use std::collections::{HashMap, HashSet};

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
// Absolute-score reference: no symmetry, pruning, component model or horizon.
fn reference(p: Position, memo: &mut Memo) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&score) = memo.get(&key) {
        return score;
    }
    let mut score = if p.player() == Player::Zero {
        i16::MIN
    } else {
        i16::MAX
    };
    for mv in p.legal_moves() {
        let mut child = p;
        child.play(mv).unwrap();
        let value = reference(child, memo);
        score = if p.player() == Player::Zero {
            score.max(value)
        } else {
            score.min(value)
        };
    }
    memo.insert(key, score);
    score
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
fn every_2x2_position_and_player_has_the_exact_value_and_an_optimal_retained_move() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = Memo::new();
    for bytes in [0, 16, 8192] {
        let mut search = Searcher::new(size, bytes)
            .unwrap()
            .with_corner_symmetry(true);
        for drawn in 0..=size.edge_mask() {
            for player in [Player::Zero, Player::One] {
                let p = state(size, drawn, player);
                let result = search.analyze(p, unlimited()).unwrap();
                assert!(result.exact);
                assert!(result.table_bytes <= bytes);
                let expected = reference(p, &mut memo);
                assert_eq!(
                    result.projected_margin(p),
                    expected,
                    "{drawn:x}, {player:?}, {bytes}"
                );
                if let Some(mv) = result.best_move {
                    let mut child = p;
                    child.play(mv).unwrap();
                    assert_eq!(reference(child, &mut memo), expected, "{drawn:x}: {mv}");
                } else {
                    assert!(p.is_over());
                }
            }
        }
    }
}

fn corner_flip(size: BoardSize, mut drawn: u64, flips: u8) -> u64 {
    let last = 2 * size.side();
    for (i, (a, b)) in [
        ((0, 1), (1, 0)),
        ((0, last - 1), (1, last)),
        ((last, 1), (last - 1, 0)),
        ((last, last - 1), (last - 1, last)),
    ]
    .into_iter()
    .enumerate()
    {
        let pair = (1 << Move::new(a.0, a.1).unwrap().index(size).unwrap())
            | (1 << Move::new(b.0, b.1).unwrap().index(size).unwrap());
        if flips & (1 << i) != 0 && (drawn & pair).count_ones() == 1 {
            drawn ^= pair;
        }
    }
    drawn
}
fn orient(size: BoardSize, drawn: u64, symmetry: u8) -> u64 {
    let mut result = 0;
    for mv in Position::new(size).legal_moves() {
        if drawn & (1 << mv.index(size).unwrap()) == 0 {
            continue;
        }
        let (mut row, mut col) = (mv.row(), mv.column());
        if symmetry >= 4 {
            col = 2 * size.side() - col;
        }
        for _ in 0..symmetry % 4 {
            (row, col) = (col, 2 * size.side() - row);
        }
        result |= 1 << Move::new(row, col).unwrap().index(size).unwrap();
    }
    result
}

#[test]
fn proved_cache_moves_map_back_across_corner_swaps_rotations_scores_and_players() {
    let size = BoardSize::FIVE;
    let remaining = [0, 30, 4, 25, 54, 29, 12, 44]
        .iter()
        .fold(0, |m, e| m | (1 << e));
    let drawn = size.edge_mask() ^ remaining;
    let mut search = Searcher::new(size, 1 << 20)
        .unwrap()
        .with_corner_symmetry(true)
        .with_dual_bounds(true)
        .with_capture_prefixes(false)
        .with_capture_oracle(false)
        .with_component_oracle(false);
    let mut memo = Memo::new();
    let initial = state(size, drawn, Player::Zero);
    let cold = search.analyze(initial, unlimited()).unwrap();
    assert!(cold.exact && cold.corner_pruned > 0);
    let mut pv = initial;
    for mv in cold.principal_variation {
        let expected = reference(pv, &mut memo);
        pv.play(mv).unwrap();
        assert_eq!(reference(pv, &mut memo), expected);
    }
    let mut distinct = HashSet::new();
    for flips in 0..16 {
        for symmetry in 0..8 {
            let transformed = orient(size, corner_flip(size, drawn, flips), symmetry);
            distinct.insert(transformed);
            for player in [Player::Zero, Player::One] {
                let raw = state(size, transformed, player);
                for score0 in [0, raw.completed_boxes() / 2, raw.completed_boxes()] {
                    let p = Position::from_parts(
                        size,
                        transformed,
                        [score0, raw.completed_boxes() - score0],
                        player,
                    )
                    .unwrap();
                    let result = search
                        .analyze(
                            p,
                            SearchLimits {
                                nodes: Some(2),
                                depth: 1,
                                ..unlimited()
                            },
                        )
                        .unwrap();
                    assert!(
                        result.exact,
                        "{transformed:x}, flips {flips}, symmetry {symmetry}"
                    );
                    assert_eq!(result.table_hits, 1);
                    assert_eq!(result.nodes, 2);
                    let expected = reference(p, &mut memo);
                    assert_eq!(result.projected_margin(p), expected);
                    let mut child = p;
                    child.play(result.best_move.unwrap()).unwrap();
                    assert_eq!(reference(child, &mut memo), expected);
                }
            }
        }
    }
    assert!(distinct.len() >= 16);
}

#[test]
fn playout_horizons_use_a_common_representative_for_corner_equivalent_boards() {
    let size = BoardSize::FIVE;
    let drawn = [0, 4, 25, 12, 32, 49].iter().fold(0, |m, e| m | (1 << e));
    let mut search = Searcher::new(size, 0)
        .unwrap()
        .with_corner_symmetry(true)
        .with_capture_prefixes(false)
        .with_capture_oracle(false)
        .with_component_oracle(false)
        .with_evaluation(Evaluation::Playout);
    let mut expected = None;
    for flips in 0..16 {
        for symmetry in 0..8 {
            let p = state(
                size,
                orient(size, corner_flip(size, drawn, flips), symmetry),
                Player::Zero,
            );
            let result = search
                .analyze(
                    p,
                    SearchLimits {
                        depth: 0,
                        ..unlimited()
                    },
                )
                .unwrap();
            assert!(!result.exact);
            assert!(result.playout_nodes > 0);
            if let Some(value) = expected {
                assert_eq!(result.value, value);
            }
            expected = Some(result.value);
        }
    }
}
