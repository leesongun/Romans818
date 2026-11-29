//! Bounded exact-ending comparison, never an opening/full-board solve. Every
//! case has maximum live degree two. Both players receive the same node cap.
use shark_engine::{BoardSize, Move, Player, Position, SearchLimits, Searcher};

fn position(remaining: u64) -> Position {
    let size = BoardSize::FIVE;
    let drawn = size.edge_mask() ^ remaining;
    let mut p = Position::new(size);
    for mv in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << mv.index(size).unwrap()) != 0 {
            p.play(mv).unwrap();
        }
    }
    Position::from_parts(size, drawn, [p.completed_boxes(), 0], Player::Zero).unwrap()
}
fn edge(row: u8, col: u8) -> u64 {
    1 << Move::new(row, col).unwrap().index(BoardSize::FIVE).unwrap()
}
fn mixed_rows() -> Position {
    // One 1-chain, one 4-chain, and four 5-chains, covering all 25 boxes.
    let mut remaining = edge(0, 1) | edge(1, 0) | edge(0, 3);
    for col in 2..=5 {
        remaining |= edge(1, 2 * col);
    }
    for row in 1..5 {
        for col in 0..=5 {
            remaining |= edge(2 * row + 1, 2 * col);
        }
    }
    position(remaining)
}
fn random_ending(mut seed: u64) -> Position {
    let size = BoardSize::FIVE;
    let mut order: Vec<_> = (0..size.edge_count()).collect();
    for i in (1..order.len()).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let at = (seed >> 32) as usize % (i + 1);
        order.swap(i, at);
    }
    let mut degree = [0u8; 25];
    let mut remaining = 0;
    for e in order {
        let mut adjacent = Vec::with_capacity(2);
        for row in 0..5 {
            for col in 0..5 {
                let boxes = edge(2 * row, 2 * col + 1)
                    | edge(2 * row + 1, 2 * col)
                    | edge(2 * row + 1, 2 * col + 2)
                    | edge(2 * row + 2, 2 * col + 1);
                if boxes & (1 << e) != 0 {
                    adjacent.push(usize::from(5 * row + col));
                }
            }
        }
        if adjacent.iter().all(|&b| degree[b] < 2) {
            remaining |= 1 << e;
            for b in adjacent {
                degree[b] += 1;
            }
        }
    }
    position(remaining)
}
fn main() {
    let mut args = std::env::args().skip(1);
    let nodes = match args.next().as_deref() {
        None => 100_000,
        Some("--nodes") => args
            .next()
            .expect("missing node limit")
            .parse::<u64>()
            .unwrap(),
        Some("--help") => {
            println!(
                "component_bench [--nodes N]\n1..100000 nodes per search, default 100000; 17 bounded degree-two endings, no full-board solve."
            );
            return;
        }
        Some(arg) => panic!("unknown option {arg}"),
    };
    assert!(args.next().is_none());
    assert!((1..=100_000).contains(&nodes));
    let mut cases = vec![("mixed-closed".to_owned(), mixed_rows())];
    cases.extend((818..834).map(|seed| (format!("degree-two-{seed}"), random_ending(seed))));
    println!("[");
    let mut first = true;
    for (name, p) in cases {
        for components in [false, true] {
            let result = Searcher::new(p.size(), 2 << 20)
                .unwrap()
                .with_component_oracle(components)
                .with_center_ordering(false)
                .with_corner_symmetry(false)
                .with_dual_bounds(false)
                .with_quiescence_limit(0)
                .unwrap()
                .analyze(
                    p,
                    SearchLimits {
                        time: None,
                        nodes: Some(nodes),
                        depth: 60,
                        cancel: None,
                    },
                )
                .unwrap();
            if !first {
                println!(",");
            }
            first = false;
            print!(
                "{{\"case\":\"{name}\",\"drawn\":\"{:015x}\",\"edges_left\":{},\"node_limit\":{nodes},\"components\":{components},\"exact\":{},\"value\":{},\"best_move\":\"{}\",\"nodes\":{},\"depth\":{},\"component_nodes\":{},\"component_hits\":{},\"elapsed_seconds\":{}}}",
                p.drawn(),
                p.remaining_edges(),
                result.exact,
                result.value,
                result.best_move.unwrap(),
                result.nodes,
                result.completed_depth,
                result.component_nodes,
                result.component_hits,
                result.elapsed.as_secs_f64()
            );
        }
    }
    println!("\n]");
}
