use shark_engine::{BoardSize, Move, Position, SearchLimits, Searcher};

fn position(drawn: u64) -> Position {
    let mut p = Position::default();
    for mv in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << mv.index(p.size()).unwrap()) != 0 {
            p.play(mv).unwrap();
        }
    }
    p
}

fn main() {
    let size = BoardSize::FIVE;
    let mut remaining = 0;
    for row in 0..5 {
        for col in 0..=5 {
            remaining |= 1
                << Move::new(2 * row + 1, 2 * col)
                    .unwrap()
                    .index(size)
                    .unwrap();
        }
    }
    let chains = position(size.edge_mask() ^ remaining);
    let mut two = 0;
    for row in [0, 2] {
        for col in 0..=5 {
            two |= 1
                << Move::new(2 * row + 1, 2 * col)
                    .unwrap()
                    .index(size)
                    .unwrap();
        }
    }
    let mut handout = position(size.edge_mask() ^ two);
    for col in 0..=3 {
        handout.play(Move::new(1, 2 * col).unwrap()).unwrap();
    }
    let end = position(size.edge_mask() ^ 0x0210_4000_1008_0111);
    println!(
        "case,edges_left,exact,depth,nodes,table_hits,endgame_hits,elapsed_us,future_margin,best_move"
    );
    for (name, p) in [
        ("empty-2x2", Position::new(BoardSize::new(2).unwrap())),
        ("five-long-chains", chains),
        ("decline-capture", handout),
        ("late-5x5", end),
        ("opening-5x5", Position::default()),
    ] {
        let limits = SearchLimits {
            time: None,
            nodes: Some(100_000),
            depth: 60,
            cancel: None,
        };
        let result = Searcher::new(p.size(), 4 * 1024 * 1024)
            .unwrap()
            .analyze(p, limits)
            .unwrap();
        println!(
            "{name},{},{},{},{},{},{},{},{},{}",
            p.remaining_edges(),
            result.exact,
            result.completed_depth,
            result.nodes,
            result.table_hits,
            result.endgame_hits,
            result.elapsed.as_micros(),
            result.value,
            result
                .best_move
                .map(|m| m.to_string())
                .unwrap_or_else(|| "-".into())
        );
    }
}
