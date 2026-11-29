use shark_engine::{
    BoardSize, Move, Player, Position, SearchLimits, Searcher, evaluation::Evaluation,
};
use std::collections::HashMap;

fn limits() -> SearchLimits {
    SearchLimits {
        time: None,
        nodes: None,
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
    let values = p
        .legal_moves()
        .map(|mv| {
            let mut next = p;
            next.play(mv).unwrap();
            minimax(next, memo)
        })
        .collect::<Vec<_>>();
    let value = if p.player() == Player::Zero {
        *values.iter().max().unwrap()
    } else {
        *values.iter().min().unwrap()
    };
    memo.insert(key, value);
    value
}
fn assert_solved(search: &mut Searcher, p: Position, memo: &mut HashMap<(u64, u8, Player), i16>) {
    let expected = minimax(p, memo);
    let result = search.analyze(p, limits()).unwrap();
    assert!(result.exact);
    assert_eq!(
        result.projected_margin(p),
        expected,
        "drawn={:x}",
        p.drawn()
    );
    if let Some(mv) = result.best_move {
        let mut next = p;
        next.play(mv).unwrap();
        assert_eq!(
            minimax(next, memo),
            expected,
            "suboptimal {mv} at {:x}",
            p.drawn()
        );
    } else {
        assert!(p.is_over());
    }
}

#[test]
fn all_small_positions_and_early_proofs_agree_with_unreduced_minimax() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = HashMap::new();
    for mode in [
        Evaluation::Neutral,
        Evaluation::Tactical,
        Evaluation::Playout,
    ] {
        let mut search = Searcher::new(size, 8192)
            .unwrap()
            .with_chain_reduction(true)
            .with_evaluation(mode);
        for drawn in 0..=size.edge_mask() {
            let p = position(size, size.edge_mask() ^ drawn);
            assert_solved(&mut search, p, &mut memo);
            let mut bounded = Searcher::new(size, 256)
                .unwrap()
                .with_chain_reduction(true)
                .with_evaluation(mode);
            let result = bounded
                .analyze(
                    p,
                    SearchLimits {
                        depth: 0,
                        nodes: Some(30),
                        ..limits()
                    },
                )
                .unwrap();
            assert!(result.nodes <= 30);
            if result.exact {
                assert_eq!(result.projected_margin(p), minimax(p, &mut memo));
                if let Some(mv) = result.best_move {
                    let mut next = p;
                    next.play(mv).unwrap();
                    assert_eq!(minimax(next, &mut memo), result.projected_margin(p));
                }
            }
        }
    }
}

fn mask(moves: &[(u8, u8)]) -> u64 {
    moves.iter().fold(0, |bits, &(r, c)| {
        bits | (1 << Move::new(r, c).unwrap().index(BoardSize::FIVE).unwrap())
    })
}

#[test]
fn opened_paths_and_handouts_preserve_values_with_every_small_branching_remainder() {
    let size = BoardSize::FIVE;
    let core = [
        (7, 8),
        (9, 8),
        (8, 7),
        (8, 9),
        (10, 7),
        (10, 9),
        (7, 10),
        (9, 10),
    ];
    let paths = [
        mask(&[(1, 2), (1, 4), (1, 6), (1, 8), (1, 10)]), // Five-box half-open path.
        mask(&[(1, 8), (1, 10)]),                         // Two-box handout choice.
        mask(&[(2, 1), (2, 3), (3, 2)]),                  // Opened four-loop, no ground.
        mask(&[(2, 3), (3, 2)]), // Three boxes; four-box handout unavailable.
    ];
    let mut memo = HashMap::new();
    let mut search = Searcher::new(size, 1 << 20)
        .unwrap()
        .with_chain_reduction(true);
    for path in paths {
        for subset in 0..256 {
            let mut remaining = path;
            for (i, &edge) in core.iter().enumerate() {
                if subset & (1 << i) != 0 {
                    remaining |= mask(&[edge]);
                }
            }
            let p = position(size, remaining);
            assert_solved(&mut search, p, &mut memo);
            let shallow = Searcher::new(size, 0)
                .unwrap()
                .with_chain_reduction(true)
                .analyze(
                    p,
                    SearchLimits {
                        depth: 0,
                        nodes: Some(100),
                        ..limits()
                    },
                )
                .unwrap();
            if shallow.exact {
                assert_eq!(shallow.projected_margin(p), minimax(p, &mut memo));
            }
        }
    }
}

#[test]
fn a_chain_handout_and_an_opened_full_board_endgame_are_solved_without_branching_depth() {
    let size = BoardSize::FIVE;
    let mut remaining = 0;
    for row in 0..5 {
        for col in 0..=5 {
            remaining |= mask(&[(2 * row + 1, 2 * col)]);
        }
    }
    let mut p = position(size, remaining);
    p.play("BA".parse().unwrap()).unwrap();
    let result = Searcher::new(size, 0)
        .unwrap()
        .with_chain_reduction(true)
        .analyze(
            p,
            SearchLimits {
                depth: 0,
                ..limits()
            },
        )
        .unwrap();
    assert!(result.exact);
    assert_eq!(result.value, 9);
    assert_eq!(result.nodes, 1);
    assert_eq!(result.chain_hits, 1);
    for mv in ["BC", "BE", "BG"] {
        p.play(mv.parse().unwrap()).unwrap();
    }
    let handout = Searcher::new(size, 0)
        .unwrap()
        .with_chain_reduction(true)
        .analyze(
            p,
            SearchLimits {
                depth: 0,
                ..limits()
            },
        )
        .unwrap();
    assert!(handout.exact);
    assert_eq!(p.preview(handout.best_move.unwrap()).unwrap().captures(), 0);
    assert_eq!(handout.best_move.unwrap(), "BK".parse::<Move>().unwrap());
}
