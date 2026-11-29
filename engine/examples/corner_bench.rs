//! Cold bounded searches, not a full 5x5 solve. All profiles use the same
//! current oracles and budgets, changing corner symmetry or full-bound joining.
use shark_engine::{BoardSize, Position, SearchLimits, Searcher};

fn random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
    value ^ (value >> 31)
}
fn sample(mut seed: u64, edges: u8) -> Position {
    let mut p = Position::default();
    while p.remaining_edges() > edges {
        let legal: Vec<_> = p.legal_moves().collect();
        let captures: Vec<_> = legal
            .iter()
            .copied()
            .filter(|&mv| p.preview(mv).unwrap().captures() > 0)
            .collect();
        let choices = if !captures.is_empty() {
            captures
        } else {
            let safe: Vec<_> = legal
                .iter()
                .copied()
                .filter(|&mv| {
                    let mut child = p;
                    child.play(mv).unwrap();
                    !child
                        .legal_moves()
                        .any(|reply| child.preview(reply).unwrap().captures() > 0)
                })
                .collect();
            if safe.is_empty() { legal } else { safe }
        };
        p.play(choices[(random(&mut seed) % choices.len() as u64) as usize])
            .unwrap();
    }
    p
}
fn main() {
    let mut nodes = 100_000;
    let mut small_nodes = None;
    let mut bytes = 2 << 20;
    let mut repeats = 2;
    let mut feature = "corners".to_owned();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--help" {
            println!(
                "corner_bench [--feature corners|bounds|pvs] [--nodes N] [--small-nodes N] [--tt-mb N] [--repeats N]\nAt most 1000000 nodes per search, 0..64 MiB table, 1..8 repeats; defaults corners, 100000, 2 and 2. --small-nodes caps only 2x2/3x3 at 20000000, otherwise the ordinary cap applies. Profile order alternates. Empty 2x2/3x3 and sixteen bounded 5x5 opening/midgame/ending positions. No full 5x5 solve."
            );
            return;
        }
        let value = args.next().expect("missing option value");
        match arg.as_str() {
            "--feature" => {
                assert!(["corners", "bounds", "pvs"].contains(&value.as_str()));
                feature = value;
            }
            "--nodes" => {
                nodes = value.parse().unwrap();
                assert!((1..=1_000_000).contains(&nodes));
            }
            "--small-nodes" => {
                let n = value.parse::<u64>().unwrap();
                assert!((1..=20_000_000).contains(&n));
                small_nodes = Some(n);
            }
            "--tt-mb" => {
                let mb: usize = value.parse().unwrap();
                assert!(mb <= 64);
                bytes = mb << 20;
            }
            "--repeats" => {
                repeats = value.parse::<u8>().unwrap();
                assert!((1..=8).contains(&repeats));
            }
            _ => panic!("unknown option {arg}"),
        }
    }
    let mut cases = vec![
        (
            "empty-2x2".to_owned(),
            Position::new(BoardSize::new(2).unwrap()),
        ),
        (
            "empty-3x3".to_owned(),
            Position::new(BoardSize::new(3).unwrap()),
        ),
    ];
    for seed in 818..822 {
        for edges in [40, 28, 24, 20] {
            cases.push((format!("game-{seed}-edges-{edges}"), sample(seed, edges)));
        }
    }
    println!("[");
    let mut first = true;
    for (name, p) in cases {
        let nodes = if p.size().side() <= 3 {
            small_nodes.unwrap_or(nodes)
        } else {
            nodes
        };
        let mut previous = None;
        for repeat in 0..repeats {
            for enabled in if repeat % 2 == 0 {
                [false, true]
            } else {
                [true, false]
            } {
                let corners = feature != "corners" || enabled;
                let dual = feature == "pvs" || feature == "bounds" && enabled;
                let result = Searcher::new(p.size(), bytes)
                    .unwrap()
                    .with_corner_symmetry(corners)
                    .with_dual_bounds(dual)
                    .with_principal_variation_search(feature == "pvs" && enabled)
                    .with_center_ordering(false)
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
                if result.exact {
                    if let Some(value) = previous {
                        assert_eq!(value, result.value);
                    }
                    if name == "empty-2x2" {
                        assert_eq!(result.value, 2);
                    }
                    if name == "empty-3x3" {
                        assert_eq!(result.value, -3);
                    }
                    previous = Some(result.value);
                }
                if !first {
                    println!(",");
                }
                first = false;
                print!(
                    "{{\"case\":\"{name}\",\"repeat\":{repeat},\"feature\":\"{feature}\",\"profile\":{enabled},\"size\":{},\"drawn\":\"{:015x}\",\"scores\":[{},{}],\"player\":{},\"edges_left\":{},\"node_limit\":{nodes},\"corners\":{corners},\"dual_bounds\":{dual},\"exact\":{},\"value\":{},\"best_move\":\"{}\",\"nodes\":{},\"depth\":{},\"table_hits\":{},\"corner_pruned\":{},\"bound_merges\":{},\"dual_hits\":{},\"pvs\":{},\"scout_searches\":{},\"scout_researches\":{},\"table_bytes\":{},\"elapsed_seconds\":{}}}",
                    p.size().side(),
                    p.drawn(),
                    p.scores()[0],
                    p.scores()[1],
                    p.player() as u8,
                    p.remaining_edges(),
                    result.exact,
                    result.value,
                    result.best_move.unwrap(),
                    result.nodes,
                    result.completed_depth,
                    result.table_hits,
                    result.corner_pruned,
                    result.bound_merges,
                    result.dual_hits,
                    result.principal_variation_search,
                    result.scout_searches,
                    result.scout_researches,
                    result.table_bytes,
                    result.elapsed.as_secs_f64()
                );
            }
        }
    }
    println!("\n]");
}
