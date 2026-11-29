use shark_engine::{BoardSize, Move, Position, SearchLimits, Searcher, topology::Graph};
use std::collections::HashSet;
use std::time::Duration;

fn position(size: BoardSize, drawn: u64) -> Position {
    let mut p = Position::new(size);
    for mv in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << mv.index(size).unwrap()) != 0 {
            p.play(mv).unwrap();
        }
    }
    p
}
fn main() {
    let small = BoardSize::new(2).unwrap();
    let mut keys = HashSet::new();
    for drawn in 0..=small.edge_mask() {
        let canonical = Graph::from_position(position(small, drawn)).canonicalize(256);
        assert!(canonical.complete);
        keys.insert(canonical.key);
    }
    eprintln!(
        "2x2: {} raw edge states -> {} exact graph identities",
        small.edge_mask() + 1,
        keys.len()
    );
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
    let mut opened = position(size, size.edge_mask() ^ remaining);
    opened.play("BA".parse().unwrap()).unwrap();
    let end = position(size, size.edge_mask() ^ 0x0210_4000_1008_0111);
    println!(
        "case,mode,remaining,exact,depth,nodes,topology_nodes,topology_hits,branches,truncated,elapsed_us,value,table_bytes"
    );
    for (name, p) in [
        ("empty-2x2", Position::new(small)),
        ("late-5x5", end),
        ("opened-five-chains", opened),
        ("opening-5x5", Position::default()),
    ] {
        for (mode, threshold) in [("geometric", 0), ("hybrid", 24), ("graph", 60)] {
            let limits = SearchLimits {
                time: Some(Duration::from_secs(2)),
                nodes: Some(100_000),
                depth: 60,
                cancel: None,
            };
            let result = Searcher::new(p.size(), 4 << 20)
                .unwrap()
                .with_capture_oracle(false)
                .with_capture_prefixes(false)
                .with_topology_limit(threshold)
                .unwrap()
                .analyze(p, limits)
                .unwrap();
            println!(
                "{name},{mode},{},{},{},{},{},{},{},{},{},{},{}",
                p.remaining_edges(),
                result.exact,
                result.completed_depth,
                result.nodes,
                result.topology_nodes,
                result.topology_hits,
                result.topology_branches,
                result.topology_truncated,
                result.elapsed.as_micros(),
                result.value,
                result.table_bytes
            );
        }
    }
}
