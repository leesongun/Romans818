use shark_engine::{
    BoardSize, Player, Position,
    topology::{self, Graph, GraphKey, GraphMove},
};
use shark_engine::{SearchLimits, Searcher};
use std::collections::HashMap;

fn state(size: BoardSize, drawn: u64) -> Position {
    let mut p = Position::new(size);
    for mv in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << mv.index(size).unwrap()) != 0 {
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
    if let Some(&value) = memo.get(&key) {
        return value;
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
fn every_2x2_graph_transition_matches_physical_rules_and_value() {
    let size = BoardSize::new(2).unwrap();
    let mut values = HashMap::<GraphKey, i16>::new();
    let mut reference = HashMap::new();
    for drawn in 0..=size.edge_mask() {
        let p = state(size, drawn);
        let graph = Graph::from_position(p);
        let canonical = graph.canonicalize(1000);
        assert!(canonical.complete);
        assert_eq!(graph.coins(), size.box_count() - p.completed_boxes());
        assert_eq!(graph.edge_count(), p.remaining_edges());
        let normalized = canonical.key.graph().unwrap();
        assert_eq!(
            normalized.canonicalize(1000).key,
            canonical.key,
            "canonicalization must be idempotent"
        );
        let final_margin = minimax(p, &mut reference);
        let future = (final_margin - p.margin()) * if p.player() == Player::Zero { 1 } else { -1 };
        if let Some(value) = values.insert(canonical.key, future) {
            assert_eq!(value, future, "isomorphic graphs have different values");
        }
        for mv in normalized.moves() {
            let physical = topology::physical_move(p, &canonical, mv)
                .expect("canonical action has a physical realization");
            let mut child = p;
            let result = child.play(physical).unwrap();
            let (child_graph, captured) = normalized.play(mv).unwrap();
            assert_eq!(captured, result.captures());
            assert_eq!(child_graph.edge_count() + 1, normalized.edge_count());
            assert_eq!(
                child_graph.canonicalize(1000).key,
                Graph::from_position(child).canonicalize(1000).key
            );
        }
    }
    assert!(
        values.len() < 300,
        "expected substantial nongeometric reduction, got {}",
        values.len()
    );
}

fn permuted(graph: Graph, order: &[u8]) -> Graph {
    // Build via the public move/identity interface rather than accessing the
    // normalizer's partition/color implementation.
    let mut inverse = [0; 25];
    for (v, &source) in order.iter().enumerate() {
        inverse[usize::from(source)] = v as u8;
    }
    let mut links = [0; 25];
    let mut ground = [0; 25];
    for mv in graph.moves() {
        let v = inverse[usize::from(mv.coin)];
        if let Some(other) = mv.other {
            let w = inverse[usize::from(other)];
            links[usize::from(v)] |= 1 << w;
            links[usize::from(w)] |= 1 << v;
        } else {
            ground[usize::from(v)] = graph.degree(mv.coin).unwrap()
                - graph
                    .moves()
                    .iter()
                    .filter(|m| {
                        m.other.is_some() && (m.coin == mv.coin || m.other == Some(mv.coin))
                    })
                    .count() as u8;
        }
    }
    Graph::new(graph.coins(), links, ground).unwrap()
}

#[test]
fn random_5x5_graphs_are_canonical_under_arbitrary_vertex_permutations() {
    let size = BoardSize::FIVE;
    let mut random = 0x818534841524b21u64;
    for _ in 0..80 {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        let graph = Graph::from_position(state(size, random & size.edge_mask()));
        let expected = graph.canonicalize(10000);
        assert!(expected.complete);
        let mut order: Vec<_> = (0..graph.coins()).collect();
        for _ in 0..5 {
            for i in (1..order.len()).rev() {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                order.swap(i, (random as usize) % (i + 1));
            }
            let transformed = permuted(graph, &order).canonicalize(10000);
            assert!(transformed.complete);
            assert_eq!(transformed.key, expected.key);
            assert_eq!(
                transformed.key.graph().unwrap().canonicalize(10000).key,
                expected.key
            );
        }
    }
    let full = Graph::from_position(Position::default()).canonicalize(10000);
    assert!(full.complete);
    assert!(full.branches < 1000);
}

#[test]
fn a_truncated_label_search_never_conflates_different_graphs() {
    let size = BoardSize::new(2).unwrap();
    let mut values = HashMap::new();
    let mut reference = HashMap::new();
    let mut truncated = 0;
    for drawn in 0..=size.edge_mask() {
        let p = state(size, drawn);
        let graph = Graph::from_position(p);
        let canonical = graph.canonicalize(0);
        if !canonical.complete {
            truncated += 1;
        }
        let value = (minimax(p, &mut reference) - p.margin())
            * if p.player() == Player::Zero { 1 } else { -1 };
        if let Some(prior) = values.insert(canonical.key, value) {
            assert_eq!(prior, value);
        }
        assert_eq!(canonical.key.graph().unwrap().coins(), graph.coins());
    }
    assert!(truncated > 0);
}

#[test]
fn malformed_keys_graphs_and_move_mappings_are_rejected() {
    assert!(Graph::new(26, [0; 25], [0; 25]).is_err());
    assert!(Graph::new(1, [0; 25], [0; 25]).is_err());
    let mut links = [0; 25];
    links[0] = 1;
    assert!(Graph::new(1, links, [0; 25]).is_err());
    assert!(GraphKey::from_words([u64::MAX; 6]).is_err());
    let p = Position::new(BoardSize::new(1).unwrap());
    let g = Graph::from_position(p);
    let canonical = g.canonicalize(100);
    let mv = GraphMove {
        coin: 0,
        other: None,
    };
    assert!(g.play(mv).is_ok());
    assert!(
        g.play(GraphMove {
            coin: 25,
            other: None
        })
        .is_err()
    );
    assert!(
        topology::physical_move(
            p,
            &canonical,
            GraphMove {
                coin: 0,
                other: Some(30)
            }
        )
        .is_none()
    );
    let mut wrong = canonical;
    wrong.order[0] = 24;
    assert!(topology::physical_move(p, &wrong, mv).is_none());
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
fn cache_modes_label_budgets_and_collisions_preserve_exact_values() {
    let size = BoardSize::new(2).unwrap();
    let mut reference = HashMap::new();
    for threshold in [0, 24, 60] {
        for branches in [0, 1, 256] {
            for bytes in [0, 128, 256, 8192] {
                let mut search = Searcher::new(size, bytes)
                    .unwrap()
                    .with_topology_limit(threshold)
                    .unwrap()
                    .with_topology_branches(branches);
                for drawn in (0..=size.edge_mask())
                    .step_by(31)
                    .filter(|mask| mask.count_ones() >= 5)
                {
                    let p = state(size, drawn);
                    let result = search.analyze(p, unlimited()).unwrap();
                    assert!(result.exact);
                    assert!(result.table_bytes <= bytes);
                    assert_eq!(result.projected_margin(p), minimax(p, &mut reference));
                    if let Some(mv) = result.best_move {
                        let mut next = p;
                        next.play(mv).unwrap();
                        assert_eq!(minimax(next, &mut reference), result.projected_margin(p));
                    }
                }
            }
        }
    }
}

#[test]
fn a_cached_graph_move_maps_to_a_different_physical_embedding() {
    let size = BoardSize::FIVE;
    let missing = |names: [&str; 2]| {
        names.iter().fold(0, |bits, text| {
            bits | (1u64
                << text
                    .parse::<shark_engine::Move>()
                    .unwrap()
                    .index(size)
                    .unwrap())
        })
    };
    let first = state(size, size.edge_mask() ^ missing(["AB", "AD"]));
    let second = state(size, size.edge_mask() ^ missing(["BA", "DK"]));
    let mut search = Searcher::new(size, 1 << 20)
        .unwrap()
        .with_capture_oracle(false)
        .with_capture_prefixes(false)
        .with_component_oracle(false)
        .with_topology_limit(24)
        .unwrap();
    let initial = search.analyze(first, unlimited()).unwrap();
    assert!(initial.exact);
    assert_eq!(initial.value, 2);
    let result = search
        .analyze(
            second,
            SearchLimits {
                depth: 1,
                nodes: Some(2),
                ..unlimited()
            },
        )
        .unwrap();
    assert!(result.exact);
    assert_eq!(result.value, 2);
    assert_eq!(result.topology_hits, 1);
    assert_eq!(
        second
            .preview(result.best_move.unwrap())
            .unwrap()
            .captures(),
        1
    );
}

#[test]
fn incomplete_graph_labeling_is_not_a_game_value_approximation() {
    let p = Position::new(BoardSize::new(2).unwrap());
    let result = Searcher::new(p.size(), 1 << 20)
        .unwrap()
        .with_topology_limit(24)
        .unwrap()
        .with_topology_branches(0)
        .analyze(p, unlimited())
        .unwrap();
    assert!(result.exact);
    assert_eq!(result.value, 2);
    assert!(result.topology_truncated > 0);
}
