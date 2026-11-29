//! Bounded paired playing-strength comparison. This plays games with capped
//! searches; it never launches a complete-game tablebase computation.
use shark_engine::montecarlo::MonteCarlo;
use shark_engine::{
    BoardSize, Player, Position, RootOrdering, SearchLimits, Searcher, evaluation::Evaluation,
};
use std::{
    env,
    time::{Duration, Instant},
};

struct Options {
    pairs: u32,
    opening: u8,
    nodes: u64,
    time: Option<Duration>,
    size: BoardSize,
    seed: u64,
    candidate: String,
    quiescence: u8,
}
fn options() -> Options {
    let mut result = Options {
        pairs: 4,
        opening: 8,
        nodes: 10_000,
        time: None,
        size: BoardSize::FIVE,
        seed: 818,
        candidate: "oracle".into(),
        quiescence: 8,
    };
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--help" {
            println!(
                "arena [--candidate oracle|prefix|components|quiescence|center|corners|bounds|pvs|identity|material|material-identity|linear|linear-identity|root-order|root-order-fine|chains|tactical|playout|combined|mcts|hybrid] [--quiescence-plies 8] [--pairs 4] [--size 5] [--opening 8] [--nodes 10000] [--time-ms N] [--seed 818]\nDefault candidate: oracle. Material compares proved all-box cutoffs against the preceding PVS defaults; material-identity enables the cutoffs on both sides. All historical profiles explicitly disable them. Root-order and root-order-fine compare rounded/finer calibrated root tie breaking against the current default, including PVS and neutral horizons. Linear compares its experimental evaluator against the current default including PVS; linear-identity uses that current configuration on both sides. Pvs compares against current full defaults with plain alpha-beta. Identity uses that same configuration on both sides. Bounds compares against the historical corner/component/prefix/opened-oracle player without PVS. Corners/center/quiescence compare against the component/prefix/opened-oracle player. Components compares against prefixes and the opened oracle. Prefix compares against that oracle alone. Other candidates compare against the older player without either reduction. Paired starts swap sides.\nAt most 64 pairs, 1000000 nodes and 1000 ms per move; no full-board solve."
            );
            std::process::exit(0);
        }
        let value = args.next().expect("missing option value");
        match arg.as_str() {
            "--pairs" => result.pairs = value.parse().unwrap(),
            "--size" => result.size = BoardSize::new(value.parse().unwrap()).unwrap(),
            "--opening" => result.opening = value.parse().unwrap(),
            "--nodes" => result.nodes = value.parse().unwrap(),
            "--time-ms" => result.time = Some(Duration::from_millis(value.parse().unwrap())),
            "--seed" => result.seed = value.parse().unwrap(),
            "--candidate" => result.candidate = value,
            "--quiescence-plies" => result.quiescence = value.parse().unwrap(),
            _ => panic!("unknown option {arg}"),
        }
    }
    assert!((1..=64).contains(&result.pairs));
    assert!((1..=1_000_000).contains(&result.nodes));
    assert!(result.quiescence <= 60);
    assert!(
        result
            .time
            .is_none_or(|time| time <= Duration::from_secs(1))
    );
    assert!(result.opening < result.size.edge_count());
    assert!(
        [
            "oracle",
            "prefix",
            "components",
            "quiescence",
            "center",
            "corners",
            "bounds",
            "pvs",
            "identity",
            "material",
            "material-identity",
            "linear",
            "linear-identity",
            "root-order",
            "root-order-fine",
            "chains",
            "tactical",
            "playout",
            "combined",
            "mcts",
            "hybrid"
        ]
        .contains(&result.candidate.as_str())
    );
    result
}
fn random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}
fn initial(options: &Options, seed: u64) -> Position {
    let mut p = Position::new(options.size);
    let mut state = seed;
    for _ in 0..options.opening {
        let safe: Vec<_> = p
            .legal_moves()
            .filter(|&mv| {
                let mut next = p;
                let captures = next.play(mv).unwrap().captures();
                captures == 0
                    && !next
                        .legal_moves()
                        .any(|reply| next.preview(reply).unwrap().captures() > 0)
            })
            .collect();
        if safe.is_empty() {
            break;
        }
        p.play(safe[(random(&mut state) as usize) % safe.len()])
            .unwrap();
    }
    p
}
#[derive(Default)]
struct Counters {
    moves: u64,
    nodes: u64,
    heuristic_leaves: u64,
    exact: u64,
    elapsed_ns: u128,
    offered_with_safe: u64,
    component_nodes: u64,
    component_hits: u64,
    quiescence_nodes: u64,
    corner_pruned: u64,
    bound_merges: u64,
    dual_hits: u64,
    scout_searches: u64,
    scout_researches: u64,
    root_order_evaluations: u64,
    material_cutoffs: u64,
    material_cache_hits: u64,
}
fn main() {
    let options = options();
    let current = [
        "linear",
        "linear-identity",
        "root-order",
        "root-order-fine",
        "material",
        "material-identity",
    ]
    .contains(&options.candidate.as_str());
    let material = ["material", "material-identity"].contains(&options.candidate.as_str());
    let baseline_material = options.candidate == "material-identity";
    let modern = current || ["pvs", "identity"].contains(&options.candidate.as_str());
    let started = Instant::now();
    let mut wins = 0;
    let mut losses = 0;
    let mut draws = 0;
    let mut margin = 0i32;
    let mut strategic = Counters::default();
    let mut neutral = Counters::default();
    let mut games = Vec::new();
    for pair in 0..options.pairs {
        let seed = options.seed.wrapping_add(u64::from(pair));
        let initial = initial(&options, seed);
        for side in [Player::Zero, Player::One] {
            let mut p = initial;
            let candidate_bytes = if options.candidate == "hybrid" {
                1 << 20
            } else {
                2 << 20
            };
            let mut mc = ["mcts", "hybrid"]
                .contains(&options.candidate.as_str())
                .then(|| MonteCarlo::new(options.size, candidate_bytes).unwrap());
            let mut a = Searcher::new(options.size, candidate_bytes)
                .unwrap()
                .with_capture_oracle(
                    modern
                        || [
                            "oracle",
                            "prefix",
                            "components",
                            "quiescence",
                            "center",
                            "corners",
                            "bounds",
                            "hybrid",
                        ]
                        .contains(&options.candidate.as_str()),
                )
                .with_capture_prefixes(
                    modern
                        || [
                            "prefix",
                            "components",
                            "quiescence",
                            "center",
                            "corners",
                            "bounds",
                        ]
                        .contains(&options.candidate.as_str()),
                )
                .with_component_oracle(
                    modern
                        || ["components", "quiescence", "center", "corners", "bounds"]
                            .contains(&options.candidate.as_str()),
                )
                .with_corner_symmetry(
                    modern || ["corners", "bounds"].contains(&options.candidate.as_str()),
                )
                .with_dual_bounds(modern || options.candidate == "bounds")
                .with_principal_variation_search(current || options.candidate == "pvs")
                .with_material_bounds(material)
                .with_root_ordering(match options.candidate.as_str() {
                    "root-order" => RootOrdering::Rounded,
                    "root-order-fine" => RootOrdering::Fine,
                    _ => RootOrdering::Natural,
                })
                .with_center_ordering(options.candidate == "center")
                .with_quiescence_limit(if options.candidate == "quiescence" {
                    options.quiescence
                } else {
                    0
                })
                .unwrap()
                .with_chain_reduction(
                    ["chains", "combined", "hybrid"].contains(&options.candidate.as_str()),
                )
                .with_evaluation(if options.candidate == "linear" {
                    Evaluation::Linear
                } else if modern
                    || [
                        "oracle",
                        "prefix",
                        "components",
                        "quiescence",
                        "center",
                        "corners",
                        "bounds",
                        "chains",
                        "mcts",
                        "hybrid",
                    ]
                    .contains(&options.candidate.as_str())
                {
                    Evaluation::Neutral
                } else if options.candidate == "tactical" {
                    Evaluation::Tactical
                } else {
                    Evaluation::Playout
                });
            let mut b = Searcher::new(options.size, 2 << 20)
                .unwrap()
                .with_capture_oracle(
                    modern
                        || [
                            "prefix",
                            "components",
                            "quiescence",
                            "center",
                            "corners",
                            "bounds",
                        ]
                        .contains(&options.candidate.as_str()),
                )
                .with_capture_prefixes(
                    modern
                        || ["components", "quiescence", "center", "corners", "bounds"]
                            .contains(&options.candidate.as_str()),
                )
                .with_component_oracle(
                    modern
                        || ["quiescence", "center", "corners", "bounds"]
                            .contains(&options.candidate.as_str()),
                )
                .with_corner_symmetry(modern || options.candidate == "bounds")
                .with_dual_bounds(modern)
                .with_principal_variation_search(current)
                .with_material_bounds(baseline_material)
                .with_center_ordering(false)
                .with_quiescence_limit(0)
                .unwrap()
                .with_chain_reduction(false)
                .with_evaluation(Evaluation::Neutral);
            let mut work = 0;
            while !p.is_over() {
                let improved = p.player() == side;
                let before = Instant::now();
                let limits = SearchLimits {
                    time: options.time,
                    nodes: Some(options.nodes),
                    depth: 60,
                    cancel: None,
                };
                let result = if improved
                    && (options.candidate == "mcts"
                        || (options.candidate == "hybrid" && p.remaining_edges() > 18))
                {
                    mc.as_mut().unwrap().analyze(p, limits)
                } else {
                    if improved { &mut a } else { &mut b }.analyze(p, limits)
                }
                .unwrap();
                let elapsed = before.elapsed().as_nanos();
                let selected = result.best_move.expect("nonterminal legal move");
                let mut selected_child = p;
                let capture = selected_child.play(selected).unwrap().captures();
                let offered_with_safe = capture == 0
                    && selected_child
                        .legal_moves()
                        .any(|reply| selected_child.preview(reply).unwrap().captures() > 0)
                    && p.legal_moves().any(|mv| {
                        let mut next = p;
                        next.play(mv).unwrap();
                        !next
                            .legal_moves()
                            .any(|reply| next.preview(reply).unwrap().captures() > 0)
                    });
                let counter = if improved {
                    &mut strategic
                } else {
                    &mut neutral
                };
                counter.moves += 1;
                counter.nodes += result.nodes;
                counter.heuristic_leaves += result.heuristic_leaves;
                counter.exact += u64::from(result.exact);
                counter.elapsed_ns += elapsed;
                counter.offered_with_safe += u64::from(offered_with_safe);
                counter.component_nodes += result.component_nodes;
                counter.component_hits += result.component_hits;
                counter.quiescence_nodes += result.quiescence_nodes;
                counter.corner_pruned += result.corner_pruned;
                counter.bound_merges += result.bound_merges;
                counter.dual_hits += result.dual_hits;
                counter.scout_searches += result.scout_searches;
                counter.scout_researches += result.scout_researches;
                counter.root_order_evaluations += result.root_order_evaluations;
                counter.material_cutoffs += result.material_cutoffs;
                counter.material_cache_hits += result.material_cache_hits;
                work += result.nodes;
                p.play(result.best_move.expect("nonterminal legal move"))
                    .unwrap();
            }
            let result = if side == Player::Zero {
                p.margin()
            } else {
                -p.margin()
            };
            margin += i32::from(result);
            if result > 0 {
                wins += 1;
            } else if result < 0 {
                losses += 1;
            } else {
                draws += 1;
            }
            games.push(format!("{{\"seed\":{seed},\"initial_drawn\":\"{:015x}\",\"strategic_player\":{},\"strategic_margin\":{result},\"nodes\":{work}}}",initial.drawn(),side as u8));
            eprintln!(
                "pair {}/{}, strategic player {}: {result:+}",
                pair + 1,
                options.pairs,
                side as u8
            );
        }
    }
    let counters = |c: &Counters| {
        format!(
            "{{\"moves\":{},\"nodes\":{},\"heuristic_leaves\":{},\"exact_moves\":{},\"elapsed_seconds\":{},\"offered_with_safe_alternative\":{},\"component_nodes\":{},\"component_hits\":{},\"quiescence_nodes\":{},\"corner_pruned\":{},\"bound_merges\":{},\"dual_hits\":{},\"scout_searches\":{},\"scout_researches\":{},\"root_order_evaluations\":{},\"material_cutoffs\":{},\"material_cache_hits\":{}}}",
            c.moves,
            c.nodes,
            c.heuristic_leaves,
            c.exact,
            c.elapsed_ns as f64 / 1e9,
            c.offered_with_safe,
            c.component_nodes,
            c.component_hits,
            c.quiescence_nodes,
            c.corner_pruned,
            c.bound_merges,
            c.dual_hits,
            c.scout_searches,
            c.scout_researches,
            c.root_order_evaluations,
            c.material_cutoffs,
            c.material_cache_hits
        )
    };
    println!(
        "{{\"candidate\":\"{}\",\"candidate_root_ordering\":{},\"candidate_material_bounds\":{material},\"baseline_material_bounds\":{baseline_material},\"current_oracle_control\":{modern},\"candidate_pvs\":{},\"baseline_pvs\":{current},\"quiescence_plies\":{},\"size\":{},\"pairs\":{},\"opening\":{},\"seed\":{},\"node_limit\":{},\"time_ms\":{},\"strategic_wins\":{wins},\"neutral_wins\":{losses},\"draws\":{draws},\"mean_strategic_margin\":{},\"strategic\":{},\"neutral\":{},\"elapsed_seconds\":{},\"games\":[{}]}}",
        options.candidate,
        ["root-order", "root-order-fine"].contains(&options.candidate.as_str()),
        current || options.candidate == "pvs",
        if options.candidate == "quiescence" {
            options.quiescence
        } else {
            0
        },
        options.size.side(),
        options.pairs,
        options.opening,
        options.seed,
        options.nodes,
        options
            .time
            .map(|t| t.as_millis().to_string())
            .unwrap_or_else(|| "null".into()),
        f64::from(margin) / f64::from(options.pairs * 2),
        counters(&strategic),
        counters(&neutral),
        started.elapsed().as_secs_f64(),
        games.join(",")
    );
}
